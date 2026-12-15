# frozen_string_literal: true

require "cgi"
require "uri"

# Search only. The transport owns request caching, timeouts, redirect checks,
# download limits and content verification. Never pass a search key to a CDN.
class StudioStockProviders
  ORIENTATIONS = %w[any portrait landscape square].freeze
  MEDIA_HOSTS = {
    "pexels" => %w[images.pexels.com videos.pexels.com player.vimeo.com vimeocdn.com],
    "pixabay" => %w[cdn.pixabay.com pixabay.com],
    "openverse" => %w[api.openverse.org upload.wikimedia.org staticflickr.com],
    "wikimedia" => %w[upload.wikimedia.org]
  }.freeze
  PAGE_HOSTS = {
    "pexels" => %w[pexels.com], "pixabay" => %w[pixabay.com],
    "openverse" => %w[flickr.com commons.wikimedia.org openverse.org],
    "wikimedia" => %w[commons.wikimedia.org]
  }.freeze

  def initialize(http:, env: ENV)
    @http = http
    @keys = %w[pexels pixabay].each_with_object({}) do |provider, keys|
      key = ["HOST_", ""].map { |prefix| env["VIDEO_STUDIO_#{prefix}#{provider.upcase}_API_KEY"].to_s.strip }
                         .find { |value| !value.empty? }
      keys[provider] = key if key && key.match?(/\A[!-~]{1,1024}\z/) && !key.start_with?("${")
    end
  end

  def configuration
    { "pexels" => @keys.key?("pexels"), "pixabay" => @keys.key?("pixabay"),
      "openverse" => true, "wikimedia" => true }
  end

  def search(provider:, query:, kind:, orientation:, page:, limit:)
    raise ArgumentError, "未知素材来源。" unless MEDIA_HOSTS.key?(provider)
    raise ArgumentError, "请在插件设置中填写 #{provider} API Key。" unless configuration[provider]
    raise ArgumentError, "无效的素材类别或画幅。" unless %w[image video].include?(kind) && ORIENTATIONS.include?(orientation)
    raise ArgumentError, "无效的页码或数量。" unless page.is_a?(Integer) && page.positive? && limit.is_a?(Integer) && limit.between?(1, 50)
    unless query.is_a?(String) && query.strip.size.between?(1, provider == "pixabay" ? 100 : 200) && !query.match?(/[[:cntrl:]]/)
      raise ArgumentError, "请输入有效的素材关键词。"
    end

    video = kind == "video"
    query = query.strip
    rows = case provider
           when "pexels" then pexels(query, video, orientation, page, limit)
           when "pixabay" then pixabay(query, video, orientation, page, limit)
           when "wikimedia" then wikimedia(query, video, orientation, page, limit)
           when "openverse"
             return [] if video
             openverse(query, orientation, page, limit)
           end
    rows.compact.select do |row|
      next false if row.values.any? { |value| value.is_a?(String) && reflects_key?(value, 8) }
      width, height = row.values_at("width", "height")
      next true if orientation == "any"
      square = (width - height).abs <= [width, height].max * 0.05
      orientation == (square ? "square" : width > height ? "landscape" : "portrait")
    end.uniq { |item| item["remoteId"] }.take(limit)
  end

  private

  def get(endpoint, params, headers = {})
    result = @http.json("#{endpoint}?#{URI.encode_www_form(params)}", headers)
    raise ArgumentError, "素材来源返回异常。" unless result.is_a?(Hash) && !result["error"]
    result
  rescue StandardError => error
    # In particular Pixabay places its key in the request query, which some
    # HTTP clients echo verbatim when a request fails.
    if reflects_key?(error.message)
      raise ArgumentError, "素材搜索失败，请检查密钥和调用额度。", cause: nil
    end
    raise
  end

  def reflects_key?(value, minimum = 1)
    @keys.values.any? do |key|
      key.size >= minimum && (value.include?(key) || value.include?(URI.encode_www_form_component(key)))
    end
  end

  def entries(list)
    list.is_a?(Array) ? list.select { |item| item.is_a?(Hash) } : []
  end

  def text(raw)
    CGI.unescapeHTML(raw.to_s[0, 2048]).gsub(/<[^>]*>/, "").gsub(/[[:space:][:cntrl:]]+/, " ").strip[0, 200]
  end

  def link(value, hosts)
    return unless value.is_a?(String) && value.bytesize.between?(1, 4096)
    value = "https:#{value}" if value.start_with?("//")
    uri = URI.parse(value)
    return unless uri.is_a?(URI::HTTPS) && uri.port == 443 && !uri.userinfo && uri.host
    return unless hosts.any? { |host| uri.host == host || uri.host.end_with?(".#{host}") }
    value
  rescue URI::Error, ArgumentError
    nil
  end

  def file(provider, url, width, height, video, bytes = nil)
    url = link(url, MEDIA_HOSTS.fetch(provider))
    return unless url
    ext = File.extname(URI.parse(url).path).downcase.delete_prefix(".")
    ext = "jpg" if ext == "jpeg"
    return unless (video ? %w[mp4 webm] : %w[jpg png webp]).include?(ext)
    return if bytes.to_s.to_i > (video ? 512 : 32) * 1024 * 1024
    width, height = width.to_s.to_i, height.to_s.to_i
    return if [width, height].min < 480 || [width, height].max < 720 || width * height > 64_000_000
    { "downloadUrl" => url, "extension" => ext, "width" => width, "height" => height }
  end

  # Prefer a full-HD rendition. Pick a higher resolution when there is no
  # full-HD stream, or the best usable lower resolution otherwise.
  def best_video(files)
    files.compact.min_by do |item|
      short, long = item.values_at("width", "height").minmax
      [short >= 1080 ? 0 : 1, (short - 1080).abs, (long - 1920).abs]
    end
  end

  def item(provider, video, media, id:, name:, author:, page:, license:, license_url:, preview:, duration: nil)
    return unless media && id.to_s.match?(/\A[A-Za-z0-9_-]{1,128}\z/)
    page = link(page, PAGE_HOSTS.fetch(provider))
    preview = link(preview, MEDIA_HOSTS.fetch(provider))
    return unless page && preview && license_url
    seconds = duration.to_s.to_f if video
    return if video && (!seconds.finite? || seconds.negative? || (seconds.positive? && seconds < 0.5))
    title = text(name)
    media.merge("provider" => provider, "remoteId" => id.to_s, "kind" => video ? "video" : "image",
                "durationSec" => seconds && seconds.positive? ? seconds : nil,
                "name" => title.empty? ? "#{provider} #{id}" : title, "author" => text(author),
                "pageUrl" => page, "license" => license, "licenseUrl" => license_url, "previewUrl" => preview)
  end

  # https://www.pexels.com/api/documentation/
  def pexels(query, video, orientation, page, limit)
    params = { query: query, page: page, per_page: limit }
    params[:orientation] = orientation unless orientation == "any"
    params[:locale] = "zh-CN" if query.match?(/\p{Han}/)
    data = get("https://api.pexels.com/v1/#{video ? 'videos/' : ''}search", params, "Authorization" => @keys["pexels"])
    entries(data[video ? "videos" : "photos"]).map do |row|
      if video
        variants = entries(row["video_files"]).map do |stream|
          next unless stream["file_type"] == "video/mp4"
          file("pexels", stream["link"], stream["width"], stream["height"], true, stream["size"])
        end
        chosen = best_video(variants)
        preview = row["image"]
        author = row["user"]["name"] if row["user"].is_a?(Hash)
      else
        src = row["src"]
        next unless src.is_a?(Hash)
        chosen = file("pexels", src["original"], row["width"], row["height"], false)
        if !chosen && src["large2x"]
          width, height = row["width"].to_s.to_i, row["height"].to_s.to_i
          next unless width.positive? && height.positive?
          scale = [1.0, 1880.0 / width, 1300.0 / height].min
          chosen = file("pexels", src["large2x"], (width * scale).round, (height * scale).round, false)
        end
        preview = src["medium"] || src["small"] || src["large"] || src["tiny"]
        author = row["photographer"]
      end
      item("pexels", video, chosen, id: row["id"], name: row["alt"] || "#{query} · #{row['id']}",
           author: author, page: row["url"], license: "Pexels License", license_url: "https://www.pexels.com/license/",
           preview: preview, duration: row["duration"])
    end
  end

  # https://pixabay.com/api/docs/ — video search does not support orientation.
  def pixabay(query, video, orientation, page, limit)
    count = [limit, 3].max
    count *= 3 if (video && orientation != "any") || orientation == "square"
    params = { key: @keys["pixabay"], q: query, page: page, per_page: count, safesearch: true,
               min_width: 480, min_height: 480, lang: query.match?(/\p{Han}/) ? "zh" : "en" }
    if video
      params[:video_type] = "film"
    else
      params[:image_type] = "photo"
      params[:orientation] = { "portrait" => "vertical", "landscape" => "horizontal" }.fetch(orientation, "all")
    end
    data = get("https://pixabay.com/api/#{video ? 'videos/' : ''}", params)
    entries(data["hits"]).map do |row|
      if video
        next unless row["videos"].is_a?(Hash)
        variants = entries(row["videos"].values)
        chosen = best_video(variants.map { |v| file("pixabay", v["url"], v["width"], v["height"], true, v["size"]) })
        thumbnail = variants.select { |v| v["thumbnail"] }.min_by { |v| (v["width"].to_s.to_i - 480).abs }
        preview = thumbnail && thumbnail["thumbnail"]
      else
        full = row["fullHDURL"]
        width, height = %w[imageWidth imageHeight].map { |key| row[key].to_s.to_i }
        next unless width.positive? && height.positive?
        # The standard key only provides the 1280px variant, not the original.
        factor = [1.0, (full ? 1920.0 : 1280.0) / [width, height].max].min
        chosen = file("pixabay", full || row["largeImageURL"], (width * factor).round, (height * factor).round, false)
        preview = row["webformatURL"] || row["previewURL"]
      end
      item("pixabay", video, chosen, id: row["id"], name: row["tags"], author: row["user"], page: row["pageURL"],
           license: "Pixabay Content License", license_url: "https://pixabay.com/service/license-summary/",
           preview: preview, duration: row["duration"])
    end
  end

  # https://api.openverse.org/v1/ — only images, with known download hosts.
  def openverse(query, orientation, page, limit)
    params = { q: query, page: page, page_size: [limit, 20].min, mature: false, filter_dead: true,
               license: "cc0,pdm,by,by-sa", source: "flickr,wikimedia", extension: "jpg,jpeg,png,webp" }
    params[:aspect_ratio] = { "portrait" => "tall", "landscape" => "wide", "square" => "square" }[orientation] unless orientation == "any"
    data = get("https://api.openverse.org/v1/images/", params)
    entries(data["results"]).map do |row|
      next if row["mature"] || row["unstable__sensitivity"] == true
      code = row["license"]
      label = { "by" => "CC BY", "by-sa" => "CC BY-SA", "cc0" => "CC0", "pdm" => "Public Domain Mark" }[code]
      next unless label
      # Some older Flickr rows still contain http links. Upgrade them before
      # host validation, never request a plaintext original or redirect.
      origin = row["url"].to_s.sub(/\Ahttp:/, "https:")
      page_url = row["foreign_landing_url"].to_s.sub(/\Ahttp:/, "https:")
      chosen = file("openverse", origin, row["width"], row["height"], false, row["filesize"])
      item("openverse", false, chosen, id: row["id"], name: row["title"], author: row["creator"],
           page: page_url, license: "#{label} #{text(row['license_version'])}".strip,
           license_url: cc_link(row["license_url"], label), preview: row["thumbnail"])
    end
  end

  def cc_link(value, label)
    url = link(value.to_s.sub(/\Ahttp:/, "https:"), %w[creativecommons.org])
    return unless url
    family = case label.downcase
             when /\Acc by-sa/ then "licenses/by-sa"
             when /\Acc by/ then "licenses/by"
             when /\Acc0/ then "publicdomain/zero"
             when /\Apublic domain/ then "publicdomain/mark"
             end
    url if family && URI.parse(url).path.start_with?("/#{family}/")
  end

  # https://www.mediawiki.org/wiki/Extension:TimedMediaHandler/API
  # imageinfo and videoinfo may not be requested together. Namespace 6 is File.
  def wikimedia(query, video, orientation, page, limit)
    prefix = video ? "vi" : "ii"
    prop = video ? "videoinfo" : "imageinfo"
    count = [limit * (orientation == "any" ? 2 : 4), 50].min
    params = { action: "query", generator: "search", gsrnamespace: 6,
               gsrsearch: "#{query} filetype:#{video ? 'video' : 'bitmap'} filew:>480 fileh:>480",
               gsrlimit: count, gsroffset: (page - 1) * count, prop: prop, format: "json", formatversion: 2,
               "#{prefix}prop" => "url|size|dimensions|mime|extmetadata#{video ? '|derivatives' : ''}",
               "#{prefix}extmetadatafilter" => "Artist|Attribution|LicenseShortName|LicenseUrl|ObjectName",
               "#{prefix}urlwidth" => 500 }
    result = get("https://commons.wikimedia.org/w/api.php", params)
    pages = result["query"]["pages"] if result["query"].is_a?(Hash)
    pages = pages.values if pages.is_a?(Hash)
    entries(pages).sort_by { |row| row["index"].to_s.to_i }.map do |page_info|
      info = entries(page_info[prop]).first
      next unless info && info["extmetadata"].is_a?(Hash)
      meta = info["extmetadata"].select { |_, field| field.is_a?(Hash) }
      license = text(meta.dig("LicenseShortName", "value"))
      next unless license.match?(/\A(?:CC BY(?:-SA)? \d\.\d(?: [a-z]{2})?|CC0(?: 1\.0)?|Public domain)\z/i)
      license_url = cc_link(meta.dig("LicenseUrl", "value"), license)
      license_url ||= link(info["descriptionurl"], PAGE_HOSTS["wikimedia"]) if license.downcase == "public domain"
      author = meta.dig("Attribution", "value")
      author = meta.dig("Artist", "value") if text(author).empty?
      name = meta.dig("ObjectName", "value") || page_info["title"].to_s.sub(/\AFile:/, "")
      original = file("wikimedia", info["url"], info["width"], info["height"], video, info["size"])
      if video
        streams = entries(info["derivatives"]).map do |v|
          next if v["src"] == info["url"] # the original may have been rejected for its size
          file("wikimedia", v["src"], v["width"], v["height"], true, v["size"])
        end
        original = best_video([original, *streams])
      end
      item("wikimedia", video, original, id: page_info["pageid"], name: name, author: author,
           page: info["descriptionurl"], license: license, license_url: license_url,
           preview: info["thumburl"], duration: info["duration"])
    end
  end
end
