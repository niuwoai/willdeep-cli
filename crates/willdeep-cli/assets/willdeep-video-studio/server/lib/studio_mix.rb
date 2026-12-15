# frozen_string_literal: true

require_relative "studio_assets"
require_relative "studio_foley"

# Assemble only the selected intervals of the optional location track. Writing
# one bounded PCM file avoids opening all 80 clips at once or inserting AAC
# priming samples at each cut. Absent/short audio is silence, never a repeat.
class StudioMix
  RATE = 48_000
  SAMPLE_BYTES = 4 # stereo signed 16-bit

  def initialize(plan, assets, dir, fps)
    @plan, @assets, @dir, @fps = plan, assets, dir, fps
    @source = File.join(dir, "source.pcm")
    @master, @music = plan.values_at("audioId", "musicId").map(&:to_s)
  end

  def source(shot, first, last)
    return unless @plan["keepSourceAudio"] == true
    id = shot["assetId"].to_s
    return if id.empty? || id == @master || id == @music
    info = @assets.fetch(id)
    return unless info["kind"] == "video" && info["hasAudio"]

    samples = (last - first) * RATE / @fps
    piece = File.join(@dir, "clip.pcm")
    # Preserve the selected in-point. Five millisecond ramps suppress clicks
    # without fading out a full syllable at each edit.
    filters = "aresample=#{RATE}:async=1:first_pts=0,atrim=end_sample=#{samples}," \
              "afade=in:d=0.005,afade=out:ss=#{samples - RATE / 200}:ns=#{RATE / 200}"
    FFmpegTool.run!([FFmpegTool.find("ffmpeg"), "-nostdin", "-y", *StudioAssets::INPUT_OPTIONS,
      "-ss", format("%.6f", shot["startSec"].to_f), "-i", @assets.path(id), "-map", "0:a:0", "-vn",
      "-t", format("%.6f", samples.fdiv(RATE)), "-af", filters, "-ac", "2", "-f", "s16le", piece])
    File.open(@source, File::WRONLY | File::CREAT, 0o600) do |io|
      io.binmode
      io.seek(first * RATE / @fps * SAMPLE_BYTES)
      IO.copy_stream(piece, io, samples * SAMPLE_BYTES)
    end
  end

  # The first mux input is the concatenated picture. Each additional input is
  # normalized to a common sample clock before side-chain compression and mix.
  def append(args, duration)
    filters = []
    tracks = []
    samples = (duration * RATE).round
    add = lambda do |name, options, gain|
      index = args.count("-i")
      args.concat(options)
      filters << "[#{index}:a:0]aresample=#{RATE},aformat=channel_layouts=stereo,asetpts=N/SR/TB," \
                 "apad=whole_len=#{samples},atrim=end_sample=#{samples},volume=#{gain.to_f.clamp(-60, 12)}dB[#{name}]"
      tracks << name
    end
    unless @master.empty?
      add.call("master", [*StudioAssets::INPUT_OPTIONS, "-i", @assets.path(@master)], 0)
    end
    if File.file?(@source)
      File.truncate(@source, samples * SAMPLE_BYTES)
      add.call("location", ["-f", "s16le", "-ar", RATE.to_s, "-ac", "2", "-i", @source], @plan.fetch("sourceGainDb", 0))
    end
    Array(@plan["audioClips"]).each_with_index do |clip, i|
      name = "clip#{i}"
      index = args.count("-i")
      args.concat([*StudioAssets::INPUT_OPTIONS, "-ss", (clip["inMs"] / 1000.0).to_s,
        "-t", (clip["durationMs"] / 1000.0).to_s, "-i", @assets.path(clip["assetId"])])
      length = clip["durationMs"] * RATE / 1000
      filters << "[#{index}:a:0]aresample=#{RATE},aformat=channel_layouts=stereo,asetpts=N/SR/TB," \
                 "atrim=end_sample=#{length},afade=in:d=0.005,afade=out:ss=#{length - RATE / 200}:ns=#{RATE / 200}," \
                 "volume=#{clip['gainDb']}dB,adelay=#{clip['atMs']}:all=1,apad=whole_len=#{samples},atrim=end_sample=#{samples}[#{name}]"
      tracks << name
    end
    stem = StudioFoley.stem(@plan, @dir, @fps)
    duck_music = !@music.empty? && @plan.fetch("duckMusic", true)
    voices = (stem || duck_music) ? voice_tracks(tracks) : []
    # Keep the time offsets, fades and volume of the actual narration. Each
    # voice goes to the final mix once, regardless of the number of compressors.
    if voices.length > 1
      filters << voices.map { |name| "[#{name}]" }.join + "amix=inputs=#{voices.length}:normalize=0[dialogue]"
      tracks -= voices
      tracks.unshift("dialogue")
    elsif voices.length == 1
      tracks.unshift(tracks.delete(voices.first))
    end
    unless @music.empty?
      add.call("music", [*StudioAssets::INPUT_OPTIONS, "-stream_loop", "-1", "-i", @assets.path(@music)], @plan.fetch("musicGainDb", -14))
      if duck_music && !voices.empty?
        # Narration takes priority, or use the camera audio when it is the
        # only dialogue source. The music recovers naturally between phrases.
        filters << "[#{tracks.first}]asplit=2[voice][trigger]"
        filters << "[music][trigger]sidechaincompress=threshold=0.025:ratio=6:attack=15:release=280[ducked]"
        tracks[0], tracks[-1] = "voice", "ducked"
      end
    end
    if stem
      add.call("foley", ["-i", stem], @plan.fetch("effectsGainDb", 0))
      # Feed the pre-music speech signal to both compressors independently.
      # A knock must never duck the score or another dialogue track.
      unless voices.empty?
        filters << "[#{tracks.first}]asplit=2[spoken][fxkey]"
        filters << "[foley][fxkey]sidechaincompress=threshold=0.035:ratio=4:attack=8:release=180[fxmix]"
        tracks[0], tracks[-1] = "spoken", "fxmix"
      end
    end
    return false if tracks.empty?

    mix = tracks.map { |name| "[#{name}]" }.join
    mix += "amix=inputs=#{tracks.length}:normalize=0," if tracks.length > 1
    gain = @plan["gainDb"].to_f.clamp(-24, 24)
    fade = [duration / 6, 0.4].min
    filters << "#{mix}volume=#{gain}dB,alimiter=limit=0.85:level=0:latency=1," \
               "afade=in:d=0.03,afade=out:st=#{duration - fade}:d=#{fade}[mix]"
    args.concat(["-filter_complex", filters.join(";"), "-map", "[mix]", "-c:a", "aac", "-b:a", "192k", "-ar", RATE.to_s, "-ac", "2"])
    true
  end

  private

  def voice_tracks(tracks)
    voices = []
    if @master.empty?
      voices << "location" if tracks.include?("location")
    elsif @plan["mode"] != "mv" && !instrumental?(@master)
      voices << "master"
    end
    fallback = nil
    Array(@plan["audioClips"]).each_with_index do |clip, i|
      case clip["role"]
      when "voice" then voices << "clip#{i}"
      when "effect" then next
      else
        # Preserve the first unlabelled clip fallback for older projects.
        fallback ||= "clip#{i}" unless instrumental?(clip["assetId"])
      end
    end
    voices << fallback if voices.empty? && fallback && @master.empty?
    voices
  end

  def instrumental?(id)
    %w[studio-score studio-foley].include?(@assets.fetch(id).dig("credit", "provider"))
  end
end
