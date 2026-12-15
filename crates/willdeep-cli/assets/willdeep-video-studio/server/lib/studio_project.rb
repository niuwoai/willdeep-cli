# frozen_string_literal: true

require "zlib"
require "digest"
require "base64"
require_relative "studio_assets"
require_relative "studio_score"
require_relative "studio_foley"
require_relative "studio_tracks"

# Read only entries written by StudioDelivery.archive (stored, ordinary ZIP).
# Never extract paths supplied by the archive or accept archived permissions,
# publication decisions, local paths, asset IDs or task/approval metadata.
class StudioProject
  MAX = 2 * 1024**3
  INVALID = "仅支持短剧工坊导出的完整私有工程 ZIP（最多 2 GiB）。请检查文件是否损坏。"
  SOURCE = %r{\Asources/(?:0|[1-9][0-9]?)\.[a-z0-9]{3,4}\z}.freeze

  def initialize(root:, assets:)
    @dir = File.join(root, "imports")
    @assets = assets
  end

  def upload(args)
    FileUtils.mkdir_p(@dir, mode: 0o700)
    raise ArgumentError, INVALID if File.symlink?(@dir)
    total, offset = args.values_at("totalBytes", "offset")
    data = Base64.strict_decode64(args["data"].to_s)
    valid = total.is_a?(Integer) && total.between?(22, MAX) && offset.is_a?(Integer) &&
      data.bytesize.between?(1, StudioAssets::CHUNK_BYTES) && offset.between?(0, total - data.bytesize)
    raise ArgumentError, INVALID unless valid
    token = args["uploadId"]
    if !token && offset == 0
      token = SecureRandom.hex(16)
      Dir.children(@dir).grep(/\A[a-f0-9]{32}-\d+\.part\z/).each do |name|
        file = File.join(@dir, name)
        FileUtils.rm_f(file) if File.file?(file) && File.mtime(file) < Time.now - 86_400
      end
    end
    raise ArgumentError, INVALID unless token.is_a?(String) && StudioAssets::ID.match?(token)
    part = File.join(@dir, "#{token}-#{total}.part")
    flags = File::WRONLY | File::NOFOLLOW | File::APPEND | File::NONBLOCK
    flags |= File::CREAT | File::EXCL if offset.zero?
    File.open(part, flags, 0o600) do |file|
      file.flock(File::LOCK_EX)
      raise ArgumentError, INVALID unless file.stat.file? && file.stat.nlink == 1 && file.size == offset
      offset += file.binmode.write(data)
    end
    ack = { "uploadId" => token, "offset" => offset }
    return ack if offset < total
    begin
      ack.merge("plan" => read(part) { |plan| yield plan })
    ensure
      FileUtils.rm_f(part)
    end
  rescue SystemCallError
    raise ArgumentError, "无法写入工程包，请检查空间并重新导入。"
  end

  def read(path)
    success = false
    created = []
    File.open(path, File::RDONLY | File::NOFOLLOW | File::NONBLOCK) do |io|
      raise ArgumentError, INVALID unless io.stat.file? && io.size.between?(22, MAX)
      files = index(io)
      # A source entry can be imported only once. Reject overlapping ranges
      # before doing any expensive decoding or writing to the asset library.
      cursor = 0
      files.values.sort_by(&:first).each do |start, length, _crc|
        raise ArgumentError, INVALID if start < cursor
        cursor = start + length
      end
      raw = +"".b
      stream(io, files.fetch("storyboard.json"), 1024 * 1024) { |part| raw << part }
      plan = JSON.parse(raw)
      raise ArgumentError, INVALID unless plan.is_a?(Hash) && plan["fps"] == 30 &&
        plan["sources"].is_a?(Hash) && plan["sources"].size <= 40 && plan["shots"].is_a?(Array) &&
        plan["shots"].size.between?(1, 80) && plan["shots"].all? { |s| s.is_a?(Hash) }
      # effects.wav and effects.json are exports, not additional audio inputs.
      # Only the editable shot cues and validated track controls drive a recut.
      StudioTracks.validate_effects!(plan)
      plan["shots"].each do |shot|
        shot["effects"] = StudioFoley.validate(shot["effects"]) if shot.key?("effects")
      end
      [plan, *plan["shots"]].each do |item|
        item["musicTheme"] = StudioMusicCues.theme!(item["musicTheme"]) if item.key?("musicTheme")
      end
      ids = {}
      plan.fetch("sources").each do |old, entry|
        raise ArgumentError, INVALID unless StudioAssets::ID.match?(old) && entry.is_a?(Hash)
        name = entry.fetch("file")
        raise ArgumentError, INVALID unless name.is_a?(String) && SOURCE.match?(name)
        kind = StudioAssets::KINDS.fetch(File.extname(name))
        metadata = credit(entry["credit"], kind)
        file = files.delete(name)
        raise ArgumentError, INVALID unless file
        digest = Digest::SHA256.new
        Dir.mktmpdir("restore-", File.dirname(path)) do |dir|
          copy = File.join(dir, File.basename(name))
          File.open(copy, "wb") do |out|
            stream(io, file, StudioAssets::LIMIT_MIB.fetch(kind) * 1024**2) do |part|
              digest << part
              out.write(part)
            end
          end
          raise ArgumentError, INVALID if entry.key?("sha256") && entry["sha256"] != digest.hexdigest
          # A same-device restore may retain a trusted upload origin only
          # when the old local asset still exists and its bytes match.
          prior = begin
            @assets.path(old)
          rescue ArgumentError
            nil
          end
          if prior && Digest::SHA256.file(prior) == digest
            ids[old] = old
          else
            asset = @assets.import_project(copy, File.basename(name), metadata)
            ids[old] = asset["id"]
            created << asset["id"]
          end
        end
      end
      rebind(plan, ids)
      result = yield plan
      success = true
      return result
    end
  rescue KeyError, JSON::ParserError, TypeError, RangeError, EOFError, NoMethodError
    raise ArgumentError, INVALID
  ensure
    created.each { |id| @assets.remove(id) rescue nil } unless success
  end

  private

  def rebind(plan, ids)
    map = lambda do |item, key|
      raise ArgumentError, INVALID unless item.is_a?(Hash)
      item[key] = ids.fetch(item[key]) unless item[key].to_s.empty?
    end
    %w[audioId musicId].each { |key| map.call(plan, key) }
    map.call(plan["branding"], "avatarId") if plan["branding"]
    (plan["shots"] + Array(plan["audioClips"])).each { |shot| map.call(shot, "assetId") }
    plan["assetIds"] = ids.values.uniq
    refs = [plan["audioId"], plan["musicId"], plan.dig("branding", "avatarId")] +
      (plan["shots"] + Array(plan["audioClips"])).map { |row| row["assetId"] }
    raise ArgumentError, INVALID unless (ids.values - refs).empty?
    # ZIPs can include notes, never grant settings or live review results.
    raise ArgumentError, INVALID if JSON.generate(plan).bytesize > 490 * 1024
  end

  def credit(value, kind)
    return nil unless value
    raise ArgumentError, INVALID unless value.is_a?(Hash) && value["kind"] == kind
    if kind == "audio"
      if value["provider"] == "studio-foley"
        return StudioFoley.validate_request(value).merge("provider" => "studio-foley", "kind" => "audio")
      end
      raise ArgumentError, INVALID unless value["provider"] == "studio-score" && value["preset"].is_a?(String) &&
        value["bpm"].is_a?(Numeric) && value.fetch("seed", 0).is_a?(Integer)
      return StudioScore.validate(value).merge("provider" => "studio-score", "kind" => "audio")
    end
    fields = value.slice("kind", "provider", "name", "author", "pageUrl", "license", "licenseUrl", "remoteId").compact
    raise ArgumentError, INVALID unless fields["provider"].is_a?(String)
    raise ArgumentError, INVALID unless fields.values.all? { |v| v.is_a?(String) && v.bytesize <= 4096 }
    fields
  end

  # Validate central directory and the corresponding local headers. Read
  # bounded ranges into files we created, with no decompression or symlinks.
  def index(io)
    io.seek(-22, IO::SEEK_END)
    marker, disk, start, count, total, bytes, offset, comment = io.read(22).unpack("VvvvvVVv")
    unless marker == 0x06054b50 && disk.zero? && start.zero? && comment.zero? &&
           count == total && count.between?(1, 256) && offset + bytes == io.size - 22
      raise ArgumentError, INVALID
    end
    io.seek(offset)
    files = {}
    count.times do
      header = io.read(46)
      raise ArgumentError, INVALID unless header && header.size == 46
      sig, _, _, flags, method, _, _, crc, packed, size, n, extra, comment, _, _, _, pos =
        header.unpack("VvvvvvvVVVvvvvvVV")
      raise ArgumentError, INVALID unless sig == 0x02014b50 && (flags & ~0x800).zero? &&
        method.zero? && packed == size && n.between?(1, 96)
      name = io.read(n)
      raise ArgumentError, INVALID unless name && name.ascii_only? && !files.key?(name) &&
        name.match?(%r{\A(?:sources/|sources/\d+\.[a-z0-9]+|[A-Za-z0-9-]+\.[a-z0-9]+)\z})
      next_pos = io.pos + extra + comment
      io.seek(pos)
      local = io.read(30)
      raise ArgumentError, INVALID unless local && local.size == 30 && local.unpack1("V") == 0x04034b50 &&
        local[4, 24] == header[6, 24] && io.read(n) == name
      from = io.pos + local[28, 2].unpack1("v")
      raise ArgumentError, INVALID if from + size > offset
      files[name] = [from, size, crc]
      io.seek(next_pos)
    end
    raise ArgumentError, INVALID unless io.pos == offset + bytes && files.key?("film.mp4")
    files
  end

  def stream(io, file, limit)
    from, left, crc = file
    raise ArgumentError, INVALID unless left.between?(1, limit)
    io.seek(from)
    value = 0
    while left.positive?
      part = io.read([left, 256 * 1024].min)
      raise ArgumentError, INVALID unless part && !part.empty?
      value = Zlib.crc32(part, value)
      yield part
      left -= part.size
    end
    raise ArgumentError, INVALID unless value == crc
  end
end
