# frozen_string_literal: true

require 'json'
require 'minitest/autorun'
require 'tmpdir'
require 'time'
require_relative '../../crates/willdeep-cli/assets/willdeep-video-studio/server/lib/video_store'
require_relative '../../crates/willdeep-cli/assets/willdeep-video-studio/server/lib/background_job_store'
require_relative '../../crates/willdeep-cli/assets/willdeep-video-studio/server/lib/video_service'

class VideoStudioQueueTest < Minitest::Test
  def with_queues
    Dir.mktmpdir('studio-queue-') do |directory|
      paths = %w[jobs.json background-jobs.json].map { |file| File.join(directory, file) }
      now = Time.now.utc.iso8601
      job = { 'id' => 'shot', 'state' => 'completed', 'title' => '雨夜', 'createdAt' => now, 'updatedAt' => now }
      paths.each { |path| File.write(path, JSON.generate(version: 1, jobs: [job], settings: { autoQA: false })) }
      video = VideoStore.new(paths.first)
      background = BackgroundJobStore.new(paths.last)
      begin
        yield video, background, paths
      ensure
        video.close
        background.close
      end
    end
  end

  def test_legacy_snapshots_are_preserved_and_reopening_does_not_duplicate_jobs
    with_queues do |video, background, paths|
      originals = paths.map { |path| File.binread(path) }
      assert_equal false, video.settings.fetch('autoQA')
      assert_equal ['shot'], background.jobs.map { |job| job.fetch('id') }
      video.update_settings('autoQA' => true)
      video.add_job('id' => 'new', 'state' => 'draft')
      video.close
      background.close
      assert_equal %w[new shot], video.jobs.map { |job| job.fetch('id') }
      assert_equal ['shot'], background.jobs.map { |job| job.fetch('id') }
      assert_equal true, video.settings.fetch('autoQA')
      assert_equal originals, paths.map { |path| File.binread(path) }
    end
  end

  def test_prune_requires_a_complete_shot_inventory
    with_queues do |video, background, _paths|
      video.add_job('id' => 'failed', 'state' => 'failed', 'createdAt' => Time.now.utc.iso8601)
      catalog = Struct.new(:list)
      [nil, catalog.new({ 'ok' => false }), catalog.new({ 'ok' => true, 'dramas' => [{}] })].each do |dramas|
        service = VideoService.new(store: video, dramas: dramas, adapter_factory: -> { flunk 'unexpected provider call' })
        result = service.prune({}, background_store: background)
        assert_equal false, result['ok']
        assert_equal 'drama_service_unavailable', result.dig('error', 'code')
        assert_equal %w[failed shot], video.jobs.map { |job| job.fetch('id') }
      end
    end
  end
end
