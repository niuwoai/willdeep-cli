# frozen_string_literal: true
require "json"
require "fileutils"
require "net/http"
require "openssl"
require "digest"

class StudioDelivery
  def self.timestamp(frame)
    ms = (frame * 1000.fdiv(StudioRenderer::FPS)).round
    format("%02d:%02d:%02d,%03d", ms / 3600000, ms / 60000 % 60, ms / 1000 % 60, ms % 1000)
  end

  def self.reviewed(dir, film, parts, plan, assets, report, target)
    File.link(film, File.join(dir, "film.mp4"))
    parts.each_with_index do |pair, i|
      File.link(pair.first, File.join(dir, "shot-#{i}.mp4"))
      File.link(pair.last, File.join(dir, "type-#{i}.png"))
    end
    File.write(File.join(dir, "review.json"), JSON.pretty_generate(report))
    package(dir, plan, assets, target)
  end

  def self.package(dir, plan, assets, target)
    cursor = 0
    elapsed = 0.0
    cues = []
    ids = [plan["audioId"], plan.dig("branding", "avatarId")]
    shots = plan.fetch("shots").each_with_index.map do |shot, i|
      ids << shot["assetId"]
      elapsed += shot.fetch("durationSec")
      finish = (elapsed * StudioRenderer::FPS).round
      caption = shot["caption"].to_s.strip
      caption = plan["title"] if caption.empty? && shot["assetId"].to_s.empty? && plan["mode"] != "mv"
      unless caption.empty?
        cues << "#{cues.size + 1}\n#{timestamp(cursor)} --> #{timestamp(finish)}\n#{caption}\n"
      end
      entry = shot.merge("startFrame" => cursor, "endFrameExclusive" => finish,
        "clip" => "shot-#{i}.mp4", "overlay" => "type-#{i}.png")
      cursor = finish
      entry
    end
    FileUtils.mkdir_p(File.join(dir, "sources"))
    sources = {}
    ids.compact.uniq.reject(&:empty?).each_with_index do |id, i|
      src = assets.path(id)
      name = "sources/#{i}#{File.extname(src)}"
      FileUtils.copy_file(src, File.join(dir, name))
      sources[id] = { "file" => name, "credit" => assets.fetch(id)["credit"] }
    end
    manifest = plan.merge("assetIds" => sources.keys, "sources" => sources, "shots" => shots, "fps" => StudioRenderer::FPS)
    File.write(File.join(dir, "storyboard.json"), JSON.pretty_generate(manifest))
    File.write(File.join(dir, "subtitles.srt"), cues.join("\n"))
    files = %w[film.mp4 storyboard.json subtitles.srt sources] + shots.flat_map { |s| s.values_at("clip", "overlay") }
    files << "review.json" if File.file?(File.join(dir, "review.json"))
    raise "zip failed" unless system({ "ZIPOPT" => nil }, "/usr/bin/zip", "-q", "-0", "-r", "bundle.zip", *files, chdir: dir)
    File.rename(File.join(dir, "bundle.zip"), target)
  end
end

class StudioOSS
  def initialize(env = ENV)
    @env = env
  end

  def publish(files)
    mode = option("UPLOAD")
    return {} unless %w[mp4 mp4_and_zip].include?(mode)
    links = {}
    failed = []
    files.each do |type, path|
      next if type == "zip" && mode == "mp4"
      begin
        links[type] = upload(path, type)
      rescue StandardError
        failed << type
      end
    end
    { "links" => links, "uploadFailed" => failed }
  end

  private

  def option(key)
    @env["VIDEO_STUDIO_OSS_#{key}"].to_s.strip
  end

  def upload(path, type)
    region = option("REGION")
    bucket = option("BUCKET")
    id = option("ACCESS_KEY_ID")
    secret = option("ACCESS_KEY_SECRET")
    raise ArgumentError if id.empty? || secret.empty?
    raise ArgumentError unless region.match?(/\A[a-z0-9-]+\z/) && bucket.match?(/\A[a-z0-9][a-z0-9-]{1,61}[a-z0-9]\z/)
    parts = option("PREFIX").split("/").reject(&:empty?)
    raise ArgumentError if parts.any? { |p| %w[. ..].include?(p) }
    key = (parts + [File.basename(path)]).map { |p| URI.encode_www_form_component(p).gsub("+", "%20").gsub("%7E", "~").gsub("*", "%2A") }.join("/")
    origin = "https://#{bucket}.oss-#{region}.aliyuncs.com"
    cdn = option("CDN").sub(%r{/$}, "").sub(%r{\Ahttps://}, "")
    raise ArgumentError unless cdn.empty? || cdn.match?(/\A[a-zA-Z0-9.-]+\z/)
    uri = URI("#{origin}/#{key}")
    time = Time.now.utc.strftime("%Y%m%dT%H%M%SZ")
    scope = [time[0, 8], region, "oss", "aliyun_v4_request"]
    headers = { "content-type" => type == "zip" ? "application/zip" : "video/mp4",
      "x-oss-date" => time, "x-oss-content-sha256" => "UNSIGNED-PAYLOAD" }
    headers["x-oss-security-token"] = option("SECURITY_TOKEN") unless option("SECURITY_TOKEN").empty?
    lines = headers.sort.map { |k, v| "#{k}:#{v}\n" }.join
    canonical = ["PUT", "/#{bucket}/#{key}", "", lines, "", "UNSIGNED-PAYLOAD"].join("\n")
    sign = ["OSS4-HMAC-SHA256", time, scope.join("/"), Digest::SHA256.hexdigest(canonical)].join("\n")
    signing_key = scope.reduce("aliyun_v4#{secret}") { |k, part| OpenSSL::HMAC.digest("SHA256", k, part) }
    signature = OpenSSL::HMAC.hexdigest("SHA256", signing_key, sign)
    req = Net::HTTP::Put.new(uri, headers)
    req["Authorization"] = "OSS4-HMAC-SHA256 Credential=#{id}/#{scope.join('/')},Signature=#{signature}"
    File.open(path, "rb") do |io|
      req.body_stream = io
      req.content_length = io.size
      Net::HTTP.start(uri.host, 443, use_ssl: true, open_timeout: 15, read_timeout: 120) do |http|
        http.max_retries = 0
        raise "OSS PUT failed" unless http.request(req).is_a?(Net::HTTPSuccess)
      end
    end
    "#{cdn.empty? ? origin : "https://#{cdn}"}/#{key}"
  end
end
