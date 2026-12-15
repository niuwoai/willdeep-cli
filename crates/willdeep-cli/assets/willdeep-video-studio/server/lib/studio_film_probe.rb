# frozen_string_literal: true

require_relative "studio_assets"
require_relative "studio_renderer"
require_relative "video_qa"

# The timeline is the same cumulative frame clock used by StudioRenderer.
class StudioFilmProbe
  attr_reader :info, :timeline, :path, :duration, :issues, :levels

  def initialize(path, plan, assets)
    @path, @plan, @assets = path, plan, assets
    @info = FFmpegTool.probe(path)
    @duration = @info && @info["durationMs"]
    raise ArgumentError, "需要可解码、时长不超过五分钟的视频。" unless @duration && @duration.between?(250, 300_100) && @info["hasVideo"]
    @issues, @levels = [], {}
    cursor = 0
    elapsed = 0.0
    @timeline = Array(plan && plan["shots"]).each_with_index.map do |shot, i|
      elapsed += shot["durationSec"]
      stop = ((elapsed * StudioRenderer::FPS).round * 1000.fdiv(StudioRenderer::FPS)).round
      entry = { "shot" => i + 1, "firstMs" => cursor, "lastMs" => stop }
      cursor = stop
      entry
    end
  end

  def shot_at(ms)
    slot = @timeline.find { |s| ms < s["lastMs"] } || @timeline.last
    slot && slot["shot"]
  end

  def scan
    ffmpeg = FFmpegTool.find("ffmpeg")
    command = [ffmpeg, "-nostdin", "-hide_banner", "-nostats", "-xerror", *StudioAssets::INPUT_OPTIONS,
               "-v", "info", "-threads", "2", "-i", path, "-map", "0:V:0",
               "-vf", "scale=320:-2,blackdetect=d=0.45:pix_th=0.06,freezedetect=n=-55dB:d=1.5"]
    command += ["-map", "0:a:0", "-af", "silencedetect=noise=-50dB:d=1.2,volumedetect"] if info["hasAudio"]
    log = FFmpegTool.run!(command + %w[-f null -], timeout: 600, return_log: true)
    log.scan(/black_start:([\d.]+) black_end:([\d.]+)/).each do |a, b|
      issue("black", a, b, "连续黑屏，请核对是否为有意留黑。", "must")
    end
    intervals(log, /freeze_start: ([\d.]+)/, /freeze_end: ([\d.]+)/, "freeze", "画面长时间静止，核对是否为静态展示。")
    if info["hasAudio"]
      intervals(log, /silence_start: ([\d.]+)/, /silence_end: ([\d.]+)/, "silence", "音轨存在持续静音。")
      mean = log[/mean_volume: (-?[\d.]+) dB/, 1]
      peak = log[/max_volume: (-?[\d.]+) dB/, 1]
      raise ArgumentError, "无法测得音轨电平。" unless mean && peak
      @levels = { "meanDb" => mean.to_f, "peakDb" => peak.to_f }
      if peak.to_f <= -50
        issue("muted", 0, duration / 1000.0, "整条音轨几乎无声。", "must")
      elsif peak.to_f > -0.2 || peak.to_f < -18
        gain = (-3 - peak.to_f).round(1).clamp(-6, 24)
        issue("level", 0, duration / 1000.0, "音轨峰值 #{peak} dB，建议调整增益。", "must", "gain", gain)
      end
    end
    check_timeline if @plan
    self
  end

  def frames(times, dir, width: 960)
    times.uniq.sort.map do |ms|
      target = File.join(dir, "frame-#{ms}.jpg")
      unless File.size?(target)
        extract(ms, target, %W[-map 0:V:0 -frames:v 1 -an -vf scale=#{width}:#{width}:force_original_aspect_ratio=decrease -q:v 3])
      end
      [ms, target]
    end
  end

  def audio(first, last, dir)
    raise ArgumentError, "这条视频没有音轨。" unless info["hasAudio"]
    target = File.join(dir, "audio-#{first}-#{last}.wav")
    extract(first, target, %W[-map 0:a:0 -vn -t #{(last - first) / 1000.0} -ac 1 -ar 16000 -c:a pcm_s16le])
    raise ArgumentError, "指定时间段的音轨不完整。" if File.size(target) < (last - first - 100).clamp(1, 60_000) * 32
    target
  end

  def sheets(media)
    result = VideoQA.new(media_host: media).material({ "id" => Digest::SHA256.file(path).hexdigest, "outputPath" => path })
    raise ArgumentError, "视频拼图提取失败。" unless result["ok"]
    result
  end

  private

  def extract(ms, target, options)
    FFmpegTool.run!([FFmpegTool.find("ffmpeg"), "-nostdin", "-y", *StudioAssets::INPUT_OPTIONS,
                     "-ss", (ms / 1000.0).to_s, "-i", path, "-map_metadata", "-1", *options, target], timeout: 60)
    raise ArgumentError, "无法提取该时段的媒体。" unless File.size?(target)
  end

  def intervals(log, start_pattern, end_pattern, rule, reason)
    ends = log.scan(end_pattern).flatten
    log.scan(start_pattern).flatten.each_with_index do |a, i|
      issue(rule, a, ends[i] || duration / 1000.0, reason, "advice")
    end
  end

  def issue(rule, a, b, reason, level, action = "none", value = nil)
    first = (a.to_f * 1000).round.clamp(0, duration - 1)
    last = (b.to_f * 1000).round.clamp(first + 1, duration)
    @issues << { "rule" => rule, "firstMs" => first, "lastMs" => last, "level" => level,
                 "shot" => shot_at(first), "reason" => reason, "action" => action, "value" => value, "source" => "local" }
  end

  def check_timeline
    @timeline.each_with_index do |slot, i|
      shot = @plan["shots"][i]
      first, last = slot.values_at("firstMs", "lastMs").map { |v| v / 1000.0 }
      if shot["caption"].to_s.length > (last - first) * 12
        issue("reading", first, last, "字幕密度超过每秒 12 字，请检查阅读时间。", "advice")
      end
      next if shot["assetId"].to_s.empty?
      asset = @assets.fetch(shot["assetId"])
      next unless asset["kind"] == "video"
      latest = (asset["durationSec"] - (last - first)).floor(3)
      next if shot["startSec"].to_f <= latest + 0.15
      if latest >= 0
        issue("overrun", first, last, "入点过晚，渲染器会重复最后一帧。", "must", "seek", latest)
      else
        issue("short", first, last, "素材短于镜头，尾帧被延长。", "advice")
      end
    end
  end
end
