# frozen_string_literal: true
require_relative "openai_videos_async"

class CloudVideo < OpenAIVideosAsyncAdapter
  MODELS = { "wan" => "wan3.0-video", "seedance" => "doubao-seedance-2-0-260128" }.freeze
  RATIOS = %w[9:16 16:9 1:1 4:3 3:4 21:9].freeze
  TASKS = %w[t2va fl2va].freeze
  ARK = "/api/v3/contents/generations/tasks"
  WAN = "/api/v1/services/aigc/video-generation/video-synthesis"

  def initialize(provider:, **options)
    @wan = provider == "wan"
    @provider = provider
    super(**options)
  end

  def capabilities
    CAPABILITIES.merge("provider" => @provider, "tasks" => TASKS,
      "aspectRatios" => RATIOS, "resolution" => resolution,
      "maxVideoReferences" => 0, "maxAudioReferences" => 0, "supportsMultipleSubjects" => false,
      "ref2va" => { "combos" => [] }, "documentedAt" => "2026-12-15")
  end

  # The providers accept a resolution tier and ratio, not arbitrary pixel sizes.
  # Derive the same values for cost previews and for the eventual POST.
  def output_parameters(input)
    unless TASKS.include?(input["task"]) && Array(input["referenceVideoPaths"]).empty? && input["referenceAudioPath"].to_s.empty?
      raise VideoProviderError.new("Wan and Seedance support text or a first frame in this version.", code: "unsupported_task")
    end
    if input["task"] == "fl2va"
      raise VideoProviderError.new("A first frame is required.", code: "missing_reference") if input["referenceImagePath"].to_s.empty?
      path = validate_reference(input["referenceImagePath"])
      if @wan && File.size(path) > 20 * 1024 * 1024
        raise VideoProviderError.new("Wan first frames must be 20 MiB or smaller.", code: "reference_too_large")
      end
    end
    w, h = input.values_at("width", "height")
    unless w.is_a?(Integer) && h.is_a?(Integer) && w.positive? && h.positive?
      raise VideoProviderError.new("Invalid video dimensions.", code: "invalid_dimensions")
    end
    ratio = "#{w / w.gcd(h)}:#{h / w.gcd(h)}"
    ratio = "16:9" if [w, h] == [832, 480]
    ratio = "9:16" if [w, h] == [480, 832]
    unless RATIOS.include?(ratio)
      raise VideoProviderError.new("Unsupported aspect ratio #{ratio}. Choose #{RATIOS.join(', ')}.", code: "unsupported_aspect_ratio")
    end
    { "ratio" => ratio, "resolution" => resolution }
  end

  def create(input)
    raise VideoProviderError, "Missing video provider key" unless configured?
    params = output_parameters(input).merge("duration" => input["duration"])
    prompt = input.fetch("prompt")
    if input["task"] == "fl2va"
      path = validate_reference(input["referenceImagePath"])
      image = "data:#{mime_type(path)};base64,#{Base64.strict_encode64(File.binread(path))}"
    end
    body = { "model" => input["model"] }
    request = Net::HTTP::Post.new(endpoint(@wan ? WAN : ARK))
    request["Content-Type"] = "application/json"
    if @wan
      request["X-DashScope-Async"] = "enable"
      body["parameters"] = params
      body["input"] = { "prompt" => prompt }
      body["input"]["media"] = [{ "type" => "first_frame", "url" => image }] if image
    else
      body.merge!(params)
      body["content"] = [{ "type" => "text", "text" => prompt }]
      body["content"] << { "type" => "image_url", "image_url" => { "url" => image }, "role" => "first_frame" } if image
    end
    request.body = JSON.generate(body)
    task = decode(request_json(request, ambiguous_submission: true), submitting: true)
    raise VideoProviderError.new("Missing task ID", ambiguous_submission: true) unless task["remoteID"]
    task
  end

  def retrieve(remote_id)
    id = validate_remote_id(remote_id)
    path = @wan ? "/api/v1/tasks" : ARK
    decode(request_json(Net::HTTP::Get.new(endpoint("#{path}/#{id}"))))
  end

  private

  def resolution
    @wan ? "720P" : "720p"
  end

  def decode(raw, submitting: false)
    data = raw.is_a?(Hash) && (@wan ? raw["output"] : raw)
    unless data.is_a?(Hash)
      raise VideoProviderError.new("Invalid cloud video task response.", code: "invalid_response", ambiguous_submission: submitting)
    end
    status = data["task_status"] || data["status"]
    status = "failed" if %w[canceled cancelled expired unknown].include?(status.to_s.downcase) || data["code"] || raw["code"]
    if !submitting && status.to_s.empty?
      raise VideoProviderError.new("Missing cloud video task status.", code: "invalid_response")
    end
    content = data["content"] if data["content"].is_a?(Hash)
    parse_task("id" => data["task_id"] || data["id"], "status" => status,
      "url" => data["video_url"] || (content && content["video_url"]),
      "error" => data["error"] || data["message"] || raw["message"])
  end
end
