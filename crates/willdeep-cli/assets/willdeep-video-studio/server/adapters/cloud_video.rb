# frozen_string_literal: true
require_relative "openai_videos_async"

class CloudVideo < OpenAIVideosAsyncAdapter
  MODELS = { "wan" => "wan3.0-video", "seedance" => "doubao-seedance-2-0-260128" }.freeze
  ARK = "/api/v3/contents/generations/tasks"
  WAN = "/api/v1/services/aigc/video-generation/video-synthesis"

  def initialize(provider:, **options)
    @wan = provider == "wan"
    @provider = provider
    super(**options)
  end

  def capabilities
    CAPABILITIES.merge("provider" => @provider, "tasks" => %w[t2va fl2va],
      "maxVideoReferences" => 0, "maxAudioReferences" => 0, "supportsMultipleSubjects" => false,
      "ref2va" => { "combos" => [] }, "documentedAt" => "2026-12-15")
  end

  def create(input)
    raise VideoProviderError, "Missing video provider key" unless configured?
    raise VideoProviderError, "Only text or first frame supported" unless capabilities["tasks"].include?(input["task"])
    w, h = input.values_at("width", "height")
    ratio = "#{w / w.gcd(h)}:#{h / w.gcd(h)}"
    ratio = "16:9" if [w, h] == [832, 480]
    ratio = "9:16" if [w, h] == [480, 832]
    raise VideoProviderError, "Unsupported aspect ratio" unless %w[9:16 16:9 1:1 4:3 3:4 21:9].include?(ratio)
    prompt = input.fetch("prompt")
    if input["task"] == "fl2va"
      path = validate_reference(input["referenceImagePath"])
      image = "data:#{mime_type(path)};base64,#{Base64.strict_encode64(File.binread(path))}"
    end
    params = { "duration" => input["duration"], "ratio" => ratio, "resolution" => @wan ? "720P" : "720p" }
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
    task = decode(request_json(request, ambiguous_submission: true))
    raise VideoProviderError.new("Missing task ID", ambiguous_submission: true) unless task["remoteID"]
    task
  end

  def retrieve(remote_id)
    id = validate_remote_id(remote_id)
    path = @wan ? "/api/v1/tasks" : ARK
    decode(request_json(Net::HTTP::Get.new(endpoint("#{path}/#{id}"))))
  end

  private

  def decode(raw)
    data = (@wan ? raw["output"] : raw) || {}
    status = data["task_status"] || data["status"]
    status = "failed" if %w[canceled cancelled expired unknown].include?(status.to_s.downcase) || data["code"] || raw["code"]
    parse_task("id" => data["task_id"] || data["id"], "status" => status,
      "url" => data["video_url"] || data.dig("content", "video_url"),
      "error" => data["error"] || data["message"] || raw["message"])
  end
end
