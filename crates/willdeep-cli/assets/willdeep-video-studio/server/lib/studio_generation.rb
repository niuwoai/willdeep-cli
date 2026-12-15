# frozen_string_literal: true

require "base64"
require "securerandom"
require "tmpdir"
require_relative "aspect_ratios"
require_relative "image_backend"
require_relative "studio_assets"
require_relative "tts_backend"
require_relative "music_backend"

# One explicit request creates one asset. Planning and rendering never call the
# providers. The host keeps its own gallery copy, direct backends use scratch.
class StudioGeneration
  ASPECTS = %w[9:16 16:9 1:1].freeze

  def initialize(assets:, media_host:, host:, env: ENV)
    @assets, @media_host, @host, @env = assets, media_host, host, env
  end

  def configuration
    { "music" => !backend("music", @media_host.root).nil?, "image" => !backend("image", @media_host.root).nil?,
      "speech" => !backend("speech", @media_host.root).nil? }
  end

  def generate(args)
    raise ArgumentError, "请确认将这段文字发送给生成服务，可能产生费用。" unless args.is_a?(Hash) && args["confirmExternal"] == true

    kind = args["kind"]
    text = args["text"]
    unless text.is_a?(String) && text.length.between?(1, 1000) && !text.strip.empty? && !text.include?("\0")
      raise ArgumentError, "请输入 1 至 1000 字的画面描述、音乐要求或解说词。"
    end
    case kind
    when "image"
      aspect = args.fetch("aspectRatio", AspectRatios::DEFAULT_ID)
      model = args.fetch("model", @env["VIDEO_STUDIO_TSINGFLY_MEDIA_KEY"].to_s.strip.empty? ? "nano-banana-2" : "Qwen-Image-2.1")
      raise ArgumentError, "不支持该画幅。" unless ASPECTS.include?(aspect)
      raise ArgumentError, "当前出图模型不支持该画幅。" unless model == "Qwen-Image-2.1" || AspectRatios.supports?(aspect, model)

      generate_asset(kind) do |provider|
        provider.generate(prompt: text.strip, model: model, size: AspectRatios.image_size(aspect), reference_paths: [])
      end
    when "music"
      seconds = args["durationSec"]
      raise ArgumentError, "配乐时长为 10 至 300 秒。" unless seconds.is_a?(Numeric) && seconds.between?(10, 300)
      generate_asset(kind) { |provider| provider.generate(prompt: text.strip, duration_seconds: seconds) }
    when "speech"
      voice = args["voice"]
      unless args["voiceConsent"] == true && voice.is_a?(String) && voice.strip.length.between?(1, 160) && !voice.match?(/[[:cntrl:]]/)
        raise ArgumentError, "请填写音色 ID 并确认已获得该音色的使用授权。"
      end
      generate_asset(kind) { |provider| provider.synthesize(text: text.strip, voice: voice.strip) }
    else
      raise ArgumentError, "仅支持生成图片、配乐或解说音频。"
    end
  end

  def import_retake(path)
    import_video(path, "retake.mp4")
  end

  # Only called with a downloaded VideoService output, never an MCP path.
  def import_video(path, name)
    File.open(path, File::RDONLY | File::NOFOLLOW | File::NONBLOCK) do |file|
      stat = file.stat
      unless stat.file? && stat.size.between?(1, StudioAssets::LIMIT_MIB["video"] * 1024 * 1024)
        raise ArgumentError, "生成的视频为空、过大或不可读取。"
      end
      upload(file.binmode, name, stat.size)
    end
  rescue SystemCallError
    raise ArgumentError, "无法读取生成的视频。", cause: nil
  end

  private

  def backend(kind, root)
    return MusicBackend.select(env: @env, media_root: root) if kind == "music"
    (kind == "image" ? ImageBackend : TTSBackend).select(host: @host, media_root: root, env: @env)
  rescue ImageBackend::Error, MusicBackend::Error, TTSBackend::Error, URI::InvalidURIError
    nil
  end

  def generate_asset(kind)
    raise ArgumentError, "导入生成素材需要 ffmpeg 和 ffprobe，请先安装。" unless FFmpegTool.available?

    Dir.mktmpdir("studio-generation-") do |scratch|
      provider = backend(kind, scratch)
      unless provider
        raise ArgumentError, "请先配置#{ { "image" => "出图", "music" => "配乐", "speech" => "配音" }.fetch(kind) }服务。"
      end

      # Never forward raw provider errors, signed download URLs or credentials.
      begin
        response = yield provider
      rescue ImageBackend::Error => error
        if error.code == ImageBackend::QUOTA_EXHAUSTED
          raise ArgumentError, "出图额度不足，请检查服务余额。", cause: nil
        end
        raise ArgumentError, "出图未成功，请检查模型配置和任务记录，避免重复计费。", cause: nil
      rescue StandardError
        raise ArgumentError, "生成服务未返回有效结果，请检查服务配置和任务记录，避免重复计费。", cause: nil
      end
      root = provider.name == "host" ? @media_host.root : scratch
      import(kind, response, root)
    end
  rescue SystemCallError, IOError
    raise ArgumentError, "无法读写生成的媒体文件，请检查目录和可用空间。", cause: nil
  end

  def import(kind, response, root)
    path = response["filePath"] if response.is_a?(Hash)
    unless path.is_a?(String) && !path.include?("\0") && File.dirname(path) == root && !File.symlink?(root)
      raise ArgumentError, "生成服务返回了无效的媒体路径。"
    end
    File.open(path, File::RDONLY | File::NOFOLLOW | File::NONBLOCK) do |file|
      stat = file.stat
      limit = kind == "image" ? ImageBackend::MAX_IMAGE_BYTES : TTSBackend::MAX_AUDIO_BYTES
      raise ArgumentError, "生成文件为空、过大或不可读取。" unless stat.file? && stat.size.between?(1, limit)

      # The host may save JPEG or WebP bytes under a .png filename.
      extension = extension_for(kind, file.binmode.read(12).to_s.b)
      file.rewind
      prefix = { "image" => "分镜", "music" => "配乐", "speech" => "解说" }.fetch(kind)
      name = "#{prefix}-#{SecureRandom.hex(4)}.#{extension}"
      upload(file, name, stat.size)
    end
  end

  def extension_for(kind, head)
    if kind == "image"
      return "png" if head.start_with?("\x89PNG\r\n\x1a\n".b)
      return "jpg" if head.start_with?("\xff\xd8".b)
      return "webp" if head.start_with?("RIFF") && head[8, 4] == "WEBP"
    else
      return "wav" if head.start_with?("RIFF") && head[8, 4] == "WAVE"
      return "mp3" if head.start_with?("ID3") || (head.start_with?("\xff".b) && (head.getbyte(1).to_i & 0xe0) == 0xe0)
      return "m4a" if head[4, 4] == "ftyp"
    end
    raise ArgumentError, "生成的文件格式与请求不符。"
  end

  # Use the same content validation, limits and preview creation as manual uploads.
  def upload(file, name, size)
    result = {}
    while file.pos < size
      offset = file.pos
      chunk = file.read([StudioAssets::CHUNK_BYTES, size - offset].min)
      raise EOFError if chunk.nil?

      result = @assets.upload({ "name" => name, "uploadId" => result["uploadId"], "offset" => offset,
                              "totalBytes" => size, "data" => Base64.strict_encode64(chunk) }, "generated")
    end
    asset = result.fetch("asset")
    raise IOError unless asset.is_a?(Hash)
    asset
  rescue StandardError
    raise ArgumentError, "文件已生成，但导入素材库失败。请先检查本地存储和 ffprobe。", cause: nil
  end
end
