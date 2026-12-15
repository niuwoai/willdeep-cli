# frozen_string_literal: true

require_relative "studio_foley"
require_relative "ffmpeg_tool"

# Resolve per-shot choices before the production snapshot is frozen. A worker
# rendering that snapshot never re-interprets a script or guesses new effects.
module EpisodeEffects
  module_function

  Invalid = Class.new(ArgumentError)
  MODES = %w[auto off manual].freeze

  def validate(raw, previous = {})
    raise Invalid, "请检查音效设置。" unless raw.is_a?(Hash)
    values = previous.merge(raw)
    mode = values.fetch("mode", "off")
    raise Invalid, "请选择自动、手动或关闭音效。" unless MODES.include?(mode)
    gain = StudioFoley.gain!(values.fetch("gainDb", 0))
    overrides = values.fetch("shotEffects", {})
    unless overrides.is_a?(Hash) && overrides.size <= 80 && overrides.keys.all? { |id| id.is_a?(String) && id.size.between?(1, 128) && !id.strip.empty? }
      raise Invalid, "请按镜头 ID 指定音效。"
    end
    { "mode" => mode, "gainDb" => gain, "shotEffects" => overrides.transform_values { |cues| StudioFoley.validate(cues) } }
  rescue ArgumentError => error
    raise Invalid, error.message
  end

  # Older work has no effects field at either level. Keep its original
  # settings shape so previously audited snapshot digests stay valid.
  def resolve(settings, episode, preview: false)
    return settings.merge("effects" => validate(settings["effects"])) if settings.key?("effects")
    active = Array(episode["shots"]).any? { |shot| shot.key?("effects") }
    return settings unless active || preview
    settings.merge("effects" => validate("mode" => active ? "auto" : "off"))
  end

  def attach(planned, shot, mix, preview:, env:)
    settings = mix["effects"]
    return unless settings
    override = settings["shotEffects"][shot["id"]]
    if preview || (settings["mode"] == "auto" && !override)
      # A replacement dialogue track or a zero original volume discards
      # the source soundtrack. Its mere presence cannot duplicate effects.
      muted = planned["voiceSource"] == "tts" && (planned["dialogueTrack"] || mix["originalVolume"] == 0)
      clip = planned.dig("video", "outputPath") unless muted
      suggestion = automatic(shot, clip, env)
      planned["autoEffects"] = suggestion if preview
    end
    planned["effects"] = case settings["mode"]
                         when "auto" then override || suggestion
                         when "manual" then override || []
                         else []
                         end
  end

  # Intentional cues (including []) take precedence. Only infer when no
  # soundtrack is present. A failed probe is not evidence of a silent clip.
  def automatic(shot, clip, env)
    explicit = shot.key?("effects")
    return StudioFoley.validate(shot["effects"]) if explicit && !shot["effectsInferred"]
    inferred = explicit ? StudioFoley.validate(shot["effects"]) : StudioFoley.infer(shot)
    return inferred if inferred.empty? || !clip
    info = FFmpegTool.probe(clip, env: env)
    info && info["hasAudio"] == false ? inferred : []
  end
end
