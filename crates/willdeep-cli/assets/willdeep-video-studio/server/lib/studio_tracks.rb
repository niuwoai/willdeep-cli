# frozen_string_literal: true

require_relative "studio_music_cues"
require_relative "studio_foley"

# All times refer to the complete edit, not the current shot. An explicit
# empty subtitle array opts out of using timestamps found on the master.
module StudioTracks
  MAX_CUES = 300
  GAIN = { type: "number", minimum: -60, maximum: 12 }.freeze
  CUE = { type: "object", additionalProperties: false, required: %w[startMs endMs text], properties: {
    startMs: { type: "integer", minimum: 0 }, endMs: { type: "integer", maximum: 300_000 },
    text: { type: "string", minLength: 1, maxLength: 120 }, translation: { type: "string", maxLength: 120 }
  } }.freeze
  SCHEMA = {
    captionPosition: { type: "string", enum: %w[lower upper] },
    corrections: { type: "array", maxItems: 32, items: { type: "object", additionalProperties: false,
      required: %w[from to], properties: { from: { type: "string" }, to: { type: "string" } } } },
    audioClips: { type: "array", maxItems: 12, items: { type: "object", additionalProperties: false,
      required: %w[assetId atMs inMs durationMs gainDb], properties: { assetId: { type: "string" },
      atMs: { type: "integer" }, inMs: { type: "integer" }, durationMs: { type: "integer" }, gainDb: GAIN,
      role: { type: "string", enum: %w[voice effect] } } } },
    musicId: { type: "string" }, musicTheme: StudioMusicCues::THEME, musicGainDb: GAIN, sourceGainDb: GAIN,
    keepSourceAudio: { type: "boolean" }, duckMusic: { type: "boolean" },
    effectsEnabled: { type: "boolean" }, effectsGainDb: StudioFoley::GAIN,
    subtitles: { type: "array", maxItems: MAX_CUES, items: CUE }
  }.freeze

  def self.validate_effects!(raw)
    if raw.key?("effectsEnabled") && ![true, false].include?(raw["effectsEnabled"])
      raise ArgumentError, "请检查音效开关。"
    end
    StudioFoley.gain!(raw["effectsGainDb"]) if raw.key?("effectsGainDb")
  end

  def self.effect_defaults!(plan)
    if plan.fetch("shots").any? { |shot| !Array(shot["effects"]).empty? }
      plan["effectsEnabled"] = true unless plan.key?("effectsEnabled")
      plan["effectsGainDb"] = 0 unless plan.key?("effectsGainDb")
    end
    plan
  end

  def self.validate(raw, assets, total)
    result = raw.slice(*SCHEMA.keys.map(&:to_s))
    validate_effects!(result)
    result["musicTheme"] = StudioMusicCues.theme!(result["musicTheme"]) if result.key?("musicTheme")
    id = result.fetch("musicId", "")
    unless id.is_a?(String) && (id.empty? || (id != raw["audioId"] && (assets.dig(id, "kind") == "audio" || assets.dig(id, "hasAudio") == true)))
      raise ArgumentError, "请另选一条已导入的有声素材作为背景音乐。"
    end
    %w[musicGainDb sourceGainDb].each do |name|
      next unless result.key?(name)
      db = result[name]
      raise ArgumentError, "轨道增益应在 -60 到 12 dB 之间。" unless db.is_a?(Numeric) && db.finite? && db.between?(-60, 12)
    end
    %w[keepSourceAudio duckMusic].each do |name|
      raise ArgumentError, "请检查原声与音乐设置。" if result.key?(name) && ![true, false].include?(result[name])
    end
    unless %w[lower upper].include?(result.fetch("captionPosition", "lower"))
      raise ArgumentError, "请选择有效字幕位置。"
    end
    result["audioClips"] = clips(result["audioClips"], assets, (total * 1000).round) if result.key?("audioClips")
    result["corrections"] = corrections(result["corrections"]) if result.key?("corrections")
    result["subtitles"] = cues(result["subtitles"], (total * 1000).round) if result.key?("subtitles")
    result
  end

  def self.clips(items, assets, end_ms)
    raise ArgumentError, "最多叠加 12 段配音或音效。" unless items.is_a?(Array) && items.size <= 12
    items.each_with_index do |clip, i|
      error = "第 #{i + 1} 段叠加音频无效，请检查素材、时间和增益。"
      raise ArgumentError, error unless clip.is_a?(Hash) && (clip.keys - ["role"]).sort == %w[assetId atMs durationMs gainDb inMs]
      raise ArgumentError, error if clip.key?("role") && !%w[voice effect].include?(clip["role"])
      id, at, offset, length, db = clip.values_at("assetId", "atMs", "inMs", "durationMs", "gainDb")
      src = assets[id]
      unless src && (src["kind"] == "audio" || src["hasAudio"]) &&
             [at, offset, length].all? { |n| n.is_a?(Integer) && n >= 0 } && length >= 100 &&
             at + length <= end_ms && offset + length <= (src["durationSec"].to_f * 1000).round &&
             db.is_a?(Numeric) && db.finite? && db.between?(-60, 12)
        raise ArgumentError, error
      end
    end
    items
  end

  # Only exact, user-specified replacements. Prohibit cascading corrections
  # so another review cannot silently mutate an already corrected caption.
  def self.corrections(items)
    error = "请填写不重复、不循环的字幕纠错词，每词最多 40 字。"
    raise ArgumentError, error unless items.is_a?(Array) && items.size <= 32
    items.each do |pair|
      unless pair.is_a?(Hash) && pair.keys.sort == %w[from to] && pair.values.all? { |s|
        s.is_a?(String) && s.strip.length.between?(1, 40) && !s.match?(/[[:cntrl:]]/)
      }
        raise ArgumentError, error
      end
    end
    words = items.map { |item| item["from"] }
    raise ArgumentError, error unless words.uniq == words && items.none? { |p| words.any? { |word| p["to"].include?(word) } }
    items
  end

  def self.cues(items, last_ms)
    raise ArgumentError, "时间轴字幕最多 #{MAX_CUES} 条。" unless items.is_a?(Array) && items.size <= MAX_CUES
    cursor = 0
    items.map.with_index do |entry, i|
      invalid = "第 #{i + 1} 条字幕应在片内、按顺序且不重叠，至少显示 100 毫秒，每行 1 到 120 字。"
      raise ArgumentError, invalid unless entry.is_a?(Hash) && (entry.keys - %w[startMs endMs text translation]).empty?
      start, finish = entry.values_at("startMs", "endMs")
      unless start.is_a?(Integer) && finish.is_a?(Integer) && start >= cursor && finish.between?(start + 100, last_ms)
        raise ArgumentError, invalid
      end
      cursor = finish
      cue = { "startMs" => start, "endMs" => finish }
      %w[text translation].each do |key|
        value = entry.fetch(key, "")
        raise ArgumentError, invalid unless value.is_a?(String) && value.length <= 120 && !value.match?(/[[:cntrl:]]/)
        value = value.strip
        raise ArgumentError, invalid if key == "text" && value.empty?
        cue[key] = value unless value.empty?
      end
      cue
    end
  end

  # ASR timings are relative to our extracted waveform, whose origin is 0.
  # Never invent timestamps for a plain text response or malformed segments.
  def self.transcript(segments, last_ms, words = nil)
    segments = phrases(words) if (segments.nil? || segments == []) && words.is_a?(Array)
    return [] unless segments.is_a?(Array)
    rows = []
    segments.each do |part|
      return [] unless part.is_a?(Hash)
      a, b, text = part.values_at("start", "end", "text")
      return [] unless [a, b].all? { |v| v.is_a?(Numeric) && v.between?(0, 601) }
      return [] unless text.is_a?(String) && b > a
      start = (a * 1000).round
      break if start >= last_ms
      finish = [(b * 1000).round, last_ms].min
      next if text.strip.empty? || (finish == last_ms && finish - start < 100)
      rows << { "startMs" => start, "endMs" => finish, "text" => text.gsub(/[[:space:]]+/, " ").strip }
    end
    cues(rows, last_ms)
  rescue ArgumentError
    []
  end

  # Some transcribers return only word timings. Group on real pauses or
  # punctuation and preserve the bounding timestamps of each spoken phrase.
  def self.phrases(words)
    rows = []
    words.each do |entry|
      return [] unless entry.is_a?(Hash)
      word, start, finish = entry.values_at("word", "start", "end")
      return [] unless word.is_a?(String) && start.is_a?(Numeric) && finish.is_a?(Numeric) && finish > start
      word = word.strip
      next if word.empty?
      prev = rows.last
      if !prev || start - prev["end"] >= 0.45 || finish - prev["start"] > 5 ||
         prev["text"].end_with?("。", "！", "？", ".", "!", "?") || prev["text"].size + word.size > 40
        rows << { "start" => start, "end" => finish, "text" => word }
      else
        return [] if start < prev["start"] || finish < prev["end"]
        prev["text"] << " " if prev["text"].match?(/[a-z0-9]\z/i) && word.match?(/\A[a-z0-9]/i)
        prev["text"] << word
        prev["end"] = finish
      end
    end
    rows
  end
end
