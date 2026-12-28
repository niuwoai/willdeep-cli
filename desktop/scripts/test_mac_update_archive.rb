# frozen_string_literal: true

require "fileutils"
require "minitest/autorun"
require "tmpdir"
require_relative "mac_update_archive"

class MacUpdateArchiveTest < Minitest::Test
  APP = "WillDeep Desktop.app"

  def setup
    @dir = Dir.mktmpdir
    @archive = File.join(@dir, "update.tar.gz")
  end

  def teardown
    FileUtils.remove_entry_secure(@dir)
  end

  def test_macos_omits_appledouble_even_with_extended_attributes
    skip "requires macOS tar" unless RUBY_PLATFORM.include?("darwin")
    app = File.join(@dir, APP)
    FileUtils.mkdir_p(File.join(app, "Contents"))
    File.write(File.join(app, "Contents", "Info.plist"), "test")
    assert system("xattr", "-w", "im.some.test", "metadata", app)
    MacUpdateArchive.create!(app, @archive)
    assert File.size?(@archive)
  end

  def test_rejects_root_sibling
    assert_invalid("._#{APP}")
  end

  def test_rejects_nested_appledouble
    assert_invalid("#{APP}/Contents/._Info.plist")
  end

  def test_rejects_missing_plist
    build_archive("#{APP}/Contents/Resources/icon.icns")
    assert_match(/Missing/, assert_raises(RuntimeError) { MacUpdateArchive.verify!(@archive, APP) }.message)
  end

  private

  def assert_invalid(entry)
    build_archive(entry, "#{APP}/Contents/Info.plist")
    error = assert_raises(RuntimeError) { MacUpdateArchive.verify!(@archive, APP) }
    assert_includes error.message, entry
  end

  def build_archive(*entries)
    Zlib::GzipWriter.open(@archive) do |gzip|
      Gem::Package::TarWriter.new(gzip) do |tar|
        entries.each { |name| tar.add_file_simple(name, 0o644, 1) { |io| io.write("x") } }
      end
    end
  end
end
