# frozen_string_literal: true

require "base64"
require "fileutils"
require "json"
require "open3"
require "securerandom"
require "time"
require_relative "ffmpeg_tool"
require_relative "media_host"

# 分块只进私有暂存区。通过解码检查后才发布到宿主媒体目录，文件名始终由
# 服务端生成。用户文件名只作展示，绝不作为路径或 ffmpeg 参数。
class StudioAssets
  CHUNK_BYTES = 256 * 1024
  LIMIT_MIB = { "image" => 32, "audio" => 200, "video" => 512 }.freeze
  KINDS = { ".jpg" => "image", ".jpeg" => "image", ".png" => "image", ".webp" => "image",
            ".mp3" => "audio", ".wav" => "audio", ".m4a" => "audio",
            ".mp4" => "video", ".mov" => "video", ".webm" => "video" }.freeze
  FORMATS = { ".jpg" => "jpeg_pipe", ".jpeg" => "jpeg_pipe", ".png" => "png_pipe", ".webp" => "webp_pipe",
              ".mp3" => "mp3", ".wav" => "wav", ".m4a" => "mov", ".mp4" => "mov", ".mov" => "mov",
              ".webm" => "matroska" }.freeze
  # 仅允许本地媒体容器，拒绝会二次打开其他路径或远端 URL 的播放列表。
  INPUT_OPTIONS = %w[-v error -max_alloc 268435456 -max_streams 32 -protocol_whitelist file
                     -format_whitelist jpeg_pipe,png_pipe,webp_pipe,mp3,wav,mov,mp4,m4a,3gp,3g2,mj2,matroska,webm].freeze
  ID = /\A[0-9a-f]{32}\z/.freeze
  INVALID = "素材损坏或格式与扩展名不符。"

  def initialize(root:, media_host:)
    @root = File.expand_path(root)
    @host = media_host
  end

  # Origin is set by the importer, never read from the client payload. Bind it
  # to the entire upload so chunks cannot change an asset's provenance.
  def upload(args, origin = "upload")
    name, total, offset = args.values_at("name", "totalBytes", "offset")
    kind = KINDS.fetch(extension(name))
    limit = LIMIT_MIB.fetch(kind)
    raise ArgumentError, "素材不能为空且不能超过 #{limit} MiB。" unless total.is_a?(Integer) && total.between?(1, limit * 1024 * 1024)
    chunk = decode(args["data"])
    raise ArgumentError, "分块位置错误。" unless offset.is_a?(Integer) && offset.between?(0, total - chunk.bytesize)

    locked do
      id = args["uploadId"]
      session = { "name" => name, "totalBytes" => total }
      session["origin"] = origin unless origin == "upload"
      if id.nil? || id == ""
        raise ArgumentError, "首个分块必须从 0 开始。" unless offset.zero?
        expire_uploads
        id = SecureRandom.hex(16)
        write_json(local(id, "pending"), session)
      elsif read_json(local(id, "pending")) != session
        raise ArgumentError, "上传文件名或大小已变化。"
      end
      part = local(id, "part")
      flags = File::WRONLY | File::APPEND | File::NOFOLLOW | File::NONBLOCK
      flags |= File::CREAT | File::EXCL if offset.zero?
      File.open(part, flags, 0o600) do |file|
        raise ArgumentError, "分块顺序错误，请重新上传。" unless file.stat.file? && file.stat.nlink == 1 && file.size == offset
        offset += file.binmode.write(chunk)
      end
      asset = finalize(id, name, kind, total, origin) if offset == total
      { "uploadId" => id, "offset" => offset, "asset" => asset }
    end
  end

  # Internal only. Reuse the local decoder and persist attribution atomically
  # with the asset. The UI never supplies a URL, disk path or credit metadata.
  def import_project(path, name, credit)
    kind = KINDS.fetch(extension(name))
    total = File.size(path)
    raise ArgumentError, INVALID unless total.between?(1, LIMIT_MIB.fetch(kind) * 1024**2)
    locked do
      id = SecureRandom.hex(16)
      FileUtils.mv(path, local(id, "part"))
      finalize(id, name, kind, total, "archive", credit)
    end
  end

  def import_stock(path, name, credit)
    kind = KINDS.fetch(extension(name))
    total = File.size(path)
    unless kind == credit["kind"] && total.between?(1, LIMIT_MIB.fetch(kind) * 1024 * 1024)
      raise ArgumentError, "下载的素材类型或大小异常。"
    end
    locked do
      id = SecureRandom.hex(16)
      FileUtils.mv(path, local(id, "part"))
      origin = %w[studio-score studio-foley].include?(credit["provider"]) ? "generated" : "stock"
      finalize(id, name, kind, total, origin, credit)
    end
  end

  def list
    locked do
      Dir.children(@root).grep(/\Astudio-[0-9a-f]{32}\.json\z/).map do |entry|
        record = read_json(File.join(@root, entry))
        present(record) if File.file?(source(record))
      end.compact.sort_by { |asset| asset["createdAt"] }.reverse
    end
  end

  def fetch(id)
    locked { present(read_json(local(id, "json"))) }
  end

  def path(id)
    locked { checked_source(read_json(local(id, "json"))) }
  end

  def recipes(add: nil, remove: nil)
    locked do
      path = File.join(@root, "director-recipes.json")
      rows = File.exist?(path) ? read_json(path).fetch("recipes") : []
      if add
        raise ArgumentError, "已保存 60 套方案，请先移除不用的方案。" if rows.size >= 60
        rows.unshift(add)
      elsif remove
        raise ArgumentError, "未找到此方案。" unless rows.reject! { |r| r["id"] == remove }
      end
      write_json(path, "recipes" => rows) if add || remove
      { "recipes" => rows }
    end
  end

  def update_analysis(id, hash)
    raise ArgumentError, "理解结果必须是对象。" unless hash.is_a?(Hash)

    locked do
      metadata = local(id, "json")
      record = read_json(metadata)
      # A new transcript may be untimed. Do not reuse cues from a previous
      # audio analysis, including when the caller switched providers.
      record.fetch("analysis").delete("subtitles") if hash.key?("audio")
      record["analysis"] = record.fetch("analysis").merge(hash)
      raise ArgumentError, "理解结果过长。" if JSON.generate(record["analysis"]).bytesize > 64 * 1024
      result = present(record)
      write_json(metadata, record)
      result
    end
  end

  def remove(id)
    locked do
      metadata = local(id, "json")
      record = read_json(metadata)
      unpublish(record)
      File.delete(metadata)
      record
    end
  end

  private

  def extension(name)
    unless name.is_a?(String) && name.bytesize.between?(1, 255) && !name.match?(/[[:cntrl:]\\\/:]/)
      raise ArgumentError, "请只提供文件名，不要包含路径。"
    end
    ext = File.extname(name).downcase
    raise ArgumentError, "暂不支持这个素材格式。" unless KINDS.key?(ext)
    ext
  end

  def decode(data)
    unless data.is_a?(String) && data.bytesize.between?(1, ((CHUNK_BYTES + 2) / 3) * 4)
      raise ArgumentError, "分块不能为空且不能超过 256 KiB。"
    end
    chunk = begin
      Base64.strict_decode64(data)
    rescue ArgumentError
      nil
    end
    raise ArgumentError, "分块编码无效或超过 256 KiB。" unless chunk && chunk.bytesize.between?(1, CHUNK_BYTES)
    chunk
  end

  def locked
    FileUtils.mkdir_p(@root, mode: 0o700)
    raise ArgumentError, "素材目录不能是符号链接。" if File.symlink?(@root)
    # Web 和桌面可能同时操作同一素材目录。分块追加、最终发布及分析合并共用文件锁。
    File.open(File.join(@root, ".studio-assets.lock"), File::RDWR | File::CREAT | File::NOFOLLOW, 0o600) do |file|
      file.flock(File::LOCK_EX)
      yield
    end
  rescue SystemCallError => error
    raise ArgumentError, "无法读写素材（#{error.class}），请检查上传进度、磁盘空间与目录权限。"
  end

  def local(id, suffix)
    raise ArgumentError, "无效的素材 ID。" unless id.is_a?(String) && ID.match?(id)
    File.join(@root, "studio-#{id}.#{suffix}")
  end

  def read_json(path)
    File.open(path, File::RDONLY | File::NOFOLLOW | File::NONBLOCK) do |file|
      raise ArgumentError, "素材记录无效。" unless file.stat.file?
      JSON.parse(file.read)
    end
  rescue Errno::ENOENT
    raise ArgumentError, "素材不存在或上传已过期。"
  rescue JSON::ParserError
    raise ArgumentError, "素材记录损坏，已保留原文件。"
  end

  def write_json(path, hash)
    temp = "#{path}.#{SecureRandom.hex(6)}.tmp"
    File.open(temp, File::WRONLY | File::EXCL | File::CREAT, 0o600) { |file| file.write(JSON.generate(hash)) }
    File.rename(temp, path)
  ensure
    FileUtils.rm_f(temp)
  end

  def expire_uploads
    cutoff = Time.now - 86_400
    Dir.children(@root).each do |name|
      match = /\Astudio-([0-9a-f]{32})\.pending\z/.match(name)
      next unless match
      id = match[1]
      part = local(id, "part")
      pending = local(id, "pending")
      discard_upload(id) if File.lstat(File.exist?(part) ? part : pending).mtime < cutoff
    end
  end

  def discard_upload(id)
    %w[pending part thumb.jpg].each { |suffix| FileUtils.rm_f(local(id, suffix)) }
  end

  def source(record)
    id = record.fetch("id")
    raise ArgumentError, "无效的素材 ID。" unless id.is_a?(String) && ID.match?(id)
    File.join(@host.desktop_root, "studio-#{id}#{extension(record.fetch('name'))}")
  end

  def poster(record)
    File.join(@host.desktop_root, "studio-#{record.fetch('id')}-poster.jpg")
  end

  def checked_source(record)
    file = source(record)
    unless !File.symlink?(@host.desktop_root) && !File.symlink?(file) && File.file?(file) && File.size(file) == record["bytes"]
      raise ArgumentError, "素材文件缺失或已被替换，请重新上传。"
    end
    file
  end

  def preview(file)
    target = File.join(@host.root, File.basename(file))
    raise ArgumentError, "预览文件不能是符号链接。" if [@host.root, target, file].any? { |p| File.symlink?(p) }
    raise ArgumentError, "无法发布素材预览。" unless @host.materialize(file)
    @host.url_for(file)
  end

  def present(record)
    entry = record.merge("url" => preview(checked_source(record)))
    entry["posterUrl"] = preview(poster(record)) if record["kind"] == "video" && File.file?(poster(record))
    entry
  end

  def unpublish(record)
    [source(record), poster(record)].each do |file|
      [@host.desktop_root, @host.web_root].uniq.each do |root|
        next if File.symlink?(root)
        target = File.join(root, File.basename(file))
        File.unlink(target) if File.exist?(target) || File.symlink?(target)
      end
    end
  end

  def finalize(id, name, kind, bytes, origin, credit = nil)
    part = local(id, "part")
    thumbnail = local(id, "thumb.jpg")
    metadata = probe(part, extension(name), kind)
    decode_sample(part, kind, thumbnail)
    raise ArgumentError, "媒体目录不能是符号链接。" if File.symlink?(@host.desktop_root)
    FileUtils.mkdir_p(@host.desktop_root)
    record = metadata.merge("id" => id, "name" => name, "kind" => kind, "bytes" => bytes, "origin" => origin,
                            "createdAt" => Time.now.utc.iso8601(6), "analysis" => {})
    record["credit"] = credit.merge(metadata.slice("width", "height", "durationSec").compact) if credit
    FileUtils.mv(part, source(record))
    FileUtils.mv(thumbnail, poster(record)) if kind == "video"
    result = present(record)
    write_json(local(id, "json"), record)
    result
  rescue StandardError
    unpublish(record) if record
    raise
  ensure
    discard_upload(id)
  end

  def probe(file, ext, kind)
    raise ArgumentError, "请先安装 ffmpeg 和 ffprobe。" unless FFmpegTool.available?
    fields = "format=format_name,duration:stream=codec_type,width,height:stream_disposition=attached_pic:stream_side_data=rotation"
    command = [FFmpegTool.find("ffprobe"), *INPUT_OPTIONS, "-show_entries", fields, "-of", "json", file]
    info = Open3.popen2(*command, err: File::NULL) do |stdin, stdout, child|
      stdin.close
      reader = Thread.new { stdout.read }
      unless child.join(15)
        FFmpegTool.terminate(child.pid)
        raise ArgumentError, "读取素材信息超时。"
      end
      raise ArgumentError, INVALID unless child.value.success?
      JSON.parse(reader.value)
    end
    formats = info.dig("format", "format_name").to_s.split(",")
    raise ArgumentError, INVALID unless formats.include?(FORMATS.fetch(ext))
    streams = Array(info["streams"]).reject { |s| s.dig("disposition", "attached_pic") == 1 }
    video = streams.find { |s| s["codec_type"] == "video" }
    audio = streams.any? { |s| s["codec_type"] == "audio" }
    if kind == "audio"
      raise ArgumentError, INVALID unless audio && !video
    else
      raise ArgumentError, INVALID unless video && (kind == "video" || !audio)
      width, height = video.values_at("width", "height")
      # 手机竖拍的 MP4 / MOV 常以横向像素存储，显示尺寸应与 ffmpeg 自动旋转后的成片一致。
      rotation = Array(video["side_data_list"]).map { |data| data["rotation"] }.compact.first
      width, height = height, width if rotation.to_i % 180 == 90
      raise ArgumentError, INVALID unless width.to_i.positive? && height.to_i.positive? && width * height <= 64_000_000
    end
    unless kind == "image"
      duration = info.dig("format", "duration").to_f
      raise ArgumentError, INVALID unless duration.finite? && duration.positive?
    end
    { "durationSec" => duration, "width" => width, "height" => height, "hasAudio" => audio }
  rescue JSON::ParserError
    raise ArgumentError, INVALID
  end

  # ffprobe 有时能读出破损文件的头信息，再解一帧确认可用。视频同时生成
  # 一份小预览图，避免素材列表为了看封面而加载整个视频。
  def decode_sample(file, kind, thumbnail)
    args = case kind
           when "audio" then %w[-map 0:a:0 -frames:a 1 -f null -]
           when "image" then %w[-map 0:V:0 -frames:v 1 -f null -]
           when "video" then ["-map", "0:V:0", "-frames:v", "1", "-vf",
                              "scale=512:512:force_original_aspect_ratio=decrease", "-f", "image2", thumbnail]
           end
    FFmpegTool.run!([FFmpegTool.find("ffmpeg"), "-nostdin", "-xerror", "-abort_on", "empty_output", *INPUT_OPTIONS, "-i", file, *args], timeout: 20)
    raise ArgumentError, INVALID if kind == "video" && !File.size?(thumbnail)
  rescue FFmpegTool::Failed
    raise ArgumentError, INVALID
  end
end
