# frozen_string_literal: true

require "base64"
require "tmpdir"
require_relative "studio_assets"
require_relative "studio_stock_http"
require_relative "studio_stock_providers"
require_relative "studio_stock_nasa"

class StudioStock
  PUBLIC = %w[provider remoteId kind name author pageUrl license licenseUrl width height durationSec].freeze
  EXPIRY = 7200
  Stopped = Class.new(StandardError)

  def initialize(root:, assets:, http: nil, env: ENV)
    @assets = assets
    @http = http || StudioStockHTTP.new(root: root)
    @providers = StudioStockProviders.new(http: @http, env: env)
    @nasa = StudioStockNasa.new(http: @http)
  end

  def configuration
    @providers.configuration.merge("nasa" => true)
  end

  def search(args)
    raise ArgumentError, "请确认将关键词发送至所选素材库。" unless args["confirmExternal"] == true
    query, kind = args.values_at("query", "kind")
    orientation, provider = args.fetch("orientation", "any"), args.fetch("provider", "all")
    page, limit = args.fetch("page", 1), args.fetch("limit", 12)
    unless query.is_a?(String) && query.strip.length.between?(1, 80) && !query.match?(/[[:cntrl:]]/) &&
        %w[image video].include?(kind) && StudioStockProviders::ORIENTATIONS.include?(orientation) &&
        page.is_a?(Integer) && page.between?(1, 30) && limit.is_a?(Integer) && limit.between?(3, 20)
      raise ArgumentError, "请检查关键词、素材类型、方向和页码。"
    end
    sources = configuration.select { |name, enabled| enabled && (provider == "all" || name == provider) }.keys
    sources.delete("openverse") if kind == "video"
    raise ArgumentError, "该素材库未配置或不支持此类型。" if sources.empty?
    params = { query: query.strip, kind: kind, orientation: orientation, page: page, limit: limit }
    groups = sources.map do |name|
      Thread.new do
        begin
          rows = name == "nasa" ? @nasa.search(**params) : @providers.search(provider: name, **params)
          [rows, nil]
        rescue StudioStockHTTP::Error => e
          [[], "#{name} · #{e.message}"]
        rescue StandardError
          [[], "#{name} · 搜索失败，请检查接口设置或稍后重试。"]
        end
      end
    end.map(&:value)
    # Interleave sources to keep video and image options diverse.
    results = []
    seen = {}
    limit.times do |i|
      groups.each do |rows, _|
        row = rows[i]
        next unless row
        key = row["downloadUrl"].to_s.empty? ? row["pageUrl"] : row["downloadUrl"]
        next if seen[key]
        seen[key] = true
        token = Digest::SHA256.hexdigest(JSON.generate([Time.now.to_i / 1800, row]))
        @http.cached("pick", token, EXPIRY) { JSON.generate(row) }
        results << row.slice(*PUBLIC).merge("token" => token)
        break if results.size >= limit
      end
      break if results.size >= limit
    end
    { "items" => results, "warnings" => groups.map(&:last).compact }
  end

  def preview(token)
    item = lookup(token)
    thumb = @http.cached("thumb", Digest::SHA256.hexdigest(item.fetch("previewUrl"))) do
      Dir.mktmpdir("studio-preview-") do |dir|
        src, dest = File.join(dir, "source"), File.join(dir, "thumb.jpg")
        @http.fetch(item["previewUrl"], src, 8 * 1024 * 1024, timeout: 12)
        FFmpegTool.run!([FFmpegTool.find("ffmpeg"), "-nostdin", *StudioAssets::INPUT_OPTIONS, "-i", src,
                         "-map", "0:V:0", "-frames:v", "1", "-vf", "scale=400:320:force_original_aspect_ratio=decrease",
                         "-q:v", "4", dest], timeout: 8)
        File.binread(dest)
      end
    end
    { "thumbnail" => "data:image/jpeg;base64,#{Base64.strict_encode64(thumb)}" }
  rescue StudioStockHTTP::Error, FFmpegTool::Failed, SystemCallError, TypeError
    raise ArgumentError, "暂时无法预览，请检查 FFmpeg 或选择其他素材。"
  end

  def download(token, context)
    item = lookup(token)
    item = @nasa.resolve(item) if item["provider"] == "nasa"
    kind, ext = item.values_at("kind", "extension")
    raise ArgumentError, "无法导入此格式。" unless StudioAssets::KINDS[".#{ext}"] == kind && %w[image video].include?(kind)
    max = StudioAssets::LIMIT_MIB.fetch(kind) * 1024 * 1024
    name = "#{item['provider']}-#{item['remoteId'].gsub(/[^A-Za-z0-9_-]/, '_')[0, 96]}.#{ext}"
    Dir.mktmpdir("studio-import-") do |dir|
      path = File.join(dir, name)
      previous = -1
      @http.fetch(item["downloadUrl"], path, max) do |received, length|
        bucket = length.positive? ? received * 20 / length : received / (2 * 1024 * 1024)
        next unless bucket != previous
        previous = bucket
        raise Stopped if context.canceled?
        context.message = [bucket * 5, 95].min if length.positive?
      end
      raise Stopped if context.canceled?
      { "asset" => @assets.import_stock(path, name, item.slice(*PUBLIC)) }
    end
  rescue Stopped
    { "canceled" => true }
  rescue StudioStockHTTP::Error => e
    raise ArgumentError, e.message
  end

  private

  def lookup(token)
    if token.is_a?(String) && token.match?(/\A[0-9a-f]{64}\z/)
      raw = @http.cached("pick", token, EXPIRY)
      return JSON.parse(raw) if raw
    end
    raise ArgumentError, "候选素材已过期或不存在，请重新搜索。"
  end
end
