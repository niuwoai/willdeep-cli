# frozen_string_literal: true

require "json"
require "fileutils"
require "digest/sha2"
require "securerandom"

# One private journal per logical request, independent of the background job
# that happens to be running it. Never persist credentials or media bytes.
class StudioReviewCheckpoint
  attr_reader :state

  def initialize(root, request_id)
    @path = File.join(root, "#{Digest::SHA256.hexdigest(request_id)}.json") if root && !request_id.to_s.empty?
  end

  def persistent?
    !@path.nil?
  end

  def open(signature)
    unless persistent?
      load_state(signature)
      return yield
    end

    FileUtils.mkdir_p(File.dirname(@path), mode: 0o700)
    raise ArgumentError, "审片记录目录不能是符号链接。" if File.symlink?(File.dirname(@path))
    File.open("#{@path}.lock", File::RDWR | File::CREAT | File::NOFOLLOW, 0o600) do |handle|
      raise ArgumentError, "同一审片请求正在执行，请稍后查看。" unless handle.flock(File::LOCK_EX | File::LOCK_NB)
      load_state(signature)
      yield
    end
  end

  def save
    return unless persistent?

    tmp = "#{@path}.#{SecureRandom.hex(8)}.tmp"
    File.open(tmp, File::WRONLY | File::CREAT | File::EXCL, 0o600) do |out|
      out.write(JSON.generate(state.merge("checksum" => Digest::SHA256.hexdigest(JSON.generate(state)))))
      out.fsync
    end
    File.rename(tmp, @path)
  ensure
    File.delete(tmp) if tmp && File.exist?(tmp)
  end

  def finish(result)
    @state = state.slice("signature", "name").merge("result" => result)
    save
  end

  private

  def load_state(signature)
    raise ArgumentError, "审片记录不能是符号链接。" if persistent? && File.symlink?(@path)
    if persistent? && File.exist?(@path)
      @state = File.open(@path, File::RDONLY | File::NOFOLLOW | File::NONBLOCK) do |io|
        JSON.parse(io.read) if io.stat.file?
      end
      unless state.is_a?(Hash) && state.delete("checksum") == Digest::SHA256.hexdigest(JSON.generate(state)) &&
             state["signature"] == signature &&
             (state["result"].is_a?(Hash) || (state["name"].to_s.match?(/\Astudio-review-[a-f0-9]{24}\z/) &&
              state["versions"].is_a?(Array) && state["answers"].is_a?(Hash) && state["retakes"].is_a?(Hash) &&
              state["usage"].is_a?(Hash)))
        raise ArgumentError, "审片记录或源文件已变更，已停止恢复以避免重复计费。"
      end
    else
      @state = { "signature" => signature, "name" => "studio-review-#{SecureRandom.hex(12)}",
                 "versions" => [], "answers" => {}, "retakes" => {}, "usage" => {} }
      save
    end
    state
  rescue JSON::ParserError
    raise ArgumentError, "审片记录损坏，已停止恢复以避免重复计费。"
  end
end
