# frozen_string_literal: true

# Untrusted direction ends here. The synthesizer accepts only the edit clock
# and this fixed vocabulary, never a prompt, an audio URL or executable data.
module StudioMusicCues
  ROLES = %w[suspense narration steady build impact resolve].freeze
  ROLE = { type: "string", enum: ROLES }.freeze
  THEME = { type: "string", minLength: 1, maxLength: 48 }.freeze
  SCHEMA = { type: "array", minItems: 1, maxItems: 80, items: {
    type: "object", additionalProperties: false, required: %w[startMs role],
    properties: { startMs: { type: "integer", minimum: 0, maximum: 299_900 }, role: ROLE, theme: THEME }
  } }.freeze

  # Themes are local musical identifiers. Keep URLs, control characters and
  # file paths out of the recipe, including the portable project archive.
  def self.theme!(value)
    unless value.is_a?(String) && value.valid_encoding? && value.match?(/\A[\p{L}\p{N}\p{M} _-]{1,48}\z/u) && !value.strip.empty?
      raise ArgumentError, "主题名限 1 至 48 个字，可用文字、数字、空格、下划线和短横线。"
    end
    value.strip
  end

  def self.validate(cues, duration_ms)
    raise ArgumentError, "剧情配乐需要 1 至 80 段。" unless cues.is_a?(Array) && cues.length.between?(1, 80)
    previous = -100
    cues.map.with_index do |cue, i|
      valid = cue.is_a?(Hash) && (cue.keys - %w[startMs role theme]).empty? && ROLES.include?(cue["role"]) &&
              cue["startMs"].is_a?(Integer) && cue["startMs"].between?(previous + 100, duration_ms - 100) &&
              (i.positive? || cue["startMs"].zero?)
      raise ArgumentError, "请检查第 #{i + 1} 段配乐。首段从 0 毫秒开始，每段至少 100 毫秒，需按时间排序且位于片内。" unless valid
      previous = cue["startMs"]
      result = cue.slice("startMs", "role")
      result["theme"] = theme!(cue["theme"]) if cue.key?("theme")
      result
    end
  end

  # Local plans and older model replies have no explicit direction.
  def self.infer(index, count, text, dialogue: false)
    explicit = text[/\b(suspense|narration|steady|build|impact|resolve)\b/i, 1]
    return explicit.downcase if explicit
    return "impact" if text.match?(/反转|揭晓|高潮|冲击|爆发|突破|真相大白|\b(reveal|twist|climax)\b/i)
    return "resolve" if text.match?(/收尾|总结|尾声|结局|落幕|\b(outro|conclusion|wrap up)\b/i)
    return "suspense" if text.match?(/悬念|悬疑|危机|疑问|秘密|为什么|\b(mystery|danger|why)\b/i)
    return "build" if text.match?(/加速|酝酿|升级|推进|倒计时|\b(countdown|rising)\b/i)
    return "resolve" if count > 1 && index == count - 1
    return "suspense" if index.zero? && text.match?(/[?？]/)
    return "narration" if dialogue || text.match?(/旁白|讲解|解说|教程|口播|\b(tutorial|voiceover)\b/i)
    return "build" if count >= 4 && index == count - 2
    "steady"
  end
end
