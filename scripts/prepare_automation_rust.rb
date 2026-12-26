#!/usr/bin/env ruby
# frozen_string_literal: true

# Build an offline, disposable Cargo runner. Never copy ~/.cargo/config.toml,
# credentials, application source, target output, or private registry data.
require 'digest'
require 'fileutils'
require 'tmpdir'

INDEX = 'index.crates.io-1949cf8c6b5b557f'
BASE = 'rust:1.94.1-bookworm'
IMAGE = 'willdeep-verify-rust:1.94.1'

def index_entry(name)
  case name.length
  when 1, 2 then "#{name.length}/#{name}"
  when 3 then "3/#{name[0]}/#{name}"
  else "#{name[0, 2]}/#{name[2, 2]}/#{name}"
  end
end

def copy_entry(path, checksum = nil)
  src = File.join(ENV.fetch('CARGO_HOME', File.expand_path('~/.cargo')), 'registry', path)
  abort "Missing #{path}. Run cargo fetch --locked first." unless File.file?(src) && !File.symlink?(src)
  abort "Checksum mismatch for #{path}" if checksum && Digest::SHA256.file(src).hexdigest != checksum
  dst = File.join('registry', path)
  FileUtils.mkdir_p(File.dirname(dst))
  FileUtils.cp(src, dst)
  File.chmod(0o644, dst)
end

lock = File.read(File.expand_path('../Cargo.lock', __dir__))
packages = lock.scan(/^name = "([\w-]+)"\nversion = "([\w.+-]+)"\nsource = "registry\+https:\/\/github\.com\/rust-lang\/crates\.io-index"\nchecksum = "([a-f0-9]{64})"/)
abort 'Requires a crates.io-only Cargo.lock' if packages.empty? || packages.size != lock.scan(/^source = /).size
abort "Install #{BASE} before offline setup" unless system('docker', 'image', 'inspect', '--format', '{{.Id}}', BASE)
Dir.mktmpdir('willdeep-rust-') do |tmp|
  Dir.chdir(tmp) do
    copy_entry("index/#{INDEX}/config.json")
    packages.each do |name, version, sum|
      copy_entry("index/#{INDEX}/.cache/#{index_entry(name)}")
      copy_entry("cache/#{INDEX}/#{name}-#{version}.crate", sum)
    end
    File.write('Dockerfile', [
      "FROM #{BASE}",
      'ENV CARGO_HOME=/tmp/cargo HOME=/tmp CARGO_NET_OFFLINE=true CARGO_TARGET_DIR=/tmp/target',
      'ENV CARGO_BUILD_JOBS=3 CARGO_PROFILE_TEST_DEBUG=0 CARGO_INCREMENTAL=0',
      'COPY --chown=65532:65532 registry/ /tmp/cargo/registry/',
      'RUN chown 65532:65532 /tmp/cargo',
      'USER 65532:65532',
      'WORKDIR /src',
      'ENTRYPOINT ["cargo"]'
    ].join("\n") + "\n")
    abort 'Offline runner build failed' unless system('docker', 'build', '--network=none', '--pull=false', '-t', IMAGE, '.')
  end
end
