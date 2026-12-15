# frozen_string_literal: true

require "digest"
require "fileutils"
require "json"
require "securerandom"
require_relative "studio_score"
require_relative "studio_music_cues"
require_relative "wav_tools"

# Both the interactive editor and durable production use the same score
# recipe. The former follows the rendered cuts, the latter the locked board.
module EpisodeScore
  module_function

  LOCAL_FIELDS = %w[preset bpm seed shotCues].freeze
  FILE_FIELDS = %w[fileName durationMs generatedFor importedFrom scoreCues scoreSHA256].freeze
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
    { "preset" => style, "bpm" => bpm, "seed" => seed, "shotCues" => cues }
  end

  def options(bgm, episode, durations: nil)
    recipe = settings(bgm)
    overrides = recipe.delete("shotCues")
    shots = Array(episode["shots"]).sort_by { |s| s["order"].to_i }
    raise ArgumentError, "请先编排 1 至 80 个分镜再使用本地配乐。" unless shots.size.between?(1, 80)
    elapsed = 0
    cues = shots.each_with_index.map do |shot, i|
      start = elapsed
      ms = durations ? durations.fetch(i) : shot["duration"].to_i * 1000
      raise ArgumentError, "第 #{i + 1} 镜不足 100 毫秒，无法安排配乐。" unless ms >= 100
      elapsed += ms
      role = overrides[shot["id"]]
      direction = shot["music"].to_s.strip.downcase
      role ||= direction if ROLES.include?(direction)
      unless role
        speech = Array(shot["dialogue"]).map { |line| line["text"].to_s.strip }.reject(&:empty?)
        text = [direction, *shot.values_at("summary", "actionStart", "actionEnd", "soundscape", "caption"), *speech].compact.join(" ")
        role = StudioMusicCues.infer(i, shots.length, text, dialogue: !speech.empty?)
      end
      { "startMs" => start, "role" => role }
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
    options(recipe, episode)
  end

  def fingerprint(options)
    Digest::SHA256.hexdigest(JSON.generate([VERSION, options]))
  end

  # Reuse only the exact audio previously generated with the same final timing,
  # cues, tempo and seed. Never replace a speaker's imported or approved file.
  def render(root:, store:, drama_id:, episode_id:, previous:, options:, &progress)
    key = fingerprint(options)
    if previous["source"] == "local" && previous["generatedFor"] == key && previous["fileName"].to_s.match?(/\Amusic-local-[a-f0-9]{24}\.wav\z/)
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
    File.rename(temporary, path)
    saved = store.record_music(drama_id, episode_id, fields, previous)
    raise ArgumentError, "配乐设置已经改变，请按新设置重新生成。" unless saved
    saved["bgm"].merge("filePath" => path)
  ensure
    FileUtils.rm_f(temporary) if temporary
    FileUtils.rm_f(path) if path && !saved
  end
end
