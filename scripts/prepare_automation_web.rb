#!/usr/bin/env ruby
# frozen_string_literal: true

# Run only against trusted, reviewed manifests. No checkout or user config in the build context.
require 'digest'
require 'fileutils'
require 'tmpdir'

web = File.expand_path('../web', __dir__)
lock = File.binread(File.join(web, 'yarn.lock'))
image = "willdeep-verify-web:#{Digest::SHA256.hexdigest(lock)}"
Dir.mktmpdir('willdeep-web-') do |tmp|
  FileUtils.cp(File.join(web, 'package.json'), tmp)
  # Keep pinned integrity hashes while fetching the public packages from one registry.
  File.binwrite(File.join(tmp, 'yarn.lock'), lock.gsub(%r{https://registry\.(?:npmmirror\.com|yarnpkg\.com)/}, 'https://registry.npmjs.org/'))
  FileUtils.cp(File.join(__dir__, 'automation-web.Dockerfile'), File.join(tmp, 'Dockerfile'))
  abort 'Web test image build failed' unless system('docker', 'build', '--pull=false', '-t', image, tmp)
end
puts image
