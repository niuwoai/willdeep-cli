# frozen_string_literal: true

require "digest"
require "fileutils"
require "ipaddr"
require "json"
require "net/http"
require "openssl"
require "securerandom"
require "timeout"
require "uri"

# All network entry points are constructed by adapters. Only opaque result IDs
# cross the bridge. Revalidate hosts at every redirect, never forward API keys.
class StudioStockHTTP
  Error = Class.new(StandardError)
  API_HOSTS = %w[api.pexels.com pixabay.com api.openverse.org commons.wikimedia.org images-api.nasa.gov].freeze
  MEDIA_HOSTS = %w[images.pexels.com videos.pexels.com www.pexels.com player.vimeo.com vimeocdn.com
                   pixabay.com cdn.pixabay.com staticflickr.com upload.wikimedia.org api.openverse.org
                   images-assets.nasa.gov].freeze
  NON_PUBLIC = %w[0.0.0.0/8 10.0.0.0/8 100.64.0.0/10 127.0.0.0/8 169.254.0.0/16
                  172.16.0.0/12 192.0.0.0/24 192.0.2.0/24 192.88.99.0/24 192.168.0.0/16
                  198.18.0.0/15 198.51.100.0/24 203.0.113.0/24 224.0.0.0/3].map { |s| IPAddr.new(s) }.freeze
  AGENT = "WillDeep-Video-Studio/0.55 (https://github.com/niuwoai/willdeep-cli)".freeze
  DAY = 86_400

  def initialize(root:)
    @root = root
  end

  def json(url, headers = {})
    # Cache equivalent queries for a day (including across MCP restarts).
    # Only digests of credentials appear in cache keys, never raw URLs.
    id = Digest::SHA256.hexdigest(JSON.generate([url.to_s, headers]))
    body = cached("api", id) do
      bytes = +"".b
      stream(url, headers, 6 * 1024 * 1024, 14, true) { |chunk, _| bytes << chunk }
      JSON.parse(bytes)
      bytes
    end
    JSON.parse(body)
  rescue JSON::ParserError
    raise Error, "素材库未返回有效数据。"
  end

  def fetch(url, path, max, timeout: 120, &progress)
    File.open(path, File::WRONLY | File::EXCL | File::CREAT, 0o600) do |file|
      file.binmode
      stream(url, {}, max, timeout, false) do |chunk, length|
        file.write(chunk)
        progress.call(file.pos, length) if progress
      end
      raise Error, "素材内容为空。" if file.pos.zero?
    end
  end

  def self.media_url?(url)
    uri = URI.parse(url.to_s)
    host = uri.host.to_s.downcase
    uri.is_a?(URI::HTTPS) && uri.port == 443 && !uri.userinfo && !uri.fragment &&
      MEDIA_HOSTS.any? { |s| host == s || host.end_with?(".#{s}") }
  rescue URI::InvalidURIError
    false
  end

  def cached(kind, id, ttl = DAY)
    raise Error, "缓存标识无效。" unless id.match?(/\A[0-9a-f]{64}\z/) && %w[api pick thumb].include?(kind)
    dir = File.join(@root, kind)
    raise Error, "缓存目录无效。" if File.symlink?(@root) || File.symlink?(dir)
    FileUtils.mkdir_p(dir, mode: 0o700)
    path = File.join(dir, id)
    if File.file?(path) && !File.symlink?(path) && File.mtime(path) > Time.now - ttl
      return File.open(path, File::RDONLY | File::NOFOLLOW) { |f| f.binmode.read }
    end
    return nil unless block_given?
    data = yield
    temp = "#{path}.#{SecureRandom.hex(8)}"
    File.open(temp, File::WRONLY | File::EXCL | File::CREAT, 0o600) { |f| f.binmode.write(data) }
    File.rename(temp, path)
    prune(dir, ttl) if rand(16).zero?
    data
  ensure
    FileUtils.rm_f(temp) if temp
  end

  private

  def prune(dir, ttl)
    entries = Dir.children(dir).grep(/\A[0-9a-f]{64}\z/).map do |id|
      path = File.join(dir, id)
      [File.lstat(path), path] rescue nil
    end.compact
    total = 0
    entries.sort_by { |stat, _| -stat.mtime.to_f }.each do |stat, path|
      if stat.mtime < Time.now - ttl || (total += stat.size) > 128 * 1024 * 1024
        FileUtils.rm_f(path)
      end
    end
  end

  def connection(uri)
    address = Addrinfo.getaddrinfo(uri.host, uri.port, :INET, :STREAM).map(&:ip_address).find do |ip|
      NON_PUBLIC.none? { |block| block.include?(IPAddr.new(ip)) }
    end
    raise Error, "无法连接到素材库的公开地址。" unless address
    http = Net::HTTP.new(uri.host, uri.port, nil)
    if http.respond_to?(:ipaddr=)
      http.ipaddr = address
    else
      # macOS Ruby 2.6's TCP dial uses address, but SNI and verification use @address.
      http.define_singleton_method(:address) { address }
    end
    http.use_ssl = true
    http.verify_mode = OpenSSL::SSL::VERIFY_PEER
    http.open_timeout = 6
    http.read_timeout = 15
    http.max_retries = 0
    http
  end

  def stream(url, headers, max, seconds, api, &consume)
    Timeout.timeout(seconds) do
      uri = URI.parse(url.to_s)
      4.times do
        valid = if api
                  uri.is_a?(URI::HTTPS) && uri.port == 443 && !uri.userinfo && API_HOSTS.include?(uri.host)
                else
                  self.class.media_url?(uri)
                end
        raise Error, "来源地址不受支持。" unless valid
        request = Net::HTTP::Get.new(uri.request_uri, headers.merge("Host" => uri.host, "User-Agent" => AGENT, "Accept-Encoding" => "identity"))
        redirect = nil
        connection(uri).request(request) do |response|
          case response
          when Net::HTTPSuccess
            length = response["content-length"].to_i
            received = 0
            raise Error, "文件超出大小限制。" if length > max
            response.read_body do |chunk|
              received += chunk.bytesize
              raise Error, "文件超出大小限制。" if received > max
              consume.call(chunk, length)
            end
            raise Error, "下载不完整，请重新选择。" if length.positive? && received != length
          when Net::HTTPRedirection
            raise Error, "服务返回了非预期跳转。" if api || response["location"].to_s.empty?
            redirect = URI.join(uri.to_s, response["location"])
            # Exit the request block without buffering arbitrary redirect bodies.
            break
          else
            raise Error, case response.code.to_i
                         when 401, 403 then "访问被拒绝，请检查密钥或重新搜索。"
                         when 429 then "请求频率过高，请稍后重试。"
                         else "请求失败（HTTP #{response.code.to_i}）。"
                         end
          end
        end
        return unless redirect
        uri = redirect
      end
      raise Error, "素材地址跳转过多。"
    end
  rescue Error
    raise
  rescue StandardError
    raise Error, "无法连接素材库，请检查网络后重试。", cause: nil
  end
end
