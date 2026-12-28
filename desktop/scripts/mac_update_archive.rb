# frozen_string_literal: true

require "rubygems/package"
require "zlib"

module MacUpdateArchive
  module_function

  def create!(app, archive)
    # macOS tar otherwise emits an AppleDouble sibling of the root bundle.
    # Tauri drops the first component, so that file would overwrite the extraction directory.
    root = File.basename(app)
    ok = system({ "COPYFILE_DISABLE" => "1" }, "tar", "--no-mac-metadata", "--no-xattrs",
                "--no-acls", "--format", "ustar", "-czf", File.expand_path(archive),
                "-C", File.dirname(app), root)
    raise "Could not package #{app}" unless ok

    verify!(archive, root)
  end

  def verify!(archive, root)
    has_plist = false
    Zlib::GzipReader.open(archive) do |gzip|
      Gem::Package::TarReader.new(gzip) do |tar|
        tar.each do |entry|
          path = entry.full_name
          valid = path.start_with?("#{root}/") &&
                  path.split("/").none? { |part| part == ".." || part.start_with?("._") }
          raise "Unexpected Tauri update entry: #{path}" unless valid

          has_plist ||= entry.file? && path == "#{root}/Contents/Info.plist"
        end
      end
    end
    raise "Missing #{root}/Contents/Info.plist in #{archive}" unless has_plist
  end
end
