# frozen_string_literal: true

# A saved recipe is copied into each cut. Editing/deleting a recipe never
# silently changes the brief against which an existing film was reviewed.
module StudioDirection
  LABELS = { "audience" => "目标观众", "hook" => "开场", "character" => "角色造型与动作",
    "scene" => "场景与光线", "style" => "镜头与节奏", "ending" => "结尾" }.freeze
  TEXT = { type: "string", maxLength: 240 }.freeze
  SCHEMA = { type: "object", additionalProperties: false, properties:
    LABELS.keys.map { |key| [key.to_sym, TEXT] }.to_h.merge(
      lessons: { type: "array", maxItems: 8, items: TEXT }
    ) }.freeze
  CUTS = %w[cut black white].freeze
  module_function

  def validate(data)
    return {} if data.nil?
    unless data.is_a?(Hash) && (data.keys - LABELS.keys - ["lessons"]).empty?
      raise ArgumentError, "请检查导演方案。"
    end
    notes = data.fetch("lessons", [])
    raise ArgumentError, "每个方案最多 8 条经验。" unless notes.is_a?(Array) && notes.size <= 8
    values = data.slice(*LABELS.keys)
    (values.values + notes).each do |s|
      unless s.is_a?(String) && s.size <= 240 && !s.match?(/[[:cntrl:]]/)
        raise ArgumentError, "导演方案每项最多 240 字，请使用单行文本。"
      end
    end
    result = values.transform_values(&:strip).reject { |_, v| v.empty? }
    notes = notes.map(&:strip).reject(&:empty?).uniq
    result["lessons"] = notes unless notes.empty?
    result.empty? ? {} : { "direction" => result }
  end

  def requirements(plan)
    data = plan["direction"] || {}
    LABELS.map { |key, label| "#{label}：#{data[key]}" if data[key] }.compact + Array(data["lessons"])
  end

  # The video provider needs visual continuity, not the private audience
  # profile, evaluation notes, subtitle corrections or presenter details.
  def visual(plan, shot)
    data = plan["direction"] || {}
    keys = %w[character scene style]
    keys << "hook" if shot.equal?(plan["shots"].first)
    keys << "ending" if shot.equal?(plan["shots"].last)
    keys.map { |k| "#{LABELS[k]}：#{data[k]}" if data[k] }.compact.join("\n")
  end
end
