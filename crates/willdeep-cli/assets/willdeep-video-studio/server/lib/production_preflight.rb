# frozen_string_literal: true

require_relative "production_design_rules"

class ProductionPreflight
  def initialize(host:, image:, compose:, video:, pipeline:)
    @host, @image, @compose, @video, @pipeline = host, image, compose, video, pipeline
  end

  def call(spec)
    compose = @compose.call
    video = @video.call
    pipeline = @pipeline.call
    checks = {
      "model" => @host.supports?(HostBridge::AI_COMPLETE),
      "metering" => @host.supports?(ProductionMeter::METHOD),
      "image" => !@image.call.nil?, "tts" => compose["tts"] == true,
      "music" => compose["music"] == true && compose["musicReachable"] == true,
      "video" => video["apiConfigured"] == true, "ffmpeg" => compose["ffmpeg"] == true,
      "pipeline" => pipeline.is_a?(Hash) && pipeline["ready"] == true,
      "audioReview" => pipeline.is_a?(Hash) && pipeline["audioReview"] == true,
      "filmReview" => pipeline.is_a?(Hash) && pipeline["filmReview"] == true
    }
    capabilities = pipeline["video"] if pipeline.is_a?(Hash)
    if capabilities
      aspect = { "portrait" => "9:16", "landscape" => "16:9", "square" => "1:1" }[spec["aspect"]]
      if ProductionDesignRules.post_dub?(capabilities) && spec["brief"].to_s.match?(ProductionDesignRules::SYNC_REQUIREMENT)
        checks["lipSync"] = false
      end
      checks["videoProvider"] = capabilities["provider"] == video["provider"]
      checks["firstFrame"] = Array(capabilities["tasks"]).include?("fl2va")
      checks["videoAspect"] = !capabilities["aspectRatios"] || capabilities["aspectRatios"].include?(aspect)
    end
    checks["delivery"] = pipeline.is_a?(Hash) && pipeline["delivery"] == true
    checks["stockVoices"] = pipeline.is_a?(Hash) && pipeline["stockVoices"] == true
    result = { "ok" => checks.values.all?, "checks" => checks, "missing" => checks.select { |_name, ready| !ready }.keys }
    if capabilities
      result["video"] = capabilities.slice("provider", "tasks", "aspectRatios", "durationRange", "ref2va")
      result["video"]["dialogueMode"] = ProductionDesignRules.post_dub?(capabilities) ? "offscreen_tts" : "image_audio"
    end
    result
  rescue StandardError => error
    { "ok" => false, "checks" => {}, "missing" => ["production_preflight_failed"], "errorClass" => error.class.name }
  end
end
