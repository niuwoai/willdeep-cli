# frozen_string_literal: true

require "digest"
require "fileutils"
require "json"
require "securerandom"
require_relative "reference_package"
require_relative "studio_score"
require_relative "studio_music_cues"
require_relative "wav_tools"

# Both the interactive editor and durable production use the same score
# recipe. The former follows the rendered cuts, the latter the locked board.
module EpisodeScore
  module_function

  THEME_MODES = %w[auto series off].freeze
  THEME_FIELDS = %w[themeMode theme shotThemes].freeze
  LOCAL_FIELDS = (%w[preset bpm seed shotCues] + THEME_FIELDS).freeze
  FILE_FIELDS = %w[fileName durationMs generatedFor importedFrom scoreCues scoreSHA256 scoreTheme].freeze
  ROLES = StudioMusicCues::ROLES
  VERSION = 1

  def local?(env = ENV)
    env["VIDEO_STUDIO_MUSIC_PROVIDER"].to_s.strip.downcase == "local"
  end

  def settings(bgm)
    style = bgm.fetch("preset", "cinematic")
    preset = StudioScore::PRESETS[style]
    raise ArgumentError, "请选择支持的短剧配乐风格。" unless preset
    bpm = bgm.fetch("bpm", preset.first)
    seed = bgm.fetch("seed", 0)
    raise ArgumentError, "配乐速度应为 70 至 160 BPM 的整数。" unless bpm.is_a?(Integer) && bpm.between?(70, 160)
    raise ArgumentError, "配乐版本号应为 0 至 999999 的整数。" unless seed.is_a?(Integer) && seed.between?(0, 999_999)
    cues = bgm.fetch("shotCues", {})
    unless cues.is_a?(Hash) && cues.size <= 80 && cues.all? { |id, role| id.is_a?(String) && id.size.between?(1, 128) && ROLES.include?(role) }
      raise ArgumentError, "请检查各镜头配乐角色，每集最多指定 80 镜。"
    end
    fields = { "preset" => style, "bpm" => bpm, "seed" => seed, "shotCues" => cues }
    # Preserve the exact shape of old, reviewed compose snapshots. These
    # scores had no motif, and enabling one must explicitly invalidate them.
    return fields if bgm["source"] == "local" && bgm["generatedFor"] && (bgm.keys & THEME_FIELDS).empty?

    mode = bgm.fetch("themeMode", "auto")
    raise ArgumentError, "请选择自动、全剧统一或关闭主题旋律。" unless THEME_MODES.include?(mode)
    theme = bgm.fetch("theme", "")
    theme = StudioMusicCues.theme!(theme) unless theme == ""
    themes = bgm.fetch("shotThemes", {})
    unless themes.is_a?(Hash) && themes.size <= 80 && themes.keys.all? { |id| id.is_a?(String) && id.size.between?(1, 128) }
      raise ArgumentError, "请检查各镜头主题旋律，每集最多指定 80 镜。"
    end
    fields.merge("themeMode" => mode, "theme" => theme, "shotThemes" => themes.transform_values { |name| StudioMusicCues.theme!(name) })
  end

  # Keep names, IDs and dialogue out of synthesized cues. An actor appears
  # under one pseudonymous key for the entire series, even after a rename.
  def theme_key(drama_id, character_id = nil)
    kind = character_id ? "character" : "series"
    digest = Digest::SHA256.hexdigest(JSON.generate([kind, drama_id, character_id]))
    "#{kind}-#{digest[0, 16]}"
  end

  def solo_character(shot, drama, cast_by_name)
    # Use the same text-based cast fallback as the picture generator for
    # older storyboards, then include any off-screen speakers.
    package = shot["package"].is_a?(Hash) ? shot["package"] : {}
    ids = ReferencePackage.cast_bindings(drama, shot, package, nil).map { |member| member["characterID"] }
    Array(shot["dialogue"]).each do |line|
      id = line["characterID"]
      if id.to_s.empty? && line["speakerID"]
        id = line["speakerID"] if Array(drama["characters"]).any? { |actor| actor["id"] == line["speakerID"] }
      end
      if id.to_s.empty?
        candidates = cast_by_name[line["speaker"].to_s.strip]
        id = candidates.first["id"] if candidates && candidates.length == 1
      end
      ids << id
    end
    ids = ids.select { |id| id.is_a?(String) && !id.empty? }.uniq
    ids.first if ids.size == 1
  end

  def directions(bgm, drama, shots)
    recipe = settings(bgm)
    overrides = recipe.delete("shotCues")
    mode = recipe.delete("themeMode") || "off"
    custom = recipe.delete("theme")
    themes = recipe.delete("shotThemes")
    drama_id = drama && drama["id"]
    if mode != "off"
      recipe["theme"] = custom unless custom.empty?
      recipe["theme"] ||= theme_key(drama_id) unless drama_id.to_s.empty?
    end
    cast_by_name = Array(drama && drama["characters"]).group_by { |c| c["name"].to_s.strip }.reject { |name, _| name.empty? }
    cues = shots.each_with_index.map do |shot, i|
      role = overrides[shot["id"]]
      direction = shot["music"].to_s.strip.downcase
      role ||= direction if ROLES.include?(direction)
      unless role
        speech = Array(shot["dialogue"]).map { |line| line["text"].to_s.strip }.reject(&:empty?)
        text = [direction, *shot.values_at("summary", "actionStart", "actionEnd", "soundscape", "caption"), *speech].compact.join(" ")
        role = StudioMusicCues.infer(i, shots.length, text, dialogue: !speech.empty?)
      end
      cue = { "role" => role }
      if mode == "auto"
        if themes.key?(shot["id"])
          cue["theme"] = themes[shot["id"]]
        elsif role != "resolve" && !drama_id.to_s.empty?
          id = solo_character(shot, drama, cast_by_name)
          cue["theme"] = theme_key(drama_id, id) if id
        end
      end
      cue
    end
    [recipe, cues]
  end

  def current_direction?(bgm, drama, episode)
    shots = Array(episode["shots"]).sort_by { |s| s["order"].to_i }
    recipe, cues = directions(bgm, drama, shots)
    recipe["theme"] == bgm["scoreTheme"] && cues == Array(bgm["scoreCues"]).map { |cue| cue.slice("role", "theme") }
  end

  def options(bgm, episode, drama: nil, durations: nil)
    shots = Array(episode["shots"]).sort_by { |s| s["order"].to_i }
    raise ArgumentError, "请先编排 1 至 80 个分镜再使用本地配乐。" unless shots.size.between?(1, 80)
    recipe, per_shot = directions(bgm, drama, shots)
    elapsed = 0
    cues = shots.each_with_index.map do |shot, i|
      start = elapsed
      ms = durations ? durations.fetch(i) : shot["duration"].to_i * 1000
      raise ArgumentError, "第 #{i + 1} 镜不足 100 毫秒，无法安排配乐。" unless ms >= 100
      elapsed += ms
      { "startMs" => start }.merge(per_shot[i])
    end
    raise ArgumentError, "本地配乐最多支持 300 秒，请缩短本集或拆分。" if elapsed > 300_000
    recipe.merge("durationSec" => [elapsed, 3000].max.fdiv(1000), "cues" => cues)
  end

  # Each episode gets a reproducible variation. Keep a reviewed recipe on
  # retries and allow a director to pin any setting, including seed zero.
  def production_options(drama, episode, bgm, chosen)
    recipe = bgm.dup
    unless bgm["source"] == "local" && bgm["generatedFor"]
      unless chosen.include?("seed")
        recipe["seed"] = Digest::SHA256.hexdigest(JSON.generate([drama["id"], episode["id"]]))[0, 16].to_i(16) % 1_000_000
      end
      unless chosen.include?("preset")
        tone = [drama["tone"], drama["genre"]].join(" ")
        recipe["preset"] = case tone
                           when /古风|古装|仙侠|武侠|国风|wuxia/i then "guofeng"
                           when /悬疑|惊悚|推理|suspense|thriller|mystery/i then "suspense"
                           when /治愈|温馨|舒缓|gentle|calm/i then "calm"
                           else "cinematic"
                           end
        recipe.delete("bpm") unless chosen.include?("bpm")
      end
    end
    options(recipe, episode, drama: drama)
  end

  def fingerprint(options)
    Digest::SHA256.hexdigest(JSON.generate([VERSION, options]))
  end

  # Reuse only the exact audio previously generated with the same final timing,
  # cues, tempo and seed. Never replace a speaker's imported or approved file.
  def render(root:, store:, drama_id:, episode_id:, previous:, options:, &progress)
    key = fingerprint(options)
    if previous["source"] == "local" && previous["generatedFor"] == key &&
       previous["scoreTheme"] == options["theme"] && previous["scoreCues"] == options["cues"] &&
       previous["fileName"].to_s.match?(/\Amusic-local-[a-f0-9]{24}\.wav\z/)
      cached = File.join(root, previous["fileName"])
      if File.file?(cached) && !File.symlink?(cached) && Digest::SHA256.file(cached).hexdigest == previous["scoreSHA256"]
        return previous.merge("filePath" => cached)
      end
    end

    FileUtils.mkdir_p(root)
    name = "music-local-#{SecureRandom.hex(12)}.wav"
    path = File.join(root, name)
    temporary = File.join(root, ".#{name}.part")
    StudioScore.new(options).write(temporary, &progress)
    duration = WavTools.info(temporary).duration_ms
    raise ArgumentError, "本地配乐时长校验失败。" unless (duration - options["durationSec"] * 1000).abs <= 1
    fields = options.slice("preset", "bpm", "seed").merge("source" => "local", "generatedFor" => key,
      "fileName" => name, "durationMs" => duration, "scoreCues" => options["cues"], "scoreSHA256" => Digest::SHA256.file(temporary).hexdigest)
    if options["theme"]
      fields["scoreTheme"] = options["theme"]
      fields["themeMode"] = previous.fetch("themeMode", "auto")
    elsif previous["themeMode"] == "auto"
      fields["themeMode"] = "off"
    end
    File.rename(temporary, path)
    saved = store.record_music(drama_id, episode_id, fields, previous)
    raise ArgumentError, "配乐设置已经改变，请按新设置重新生成。" unless saved
    saved["bgm"].merge("filePath" => path)
  ensure
    FileUtils.rm_f(temporary) if temporary
    FileUtils.rm_f(path) if path && !saved
  end
end
