# frozen_string_literal: true

require_relative "studio_understanding"
require_relative "studio_direction"

# Sample only the interval actually used by the edit. A critic can return
# scores and an explanation, never tool calls or edits to the timeline.
class StudioCasting < StudioUnderstanding
  FIELDS = %w[match continuity composition].freeze
  PROMPT = <<~TEXT
    你是选片师。仅看本镜抽样图。核对可见动作与画面要求、角色场景风格、构图可读性。
    看不清时请保守评分，不推测画外内容。只返回 JSON，三项整数各 0 到 100，并简述可见证据。
    {"match":0,"continuity":0,"composition":0,"evidence":"说明具体动作、构图或不符处"}
  TEXT

  def signature
    config = provider("vision")
    raise ArgumentError, "候选内容评分需要配置图片理解服务。" unless config[:state] == "configured"
    [config[:endpoint].to_s, config[:model]]
  end

  def judge(plan, row)
    shot = plan.fetch("shots").fetch(row.fetch("shot") - 1)
    config = provider("vision")
    Dir.mktmpdir("studio-casting-") do |dir|
      frames = extract_frames(@assets.path(row.fetch("assetId")), shot.merge("kind" => "video"), dir)
      parts = frames.map { |_, file| { "type" => "image_url", "image_url" => {
        "url" => "data:image/jpeg;base64,#{Base64.strict_encode64(File.binread(file))}" } } }
      prompt = [shot["visual"], StudioDirection.visual(plan, shot)].join("\n")
      value = JSON.parse(chat(config, PROMPT, prompt, parts).strip.sub(/\A```(?:json)?/i, "").sub(/```\z/, ""))
      unless value.is_a?(Hash) && FIELDS.all? { |k| value[k].is_a?(Integer) && value[k].between?(0, 100) } &&
             value["evidence"].is_a?(String) && !value["evidence"].strip.empty?
        raise Error, "候选评分不完整。"
      end
      score = value["match"] * 0.5 + value["continuity"] * 0.3 + value["composition"] * 0.2
      { "score" => score.round(1), "evidence" => value["evidence"][0, 240], "ratings" => value.slice(*FIELDS) }
    end
  end
end
