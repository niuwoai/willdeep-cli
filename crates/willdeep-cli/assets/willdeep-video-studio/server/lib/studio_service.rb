# frozen_string_literal: true

require "digest"
require "fileutils"
require "securerandom"
require_relative "ffmpeg_tool"
require_relative "job_runner"
require_relative "studio_assets"
require_relative "studio_generation"
require_relative "studio_planner"
require_relative "studio_lipsync"
require_relative "studio_stock"
require_relative "studio_renderer"
require_relative "studio_understanding"

# MV / 教程视频独立于短剧的分集、角色和审核状态。共用现有的后台任务与中断恢复机制，
# 单独设一条有界队列，避免多条全高清转码并行挤占短剧任务。
class StudioService
  STRING = { type: "string" }.freeze
  BOOLEAN = { type: "boolean" }.freeze
  REQUEST = { requestID: STRING }.freeze
  ASPECT = { type: "string", enum: %w[9:16 16:9 1:1] }.freeze
  BRANDING = { type: "object", additionalProperties: false, properties: {
    brand: STRING, slogan: STRING, presenter: STRING, role: STRING, avatarId: STRING, watermark: BOOLEAN,
    position: { type: "string", enum: %w[top-left top-right bottom-left bottom-right] },
    avatarMode: { type: "string", enum: %w[still live] }, frameSec: { type: "number", minimum: 0 },
    size: { type: "number", minimum: 0.10, maximum: 0.32 }, zoom: { type: "number", minimum: 1, maximum: 4 },
    cropX: { type: "number", minimum: 0, maximum: 1 }, cropY: { type: "number", minimum: 0, maximum: 1 }
  } }.freeze
  PLAN_INPUT = {
    branding: BRANDING, audioOnly: BOOLEAN,
    mode: { type: "string", enum: %w[auto mv business] }, brief: STRING, title: STRING,
    assetIds: { type: "array", items: STRING, maxItems: 40 }, audioId: STRING,
    aspectRatio: ASPECT, durationSec: { type: "number", minimum: 3, maximum: 300 }
  }.freeze
  PLAN = { type: "object", properties: PLAN_INPUT.merge(
    shots: { type: "array", minItems: 1, maxItems: 80, items: {
      type: "object", properties: { label: STRING, caption: STRING, searchQuery: STRING, framing: { type: "string", enum: %w[fit cover] }, highlight: STRING, visual: STRING,
        durationSec: { type: "number", minimum: 0.5 }, assetId: STRING, startSec: { type: "number", minimum: 0 } },
      required: %w[durationSec]
    } }
  ), required: %w[mode title aspectRatio shots assetIds] }.freeze

  def self.tool(name, description, properties = {}, required = [])
    item = { name: "studio.#{name}", description: description,
             inputSchema: { type: "object", properties: properties, required: required, additionalProperties: false } }
    item[:annotations] = { readOnlyHint: true } if %w[list status].include?(name)
    item
  end

  TOOLS = [
    tool("list", "List local studio assets, model readiness and recent music video or tutorial video jobs. No external request."),
    tool("search", "Search stock photos or videos with permission to send just the keywords. Returns picks, author, license, source page and short-lived tokens, not local media.",
         { provider: { type: "string", enum: %w[all pexels pixabay wikimedia openverse nasa] },
           query: STRING, kind: { type: "string", enum: %w[image video] },
           orientation: { type: "string", enum: %w[portrait landscape square any] },
           page: { type: "integer", minimum: 1, maximum: 30 }, limit: { type: "integer", minimum: 3, maximum: 20 },
           confirmExternal: BOOLEAN }, %w[query kind confirmExternal]),
    tool("preview", "Load a small JPEG preview for one result of a user-authorized search.", { token: STRING }, %w[token]),
    tool("download", "Import one authorized stock result with attribution after checking usage terms. Poll studio.status. Use the returned asset ID for the shot.",
         REQUEST.merge(token: STRING, confirmExternal: BOOLEAN), %w[token confirmExternal]),
    tool("lipsync", "Optional audio-driven avatar video. Sends the source frame or silent video and soundtrack to the configured provider. Requires rights to the face and voice and explicit consent. Poll studio.status. Use the new asset as a live avatar.",
         REQUEST.merge(avatarId: STRING, audioId: STRING, voiceConsent: BOOLEAN, confirmExternal: BOOLEAN),
         %w[avatarId audioId voiceConsent confirmExternal]),
    tool("upload", "Import one ordered Base64 chunk (up to 256 KiB decoded) from user-selected media. Start at offset 0. Reuse returned uploadId and offset until asset arrives.",
         { name: STRING, uploadId: STRING, offset: { type: "integer" }, totalBytes: { type: "integer" }, data: STRING }, %w[name offset totalBytes data]),
    tool("remove", "Remove an imported studio copy after user confirmation. Old edits referencing this asset may no longer render.",
         { assetId: STRING, confirm: BOOLEAN }, %w[assetId confirm]),
    tool("analyze", "Queue vision and/or audio analysis of one asset. Only with user consent to send sampled media and optional brief to the configured endpoints. Poll studio.status.",
         REQUEST.merge(assetId: STRING, vision: BOOLEAN, audio: BOOLEAN, brief: STRING, confirmExternal: BOOLEAN), %w[assetId confirmExternal]),
    tool("plan", "Queue an editable music video (mv) or tutorial (business, legacy ID). Select assets by ID and one optional audioId. ai=true sends the brief and asset summaries to the host model. Poll studio.status.",
         PLAN_INPUT.merge(REQUEST).merge(ai: BOOLEAN, providerID: STRING, model: STRING), %w[brief]),
    tool("generate", "Queue one AI image, instrumental music track (10–300 s) or narration asset using configured generation backends. Requires explicit external consent and, for speech, an authorized voice and voiceConsent. Poll studio.status.",
         REQUEST.merge(kind: { type: "string", enum: %w[image speech music] }, durationSec: { type: "number", minimum: 10, maximum: 300 }, text: STRING, aspectRatio: ASPECT, voice: STRING,
                       model: STRING, confirmExternal: BOOLEAN, voiceConsent: BOOLEAN), %w[kind text confirmExternal]),
    tool("save", "Save an edited studio plan locally without rendering. Poll studio.status.", REQUEST.merge(plan: PLAN), %w[plan]),
    tool("render", "Render an edited studio plan to local MP4 using only assetIds, caption text and the optional audioId. Does not generate AI assets. Poll studio.status.",
         REQUEST.merge(plan: PLAN), %w[plan]),
    tool("status", "Read a studio job by jobID including its completed plan, asset or MP4 playback and output path.", { jobID: STRING }, %w[jobID]),
    tool("cancel", "Stop a queued studio job or cancel at the next render boundary. Does not undo upstream calls.", { jobID: STRING }, %w[jobID])
  ].freeze

  def initialize(root:, media_host:, host:, output:, settings:)
    @host, @media, @output, @settings = host, media_host, output, settings
    @assets = StudioAssets.new(root: File.join(root, "assets"), media_host: media_host)
    @stock = StudioStock.new(root: File.join(root, "stock"), assets: @assets)
    @lipsync = StudioLipsync.new(assets: @assets)
    @understanding = StudioUnderstanding.new(assets: @assets)
    @generation = StudioGeneration.new(assets: @assets, media_host: media_host, host: host)
    @planner = StudioPlanner.new(assets: @assets, host: host)
    @runner = JobRunner.new(store: BackgroundJobStore.new(File.join(root, "projects.json")), workers: 1, max_queued: 12)
    @lock = Mutex.new
    %w[plan generate analyze save render lipsync download].each do |name|
      @runner.register("studio.#{name}") do |args, context|
        protect { HostBridge.with_timeout(600) { execute(name, args, context) } }
      end
    end
  end

  def call(name, args)
    protect do
      schema = TOOLS.find { |tool| tool[:name] == "studio.#{name}" }.fetch(:inputSchema)
      raise ArgumentError, "请检查参数。" unless args.is_a?(Hash) && (schema[:required] - args.keys).empty? &&
                                              (args.keys - schema[:properties].keys.map(&:to_s)).empty?
      raise ArgumentError, "单次请求过大，请分块导入。" if JSON.generate(args).bytesize > 512 * 1024
      case name
      when "search" then @stock.search(args)
      when "preview" then @stock.preview(args.fetch("token"))
      when "upload" then @assets.upload(args)
      when "list"
        jobs = @runner.start.store.jobs
        config = @understanding.configuration.merge(@generation.configuration).merge(@lipsync.configuration).merge(
          "stock" => @stock.configuration,
          "ai" => @host.supports?(HostBridge::AI_COMPLETE), "ffmpeg" => FFmpegTool.available?
        )
        history = jobs.select { |job| %w[studio.plan studio.render studio.save].include?(job["kind"]) || active?(job) }
        { "assets" => @assets.list, "configuration" => config, "jobs" => history.first(30).map { |job| summary(job) } }
      when "remove"
        raise ArgumentError, "请先确认删除导入的副本。" unless args["confirm"] == true
        @lock.synchronize do
          used = @runner.start.store.jobs.any? do |job|
            next false unless active?(job)
            input = job["arguments"]
            input.values_at("assetId", "avatarId", "audioId").include?(args["assetId"]) || Array((input["plan"] || input)["assetIds"]).include?(args["assetId"])
          end
          raise ArgumentError, "任务正在使用此素材，请在结束后移除。" if used
          { "asset" => @assets.remove(args["assetId"]) }
        end
      when "status", "cancel"
        job = name == "cancel" ? @runner.start.cancel(args["jobID"]) : @runner.start.find(args["jobID"])
        raise ArgumentError, "找不到这条短片任务。" unless job
        details(job)
      else
        enqueue(name, args)
      end
    end
  end

  private

  def protect
    { "ok" => true }.merge(yield)
  rescue ArgumentError, StudioUnderstanding::Error => e
    failure("studio_invalid", e.message)
  rescue JobRunner::QueueFull
    failure("studio_busy", "短片任务队列已满，请稍后再试。")
  rescue BackgroundJobStore::Unavailable
    failure("studio_unavailable", "无法读取短片任务记录，原文件已保留。")
  rescue StandardError => e
    # 不把上游响应、命令行、磁盘路径或密钥写进任务台账。
    warn "studio: #{e.class} at #{e.backtrace&.first}"
    failure("studio_failed", "短片任务失败，请检查素材、接口配置、FFmpeg 和磁盘空间。")
  end

  def failure(code, message)
    { "ok" => false, "error" => { "code" => code, "message" => message[0, 500] } }
  end

  def active?(job)
    BackgroundJobStore::ACTIVE_STATES.include?(job["state"])
  end

  def enqueue(name, args)
    input = args.reject { |key, _| key == "requestID" }
    if %w[generate analyze lipsync download].include?(name) && input["confirmExternal"] != true
      raise ArgumentError, "请确认将内容发送至配置的接口。"
    end
    if name == "lipsync" && input["voiceConsent"] != true
      raise ArgumentError, "请确认已取得肖像与声音授权。"
    end
    if %w[save render].include?(name)
      input = { "plan" => validate_plan(input["plan"]) }
    elsif name == "plan"
      input = { "assetIds" => [], "mode" => "auto", "aspectRatio" => "9:16" }.merge(input)
      if input.key?("branding")
        raise ArgumentError, "请选择头像素材。" unless input["assetIds"].is_a?(Array) && input["assetIds"].size <= 40
        input["branding"] = branding(input["branding"], input["assetIds"].map { |id| [id, @assets.fetch(id)] }.to_h)
        input.delete("branding") unless input["branding"]
      end
      if input["ai"] == true
        settings = @settings.call
        input["providerID"] ||= settings["assistantProviderID"]
        input["model"] ||= settings["assistantModel"]
      end
    end
    digest = Digest::SHA256.hexdigest(JSON.generate(input))
    token = args["requestID"].to_s
    label = input.dig("plan", "title") || input["title"] || input["brief"] || name
    job, = @lock.synchronize do
      @runner.submit(kind: "studio.#{name}", arguments: input, label: label.to_s[0, 80],
        request_id: token.empty? ? nil : "#{digest}/#{token[0, 96]}", dedupe_key: "#{name}/#{digest}")
    end
    { "job" => summary(job), "jobID" => job["id"] }
  end

  def execute(name, input, context)
    case name
    when "download" then @stock.download(input["token"], context)
    when "lipsync" then { "asset" => @lipsync.generate(input) }
    when "generate" then { "asset" => @generation.generate(input) }
    when "analyze" then { "asset" => @understanding.analyze(input) }
    when "plan" then { "plan" => validate_plan(@planner.plan(input)) }
    when "save" then { "plan" => input["plan"] }
    when "render" then render(input["plan"], context)
    end
  end

  def summary(job)
    job.slice("id", "kind", "state", "createdAt", "error", "cancelRequested").merge(
      "title" => job.dig("result", "plan", "title") || job["label"], "percent" => job["state"] == "completed" ? 100 : job["message"].to_i
    )
  end

  def details(job)
    result = (job["result"] || {}).slice("plan", "asset", "outputPath")
    result["plan"] ||= job.dig("arguments", "plan") if job["kind"] == "studio.render"
    if result["outputPath"]
      name = File.basename(result["outputPath"])
      result["url"] = @media.url_for(name) if @media.path_for(name)
    end
    if result["asset"]
      result["asset"] = @assets.fetch(result["asset"]["id"])
    end
    { "job" => summary(job) }.merge(result)
  end

  def render(plan, context)
    FileUtils.mkdir_p(@output)
    name = "studio-#{plan['mode']}-#{SecureRandom.hex(12)}.mp4"
    destination = File.join(@output, name)
    temp = File.join(@output, ".partial-#{name}")
    previous = -1
    StudioRenderer.new(assets: @assets).render(plan, temp) do |percent|
      return { "canceled" => true } if context.canceled?
      value = percent.to_i.clamp(0, 99)
      if value > previous
        context.message = value
        previous = value
      end
    end
    return { "canceled" => true } if context.canceled?
    raise ArgumentError, "渲染未生成有效的 MP4。" unless File.size?(temp)
    File.rename(temp, destination)
    mirror_output(destination, name)
    { "outputPath" => destination, "plan" => plan }
  ensure
    FileUtils.rm_f(temp) if temp
  end

  def mirror_output(source, name)
    FileUtils.mkdir_p(@media.desktop_root)
    target = File.join(@media.desktop_root, name)
    return if target == source
    begin
      File.link(source, target)
    rescue Errno::EXDEV
      FileUtils.copy_file(source, target)
    end
  rescue SystemCallError
    # 输出目录中的原件已经完成，宿主无法预览时仍可交付。
    nil
  end

  def number(value, low, high)
    raise ArgumentError, "时长或入点超出范围。" unless value.is_a?(Numeric) && value.finite? && value.between?(low, high)
    value.round(3)
  end

  def text(value, max)
    value ||= ""
    raise ArgumentError, "文本格式不正确或超过 #{max} 字。" unless value.is_a?(String) && value.size <= max && !value.include?("\0")
    value.strip
  end

  def branding(raw, assets)
    return nil if raw.nil?
    raise ArgumentError, "品牌设置格式不正确。" unless raw.is_a?(Hash)
    info = { "brand" => text(raw["brand"], 24), "slogan" => text(raw["slogan"], 48),
             "presenter" => text(raw["presenter"], 20), "role" => text(raw["role"], 32), "avatarId" => text(raw["avatarId"], 64) }
    return nil if info.values.all?(&:empty?)
    avatar = assets[info["avatarId"]]
    if !info["avatarId"].empty? && (!avatar || !%w[video image].include?(avatar["kind"]))
      raise ArgumentError, "头像必须是已选择的图片或视频。"
    end
    info["position"] = raw.fetch("position", "top-right")
    info["avatarMode"] = raw.fetch("avatarMode", "still")
    raise ArgumentError, "请选择头像位置和播放方式。" unless %w[top-left top-right bottom-left bottom-right].include?(info["position"]) &&
      %w[still live].include?(info["avatarMode"])
    info["watermark"] = raw["watermark"] == true && !info["brand"].empty?
    info["size"] = number(raw.fetch("size", 0.18), 0.10, 0.32)
    info["zoom"] = number(raw.fetch("zoom", 1), 1, 4)
    %w[cropX cropY].each { |key| info[key] = number(raw.fetch(key, 0.5), 0, 1) }
    info["frameSec"] = 0
    if avatar && avatar["kind"] == "video" && info["avatarMode"] == "still"
      info["frameSec"] = number(raw.fetch("frameSec", 0), 0, avatar["durationSec"].to_f)
      raise ArgumentError, "请在视频结束前选择头像帧。" if info["frameSec"] >= avatar["durationSec"].to_f
    end
    info["avatarMode"] = "still" unless avatar && avatar["kind"] == "video"
    info
  end

  # 用户可在页面或 MCP 编辑任意分镜。仅将明确许可的字段交给渲染器，不信任客户端的时长、路径和素材类型。
  def validate_plan(raw)
    raise ArgumentError, "请先生成分镜。" unless raw.is_a?(Hash) && %w[mv business].include?(raw["mode"]) &&
      ASPECT[:enum].include?(raw["aspectRatio"]) && raw["shots"].is_a?(Array) && raw["shots"].size.between?(1, 80)
    title = text(raw["title"], 80)
    raise ArgumentError, "请填写片名。" if title.empty?
    ids = raw["assetIds"]
    raise ArgumentError, "每个方案最多选择 40 份不同的素材。" unless ids.is_a?(Array) && ids.size <= 40 && ids.uniq == ids
    assets = ids.each_with_object({}) { |id, map| map[id] = @assets.fetch(id) }
    audio = text(raw["audioId"], 64)
    unless audio.empty? || assets.dig(audio, "kind") == "audio" || assets.dig(audio, "hasAudio") == true
      raise ArgumentError, "请选择有声音的主音轨。"
    end
    shots = raw["shots"].map do |shot|
      raise ArgumentError, "分镜格式有误。" unless shot.is_a?(Hash)
      id = text(shot["assetId"], 64)
      kind = assets.dig(id, "kind")
      raise ArgumentError, "镜头只能使用已选图片或视频。" unless id.empty? || %w[image video].include?(kind)
      start = kind == "video" ? number(shot["startSec"] || 0, 0, assets[id]["durationSec"].to_f) : 0
      raise ArgumentError, "入点不能到达视频结尾。" if kind == "video" && start >= assets[id]["durationSec"].to_f
      raise ArgumentError, "主音轨已选择仅使用原声，请更换镜头画面。" if !id.empty? && id == audio && raw["audioOnly"] == true
      framing = shot.fetch("framing", raw["mode"] == "mv" && assets.dig(id, "credit") ? "cover" : "fit")
      raise ArgumentError, "请选择完整显示或铺满画幅。" unless %w[fit cover].include?(framing)
      { "framing" => framing, "searchQuery" => text(shot["searchQuery"], 80), "assetId" => id, "startSec" => start, "label" => text(shot["label"], 24), "visual" => text(shot["visual"], 1000),
        "highlight" => text(shot["highlight"], 24), "caption" => text(shot["caption"], 120), "durationSec" => number(shot["durationSec"], 0.5, 300) }
    end
    total = number(shots.sum { |shot| (shot["durationSec"] * 1000).round } / 1000.0, 3, 300)
    plan = { "title" => title, "brief" => text(raw["brief"], 4000), "mode" => raw["mode"], "aspectRatio" => raw["aspectRatio"],
      "assetIds" => ids, "audioId" => audio, "durationSec" => total, "shots" => shots }
    info = branding(raw["branding"], assets)
    plan["branding"] = info if info
    plan["audioOnly"] = true if raw["audioOnly"] == true && !audio.empty?
    plan
  end
end
