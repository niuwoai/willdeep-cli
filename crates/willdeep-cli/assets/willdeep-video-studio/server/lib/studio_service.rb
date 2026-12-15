# frozen_string_literal: true

require "digest"
require "fileutils"
require "securerandom"
require_relative "ffmpeg_tool"
require_relative "job_runner"
require_relative "studio_assets"
require_relative "studio_generation"
require_relative "studio_direction"
require_relative "studio_project"
require_relative "studio_planner"
require_relative "studio_lipsync"
require_relative "studio_stock"
require_relative "studio_renderer"
require_relative "studio_understanding"
require_relative "studio_review"
require_relative "studio_score"
require_relative "studio_foley"
require_relative "studio_tracks"
require_relative "studio_fill"
require_relative "studio_coverage"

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
    direction: StudioDirection::SCHEMA, branding: BRANDING, audioOnly: BOOLEAN,
    mode: { type: "string", enum: %w[auto mv business] }, brief: STRING, title: STRING,
    assetIds: { type: "array", items: STRING, maxItems: 40 }, audioId: STRING,
    aspectRatio: ASPECT, durationSec: { type: "number", minimum: 3, maximum: 300 }
  }.merge(StudioTracks::SCHEMA).freeze
  MEDIA_SOURCE = { assetId: STRING, videoID: STRING, renderID: STRING, version: { type: "integer", minimum: 1 } }.freeze
  PLAN = { type: "object", properties: PLAN_INPUT.merge(StudioCoverage::PROPERTIES).merge(
    revision: { type: "string", maxLength: 48 }, gainDb: { type: "number", minimum: -24, maximum: 24 },
    shots: { type: "array", minItems: 1, maxItems: 80, items: {
      type: "object", properties: { effects: StudioFoley::SCHEMA, musicCue: StudioMusicCues::ROLE, musicTheme: StudioMusicCues::THEME,
        transition: { type: "string", enum: StudioDirection::CUTS }, label: STRING, caption: STRING, searchQuery: STRING, framing: { type: "string", enum: %w[fit cover] }, highlight: STRING, visual: STRING,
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
    tool("list", "List local studio assets, model readiness and recent music video or tutorial video jobs. No external request.",
         { historyLimit: { type: "integer", minimum: 1, maximum: 500 } }),
    tool("restore", "Read a private Studio project ZIP in ordered chunks. Never restore cloud permissions or review approval. On the last chunk, returns an editable plan. Save with studio.save.",
         { uploadId: STRING, offset: { type: "integer" }, totalBytes: { type: "integer" }, data: STRING }, %w[offset totalBytes data]),
    tool("recipe", "Save a new local reusable director and brand preset, or remove exactly one preset with id and confirm. Includes only explicitly chosen direction, lessons and branding. No credentials or media copies.",
         { name: STRING, direction: StudioDirection::SCHEMA, branding: BRANDING, id: STRING, confirm: BOOLEAN }),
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
    tool("plan", "Queue an editable music video (mv) or tutorial (business, legacy ID). Select assets by ID and one optional audioId. If the user chose a series theme, pass musicTheme to keep its name locally. ai=true sends the brief and asset summaries to the host model. The same response can suggest local sound effects. Each shot accepts up to three effects at shot-relative offsetMs. Use [] for silence, effectsEnabled=false to mute the effects track, or effectsGainDb to adjust it. Poll studio.status.",
         PLAN_INPUT.merge(REQUEST).merge(ai: BOOLEAN, providerID: STRING, model: STRING), %w[brief]),
    tool("generate", "Queue one AI image, explicitly authorized ACE-Step track (10–300 s) or narration asset. Use studio.score for background music by default. Requires explicit external consent and, for speech, an authorized voice and voiceConsent. Poll studio.status.",
         REQUEST.merge(kind: { type: "string", enum: %w[image speech music] }, durationSec: { type: "number", minimum: 10, maximum: 300 }, text: STRING, aspectRatio: ASPECT, voice: STRING,
                       model: STRING, confirmExternal: BOOLEAN, voiceConsent: BOOLEAN), %w[kind text confirmExternal]),
    tool("score", "Create original instrumental background music locally. No credentials, upload or remote generation. Choose tutorial (demo at 120 BPM), calm, pulse, jazz, lofi, guofeng, suspense or cinematic. For story scoring, set cues[i].startMs to cumulative edit time starting at zero and cues[i].role to shot.musicCue (suspense, narration, steady, build, impact or resolve). Omit cues for a uniform arrangement. Use only names chosen by the user. Copy plan.musicTheme to optional theme for a recurring series motif. Copy a shot.musicTheme to cues[i].theme for a character override. Omit the override to inherit the series theme. Change seed for a variation. Poll studio.status, add asset.id to plan.assetIds and set musicId to mix it under narration.",
         REQUEST.merge(StudioScore::PROPERTIES), %w[durationSec]),
    tool("foley", "Synthesize a local WAV sound effects asset. Supply durationSec (0.1 to 300), optional seed and 1 to 240 events. Each event uses kind (footsteps, knock, rain, heartbeat, whoosh or roomtone), atMs relative to the WAV start and optional durationMs and gainDb. Poll studio.status, add asset.id to plan.assetIds and place it in audioClips with role=effect. Mark additional narration clips role=voice to duck background music and shot effects. For effects tied to shot edits, use shots[i].effects directly and skip creating a duplicate WAV asset.",
         REQUEST.merge(StudioFoley::PROPERTIES), %w[durationSec events]),
    tool("fill", "Generate paid shot candidates, check video quality locally and place the best usable takes. Omit shotNumbers for empty slots only. Optional semantic ranking sends candidate frames and visual directions to vision, requiring separate confirmVision and maxVisionCalls equal to maxVideos. Requires explicit consent and an exact approved maxVideos = shots × candidates. Reuse requestID after interruption. Never publishes.",
         REQUEST.merge(StudioFill::PROPERTIES).merge(plan: PLAN), %w[plan requestID confirmExternal confirmPaid maxVideos]),
    tool("resume", "Resume an interrupted Studio fill or review using the original job, inputs and approved limits. Only when the job is resumable. Poll studio.status with the returned jobID.",
         { jobID: STRING }, %w[jobID]),
    tool("publish", "With explicit consent, upload a previously accepted render again to configured OSS. Never uploads the private project, buys media or re-renders.",
         { jobID: STRING, confirm: BOOLEAN }, %w[jobID confirm]),
    tool("save", "Save an edited studio plan locally without rendering. Preserve plan.musicTheme and optional shots[i].musicTheme overrides when recutting. Use studio.score to regenerate audio after edits. Poll studio.status.", REQUEST.merge(plan: PLAN), %w[plan]),
    tool("render", "Omit review only for a local preview. Use review mode local for technical checks or an authorized model for content checks. Generate a private project ZIP and a separate delivery ZIP. Review checks the actual film, repairs and compares versions before OSS. Local uses no model. Other modes require consent to send frames, audio and brief. Paid text-to-video replacements need explicit confirmRetakes and maxRetakes. Poll studio.status.",
         REQUEST.merge(plan: PLAN, review: StudioReviewBudget::SCHEMA), %w[plan]),
    tool("inspect", "Inspect actual media locally using exactly one assetId, downloaded videoID or renderID (optional version). Return technical checks, optional contact sheets, frames and WAV for an interval of up to 60s. Poll studio.status.",
         REQUEST.merge(MEDIA_SOURCE).merge(firstMs: { type: "integer" }, lastMs: { type: "integer" },
           frameCount: { type: "integer", minimum: 0, maximum: 24 }, audio: BOOLEAN, sheets: BOOLEAN)),
    tool("review", "Review a videoID (can wait for a running video.generate job with deferUpload), imported assetId or previous renderID. Does not modify original. Use studio.render with review for editable shot repairs. Only videoID can authorize paid whole-clip text retakes and publish the accepted version. Poll studio.status.",
         REQUEST.merge(MEDIA_SOURCE).merge(brief: STRING, review: StudioReviewBudget::SCHEMA), %w[review]),
    tool("status", "Read a studio job by jobID including its completed plan, asset or MP4 playback and output path.", { jobID: STRING }, %w[jobID]),
    tool("cancel", "Stop a queued studio job or cancel at the next render boundary. Does not undo upstream calls.", { jobID: STRING }, %w[jobID])
  ].freeze

  def initialize(root:, media_host:, host:, output:, settings:, videos: nil, video_store: nil)
    @root = root
    @review_root = File.join(root, "reviews")
    @videos, @video_store = videos, video_store
    @host, @media, @output, @settings = host, media_host, output, settings
    @assets = StudioAssets.new(root: File.join(root, "assets"), media_host: media_host)
    @stock = StudioStock.new(root: File.join(root, "stock"), assets: @assets)
    @lipsync = StudioLipsync.new(assets: @assets)
    @understanding = StudioUnderstanding.new(assets: @assets)
    @generation = StudioGeneration.new(assets: @assets, media_host: media_host, host: host)
    @planner = StudioPlanner.new(assets: @assets, host: host)
    @runner = JobRunner.new(store: BackgroundJobStore.new(File.join(root, "projects.json")), workers: 1, max_queued: 12)
    @lock = Mutex.new
    %w[plan generate score foley fill analyze save render lipsync download inspect review].each do |name|
      @runner.register("studio.#{name}") do |args, context|
        run_with_recovery(name, args, context)
      end
    end
  end

  # This entry point runs only after the stdio host has initialized, never
  # as a side effect of studio.list or an unauthenticated HTTP connection.
  def recover_overnight
    return unless File.file?(@runner.store.path)
    @lock.synchronize do
      return if @recovery_checked
      @recovery_checked = true
      jobs = @runner.start.store.jobs
      seen = {}
      jobs.each do |job|
        token = job["requestID"]
        next if token.to_s.empty? || seen[token]
        seen[token] = true
        next unless job["state"] == "interrupted" && resumable?(job)
        input = job["arguments"]
        next unless input.dig("review", "autoResume") == true
        next unless input["recoveryTarget"] == recovery_target
        begin
          StudioReviewBudget.validate(input.fetch("review"), @host)
        rescue ArgumentError
          next
        end
        @runner.recover_interrupted(job.fetch("id"))
      end
    end
  rescue BackgroundJobStore::Unavailable, JobRunner::QueueFull
    warn "Studio overnight recovery paused. Reopen the job to resume."
  end

  def call(name, args)
    protect do
      schema = TOOLS.find { |tool| tool[:name] == "studio.#{name}" }.fetch(:inputSchema)
      raise ArgumentError, "请检查参数。" unless args.is_a?(Hash) && (schema[:required] - args.keys).empty? &&
                                              (args.keys - schema[:properties].keys.map(&:to_s)).empty?
      raise ArgumentError, "单次请求过大，请分块导入。" if JSON.generate(args).bytesize > 512 * 1024
      case name
      when "restore"
        StudioProject.new(root: @root, assets: @assets).upload(args) do |plan|
          validated = validate_plan(plan)
          raise ArgumentError, StudioProject::INVALID if JSON.generate(validated).bytesize > 490 * 1024
          validated
        end
      when "recipe"
        if args.key?("id")
          unless args["id"].is_a?(String) && StudioAssets::ID.match?(args["id"]) && args["confirm"] == true && (args.keys - %w[id confirm]).empty?
            raise ArgumentError, "请确认移除指定方案。"
          end
          @assets.recipes(remove: args["id"])
        else
          name = text(args["name"], 60)
          raise ArgumentError, "请填写方案名称。" if name.empty?
          item = StudioDirection.validate(args["direction"])
          id = args.dig("branding", "avatarId").to_s if args["branding"].is_a?(Hash)
          info = branding(args["branding"], id.to_s.empty? ? {} : { id => @assets.fetch(id) })
          item["branding"] = info if info
          raise ArgumentError, "请先填写导演方案或品牌资料。" if item.empty?
          @assets.recipes(add: item.merge("name" => name, "id" => SecureRandom.hex(16)))
        end
      when "search" then @stock.search(args)
      when "preview" then @stock.preview(args.fetch("token"))
      when "upload" then @assets.upload(args)
      when "list"
        limit = args.fetch("historyLimit", 30)
        raise ArgumentError, "历史条数须在 1 到 500 之间。" unless limit.is_a?(Integer) && limit.between?(1, 500)
        jobs = @runner.start.store.jobs
        config = @understanding.configuration.merge(@generation.configuration).merge(@lipsync.configuration).merge(
          "stock" => @stock.configuration,
          "videoReady" => !!(@videos && @videos.status["apiConfigured"]),
          "imageModel" => ENV["VIDEO_STUDIO_TSINGFLY_MEDIA_KEY"].to_s.strip.empty? ? "nano-banana-2" : "Qwen-Image-2.1",
          "ai" => @host.supports?(HostBridge::AI_COMPLETE), "ffmpeg" => FFmpegTool.available?
        )
        history = jobs.select { |job| %w[studio.plan studio.render studio.save studio.review studio.fill].include?(job["kind"]) || active?(job) }
        { "recipes" => @assets.recipes["recipes"], "assets" => @assets.list, "configuration" => config, "historyCount" => history.size, "jobs" => history.first(limit).map { |job| summary(job) } }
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
      when "resume" then resume(args["jobID"])
      when "publish" then publish(args)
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

  # Bind auto-recovery to the same configured destinations without storing
  # keys. In particular, never deliver to a different bucket after restart.
  def recovery_target
    settings = ENV.select { |key, _| key.match?(/\AVIDEO_STUDIO_(?:HOST_)?(?:VISION|AUDIO_UNDERSTANDING|OSS|VIDEO|PROVIDER)/) &&
      !key.match?(/KEY|TOKEN|SECRET|PASSWORD/) }
    StudioReview.digest([settings, @understanding.configuration, @output, @videos && @videos.status.slice("provider", "apiBase")])
  end

  def run_with_recovery(name, args, context)
    options = args["review"] || {}
    retry_delays = options["autoResume"] ? [15, 45, 120] : []
    loop do
      if options["autoResume"] && args["recoveryTarget"] != recovery_target
        return failure("review_interrupted", "服务或交付配置发生变化，已暂停自动恢复。")
      end
      result = protect { HostBridge.with_timeout(600) { execute(name, args, context) } }
      return result unless result.dig("error", "code") == "review_interrupted" && !retry_delays.empty?
      delay = retry_delays.shift
      deadline = Time.iso8601(options.fetch("deadline"))
      return result if Time.now + delay >= deadline
      context.message = "0|1|reconnect|#{result.dig('review', 'calls').to_i}|#{result.dig('review', 'retakes').to_i}"
      context.sleep(delay)
      return { "canceled" => true } if context.canceled?
      return result if Time.now >= deadline
    end
  end

  def protect
    { "ok" => true }.merge(yield)
  rescue StudioReviewBudget::Transient => e
    failure("review_interrupted", e.message)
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
    if name == "score"
      input = StudioScore.validate(input)
    elsif name == "foley"
      raise ArgumentError, "音效参数无效。" unless (input.keys - StudioFoley::PROPERTIES.keys.map(&:to_s)).empty?
      input = StudioFoley.validate_request(input)
    elsif name == "fill"
      input = StudioFill.validate(args.merge("plan" => validate_plan(args["plan"])), @videos)
      StudioCasting.new(assets: @assets).signature if input["confirmVision"]
    elsif %w[save render].include?(name)
      input = { "plan" => validate_plan(input["plan"]) }
      input["review"] = StudioReviewBudget.validate(args["review"], @host) if args.key?("review") && name == "render"
    elsif %w[review inspect].include?(name)
      if name == "review" && input.key?("videoID")
        find_review_video(input)
      else
        media_source(input)
      end
      if name == "review"
        input["review"] = StudioReviewBudget.validate(input["review"], @host)
        if !input["videoID"] && input["review"]["maxRetakes"].positive?
          raise ArgumentError, "重拍仅限生成任务或可编辑分镜。"
        end
        input["brief"] = text(input["brief"], 4000)
      end
    elsif name == "plan"
      input = { "assetIds" => [], "mode" => "auto", "aspectRatio" => "9:16" }.merge(input)
      input["musicTheme"] = StudioMusicCues.theme!(input["musicTheme"]) if input.key?("musicTheme")
      StudioTracks.validate_effects!(input)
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
    if name == "render" && input["review"]
      StudioCoverage.check!(input["plan"], @assets, requirements: input["review"]["requirements"])
    end
    if input["review"] && input["review"]["mode"] != "local"
      config = @understanding.configuration
      raise ArgumentError, "请先配置图片理解服务。" unless config.dig("vision", "configured")
      plan = input["plan"] || {}
      audio = !Array(plan["audioClips"]).empty? || plan["keepSourceAudio"] || %w[audioId musicId].any? { |key| !plan[key].to_s.empty? }
      if (audio || (input["plan"] && StudioFoley.active?(plan))) && !config.dig("audio", "configured")
        raise ArgumentError, "请先配置音频理解服务。"
      end
      if input["review"]["maxRetakes"].positive? && !(@videos && @videos.status["apiConfigured"])
        raise ArgumentError, "启用重拍前请配置视频密钥。"
      end
    end
    input["recoveryTarget"] = recovery_target if input.dig("review", "autoResume")
    digest = StudioReview.digest(input)
    token = args["requestID"].to_s
    token = SecureRandom.uuid if token.empty? && input["review"]
    label = input.dig("plan", "title") || input["title"] || input["brief"] || name
    label = @assets.fetch(input["assetId"])["name"] if name == "review" && input["assetId"]
    label = name if label.to_s.strip.empty?
    request = token.empty? ? nil : "#{digest}/#{token[0, 96]}"
    request = "#{name}/#{Digest::SHA256.hexdigest(token)}" if input["review"] || name == "fill"
    job, = @lock.synchronize do
      if input["review"] || name == "fill"
        prior = @runner.start.store.jobs.find { |j| j["requestID"] == request }
        if prior && StudioReview.digest(prior["arguments"]) != digest
          raise ArgumentError, "原请求的内容或授权已改变，请使用新的 requestID。"
        end
      end
      @runner.submit(kind: "studio.#{name}", arguments: input, label: label.to_s[0, 80],
        request_id: request, dedupe_key: "#{name}/#{digest}")
    end
    { "job" => summary(job), "jobID" => job["id"] }
  end

  def resumable?(job)
    return false if job["requestID"].to_s.empty? || job["cancelRequested"]
    return false unless job["kind"] == "studio.fill" || (%w[studio.review studio.render].include?(job["kind"]) && job.dig("arguments", "review"))
    job["state"] == "interrupted" || (job["state"] == "failed" && %w[fill_interrupted review_interrupted].include?(job.dig("error", "code")))
  end

  # Resume the server-side snapshot only. A caller cannot substitute a new
  # budget, paid slot count, prompt or consent flags under a previous grant.
  def resume(id)
    original = @runner.start.find(id)
    raise ArgumentError, "这项任务无法续跑，请检查任务记录。" unless original && resumable?(original)
    input = original.fetch("arguments")
    StudioReviewBudget.validate(input["review"], @host) if input["review"]
    job, = @lock.synchronize do
      @runner.submit(kind: original.fetch("kind"), arguments: input, label: original["label"],
        request_id: original.fetch("requestID"), dedupe_key: original["dedupeKey"])
    end
    { "job" => summary(job), "jobID" => job["id"] }
  end

  def publish(args)
    raise ArgumentError, "请确认上传到已配置的 OSS。" unless args["confirm"] == true
    job = @runner.start.find(args["jobID"])
    result = job && job["result"]
    review = result && result["review"]
    unless job && job["state"] == "completed" && result && result["publishable"] && review && review["accepted"]
      raise ArgumentError, "只能重新上传已通过检查的定稿。"
    end
    files = { "mp4" => result.fetch("outputPath") }
    files["zip"] = result["deliveryPath"] if result["deliveryPath"]
    files.each do |type, path|
      unless File.file?(path) && !File.symlink?(path) && Digest::SHA256.file(path).hexdigest == result.dig("deliveryHashes", type)
        raise ArgumentError, "定稿已更改或丢失，请重新审片。"
      end
    end
    delivery = StudioOSS.new.publish(files)
    raise ArgumentError, "请在设置中启用 OSS 上传。" if delivery.empty?
    @runner.store.update(job["id"]) { |record| record["result"].merge!(delivery) }
    delivery
  end

  def reviewed(session, plan, source: nil, publishable: true)
    result = session.run(plan, source: source)
    if publishable && result.dig("review", "accepted")
      winner = result["review"]["versions"].find { |v| v["version"] == result["review"]["selected"] }
      result["publishable"] = true
      result["deliveryHashes"] = { "mp4" => winner.fetch("sha256") }
      result["deliveryHashes"]["zip"] = Digest::SHA256.file(result["deliveryPath"]).hexdigest if result["deliveryPath"]
    end
    result
  end

  def execute(name, input, context)
    case name
    when "score" then StudioScore.new(input).generate(@assets, context)
    when "foley" then StudioFoley.new(input).generate(@assets, context)
    when "fill" then StudioFill.new(videos: @videos, generation: @generation, assets: @assets, root: @root).run(input, context)
    when "download" then @stock.download(input["token"], context)
    when "lipsync" then { "asset" => @lipsync.generate(input) }
    when "generate" then { "asset" => @generation.generate(input) }
    when "analyze" then { "asset" => @understanding.analyze(input) }
    when "plan" then { "plan" => validate_plan(@planner.plan(input)) }
    when "save" then { "plan" => input["plan"] }
    when "inspect" then inspect_media(input)
    when "review"
      if input.key?("videoID")
        original = find_review_video(input)
        options = input["review"].merge("inspectOnly" => !original["reviewOnly"] || !!original["productionOnly"],
          "allowTextRetake" => !original["productionOnly"] && original.dig("request", "task") == "t2va")
        session = review_session(options, context)
        path = session.await_source(original)
        return { "canceled" => true } if context.canceled?
      else
        path, original = media_source(input)
        session = review_session(input["review"].merge("inspectOnly" => true), context)
      end
      info = FFmpegTool.probe(path)
      raise ArgumentError, "视频不可读。" unless info && info["hasVideo"]
      aspect = %w[9:16 16:9 1:1].min_by do |id|
        w, h = id.split(":").map(&:to_f)
        (w / h - info["width"].fdiv(info["height"])).abs
      end
      spec = { "title" => original["title"].to_s, "shots" => [], "aspectRatio" => aspect,
        "brief" => input["brief"].empty? ? (original["brief"] || original["prompt"]).to_s[0, 4000] : input["brief"] }
      reviewed(session, spec, source: path, publishable: !!(input["videoID"] && !options["inspectOnly"]))
    when "render"
      return render(input["plan"], context) unless input["review"]
      reviewed(review_session(input["review"], context), input["plan"])
    end
  end

  def review_session(options, context)
    StudioReview.new(assets: @assets, media: @media, host: @host, output: @output, videos: @videos,
      generation: @generation, options: options, context: context, mirror: method(:mirror_output),
      checkpoint_root: @review_root, request_id: @runner.find(context.job_id)&.fetch("requestID", nil), video_store: @video_store)
  end

  def find_review_video(args)
    raise ArgumentError, "请选择单一视频。" if args.key?("assetId") || args.key?("renderID")
    job = @video_store && @video_store.find_job(args["videoID"])
    unless job && !job["deletedAt"] && %w[completed queued in_progress].include?(job["state"])
      raise ArgumentError, "找不到可审查的视频任务。"
    end
    job
  end

  def media_source(args)
    raise ArgumentError, "请选择一份视频。" unless %w[assetId videoID renderID].count { |k| args.key?(k) } == 1
    if args.key?("assetId")
      asset = @assets.fetch(args["assetId"])
      raise ArgumentError, "请选择视频素材。" unless asset["kind"] == "video"
      return [@assets.path(asset["id"]), asset]
    elsif args.key?("videoID")
      job = @video_store && @video_store.find_job(args["videoID"])
      raise ArgumentError, "未找到已下载的视频。" unless job && job["state"] == "completed" && !job["deletedAt"]
      path, original = job["outputPath"], job
    else
      job = @runner.start.find(args["renderID"])
      raise ArgumentError, "未找到已完成的成片。" unless job && job["state"] == "completed" && %w[studio.render studio.review].include?(job["kind"])
      result = job["result"]
      path, original = result["outputPath"], result["plan"] || {}
      if args.key?("version")
        entry = Array(result.dig("review", "versions")).find { |v| v["version"] == args["version"] }
        raise ArgumentError, "找不到此版本。" unless entry
        original = entry["plan"] || original
        path = File.join(@output, File.basename(entry["file"]))
      end
    end
    raise ArgumentError, "找不到本地视频。" unless File.file?(path.to_s) && !File.symlink?(path)
    [path, original]
  end

  def inspect_media(args)
    path, plan = media_source(args)
    probe = StudioFilmProbe.new(path, plan["shots"] ? plan : nil, @assets).scan
    first = args.fetch("firstMs", 0)
    raise ArgumentError, "起点超出范围。" unless first.is_a?(Integer) && first.between?(0, probe.duration - 1)
    last = args.fetch("lastMs", [first + 60_000, probe.duration].min)
    count = args.fetch("frameCount", 5)
    raise ArgumentError, "检查区间最多 60 秒、24 帧。" unless last.is_a?(Integer) && last.between?(first + 1, [first + 60_000, probe.duration].min) && count.is_a?(Integer) && count.between?(0, 24)
    data = { "info" => probe.info, "issues" => probe.issues, "levels" => probe.levels, "firstMs" => first, "lastMs" => last }
    data["sheets"] = probe.sheets(@media) if args["sheets"] == true
    Dir.mktmpdir("inspect-") do |dir|
      publish = lambda do |file|
        name = "inspect-#{SecureRandom.hex(12)}#{File.extname(file)}"
        mirror_output(file, name)
        { "path" => @media.path_for(name), "url" => @media.url_for(name) }
      end
      times = count.times.map { |i| first + ((last - first) * i / count) }
      data["frames"] = probe.frames(times, dir).map { |ms, file| publish.call(file).merge("ms" => ms) }
      data["audio"] = publish.call(probe.audio(first, last, dir)) if args["audio"] == true
      { "inspection" => data }
    end
  end

  def summary(job)
    _, version, stage, calls, retakes = job["message"].to_s.split("|")
    job.slice("id", "kind", "state", "createdAt", "error", "cancelRequested").merge(
      "resumable" => !!resumable?(job), "stage" => stage, "version" => version.to_i, "calls" => calls.to_i, "retakes" => retakes.to_i,
      "revision" => job.dig("result", "plan", "revision") || job.dig("arguments", "plan", "revision"),
      "title" => job.dig("result", "plan", "title") || job["label"], "percent" => job["state"] == "completed" ? 100 : job["message"].to_i
    )
  end

  def details(job)
    result = (job["result"] || {}).slice("review", "fill", "deliveryPath", "deliveryFailed", "publishable", "reportPath", "inspection", "plan", "asset", "outputPath", "archivePath", "archiveFailed", "links", "uploadFailed")
    result["plan"] ||= job.dig("arguments", "plan") if job["kind"] == "studio.render"
    if result["review"]
      result["reportUrl"] = @media.url_for(result["reportPath"]) if @media.path_for(File.basename(result["reportPath"]))
      result["review"]["versions"].each do |entry|
        entry["url"] = @media.url_for(entry["file"]) if @media.path_for(entry["file"])
      end
    end
    if result["outputPath"]
      name = File.basename(result["outputPath"])
      result["url"] = @media.url_for(name) if @media.path_for(name)
    end
    if result["deliveryPath"]
      name = File.basename(result["deliveryPath"])
      result["deliveryUrl"] = @media.url_for(name) if @media.path_for(name)
    end
    if result["archivePath"]
      name = File.basename(result["archivePath"])
      result["archiveUrl"] = @media.url_for(name) if @media.path_for(name)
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
    archive = destination.sub(/\.mp4$/, ".zip")
    StudioRenderer.new(assets: @assets, archive: archive + ".part").render(plan, temp) do |percent|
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
    result = { "outputPath" => destination, "plan" => plan }
    if File.size?(archive + ".part")
      File.rename(archive + ".part", archive)
      mirror_output(archive, File.basename(archive))
      result["archivePath"] = archive
    else
      result["archiveFailed"] = true
    end
    result # No review requested. This is a local preview, never a publication.
  ensure
    FileUtils.rm_f(archive + ".part") if archive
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
      item = { "framing" => framing, "searchQuery" => text(shot["searchQuery"], 80), "assetId" => id, "startSec" => start, "label" => text(shot["label"], 24), "visual" => text(shot["visual"], 1000),
        "highlight" => text(shot["highlight"], 24), "caption" => text(shot["caption"], 120), "durationSec" => number(shot["durationSec"], 0.5, 300) }
      if shot.key?("musicCue")
        raise ArgumentError, "请选择有效的镜头配乐段落。" unless StudioMusicCues::ROLES.include?(shot["musicCue"])
        item["musicCue"] = shot["musicCue"]
      end
      item["musicTheme"] = StudioMusicCues.theme!(shot["musicTheme"]) if shot.key?("musicTheme")
      item["effects"] = StudioFoley.validate(shot["effects"]) if shot.key?("effects")
      transition = shot.fetch("transition", "cut")
      raise ArgumentError, "请选择有效的转场。" unless StudioDirection::CUTS.include?(transition)
      item["transition"] = transition unless transition == "cut"
      item
    end
    total = number(shots.sum { |shot| (shot["durationSec"] * 1000).round } / 1000.0, 3, 300)
    plan = { "title" => title, "brief" => text(raw["brief"], 4000), "mode" => raw["mode"], "aspectRatio" => raw["aspectRatio"],
      "assetIds" => ids, "audioId" => audio, "durationSec" => total, "shots" => shots }
    plan["revision"] = text(raw["revision"], 48) if raw.key?("revision")
    plan.merge!(StudioDirection.validate(raw["direction"]))
    plan.merge!(StudioTracks.validate(raw, assets, total))
    plan.merge!(StudioCoverage.validate(raw))
    plan["gainDb"] = number(raw["gainDb"], -24, 24) if raw.key?("gainDb")
    info = branding(raw["branding"], assets)
    plan["branding"] = info if info
    plan["audioOnly"] = true if raw["audioOnly"] == true && !audio.empty?
    StudioTracks.effect_defaults!(plan)
  end
end
