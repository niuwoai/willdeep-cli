# frozen_string_literal: true

require "digest"
require "fileutils"
require "json"
require "open3"
require "optparse"
require "rbconfig"
require "tmpdir"
require_relative "scripts/mac_update_archive"

DESKTOP = File.expand_path(__dir__)
ROOT = File.expand_path("..", DESKTOP)
BUILD = File.join(ROOT, ".build", "desktop")
APP = "WillDeep Desktop"
TAURI_CLI = File.join(DESKTOP, "node_modules", "@tauri-apps", "cli", "tauri.js")
ARM_MAC = "aarch64-apple-darwin"
INTEL_MAC = "x86_64-apple-darwin"
UNIVERSAL_MAC = "universal-apple-darwin"
DEVELOPER_ID = ENV.fetch(
  "WILLDEEP_DEVELOPER_ID",
  "Developer ID Application: Beijing Alibaba information Technology Co., Ltd. (ZH2S7D6PL6)"
)
NOTARY_PROFILE = "willdeep-desktop-notary"

def run!(*command, directory: ROOT, env: {})
  return if system(env, *command, chdir: directory)

  abort "Build command failed: #{command.take(2).join(' ')}"
end

def capture!(*command, env: {})
  output, status = Open3.capture2(env, *command, chdir: ROOT)
  abort "Build command failed: #{command.take(2).join(' ')}" unless status.success?

  output
end

# Notarization credentials stay in the environment; the profile is only a local
# Keychain alias so the app password never reaches this repository or a log.
def store_notary_credentials
  apple_id = ENV.fetch("APPLE_NOTARY_APPLE_ID", "").strip
  team_id = ENV.fetch("APPLE_NOTARY_TEAM_ID", "").strip
  password = ENV.fetch("APPLE_NOTARY_APP_PASSWORD", "").strip
  credentials = [apple_id, team_id, password]
  if credentials.all?(&:empty?)
    # Validate a preconfigured profile without printing submission history.
    _, _, status = Open3.capture3("xcrun", "notarytool", "history", "--keychain-profile", NOTARY_PROFILE,
                                 "--output-format", "json")
    abort "Cannot use notary profile #{NOTARY_PROFILE}. Check the keychain and Apple connection." unless status.success?
    return
  end
  abort "Set all three APPLE_NOTARY_* values or use the existing keychain profile" if credentials.any?(&:empty?)

  store = Open3.capture2(
    "xcrun", "notarytool", "store-credentials", NOTARY_PROFILE,
    "--apple-id", apple_id, "--team-id", team_id, "--password", password
  )
  abort "notarytool store-credentials failed: #{store[0].strip}" unless store[1].success?
  puts "notary credentials stored: profile #{NOTARY_PROFILE}"
end

# The login keychain can hold several Developer ID Application certificates for one
# team; codesign then refuses the ambiguous display name. Signing by certificate
# SHA-1 selects exactly the intended identity.
def signing_identity(identity)
  return identity if identity.match?(/\A[0-9A-Fa-f]{40}\z/)

  identities, status = Open3.capture2("security", "find-identity", "-v", "-p", "codesigning", chdir: ROOT)
  abort "security find-identity failed" unless status.success?
  fingerprint = identities.lines.map do |line|
    line.match(/\)\s+([0-9A-Fa-f]{40})\s+"#{Regexp.escape(identity)}"/i)&.[](1)
  end.compact
  case fingerprint.length
  when 1 then fingerprint.first
  when 0 then abort "Developer ID signing identity not found: #{identity}"
  else
    abort "Developer ID signing identity is ambiguous (#{fingerprint.length} certificates); set " \
          "WILLDEEP_DEVELOPER_ID to a certificate SHA-1"
  end
end

def stage_runtime(target, host, cargo_target)
  extension = target.include?("windows") ? ".exe" : ""
  build_args = target == host ? [] : ["--target", target]
  run!("cargo", "build", "--release", "--locked", "-p", "willdeep", *build_args)
  output_target = target == host ? cargo_target : File.join(cargo_target, target)
  source = File.join(output_target, "release", "willdeep#{extension}")
  binaries = File.join(DESKTOP, "binaries")
  destination = File.join(binaries, "willdeep-#{target}#{extension}")
  FileUtils.mkdir_p(binaries)
  Dir.mktmpdir("stage-", binaries) do |staging|
    staged = File.join(staging, File.basename(destination))
    FileUtils.cp(source, staged)
    # macOS can keep the old code signature cached when replacing executable bytes in place.
    FileUtils.mv(staged, destination, force: true)
  end
  destination
end

def check_universal_binaries(app, target)
  return unless target == UNIVERSAL_MAC

  [File.join(app, "Contents", "MacOS", "willdeep-desktop"), File.join(app, "Contents", "MacOS", "willdeep")].each do |binary|
    architectures = capture!("lipo", "-archs", binary).split
    abort "Missing macOS architecture in #{binary}" unless (%w[arm64 x86_64] - architectures).empty?
  end
end

def sign_bundle(app, target, identity)
  check_universal_binaries(app, target)
  runtime = File.join(app, "Contents", "MacOS", "willdeep")
  main = File.join(app, "Contents", "MacOS", "willdeep-desktop")
  # Sign the deepest bundles first so the outer signature covers already signed children.
  # --options only accepts "runtime"; hardened runtime is implied for Developer ID apps.
  [runtime, main, app].each do |item|
    run!("codesign", "--force", "--sign", identity, "--options", "runtime", "--timestamp", item)
  end
  run!("codesign", "--verify", "--deep", "--strict", app)
end

def create_image(app, target, version, suffix)
  arch = target == UNIVERSAL_MAC ? "universal" : target.split("-").first
  image = File.join(BUILD, "WillDeep-Desktop-#{version}-macOS-#{arch}#{suffix}.dmg")
  Dir.mktmpdir("willdeep-desktop-", BUILD) do |staging|
    run!("ditto", app, File.join(staging, "#{APP}.app"))
    File.symlink("/Applications", File.join(staging, "Applications"))
    run!("hdiutil", "create", "-ov", "-volname", APP, "-format", "UDZO", "-srcfolder", staging, image)
  end
  run!("hdiutil", "verify", image)
  image
end

def report_image(image)
  puts "#{image}\nSHA-256 #{Digest::SHA256.file(image).hexdigest}"
end

def updater_signing_available?
  !ENV.fetch("TAURI_SIGNING_PRIVATE_KEY", "").strip.empty? ||
    !ENV.fetch("TAURI_SIGNING_PRIVATE_KEY_PATH", "").strip.empty?
end

def create_mac_updater_archive(app, target, version)
  arch = target == UNIVERSAL_MAC ? "universal" : target.split("-").first
  archive = File.join(BUILD, "WillDeep-Desktop-#{version}-macOS-#{arch}.app.tar.gz")
  MacUpdateArchive.create!(app, archive)
  run!("node", TAURI_CLI, "signer", "sign", "--app-version", version, archive, directory: DESKTOP)
  sig = "#{archive}.sig"
  abort "Expected updater signature not found: #{sig}" unless File.exist?(sig)
  puts "#{archive}\nSHA-256 #{Digest::SHA256.file(archive).hexdigest}\nSIG #{sig}"
  [archive, sig]
end

# The DMG must be signed before notarization: stapling replaces the image payload,
# so signing afterwards would drop the ticket.
def notarize_and_staple(image)
  puts "submitting for notarization: #{image}"
  response = capture!("xcrun", "notarytool", "submit", image, "--keychain-profile", NOTARY_PROFILE,
                      "--wait", "--output-format", "json")
  submission = JSON.parse(response)
  puts "notary submission #{submission.fetch('id')}: #{submission.fetch('status')}"
  abort "Apple did not accept #{image}" unless submission.fetch("status") == "Accepted"

  run!("xcrun", "stapler", "staple", image)
  run!("xcrun", "stapler", "validate", image)
  puts "notarization accepted and stapled: #{image}"
end

host = capture!("rustc", "-vV").lines.grep(/^host: /).first.split.last
mac = RbConfig::CONFIG.fetch("host_os").include?("darwin")
target = mac ? UNIVERSAL_MAC : host
sign = false
updater = nil
OptionParser.new do |parser|
  parser.on("--target TARGET") { |value| target = value }
  parser.on("--[no-]sign") { |value| sign = value }
  parser.on("--[no-]updater") { |value| updater = value }
end.parse!
abort "Unexpected arguments: #{ARGV.join(' ')}" unless ARGV.empty?
updater_enabled = updater.nil? ? (sign && updater_signing_available?) : updater
abort "Updater artifacts require TAURI_SIGNING_PRIVATE_KEY or TAURI_SIGNING_PRIVATE_KEY_PATH" if updater_enabled && !updater_signing_available?
identity = sign ? signing_identity(DEVELOPER_ID) : nil
store_notary_credentials if sign

version = JSON.parse(File.read(File.join(DESKTOP, "tauri.conf.json"))).fetch("version")
run!(RbConfig.ruby, "scripts/check_release_version.rb", version)
run!("yarn", "--cwd", "web", "build")
run!("yarn", "tauri", "icon", "../web/src/assets/willdeep-app-icon.png", directory: DESKTOP)
cargo_target = JSON.parse(capture!("cargo", "metadata", "--locked", "--no-deps", "--format-version", "1")).fetch("target_directory")
targets = target == UNIVERSAL_MAC ? [ARM_MAC, INTEL_MAC] : [target]
runtime_binaries = targets.map { |triple| stage_runtime(triple, host, cargo_target) }
if target == UNIVERSAL_MAC
  binaries = File.join(DESKTOP, "binaries")
  Dir.mktmpdir("universal-", binaries) do |staging|
    name = "willdeep-#{UNIVERSAL_MAC}"
    universal_runtime = File.join(staging, name)
    run!("lipo", "-create", *runtime_binaries, "-output", universal_runtime)
    FileUtils.chmod(0o755, universal_runtime)
    FileUtils.mv(universal_runtime, File.join(binaries, name), force: true)
  end
end

FileUtils.mkdir_p(BUILD)
desktop_target = File.join(DESKTOP, "target")
bundle = if mac
           "app"
         elsif host.include?("windows")
           "nsis"
         else
           "deb"
         end
# The bundle step never signs; signing happens here so Developer ID and notarization
# stay in one place instead of depending on Tauri's signing environment.
signing = mac ? ["--no-sign"] : []
updater_config = !mac && updater_enabled ? ["--config", '{"bundle":{"createUpdaterArtifacts":true}}'] : []
run!("node", TAURI_CLI, "build", "--ci", "--target", target, "--bundles", bundle, *signing, *updater_config, "--", "--locked",
     directory: DESKTOP, env: { "CARGO_TARGET_DIR" => desktop_target })

bundles = File.join(desktop_target, target, "release", "bundle")
if mac
  app = File.join(bundles, "macos", "#{APP}.app")
  if sign
    sign_bundle(app, target, identity)
    image = create_image(app, target, version, "-signed")
    run!("codesign", "--sign", identity, "--timestamp", image)
    run!("codesign", "--verify", "--strict", image)
    notarize_and_staple(image)
    run!("codesign", "--verify", "--strict", image)
    run!("codesign", "--verify", "--deep", "--strict", app)
    run!("hdiutil", "verify", image)
    report_image(image)
    if updater_enabled
      run!("xcrun", "stapler", "staple", app)
      run!("xcrun", "stapler", "validate", app)
      create_mac_updater_archive(app, target, version)
    end
  else
    check_universal_binaries(app, target)
    run!("codesign", "--force", "--sign", "-", "--timestamp=none", File.join(app, "Contents", "MacOS", "willdeep"))
    run!("codesign", "--force", "--sign", "-", "--timestamp=none", app)
    run!("codesign", "--verify", "--deep", "--strict", app)
    report_image(create_image(app, target, version, ""))
  end
else
  puts File.join(bundles, bundle)
end
