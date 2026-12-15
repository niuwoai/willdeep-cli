# frozen_string_literal: true
require_relative "studio_direction"

# Check objective source requirements, not the semantic contents of a clip.
# An upload is evidence of its route into Studio, not proof it is authentic.
module StudioCoverage
  MODES = %w[auto cards media video recording].freeze
  PROPERTIES = {
    visualRequirement: { type: "string", enum: MODES, description: "Final shot coverage: auto checks explicit brief constraints, cards allows backgrounds, media requires an asset per shot, video requires video per shot, recording requires uploaded video per shot. Review requirements still apply." }
  }.freeze
  LABELS = { "media" => "图片或视频", "video" => "视频素材", "recording" => "用户上传的原始视频" }.freeze

  module_function

  def validate(raw)
    return {} unless raw.key?("visualRequirement")
    raise ArgumentError, "请选择有效的画面素材要求。" unless MODES.include?(raw["visualRequirement"])
    raw.slice("visualRequirement")
  end

  def check!(plan, assets, requirements: [])
    levels, need_source = rules(plan, requirements)
    return if levels.empty? && !need_source

    cache = {}
    source_found = false
    missing = Hash.new { |h, k| h[k] = [] }
    plan["shots"].each_with_index do |shot, i|
      level = levels[i + 1]
      next unless level || need_source
      id = shot["assetId"].to_s
      asset = id.empty? ? nil : (cache[id] ||= assets.fetch(id))
      source_found ||= uploaded?(asset)
      next unless level
      valid = case level
              when "recording" then uploaded?(asset)
              when "video" then asset && asset["kind"] == "video"
              else asset && %w[video image].include?(asset["kind"])
              end
      missing[level] << i + 1 unless valid
    end
    errors = missing.map { |level, shots| "第 #{shots.join('、')} 镜缺少#{LABELS.fetch(level)}" }
    errors << "请导入并实际选用至少一段原始录屏或实拍视频" if need_source && !source_found
    raise ArgumentError, "#{errors.join('。')}。可先快速预览，补齐后再交付。" unless errors.empty?
    true
  end

  # Cover the whole replacement set at once. Checking targets individually
  # would let a single batch replace the last two uploaded clips together.
  def protected?(plan, numbers, requirements: [], assets: nil)
    levels, need_source = rules(plan, requirements)
    targets = Array(numbers)
    return true if targets.any? { |n| levels[n] == "recording" }
    return false unless need_source
    return true unless assets
    plan["shots"].each_with_index.none? do |shot, i|
      !targets.include?(i + 1) && !shot["assetId"].to_s.empty? && uploaded?(assets.fetch(shot["assetId"]))
    end
  end

  def uploaded?(asset)
    asset && asset["kind"] == "video" && asset["origin"] == "upload" && !asset["credit"]
  end

  # Infer only positive constraints on the finished visuals. Neither dialogue
  # in the supplied script nor planner-generated visual prompts are directives.
  def rules(plan, requirements)
    mode = plan.fetch("visualRequirement", "auto")
    numbers = (1..plan["shots"].size).to_a
    levels = {}
    numbers.each { |n| levels[n] = mode } if LABELS.key?(mode)
    need_source = false
    texts = Array(requirements) + StudioDirection.requirements(plan)
    if mode == "auto"
      texts << plan["brief"].to_s.split(/(?:歌词|口播稿?|逐字稿|讲稿|解说词|文案|旁白|lyrics|script|voiceover)\s*[：:]/i, 2).first
    end
    texts.compact.each do |text|
      text.split(/[，,。；;！!？?\n]/).each do |clause|
        rule = directive(clause)
        next unless rule
        number = clause[/(?:第\s*|\bshot\s*#?)(\d+)\s*(?:个?镜头?|段|\b)/i, 1]
        next if number && !numbers.include?(number.to_i)
        if rule == "recording" && !number && !clause.match?(/全程|全部|所有|每(?:个)?镜|只(?:能)?用|仅用|\b(?:only|all|every|throughout|entire)\b/i)
          need_source = true
          rule = "media"
        end
        (number ? [number.to_i] : numbers).each do |n|
          levels[n] = rule if MODES.index(rule) > MODES.index(levels[n] || "auto")
        end
      end
    end
    [levels, need_source]
  end

  NO_CARDS = /
    (?:禁止|不要|不得|不能|拒绝|不允许)(?:使用|出现|有|用)?(?:空白占位|渐变(?:色)?背景|渐变占位|占位画面|纯字幕卡) |
    \bno\s+(?:placeholders?|gradient\s+backgrounds?|text[-\s]only\s+cards?)\b
  /ix
  EXEMPT = /
    不用|不必|不需|无需|无须|不要|不得|禁止|不能|没必要|避免|可以不|怎么|如何|怎样|仿真|模拟|风格|可选|
    录屏(?:软件|工具|功能|按钮|设置|教程怎么)|\b(?:without|no|not|avoid|how\s+to|optional|simulated)\b
  /ix
  RECORDING = /
    (?:必须|务必|要求|要有|需要|使用|请用|用|采用|加入|保留|包含|全程|仅限|展示|基于|根据)\s*
      (?:我的?|上传的?|提供的?|自己的?|原始|原版|真实|实际|实机|已有的?|这段|的|用|有){0,4}
      (?:录屏|屏幕录像|屏幕录制|实拍(?!照片|图片)) |
    (?:真实|实际|原始|实机)录屏 |
    \b(?:use|include|keep|require|only)\s+(?:(?:the|my|our|a|an)\s+)?
      (?:(?:actual|real|uploaded|original|supplied)\s+)?(?:screen\s+recordings?|live[-\s]action\s+footage)\b
  /ix
  VIDEO = /
    (?:全程|每一?(?:个)?镜(?:头)?|所有镜头|第\s*\d+\s*个?镜头?)
      (?:都|只|是|要|用|为|有|需|必须|使用|采用|真正的|真实的){0,6}(?:动态(?:视频|画面)|视频(?:素材|画面)?|运动画面) |
    \b(?:every\s+shot|each\s+shot|all\s+shots|shot\s+\#?\d+)\s+
      (?:(?:must|should)\s+)?(?:(?:use|be|have)\s+)?(?:moving\s+)?video\b
  /ix

  def directive(text)
    return "media" if text.match?(NO_CARDS)
    return if text.match?(EXEMPT)
    return "recording" if text.match?(RECORDING)
    return "video" if text.match?(VIDEO)
    nil
  end
end
