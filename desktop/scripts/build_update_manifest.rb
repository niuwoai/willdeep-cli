#!/usr/bin/env ruby
# frozen_string_literal: true

require "digest"
require "json"
require "optparse"
require "time"

# Generates either:
#   - `tauri-static`: standard Tauri 2 updater `latest.json`
#   - `someim-admin`: per-platform payloads for `POST /api/v1/admin/app-updates` (app_id=willdeep-desktop)

options = {
  app_id: "willdeep-desktop",
  app_name: "WillDeep Desktop",
  channel: "stable",
  format: "tauri-static",
  pub_date: Time.now.utc.iso8601,
  notes: "",
  platforms: []
}

OptionParser.new do |parser|
  parser.banner = "Usage: build_update_manifest.rb --version VER --platform TARGET=URL:SIG_PATH[:ARTIFACT_PATH] ..."
  parser.on("--version VERSION", "Release semver version (e.g. 0.199.0)") { |v| options[:version] = v }
  parser.on("--app-id ID", "App ID on some.im (default: willdeep-desktop)") { |v| options[:app_id] = v }
  parser.on("--channel CHANNEL", "Release channel (default: stable)") { |v| options[:channel] = v }
  parser.on("--notes TEXT", "Release notes text") { |v| options[:notes] = v }
  parser.on("--notes-file PATH", "Read release notes from file") { |v| options[:notes] = File.read(v).strip }
  parser.on("--pub-date ISO8601", "Publish timestamp in RFC3339 UTC") { |v| options[:pub_date] = Time.parse(v).utc.iso8601 }
  parser.on("--format FORMAT", %w[tauri-static someim-admin], "Output format: tauri-static | someim-admin") { |v| options[:format] = v }
  parser.on("--platform SPEC", "TARGET=URL:SIG_PATH[:ARTIFACT_PATH] (repeatable)") { |v| options[:platforms] << v }
  parser.on("--output PATH", "Write JSON to file instead of stdout") { |v| options[:output] = v }
end.parse!

abort "--version is required" if options[:version].to_s.strip.empty?
abort "at least one --platform is required" if options[:platforms].empty?

parsed = options[:platforms].map do |spec|
  target, rest = spec.split("=", 2)
  abort "invalid --platform spec (expected TARGET=URL:SIG_PATH): #{spec}" if target.to_s.empty? || rest.to_s.empty?

  # Split URL (https://...) cleanly from :SIG_PATH[:ARTIFACT_PATH]
  match = rest.match(%r{\A(https://[^:]+(?::\d+)?(?:/[^:]*)?):([^:]+)(?::(.+))?\z})
  abort "invalid platform URL/signature spec (URL must be https://): #{spec}" unless match

  url, sig_path, artifact_path = match.captures
  abort "signature file not found: #{sig_path}" unless File.file?(sig_path)
  signature = File.read(sig_path).strip
  abort "signature file is empty: #{sig_path}" if signature.empty?

  entry = {
    target: target.strip,
    url: url.strip,
    signature: signature
  }
  if artifact_path && !artifact_path.strip.empty?
    abort "artifact file not found: #{artifact_path}" unless File.file?(artifact_path)
    entry[:sha256] = Digest::SHA256.file(artifact_path).hexdigest
    entry[:file_size_bytes] = File.size(artifact_path)
  end
  entry
end

payload = if options[:format] == "tauri-static"
            platforms = {}
            parsed.each do |item|
              platforms[item[:target]] = {
                "signature" => item[:signature],
                "url" => item[:url]
              }
            end
            {
              "version" => options[:version],
              "notes" => options[:notes],
              "pub_date" => options[:pub_date],
              "platforms" => platforms
            }
          else
            published_at_db = Time.parse(options[:pub_date]).utc.strftime("%Y-%m-%d %H:%M:%S")
            parsed.map do |item|
              row = {
                "app_id" => options[:app_id],
                "app_name" => options[:app_name],
                "platform" => item[:target],
                "channel" => options[:channel],
                "latest_version" => options[:version],
                "download_url" => item[:url],
                "release_notes" => options[:notes],
                "ed_signature" => item[:signature],
                "enabled" => true,
                "published_at" => published_at_db
              }
              row["sha256"] = item[:sha256] if item[:sha256]
              row["file_size_bytes"] = item[:file_size_bytes] if item[:file_size_bytes]
              row
            end
          end

rendered = "#{JSON.pretty_generate(payload)}\n"
if options[:output]
  File.write(options[:output], rendered)
else
  puts rendered
end
