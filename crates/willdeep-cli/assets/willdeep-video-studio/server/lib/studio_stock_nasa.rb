# frozen_string_literal: true

require "cgi"
require "uri"

# https://images.nasa.gov/docs/images.nasa.gov_api_docs.pdf
# Search links on videos often only contain posters. Resolve a single chosen
# asset via its NASA ID at import time, never via an arbitrary manifest URL.
class StudioStockNasa
  API = "https://images-api.nasa.gov"
  TERMS = "https://www.nasa.gov/nasa-brand-center/images-and-media/"
  LICENSE = "NASA Media Guidelines"
  FORMATS = { "image" => %w[jpg jpeg png webp], "video" => %w[mp4 mov webm] }.freeze
  PREFERENCE = { "image" => %w[large medium orig small thumb], "video" => %w[medium large small orig mobile] }.freeze

  def initialize(http:)
    @http = http
  end

  def search(query:, kind:, orientation:, page:, limit:)
    unless FORMATS.key?(kind) && %w[any portrait landscape square].include?(orientation) &&
           page.is_a?(Integer) && page.positive? && limit.is_a?(Integer) && limit.between?(1, 100)
      raise ArgumentError, "NASA 素材筛选条件无效。"
    end
    unless query.is_a?(String) && query.strip.size.between?(1, 200) && !query.match?(/[[:cntrl:]]/)
      raise ArgumentError, "请输入有效的素材关键词。"
    end
    count = orientation == "any" ? limit : [limit * 3, 100].min
    params = URI.encode_www_form("q" => query.strip, "media_type" => kind, "page" => page, "page_size" => count)
    records = collection(@http.json("#{API}/search?#{params}"))
    results = []
    records.each do |record|
      next unless record.is_a?(Hash) && record["data"].is_a?(Array)
      data = record["data"].first
      next unless data.is_a?(Hash) && data["media_type"] == kind
      id = data["nasa_id"]
      next unless valid_id?(id)
      next if results.any? { |item| item["remoteId"] == id }

      links = candidates(record["links"], id, kind)
      preview = links.select { |link| FORMATS["image"].include?(link["extension"]) }
                     .min_by { |link| link["rel"] == "preview" ? 0 : link["variant"] == "thumb" ? 1 : 2 }
      next unless preview

      media = best(links, kind)
      width, height = dimensions(media, data, preview)
      next unless orientation == "any" || orientation == direction(width, height)
      results << {
        "provider" => "nasa", "remoteId" => id, "kind" => kind, "width" => width, "height" => height,
        "durationSec" => kind == "video" ? seconds(data["duration"]) : nil,
        "name" => label(data["title"], id), "author" => label(data["photographer"], data["secondary_creator"], data["center"], "NASA"),
        "pageUrl" => "https://images.nasa.gov/details/#{segment(id)}", "license" => LICENSE, "licenseUrl" => TERMS,
        "previewUrl" => preview.fetch("href"), "downloadUrl" => media ? media.fetch("href") : "",
        "extension" => media ? media.fetch("extension") : ""
      }
      break if results.size >= limit
    end
    results
  end

  def resolve(item)
    id, kind = item.values_at("remoteId", "kind")
    unless item["provider"] == "nasa" && valid_id?(id) && FORMATS.key?(kind)
      raise ArgumentError, "NASA 素材编号无效。"
    end
    media = best(candidates([item["downloadUrl"]], id, kind), kind)
    unless media
      body = @http.json("#{API}/asset/#{segment(id)}")
      media = best(candidates(collection(body), id, kind), kind)
    end
    raise ArgumentError, "NASA 未提供可导入的文件格式，请选择其他素材。" unless media
    resolved = item.merge("downloadUrl" => media.fetch("href"), "extension" => media.fetch("extension"))
    width, height = dimensions(media)
    resolved.merge!("width" => width, "height" => height) if width.positive?
    resolved
  end

  private

  def collection(body)
    return body if body.is_a?(Array)
    group = body["collection"] if body.is_a?(Hash)
    return group["items"] if group.is_a?(Hash) && group["items"].is_a?(Array)
    raise ArgumentError, "NASA 素材服务返回了无法读取的清单。"
  end

  def label(*values)
    value = values.find { |entry| entry.is_a?(String) && !entry.strip.empty? }
    CGI.unescapeHTML(value[0, 2048]).gsub(/<[^>]*>/, "").gsub(/[[:cntrl:] ]+/, " ").strip[0, 160]
  end

  def valid_id?(value)
    value.is_a?(String) && value.bytesize.between?(1, 240) && !value.strip.empty? &&
      !%w[. ..].include?(value) && !value.match?(/[\x00-\x1f\x7f\\\/%?#]/)
  end

  def segment(value)
    URI.encode_www_form_component(value).gsub("+", "%20")
  end

  def candidates(links, id, kind)
    return [] unless links.is_a?(Array)
    links.map do |raw|
      link = raw.is_a?(String) ? { "href" => raw } : raw
      next unless link.is_a?(Hash) && link["href"].is_a?(String)
      url = link["href"]
      next if url.bytesize > 2048
      uri = URI.parse(url.gsub(" ", "%20"))
      next unless uri.is_a?(URI::HTTPS) && uri.host == "images-assets.nasa.gov" && uri.port == 443
      next if uri.userinfo || uri.query || uri.fragment
      path = URI::DEFAULT_PARSER.unescape(uri.path)
      next unless path.valid_encoding?
      root, category, folder, filename, extra = path.split("/", -1)
      next unless root == "" && category == kind && folder == id && valid_id?(filename) && !extra
      extension = File.extname(filename).delete_prefix(".").downcase
      extension = "jpg" if extension == "jpeg"
      variant = File.basename(filename, ".*").split("~").last.to_s.downcase
      link.merge("href" => uri.to_s, "extension" => extension, "variant" => variant)
    rescue URI::Error, ArgumentError
      nil
    end.compact
  end

  # Prefer web derivatives to large archival TIFFs and mezzanine movies.
  def best(links, kind)
    formats = FORMATS.fetch(kind)
    variants = PREFERENCE.fetch(kind)
    links.select do |link|
      formats.include?(link["extension"]) && link["variant"] != "thumb" && link["rel"] != "preview"
    end.min_by do |link|
      [kind == "video" ? formats.index(link["extension"]) : 0, variants.index(link["variant"]) || 3]
    end
  end

  def dimensions(*entries)
    entries.compact.each do |entry|
      values = entry.values_at("width", "height")
      next unless values.all? { |n| n.to_s.match?(/\A[1-9][0-9]{0,5}\z/) }
      return values.map(&:to_i)
    end
    [0, 0]
  end

  def direction(width, height)
    return if width.zero? || height.zero?
    return "square" if (width - height).abs <= [width, height].max * 0.05
    width > height ? "landscape" : "portrait"
  end

  def seconds(value)
    return unless value.to_s.match?(/\A(?:\d+:){0,2}\d+(?:\.\d+)?\z/)
    duration = value.to_s.split(":").reduce(0.0) { |sum, unit| sum * 60 + unit.to_f }
    duration if duration.finite? && duration.positive?
  end
end
