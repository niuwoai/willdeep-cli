# frozen_string_literal: true

require_relative "studio_delivery"

# OSS receipts are separate from the immutable Runtime delivery proof.
# A failed PUT must never invalidate the verified films or buy new media.
class ProductionPublication
  def initialize(env: ENV, oss: StudioOSS.new(env))
    @oss = oss
    @mode = env["VIDEO_STUDIO_OSS_UPLOAD"].to_s.strip
    if %w[mp4 mp4_and_zip].include?(@mode)
      destination = %w[REGION BUCKET PREFIX CDN UPLOAD].map { |key| env["VIDEO_STUDIO_OSS_#{key}"].to_s.strip }
      @target = Digest::SHA256.hexdigest(JSON.generate(destination))
    end
  end

  attr_reader :target

  # This method receives only fully verified episode and public-archive proofs.
  # Never pass the private manifest, records dossier or source media to OSS.
  def report(directory, manifest, files, publish: false)
    return { "status" => "disabled" } unless target
    expected = files.reject { |file| file["selector"] == "archive" && @mode != "mp4_and_zip" }
    key = Digest::SHA256.hexdigest("#{target}:#{manifest.fetch('sha256')}")
    receipt = File.join(directory, "publication-#{key}.json")
    return status(receipt, expected) unless publish

    # Independent CLI and UI processes can ask for the same upload concurrently.
    # Take a lock on the verified manifest and checkpoint each completed object.
    File.open(manifest.fetch("filePath"), "rb") do |lock|
      return status(receipt, expected) unless lock.flock(File::LOCK_EX | File::LOCK_NB)
      result = status(receipt, expected)
      expected.each do |file|
        selector = file.fetch("selector")
        next if result["links"].key?(selector)
        path = File.join(directory, file.fetch("filename"))
        type = selector == "archive" ? "zip" : "mp4"
        ProductionTextRules.require!(File.file?(path) && !File.symlink?(path) && File.size(path) == file["bytes"] &&
          Digest::SHA256.file(path).hexdigest == file["sha256"], "production_delivery_file_changed")
        link = @oss.publish(type => path).dig("links", type)
        if valid_link?(link)
          result["links"][selector] = link
          result["uploadFailed"].delete(selector)
        else
          result["uploadFailed"] |= [selector]
        end
        yield receipt, JSON.generate(result.slice("links", "uploadFailed"))
      end
      status(receipt, expected)
    end
  end

  private

  def valid_link?(link)
    link.is_a?(String) && link.match?(%r{\Ahttps://[a-zA-Z0-9.-]+/[^\s?#]+\z})
  end

  def status(path, expected)
    data = if File.file?(path) && !File.symlink?(path)
             JSON.parse(File.binread(path))
           else
             {}
           end
    keys = expected.map { |file| file.fetch("selector") }
    links = data.fetch("links", {}).slice(*keys).select { |_key, link| valid_link?(link) }
    failed = Array(data["uploadFailed"]) & (keys - links.keys)
    state = links.length == keys.length ? "complete" : failed.empty? ? "pending" : "partial"
    { "status" => state, "links" => links, "uploadFailed" => failed }
  end
end
