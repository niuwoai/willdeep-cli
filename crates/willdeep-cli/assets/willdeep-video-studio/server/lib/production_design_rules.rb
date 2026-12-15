# frozen_string_literal: true

require_relative "production_text_rules"
require_relative "production_text_contracts"
require_relative "reference_package"
require_relative "studio_foley"

# Code owns durations, dialogue and identities. Models may propose only creative fields.
module ProductionDesignRules
  extend self
  FIELDS = { "title" => 160, "summary" => 2_000, "actionStart" => 2_000, "actionEnd" => 2_000,
             "cameraIntent" => 1_000, "soundscape" => 1_000, "music" => 500,
             "startPrompt" => 8_000, "endPrompt" => 8_000 }.freeze
  KEY = /\A[a-z][a-z0-9_-]{0,63}\z/
  BATCH = 6
  EFFECTS_INSTRUCTION = "每镜可在 effects 字段按 effectsSchema 安排 0 至 3 个本地音效。脚步 footsteps、敲门 knock、雨声 rain、心跳 heartbeat、转场 whoosh、室内底噪 roomtone。" \
    "按动作发生时间填写本镜内的 offsetMs，默认 0；durationMs 可省略，gainDb 默认 0。无需本地音效用 []，这时保留 soundscape 的原生环境声。不要把音效参数、命令、网址或文件写入镜头描述和画面提示词。"

  # Only fresh model output is normalized. Do not migrate stored storyboards
  # during review or resume: their approval digests cover the original fields.
  def normalize_effects!(shot)
    shot.delete("effectsInferred")
    shot["effects"] = StudioFoley.validate(shot["effects"])
  rescue ArgumentError
    shot["effects"] = StudioFoley.infer(shot.slice(*FIELDS.keys))
    shot["effectsInferred"] = true
  end

  OFFSCREEN_DIALOGUE = "当前视频模型不能用对白音轨生成口型。带对白的镜头请安排过肩、背影、听者反应或手部动作，避免拍到说话人的嘴；cameraIntent 和画面描述都要体现这个安排。"

  OFFSCREEN_CAMERA = /过肩|背影|背向|背面|背对|背后|听者|听众|反应|手部|画外|背拍|反打|over.the.shoulder|from behind|reaction|off.screen|hands/i
  SYNC_REQUIREMENT = /对口型|(?:唇形|嘴型|口型)(?:必须|要求|要|需|精确|准确|严格|真实|完全|精准|与对白|与声音)*?(?:一致|对齐|同步|匹配)|(?:真实|精准|严格|必须|准确|清晰可见)(?:的)?(?:唇形|嘴型|口型)|lip[- ]?sync/i

  def post_dub?(capabilities)
    capabilities && !(Array(capabilities["tasks"]).include?("ref2va") &&
      Array(capabilities.dig("ref2va", "combos")).include?("image_audio"))
  end

  # The same camera rule is enforced at video submission. Check the proposed
  # storyboard first, while the director can still correct it without buying media.
  def check_cameras!(shots, capabilities)
    return unless post_dub?(capabilities)
    shots.each do |shot|
      next if Array(shot["dialogueIDs"] || shot["dialogue"]).empty?
      camera = shot["cameraIntent"].to_s
      require!(camera.match?(OFFSCREEN_CAMERA) && !camera.match?(ReferencePackage::CLOSE_UP_WORDS) && !camera.match?(SYNC_REQUIREMENT),
        "production_video_lip_sync_unsupported: shot #{shot['order']} #{OFFSCREEN_DIALOGUE}")
    end
  end

  class CastInvalid < ProductionTextRules::Invalid
    attr_reader :repair_material

    def initialize(code, order, names, invalid: [], missing: [])
      @repair_material = { "shotOrder" => order, "allowedCharacters" => names,
        "invalidCharacters" => invalid, "missingSpeakers" => missing,
        "instruction" => "仅修正该镜cast中的锁定角色姓名和缺失说话人；画外声音保持画外，不改写对白、镜号或时长。" }
      super(code)
    end
  end

  def require!(condition, code)
    ProductionTextRules.require!(condition, code)
  end

  def key!(value)
    require!(value.is_a?(String) && KEY.match?(value), "production_asset_key_invalid")
  end

  def lines(candidate)
    candidate.fetch("scenes").flat_map do |scene|
      scene.fetch("beats").each_with_index.map do |beat, index|
        next unless beat["speaker"]
        { "sourceID" => "#{scene['id']}d#{index + 1}", "sceneID" => scene["id"], "speaker" => beat["speaker"], "text" => beat["text"] }
      end.compact
    end
  end

  def slots(candidate, seconds)
    scenes = candidate.fetch("scenes")
    require!(scenes.length * 4 <= seconds, "production_too_many_scenes_for_duration")
    weights = scenes.map { |scene| JSON.generate(scene["beats"]).length }
    remaining = seconds - scenes.length * 4
    allocated = weights.map { |weight| 4 + remaining * weight / weights.sum }
    (seconds - allocated.sum).times { |index| allocated[index % allocated.length] += 1 }
    all_lines = lines(candidate)
    result = scenes.each_with_index.flat_map do |scene, index|
      duration = allocated[index]
      count = (duration / 15.0).ceil
      dialogue = all_lines.select { |line| line["sceneID"] == scene["id"] }
      count.times.map do |part|
        selected = dialogue.each_with_index.select { |_line, position| position * count / [dialogue.length, 1].max == part }.map(&:first)
        { "sceneID" => scene["id"], "duration" => duration / count + (part < duration % count ? 1 : 0),
          "dialogueIDs" => selected.map { |line| line["sourceID"] } }
      end
    end
    result.each_with_index { |slot, index| slot["order"] = index + 1 }
    require!(result.length <= 40 && result.all? { |slot| slot["duration"].between?(4, 15) }, "production_shot_duration_invalid")
    result
  end

  def shots!(value, expected, candidate, names)
    require!(value.is_a?(Hash) && value["shots"].is_a?(Array) && value["shots"].length == expected.length, "production_shot_coverage_invalid")
    dialogue = lines(candidate)
    value["shots"].zip(expected).each do |shot, slot|
      require!(shot.is_a?(Hash) && shot.slice(*slot.keys) == slot, "production_shot_contract_changed")
      FIELDS.each { |key, maximum| ProductionTextRules.text!(shot[key], key, maximum) }
      key!(shot["sceneKey"])
      require!(shot["cast"].is_a?(Array) && shot["cast"].length.between?(1, names.length), "production_shot_cast_invalid")
      invalid = shot["cast"].reject { |entry| entry.is_a?(Hash) && names.include?(entry["name"]) }
      unless invalid.empty?
        raise CastInvalid.new("production_shot_character_invalid", slot["order"], names,
          invalid: invalid.map { |entry| entry.is_a?(Hash) ? entry["name"].to_s[0, 120] : "invalid_cast_entry" })
      end
      cast_names = shot["cast"].map do |entry|
        key!(entry["appearanceKey"])
        entry["name"]
      end
      missing = dialogue.select { |line| slot["dialogueIDs"].include?(line["sourceID"]) }.map { |line| line["speaker"] }.uniq - cast_names
      unless cast_names.uniq == cast_names && missing.empty?
        raise CastInvalid.new("production_dialogue_speaker_missing", slot["order"], names, missing: missing)
      end
      require!(shot["propKeys"].is_a?(Array) && shot["propKeys"].length <= 8 && shot["propKeys"].uniq == shot["propKeys"], "production_shot_props_invalid")
      shot["propKeys"].each { |key| key!(key) }
    end
    value
  end

  def definitions(shots)
    shots.flat_map do |shot|
      [{ "key" => shot["sceneKey"], "kind" => "scene" }] +
        shot["cast"].map { |entry| { "key" => entry["appearanceKey"], "kind" => "appearance", "character" => entry["name"] } } +
        shot["propKeys"].map { |key| { "key" => key, "kind" => "prop" } }
    end.uniq
  end

  def exact_array(items)
    { "type" => "array", "prefixItems" => items, "items" => false,
      "minItems" => items.length, "maxItems" => items.length }
  end

  def asset_schema(expected, names, voice_catalog, locked, local_music: false)
    contract = ProductionTextContracts
    assets = expected.map do |identity|
      contract.object(identity.transform_values { |value| { "const" => value } }.merge(
        "name" => contract.text(120), "prompt" => contract.text(8_000), "notes" => contract.text(4_000)))
    end
    characters = names.map do |name|
      properties = { "name" => { "const" => name }, "visualPrompt" => contract.text(8_000) }
      unless voice_catalog.empty?
        properties["voicePresetID"] = locked.key?(name) ? { "const" => locked.fetch(name) } : { "enum" => voice_catalog.map { |entry| entry.fetch("id") } }
      end
      contract.object(properties)
    end
    fields = { "assets" => exact_array(assets), "characters" => exact_array(characters) }
    fields["musicPrompt"] = contract.text(2_000) unless local_music
    contract.object(fields)
  end

  def assets!(value, expected, names, local_music: false)
    require!(value.is_a?(Hash) && value["assets"].is_a?(Array), "production_asset_definitions_invalid")
    require!(value["assets"].map { |entry| entry.slice("key", "kind", "character") } == expected, "production_asset_coverage_invalid")
    value["assets"].each_with_index do |entry, index|
      %w[name prompt notes].each { |key| ProductionTextRules.text!(entry[key], "assets[#{index}].#{key}", key == "prompt" ? 8_000 : key == "notes" ? 4_000 : 120) }
    end
    require!(value["characters"].is_a?(Array) && value["characters"].map { |entry| entry["name"] } == names, "production_visual_character_coverage_invalid")
    value["characters"].each { |entry| ProductionTextRules.text!(entry["visualPrompt"], "visualPrompt", 8_000) }
    ProductionTextRules.text!(value["musicPrompt"], "musicPrompt", 2_000) unless local_music
    value
  end
end
