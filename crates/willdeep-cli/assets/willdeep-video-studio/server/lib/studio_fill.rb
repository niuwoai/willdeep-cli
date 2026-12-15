# frozen_string_literal: true
require_relative "studio_direction"

require "digest/sha2"
require "fileutils"
require "json"
require "securerandom"
require_relative "aspect_ratios"
require_relative "studio_coverage"
require_relative "studio_generation"
require_relative "studio_casting"

# A fill buys only text-to-video candidates. Each slot is reserved durably
# before submission so a restarted Studio job never rebuys a missing task.
class StudioFill
  PROPERTIES = {
    shotNumbers: { type: "array", minItems: 1, maxItems: 40, uniqueItems: true,
      items: { type: "integer", minimum: 1, maximum: 80 },
      description: "1-based shots to replace. Omit to fill only shots without media." },
    candidates: { type: "integer", minimum: 1, maximum: 3, default: 1 },
    maxVideos: { type: "integer", minimum: 1, maximum: 120, description: "Exact approved shot count × candidates per shot." },
    confirmVision: { type: "boolean" }, maxVisionCalls: { type: "integer", minimum: 0, maximum: 120 },
    confirmExternal: { type: "boolean" }, confirmPaid: { type: "boolean" }
  }.freeze
  Pause = Class.new(StandardError)
  Unconfirmed = Class.new(StandardError)
  Stop = Class.new(StandardError)

  # StudioService validates the editable plan first. Reject the whole order
  # before spending anything, including problems on its very last shot.
  def self.validate(input, videos)
    id, plan, count = input.values_at("requestID", "plan", "candidates")
    unless id.is_a?(String) && id.length.between?(1, 96) && !id.strip.empty? && !id.match?(/[[:cntrl:]]/)
      raise ArgumentError, "请提供 1 至 96 字的 requestID，恢复任务时请沿用原值。"
    end
    unless input["confirmExternal"] == true && input["confirmPaid"] == true
      raise ArgumentError, "请明确授权发送创作要求、画面描述并付费生成视频。"
    end
    shots = plan.fetch("shots")
    targets = input.fetch("shotNumbers") { shots.each_index.select { |i| shots[i]["assetId"].to_s.empty? }.map(&:succ) }
    unless targets.is_a?(Array) && targets.size.between?(1, 40) && targets.uniq == targets &&
           targets.all? { |n| n.is_a?(Integer) && n.between?(1, shots.size) }
      raise ArgumentError, "请选择 1 至 40 个不重复的有效镜头，省略镜号时仅补未选画面的镜头。"
    end
    count = 1 unless input.key?("candidates")
    unless count.is_a?(Integer) && count.between?(1, 3) && input["maxVideos"].is_a?(Integer) && input["maxVideos"] == targets.size * count
      raise ArgumentError, "每镜可生成 1 至 3 条，授权总条数必须等于镜头数乘以每镜候选数。"
    end
    if input.key?("maxVisionCalls") || input.key?("confirmVision")
      unless input["confirmVision"] == true && input["maxVisionCalls"].is_a?(Integer) && input["maxVisionCalls"] == input["maxVideos"]
        raise ArgumentError, "请单独授权发送候选抽帧、画面描述及导演画面设定，额度须等于候选总数。"
      end
    end
    targets.each do |number|
      shot = shots[number - 1]
      raise ArgumentError, "请先填写第 #{number} 镜的画面描述。" if shot["visual"].to_s.strip.empty?
      raise ArgumentError, "第 #{number} 镜超过 15 秒，请先拆分镜头。" if shot["durationSec"] > 15
    end
    if referenced(plan, targets).size + targets.size > 40
      raise ArgumentError, "补镜后会超过 40 份在用素材，请精简分镜或音轨。"
    end
    raise ArgumentError, "请先安装 ffmpeg 和 ffprobe。" unless FFmpegTool.available?
    raise ArgumentError, "请先配置视频生成服务。" unless videos && videos.status["apiConfigured"]
    input.merge("shotNumbers" => targets.sort, "candidates" => count)
  end

  def self.referenced(plan, skip = [])
    ids = [plan["audioId"], plan["musicId"], plan.dig("branding", "avatarId")]
    ids.concat(Array(plan["audioClips"]).map { |clip| clip["assetId"] })
    plan["shots"].each_with_index { |shot, i| ids << shot["assetId"] unless skip.include?(i + 1) }
    ids.compact.reject(&:empty?).uniq
  end

  def initialize(videos:, generation:, assets:, root:, critic: nil)
    @critic = critic || StudioCasting.new(assets: assets)
    @videos, @generation, @assets = videos, generation, assets
    @directory = File.join(root, "fill")
  end

  def run(input, context)
    @input, @context = self.class.validate(input, @videos), context
    @plan = @input.fetch("plan")
    if StudioCoverage.protected?(@plan, @input["shotNumbers"], assets: @assets)
      raise ArgumentError, "本方案明确要求原始录屏或实拍，请先选用上传的视频并保留相应镜头，无法用生成视频代替。"
    end
    @key = Digest::SHA256.hexdigest(@input.fetch("requestID"))
    @path = File.join(@directory, "#{@key}.json")
    FileUtils.mkdir_p(@directory, mode: 0o700)
    raise ArgumentError, "补镜目录不能是符号链接。" if File.symlink?(@directory)
    File.open("#{@path}.lock", File::RDWR | File::CREAT | File::NOFOLLOW, 0o600) do |lock|
      raise ArgumentError, "该补镜请求正在执行，请稍后查看。" unless lock.flock(File::LOCK_EX | File::LOCK_NB)
      prepare
      perform
    end
  end

  private

  def prepare
    @requests = {}
    dimensions = AspectRatios.video_size(@plan["aspectRatio"])
    @input["shotNumbers"].each do |number|
      shot = @plan["shots"][number - 1]
      prompt = [@plan["brief"].to_s[0, 1200].strip, StudioDirection.visual(@plan, shot), "本镜画面：#{shot['visual'].strip}"].reject(&:empty?).join("\n")
      request = dimensions.merge("prompt" => prompt, "duration" => shot["durationSec"].ceil.clamp(4, 15), "source" => "studio.fill")
      preview = @videos.generate(request.merge("dryRun" => true), review_only: true)
      unless preview["ok"] && preview["dryRun"] && preview["request"].is_a?(Hash)
        raise ArgumentError, "第 #{number} 镜未通过视频预检，请检查模型、时长与画幅。"
      end
      @requests[number] = request.merge(preview["request"].slice("model", "inferenceSteps", "resolution", "ratio"))
    end
    provider = @videos.status.slice("provider", "apiBase")
    contract = [@plan, @requests, @input["candidates"], provider]
    contract << [@input["maxVisionCalls"], @critic.signature] if @input["confirmVision"]
    @signature = Digest::SHA256.hexdigest(JSON.generate(contract))
    slots = @input["shotNumbers"].product((1..@input["candidates"]).to_a)
    if File.exist?(@path)
      stored = File.open(@path, File::RDONLY | File::NOFOLLOW | File::NONBLOCK) { |io| JSON.parse(io.read) if io.stat.file? }
      @rows = stored["rows"] if stored.is_a?(Hash) && stored["signature"] == @signature
      unless @rows.is_a?(Array) && stored["checksum"] == Digest::SHA256.hexdigest(JSON.generate(@rows)) &&
             @rows.all? { |r| r.is_a?(Hash) } && @rows.map { |r| r.values_at("shot", "candidate") } == slots
        raise ArgumentError, "原补镜方案、服务或记录已变化，已停止恢复以免重复计费。"
      end
    else
      @rows = slots.map { |shot, n| { "shot" => shot, "candidate" => n, "status" => "pending" } }
      save
    end
  rescue JSON::ParserError
    raise ArgumentError, "补镜记录损坏，已停止恢复以免重复计费。"
  end

  def save
    temp = "#{@path}.#{SecureRandom.hex(8)}.tmp"
    File.open(temp, File::WRONLY | File::CREAT | File::EXCL, 0o600) do |io|
      io.write(JSON.generate("signature" => @signature, "rows" => @rows, "checksum" => Digest::SHA256.hexdigest(JSON.generate(@rows))))
      io.fsync
    end
    File.rename(temp, @path)
  ensure
    FileUtils.rm_f(temp) if temp
  end

  def perform
    @rows.each_with_index do |row, i|
      check
      @context.message = "#{100 * i / @rows.size}|#{row['shot']}|fill|#{i}|0"
      if row["status"] == "pending"
        process(row)
        save
      end
      next unless @input["confirmVision"] && row["status"] == "ready" && !row.key?("score")
      check
      if row["visionReserved"]
        row["reason"] = "评分已预扣但未取得结果，未重复调用。"
      else
        row["visionReserved"] = true
        save
        begin
          row.merge!(@critic.judge(@plan, row))
        rescue JSON::ParserError, StudioUnderstanding::Error, FFmpegTool::Failed, SystemCallError, ArgumentError
          row["reason"] = "内容评分未完成，已保留视频供手选，未自动重试。"
        end
      end
      save
    end
    check
    result
  rescue Stop
    result.merge("canceled" => true)
  rescue Pause, Unconfirmed => e
    code = e.is_a?(Pause) ? "fill_interrupted" : "fill_unconfirmed"
    result.merge("ok" => false, "error" => { "code" => code, "message" => e.message })
  end

  def check
    raise Stop if @context.canceled?
  end

  def process(row)
    number, candidate = row.values_at("shot", "candidate")
    token = "studio.fill/#{@key}/#{number}/#{candidate}"
    if row["reserved"]
      # VideoService writes its task before the provider POST. Do not call
      # generate again if that record cannot be found or was removed.
      job = @videos.jobs_with_media.find { |j| j["requestID"] == token }
      unless job && (!row["videoID"] || job["id"] == row["videoID"])
        raise Unconfirmed, "无法确认第 #{number} 镜的提交状态，请先核对视频任务，避免重复计费。"
      end
    else
      row["reserved"] = true
      save
      request = @requests.fetch(number).merge("requestID" => token, "seed" => Digest::SHA256.hexdigest(token)[0, 7].hex,
        "title" => "第 #{number} 镜 · 候选 #{candidate}")
      job = begin
        @videos.generate(request, review_only: true)["job"]
      rescue StandardError
        raise Unconfirmed, "提交时连接中断，请先核对视频任务，避免重复计费。", cause: nil
      end
      raise Unconfirmed, "未能确认视频提交状态，请先检查视频任务，避免重复计费。" unless job && job["id"]
    end
    row["videoID"] = job["id"]
    save
    check
    job = wait(job)
    if job["ambiguousSubmission"] || !%w[completed canceled cancelled failed].include?(job["state"])
      raise Unconfirmed, "上游提交结果不明，已暂停补镜，请先核对视频任务。"
    end
    unless job["state"] == "completed"
      row.merge!("status" => "failed", "reason" => "生成失败，未自动重购。")
      return
    end
    path = job["outputPath"].to_s
    unless File.file?(path)
      download = read_task(:download, job)
      path = download.dig("job", "outputPath").to_s
    end
    raise Pause, "视频下载未完成，请沿用原请求恢复。" unless File.file?(path) && !File.symlink?(path)
    check
    assess(row, path)
  end

  def wait(job)
    until_time = Process.clock_gettime(Process::CLOCK_MONOTONIC) + 3600
    while %w[queued in_progress].include?(job["state"])
      raise Pause, "等待视频超过一小时，请沿用原请求恢复。" if Process.clock_gettime(Process::CLOCK_MONOTONIC) >= until_time
      @context.sleep(5)
      check
      response = read_task(:refresh, job)
      raise Pause, "查询视频状态失败，请沿用原请求恢复。" unless response["ok"] && response["job"]
      job = response["job"]
      check
    end
    job
  end

  def read_task(operation, job)
    @videos.public_send(operation, "id" => job["id"])
  rescue StandardError
    raise Pause, "视频任务暂时不可用，请沿用原请求恢复。", cause: nil
  end

  # Inspect the actual portion used by the timeline, excluding audio. A long
  # audio stream must not disguise a short or undecodable picture track.
  def assess(row, path)
    seconds = @plan["shots"][row["shot"] - 1]["durationSec"]
    command = [FFmpegTool.find("ffmpeg"), "-nostdin", "-hide_banner", "-nostats", "-xerror", *StudioAssets::INPUT_OPTIONS,
      "-v", "info", "-threads", "2", "-t", seconds.to_s, "-i", path, "-map", "0:V:0", "-an",
      "-vf", "scale=320:-2,blackdetect=d=0.4:pix_th=0.06,freezedetect=n=-55dB:d=1.0",
      "-progress", "pipe:2", "-f", "null", "-"]
    log = FFmpegTool.run!(command, timeout: 90, return_log: true)
    if log.scan(/out_time_us=(\d+)/).flatten.last.to_i < (seconds - 0.15) * 1_000_000
      return row.merge!("status" => "rejected", "reason" => "可解码画面不足镜头时长。")
    end
    return row.merge!("status" => "rejected", "reason" => "画面存在连续黑屏。") if log.include?("black_start:")
    starts = log.scan(/freeze_start: ([\d.]+)/).flatten
    ends = log.scan(/freeze_end: ([\d.]+)/).flatten
    frozen = starts.each_with_index.sum { |s, i| ((ends[i] || seconds).to_f - s.to_f).clamp(0, seconds) }
    check
    asset = @generation.import_video(path, "镜头#{row['shot']}-候选#{row['candidate']}-#{@key[0, 6]}.mp4")
    w, h = asset.values_at("width", "height")
    dims = @requests[row["shot"]]
    crop = (w.fdiv(h) / dims["width"].fdiv(dims["height"])).then { |r| 1 - [r, 1 / r].min }
    row.merge!("status" => "ready", "assetId" => asset["id"], "freezeMs" => (frozen * 1000).round,
      "cropPermille" => (crop * 1000).round, "pixels" => w * h)
  rescue FFmpegTool::Failed
    row.merge!("status" => "rejected", "reason" => "画面解码失败。")
  rescue ArgumentError
    raise Pause, "视频已生成，导入失败，请检查本地存储后沿用原请求恢复。"
  end

  def result
    plans = @plan["shots"].map(&:dup)
    filled = []
    rows = @rows.map { |r| r.reject { |k, _| k == "reserved" }.merge("selected" => false) }
    rows.group_by { |r| r["shot"] }.each do |number, choices|
      ready = choices.select { |r| r["status"] == "ready" }
      ready = ready.select { |r| r.key?("score") } if @input["confirmVision"]
      best = ready.min_by { |r| [-r.fetch("score", 0), r["freezeMs"], r["cropPermille"], -r["pixels"], r["candidate"]] }
      next unless best
      @assets.path(best.fetch("assetId"))
      best["selected"] = true
      plans[number - 1].merge!("assetId" => best["assetId"], "startSec" => 0)
      filled << number
    end
    plan = @plan.merge("shots" => plans)
    active = self.class.referenced(plan)
    ids = plan["assetIds"] | active
    plan["assetIds"] = ids - (ids - active).first([ids.size - 40, 0].max)
    { "plan" => plan, "fill" => { "requested" => rows.size, "requestID" => @input["requestID"],
      "visionCalls" => rows.count { |r| r["visionReserved"] }, "candidates" => rows, "filled" => filled, "missing" => @input["shotNumbers"] - filled } }
  end
end
