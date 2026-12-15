# frozen_string_literal: true

require "net/http"
require "openssl"
require "tmpdir"
require "timeout"
require "uri"
require_relative "../adapters/openai_videos_async"
require_relative "aspect_ratios"
require_relative "h3_prompt"
require_relative "studio_assets"
require_relative "wav_tools"

# One explicit request creates one avatar asset. Never infer permission from
# the existence of video-generation, TTS or analysis credentials.
class StudioLipsync
  LOOPBACK = %w[localhost 127.0.0.1 ::1].freeze
  MAX_BYTES = 256 * 1024 * 1024
  MAX_SECONDS = { "multipart" => 300, "ref2va" => OpenAIVideosAsyncAdapter::MAX_DURATION }.freeze
  ProviderError = Class.new(StandardError)

  def initialize(assets:, env: ENV)
    @assets, @env = assets, env
  end

  def configuration
    config = provider
    { "lipsync" => !config.nil?, "lipsyncProvider" => config ? config[:name] : "none" }
  end

  def generate(input)
    unless input.is_a?(Hash) && input["voiceConsent"] == true && input["confirmExternal"] == true
      raise ArgumentError, "请确认已获肖像与声音使用授权，并同意向口型服务发送所选画面和声音，可能产生费用。"
    end
    config = provider
    raise ArgumentError, "请先在插件设置中启用并配置口型服务。" unless config
    raise ArgumentError, "制作动态头像需要 FFmpeg 和 ffprobe。" unless FFmpegTool.available?(env: @env)
    avatar = @assets.fetch(input["avatarId"])
    track = @assets.fetch(input["audioId"])
    raise ArgumentError, "请选择头像图片或视频。" unless %w[image video].include?(avatar["kind"])
    unless track["kind"] == "audio" || (track["kind"] == "video" && track["hasAudio"] == true)
      raise ArgumentError, "请选择音频或有声视频作为驱动音轨。"
    end

    Dir.mktmpdir("studio-lipsync-") do |dir|
      audio = File.join(dir, "speech.wav")
      duration = extract_audio(@assets.path(track["id"]), audio, MAX_SECONDS.fetch(config[:name]))
      h3 = config[:name] == "ref2va"
      frame_size = closest_size(avatar) if h3
      face = extract_face(@assets.path(avatar["id"]), avatar["kind"], dir, duration, frame_size)
      video = File.join(dir, "generated.mp4")
      if h3
        ref2va(config, face, audio, duration, frame_size, video)
      else
        multipart(config, face, audio, video)
      end
      # The generator may return silence or synthesize a different voice. Use
      # the original authorized track and require a real moving-video stream.
      output = File.join(dir, "avatar.mp4")
      finish(video, @assets.path(track["id"]), output, duration)
      import(output)
    end
  rescue ProviderError => error
    raise ArgumentError, error.message, cause: nil
  rescue FFmpegTool::Failed, WavTools::Error, SystemCallError, IOError
    raise ArgumentError, "动态头像处理失败，请检查素材、服务返回的视频与本地磁盘。", cause: nil
  end

  private

  def provider
    read = lambda do |source|
      %w[PROVIDER API_BASE API_KEY MODEL].map { |key| @env["VIDEO_STUDIO_#{source}LIPSYNC_#{key}"].to_s.strip }
    end
    hosted = read.call("HOST_")
    name, base, key, model = hosted.all?(&:empty?) ? read.call("") : hosted
    return nil unless MAX_SECONDS.key?(name)
    uri = URI.parse(base)
    return nil if uri.host.to_s.empty? || uri.userinfo || uri.fragment || uri.query
    return nil unless uri.scheme == "https" || (uri.scheme == "http" && LOOPBACK.include?(uri.hostname))
    return nil unless uri.port.between?(1, 65_535) && key.match?(/\A[!-~]{0,4096}\z/) && model.match?(/\A[[:graph:]]{0,256}\z/)
    if name == "ref2va"
      return nil if key.empty?
      uri.path = uri.path.sub(%r{/v1/videos/?\z}, "/v1")
      model = "MiniMax-H3" if model.empty?
    end
    { name: name, uri: uri, key: key, model: model }
  rescue URI::Error, ArgumentError
    nil
  end

  def ffmpeg(*args)
    FFmpegTool.run!([FFmpegTool.find("ffmpeg", env: @env), "-nostdin", "-xerror", "-threads", "2", *args], timeout: 180)
  end

  def extract_audio(source, audio, limit)
    # Decode an extra fraction to detect over-limit inputs without trusting
    # container duration (which may also include a much longer video track).
    ffmpeg(*StudioAssets::INPUT_OPTIONS, "-i", source, "-map", "0:a:0", "-vn", "-map_metadata", "-1", "-map_metadata:s", "-1", "-map_chapters", "-1",
           "-t", (limit + 0.25).to_s, "-ac", "1", "-ar", "16000", "-c:a", "pcm_s16le", audio)
    seconds = WavTools.info(audio).duration_ms / 1000.0
    raise ArgumentError, "当前口型服务支持最长 #{limit} 秒的音轨，请先裁剪。" if seconds > limit
    raise ArgumentError, "驱动音轨为空或过短。" unless seconds.positive?
    seconds
  end

  def closest_size(avatar)
    ratio = avatar.fetch("width").fdiv(avatar.fetch("height"))
    AspectRatios::RATIOS.map { |entry| entry.fetch("video") }.min_by do |size|
      Math.log(ratio / size["width"].fdiv(size["height"])).abs
    end
  end

  def extract_face(source, kind, dir, duration, frame_size)
    movie = kind == "video" && !frame_size
    file = File.join(dir, movie ? "face.mp4" : "face.jpg")
    filter = if frame_size
               size = "#{frame_size['width']}:#{frame_size['height']}"
               "scale=#{size}:force_original_aspect_ratio=decrease,pad=#{size}:(ow-iw)/2:(oh-ih)/2,setsar=1"
             else
               "scale='min(iw,1024)':'min(ih,1024)':force_original_aspect_ratio=decrease:force_divisible_by=2,setsar=1"
             end
    options = if movie
                ["-t", duration.to_s, "-vf", "fps=25,#{filter}", "-c:v", "libx264", "-pix_fmt", "yuv420p",
                 "-crf", "20", "-maxrate", "4M", "-bufsize", "8M", "-preset", "veryfast"]
              else
                ["-frames:v", "1", "-vf", filter, "-q:v", "2"]
              end
    ffmpeg(*StudioAssets::INPUT_OPTIONS, "-i", source, "-map", "0:V:0", "-an", "-map_metadata", "-1", "-map_metadata:s", "-1", "-map_chapters", "-1",
           *options, "-threads", "2", file)
    raise ArgumentError, "无法提取头像画面，或提取结果过大。" unless File.size?(file) && File.size(file) <= MAX_BYTES
    file
  end

  # Self-hosted synchronous endpoint. Filenames, metadata, unrelated audio
  # streams and the source video's soundtrack never accompany the request.
  def multipart(config, face, audio, output)
    image = File.extname(face) == ".jpg"
    request = Net::HTTP::Post.new(config[:uri])
    request["Authorization"] = "Bearer #{config[:key]}" unless config[:key].empty?
    File.open(face, "rb") do |visual|
      File.open(audio, "rb") do |sound|
        parts = [
          [image ? "image" : "video", visual, { filename: File.basename(face), content_type: image ? "image/jpeg" : "video/mp4" }],
          ["audio", sound, { filename: "speech.wav", content_type: "audio/wav" }]
        ]
        parts << ["model", config[:model]] unless config[:model].empty?
        request.set_form(parts, "multipart/form-data")
        receive(request, output)
      end
    end
  end

  def prompt
    H3Prompt.render({
      "subjects" => [{ "index" => 1, "name" => "the presenter", "identity" => "Preserve the original face and hairstyle." }],
      "props" => [], "dialogue" => [], "style" => "Natural direct-to-camera presentation.",
      "actionStart" => "The presenter lip-syncs precisely to <Audio 1> from the first syllable, with natural blinking and pauses.",
      "cameraIntent" => "fixed single shot without cuts, face visible throughout", "audioRetention" => "fully_copy",
      "soundscape" => "Copy <Audio 1> exactly. No other voices.", "music" => "N/A"
    }, task: "ref2va", combo: "image_audio")
  end

  def ref2va(config, face, audio, duration, frame_size, output)
    adapter = OpenAIVideosAsyncAdapter.new(base_url: config[:uri].to_s, api_key: config[:key],
      output_directory: File.dirname(output), open_timeout: 10, read_timeout: 60)
    request = frame_size.merge("task" => "ref2va", "combo" => "image_audio", "prompt" => prompt,
      "referenceImagePath" => face, "referenceAudioPath" => audio, "model" => config[:model], "inferenceSteps" => 20,
      "duration" => [duration.ceil, OpenAIVideosAsyncAdapter::MIN_DURATION].max)
    Timeout.timeout(480) do
      task = adapter.create(request)
      id = task["remoteID"]
      while %w[queued in_progress].include?(task["state"])
        sleep 4
        task = adapter.retrieve(id)
        raise ProviderError, "口型服务返回的任务编号不一致。" unless task["remoteID"] == id
      end
      raise ProviderError, "口型生成失败，请查看服务端任务记录。" unless task["state"] == "completed"
      uri = URI.parse(task["outputURL"].to_s)
      local = uri.host == config[:uri].host && uri.port == config[:uri].port && LOOPBACK.include?(uri.hostname)
      unless uri.host && !uri.userinfo && !uri.fragment && (uri.scheme == "https" || (local && uri.scheme == "http"))
        raise ProviderError, "口型视频下载地址无效。"
      end
      receive(Net::HTTP::Get.new(uri), output) # CDN downloads do not receive API credentials.
    end
  rescue VideoProviderError, Timeout::Error, URI::Error
    raise ProviderError, "口型服务未返回可用视频，请先核对服务端任务，避免重复计费。", cause: nil
  end

  def receive(request, output)
    uri = request.uri
    request["Accept"] = "video/mp4"
    http = Net::HTTP.new(uri.hostname, uri.port, LOOPBACK.include?(uri.hostname) ? nil : :ENV)
    http.use_ssl = uri.scheme == "https"
    http.verify_mode = OpenSSL::SSL::VERIFY_PEER if http.use_ssl?
    http.open_timeout, http.read_timeout = 10, 420
    http.write_timeout = 60 if http.respond_to?(:write_timeout=)
    http.max_retries = 0 if http.respond_to?(:max_retries=)
    Timeout.timeout(480) do
      http.start do |client|
        client.request(request) do |response|
          raise ProviderError, "口型服务返回 HTTP #{response.code.to_i}，请检查接口与权限。" unless response.code == "200"
          raise ProviderError, "口型视频超过 256 MiB。" if response["Content-Length"].to_i > MAX_BYTES
          File.open(output, "wb") do |file|
            response.read_body do |chunk|
              raise ProviderError, "口型视频超过 256 MiB。" if file.pos + chunk.bytesize > MAX_BYTES
              file.write(chunk)
            end
          end
        end
      end
    end
  rescue ProviderError
    raise
  rescue StandardError
    raise ProviderError, "口型服务请求失败或超时，未自动重试，请先检查服务端任务。", cause: nil
  end

  def finish(video, track, output, duration)
    unless File.size?(video) && File.binread(video, 12).to_s[4, 4] == "ftyp"
      raise ArgumentError, "口型服务没有返回有效的 MP4 视频。"
    end
    # Force the container and whitelist local protocols before decoding any
    # upstream bytes. Re-encode just the selected streams, stripping metadata.
    ffmpeg(*StudioAssets::INPUT_OPTIONS, "-f", "mov", "-i", video, *StudioAssets::INPUT_OPTIONS, "-i", track,
           "-map", "0:V:0", "-map", "1:a:0", "-map_metadata", "-1", "-map_metadata:s", "-1", "-map_chapters", "-1", "-t", duration.to_s,
           "-vf", "fps=25,scale='min(iw,1536)':'min(ih,1536)':force_original_aspect_ratio=decrease:force_divisible_by=2,setsar=1",
           "-c:v", "libx264", "-preset", "veryfast", "-threads", "2", "-crf", "19", "-pix_fmt", "yuv420p",
           "-maxrate", "6M", "-bufsize", "12M", "-c:a", "aac", "-b:a", "160k", "-movflags", "+faststart", "-shortest", output)
    info = FFmpegTool.probe(output, env: @env)
    unless info && info["hasVideo"] && info["hasAudio"] && info["durationMs"].to_i >= (duration * 1000).round - 150
      raise ArgumentError, "服务返回的画面没有覆盖驱动音轨，请检查服务的时长限制。"
    end
  end

  def import(output)
    size = File.size(output)
    name = "动态头像-#{SecureRandom.hex(4)}.mp4"
    result = {}
    File.open(output, "rb") do |file|
      while file.pos < size
        offset = file.pos
        chunk = file.read(StudioAssets::CHUNK_BYTES)
        raise IOError unless chunk
        result = @assets.upload({ "name" => name, "uploadId" => result["uploadId"], "offset" => offset,
          "totalBytes" => size, "data" => Base64.strict_encode64(chunk) }, "lipsync")
      end
    end
    result.fetch("asset")
  end
end
