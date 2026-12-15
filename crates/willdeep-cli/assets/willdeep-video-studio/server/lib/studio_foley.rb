# frozen_string_literal: true

require "tmpdir"
require "json"
require_relative "studio_foley_synth"

# Shot cues are local to the edit, never to the source file's in-point.
# Renderers and exported recipes share the same bounded millisecond clock.
class StudioFoley
  KINDS = %w[footsteps knock rain heartbeat whoosh roomtone].freeze
  DEFAULT_MS = { "knock" => 900, "whoosh" => 650 }.freeze
  GAIN = { type: "number", minimum: -60, maximum: 6 }.freeze
  CUE = { type: "object", additionalProperties: false, required: %w[kind], properties: {
    kind: { type: "string", enum: KINDS }, offsetMs: { type: "integer", minimum: 0, maximum: 599_999 },
    durationMs: { type: "integer", minimum: 50, maximum: 600_000 }, gainDb: GAIN
  } }.freeze
  SCHEMA = { type: "array", maxItems: 3, items: CUE }.freeze
  EVENT = CUE.merge(required: %w[kind atMs], properties: CUE[:properties].reject { |k, _| k == :offsetMs }.merge(
    atMs: { type: "integer", minimum: 0, maximum: 299_999 })).freeze
  PROPERTIES = { durationSec: { type: "number", minimum: 0.1, maximum: 300 },
                 events: { type: "array", minItems: 1, maxItems: 240, items: EVENT },
                 seed: { type: "integer", minimum: 0, maximum: 999_999 } }.freeze
  INVALID = "请检查音效类型、起点、时长和增益。"

  def self.gain!(value)
    raise ArgumentError, "音效增益应在 -60 到 6 dB 之间。" unless value.is_a?(Numeric) && value.finite? && value.between?(-60, 6)
    value
  end

  def self.check(cue, absolute)
    position = absolute ? "atMs" : "offsetMs"
    unless cue.is_a?(Hash) && (cue.keys - ["kind", position, "gainDb", "durationMs"]).empty? && KINDS.include?(cue["kind"])
      raise ArgumentError, INVALID
    end
    offset = cue.fetch(position, absolute ? nil : 0)
    raise ArgumentError, INVALID unless offset.is_a?(Integer) && offset.between?(0, 599_999)
    if cue.key?("durationMs")
      ms = cue["durationMs"]
      raise ArgumentError, INVALID unless ms.is_a?(Integer) && ms.between?(50, 600_000)
    end
    gain!(cue["gainDb"]) if cue.key?("gainDb")
    cue.slice("kind", position, "durationMs", "gainDb")
  end

  def self.validate(cues)
    raise ArgumentError, "每个分镜最多设置 3 个音效。" unless cues.is_a?(Array) && cues.size <= 3
    cues.map { |cue| check(cue, false) }
  end

  PATTERNS = {
    "rain" => /下雨|雨声|暴雨|大雨|小雨|细雨|雨夜|雨滴|雨点|淅沥|\brain(?:fall|ing|y)?\b/i,
    "roomtone" => /室内底噪|房间底噪|空调声|室内环境声|\broom[ -]?tone\b/i,
    "knock" => /敲门|敲了.{0,4}门|叩门|门外.{0,4}咚咚|\bknock(?:s|ing|ed)?\b/i,
    "footsteps" => /脚步|足音|走廊.{0,4}走来|\bfootsteps?\b|\bfootfalls?\b/i,
    "heartbeat" => /心跳|心搏|\bheart[ -]?beats?\b/i,
    "whoosh" => /呼啸转场|转场音|快速甩镜|嗖的一声|\b(?:whoosh|swoosh|whip pan)\b/i
  }.freeze

  def self.infer(shot)
    text = shot.values_at("soundscape", "summary", "actionStart", "actionEnd", "visual", "label", "caption").compact.join("。")
    return [] if text.match?(/无音效|不要音效|完全静音|无声画面|\bno (?:sfx|sound effects)\b/i)
    clauses = text.split(/[。！？；，,;!\n]/).reject { |s| s.match?(/没有|不要|不再|无声|无雨|无脚步|停止|消失|雨停|\b(?:no|without|silent)\b/i) }
    kinds = PATTERNS.select { |_name, pattern| clauses.any? { |s| pattern.match?(s) } }.keys
    kinds.delete("roomtone") if kinds.include?("rain")
    kinds.take(3).map { |kind| { "kind" => kind } }
  end

  # Each voice's noise stream depends on its ordinal within the kind.
  # Ruby may reorder equal keys, so preserve input order for simultaneous
  # cues even when the exported recipe is validated more than once.
  def self.time_order(events)
    events.sort_by.with_index { |event, index| [event.fetch("atMs"), index] }
  end

  def self.timeline(arrays, durations)
    unless arrays.is_a?(Array) && durations.is_a?(Array) && arrays.size == durations.size && arrays.size <= 80 &&
           durations.all? { |ms| ms.is_a?(Integer) && ms.positive? } && durations.sum <= 600_000
      raise ArgumentError, "音效时间轴最多支持 80 镜和 600 秒。"
    end
    cursor = 0
    events = []
    arrays.each_with_index do |cues, index|
      length = durations[index]
      validate(cues).each do |cue|
        offset = cue.fetch("offsetMs", 0)
        remaining = length - offset
        next if remaining < 50
        ms = [cue.fetch("durationMs", DEFAULT_MS.fetch(cue["kind"], remaining)), remaining].min
        events << { "kind" => cue["kind"], "atMs" => cursor + offset, "durationMs" => ms, "gainDb" => cue.fetch("gainDb", 0) }
      end
      cursor += length
    end
    # A rain bed running over consecutive cuts is one continuous performance.
    tails = {}
    time_order(events).each_with_object([]) do |e, result|
      key = [e["kind"], e["gainDb"]]
      tail = tails[key]
      if tail && tail["atMs"] + tail["durationMs"] == e["atMs"]
        tail["durationMs"] += e["durationMs"]
      else
        result << e
        tails[key] = e if %w[rain roomtone footsteps heartbeat].include?(e["kind"])
      end
    end
  end

  def self.plan_events(plan, fps = 30)
    return [] if plan["effectsEnabled"] == false
    shots = plan.fetch("shots", [])
    return [] unless shots.any? { |s| s["effects"].is_a?(Array) && !s["effects"].empty? }
    durations = cut_lengths(shots, fps)
    timeline(shots.map { |s| s.fetch("effects", []) }, durations)
  end

  def self.cut_lengths(shots, fps)
    previous = 0
    elapsed = 0.0
    shots.map do |shot|
      elapsed += shot.fetch("durationSec")
      finish = ((elapsed * fps).round * 1000.0 / fps).round
      length = finish - previous
      previous = finish
      length
    end
  end

  # Audio review repairs only cues that actually intersect the heard issue.
  # Preserve per-shot indices even when several beds merge in the render.
  def self.overlaps(plan, first_ms, last_ms)
    return [] if plan["effectsEnabled"] == false
    shots = Array(plan["shots"])
    return [] unless shots.any? { |s| s.key?("effects") }
    lengths = cut_lengths(shots, 30)
    cursor = 0
    hits = []
    shots.each_with_index do |shot, i|
      Array(shot["effects"]).each_with_index do |cue, j|
        at = cue.fetch("offsetMs", 0)
        length = [cue.fetch("durationMs", DEFAULT_MS.fetch(cue["kind"], lengths[i])), lengths[i] - at].min
        hits << [i, j] if length >= 50 && cursor + at < last_ms && cursor + at + length > first_ms
      end
      cursor += lengths[i]
    end
    hits
  end

  # Store an uncompressed, pre-ducking stem for the private editor. Reviewed
  # cuts are packaged from a different directory; reconstruct the winning
  # cut's recipe there instead of reusing a rejected candidate's audio.
  def self.stem(plan, dir, fps)
    events = plan_events(plan, fps)
    return if events.empty?
    length = plan.fetch("shots").reduce(0.0) { |time, shot| time + shot.fetch("durationSec") }
    ms = ((length * fps).round * 1000.0 / fps).round
    path = File.join(dir, "effects.wav")
    manifest = File.join(dir, "effects.json")
    data = JSON.pretty_generate("durationSec" => ms / 1000.0, "events" => events, "seed" => 0)
    unless File.file?(path) && File.file?(manifest) && File.read(manifest) == data
      write(path, events, ms)
      File.write(manifest, data)
    end
    path
  end

  def self.active?(plan)
    !plan_events(plan).empty?
  end

  # Disallow unbounded overlapping input on the public standalone tool.
  def self.normalize_events(events, ms)
    raise ArgumentError, INVALID unless events.is_a?(Array) && events.length.between?(1, 240)
    active = []
    checked = events.map { |event| check(event, true) }
    time_order(checked).map do |e|
      at = e.fetch("atMs")
      remaining = ms - at
      raise ArgumentError, "音效起点必须在片中，并留出至少 50 毫秒。" if remaining < 50
      length = [e.fetch("durationMs", DEFAULT_MS.fetch(e["kind"], remaining)), remaining].min
      active.reject! { |stop| stop <= at }
      raise ArgumentError, "同一时刻最多同时播放 6 个音效。" if active.length >= 6
      active << at + length
      e.merge("durationMs" => length, "gainDb" => e.fetch("gainDb", 0))
    end
  end

  def self.validate_request(input)
    duration = input["durationSec"]
    seed = input.fetch("seed", 0)
    raise ArgumentError, "音效总时长应为 0.1 至 300 秒。" unless duration.is_a?(Numeric) && duration.finite? && duration.between?(0.1, 300)
    raise ArgumentError, "音效版本号应为 0 至 999999。" unless seed.is_a?(Integer) && seed.between?(0, 999_999)
    { "durationSec" => duration.round(3), "seed" => seed, "events" => normalize_events(input["events"], (duration * 1000).round) }
  end

  def self.write(path, events, duration_ms, seed: 0, &progress)
    raise ArgumentError, INVALID unless duration_ms.is_a?(Integer) && duration_ms.between?(50, 600_000) && seed.is_a?(Integer) && seed.between?(0, 999_999)
    StudioFoleySynth.new(normalize_events(events, duration_ms), duration_ms, seed).write(path, &progress)
  end

  def initialize(input)
    @recipe = self.class.validate_request(input)
  end

  def generate(assets, context)
    Dir.mktmpdir("studio-foley-") do |dir|
      name = "本地音效-v#{@recipe['seed']}.wav"
      path = File.join(dir, name)
      self.class.write(path, @recipe["events"], (@recipe["durationSec"] * 1000).round, seed: @recipe["seed"]) do |percent|
        return { "canceled" => true } if context.canceled?
        context.message = percent
      end
      credit = @recipe.merge("kind" => "audio", "provider" => "studio-foley")
      { "asset" => assets.import_stock(path, name, credit) }
    end
  end
end
