# frozen_string_literal: true
require_relative "studio_direction"

require "time"
require_relative "host_bridge"
require_relative "aspect_ratios"
require_relative "studio_critics"
require_relative "studio_coverage"
require_relative "studio_review_checkpoint"

class StudioReviewBudget
  LIMITS = { "local" => 2, "standard" => 2, "fine" => 5, "director" => 10, "overnight" => 20 }.freeze
  Stop = Class.new(StandardError)
  attr_reader :options, :calls, :retakes, :estimate, :context
  SCHEMA = { type: "object", additionalProperties: false, properties: {
    mode: { type: "string", enum: LIMITS.keys }, confirmExternal: { type: "boolean" }, hostJudge: { type: "boolean" },
    expectedSpeech: { type: "string", maxLength: 5000 },
    requirements: { type: "array", maxItems: 12, items: { type: "string" } },
    maxRounds: { type: "integer", minimum: 0, maximum: 20 }, maxCalls: { type: "integer", minimum: 0, maximum: 500 },
    maxRetakes: { type: "integer", minimum: 0, maximum: 20 }, confirmRetakes: { type: "boolean" },
    autoResume: { type: "boolean" }, deadline: { type: "string" }, budgetCny: { type: "number" }, callCny: { type: "number" }, retakeCny: { type: "number" }
  } }.freeze

  def self.validate(input, host)
    raise ArgumentError, "请检查审片参数。" unless input.is_a?(Hash) && (input.keys - SCHEMA[:properties].keys.map(&:to_s)).empty?
    mode = input.fetch("mode", "local")
    raise ArgumentError, "请选择审片模式。" unless LIMITS.key?(mode)
    values = { "mode" => mode, "requirements" => [], "maxCalls" => 40, "maxRetakes" => 0, "maxRounds" => LIMITS[mode] }.merge(input)
    SCHEMA[:properties].each do |key, schema|
      next unless values.key?(key.to_s)
      v = values[key.to_s]
      valid = case schema[:type]
              when "integer" then v.is_a?(Integer) && v.between?(schema[:minimum], schema[:maximum])
              when "number" then v.is_a?(Numeric) && v.finite? && v.between?(0.0001, 1_000_000)
              when "boolean" then [true, false].include?(v)
              when "array" then v.is_a?(Array) && v.size <= 12 && v.all? { |r| r.is_a?(String) && r.strip.length.between?(1, 300) }
              when "string" then v.is_a?(String) && v.length <= schema.fetch(:maxLength, 100)
              end
      raise ArgumentError, "无效审片参数 #{key}" unless valid
    end
    values["maxRounds"] = [values["maxRounds"], LIMITS[mode]].min
    if mode == "local"
      raise ArgumentError, "本地技术检查不支持内容验收，请选择模型审片。" if values["expectedSpeech"] || !values["requirements"].empty?
      raise ArgumentError, "本地检查不能调用模型。" if values["hostJudge"] || values["maxRetakes"].positive?
      values["maxCalls"] = 0
    else
      raise ArgumentError, "请确认允许发送成片抽帧、音轨和需求进行审片。" unless values["confirmExternal"]
      raise ArgumentError, "当前宿主不支持独立终审。" if values["hostJudge"] && !(host && host.supports?(HostBridge::AI_COMPLETE))
      raise ArgumentError, "付费重拍需单独授权。" if values["maxRetakes"].positive? && !values["confirmRetakes"]
      if values["budgetCny"] && (!values["callCny"] || (values["maxRetakes"].positive? && !values["retakeCny"]))
        raise ArgumentError, "金额预算需要填写每次审片与每段重拍的预估费用。"
      end
    end
    if values["autoResume"] && (mode != "overnight" || !values["deadline"])
      raise ArgumentError, "自动恢复只适用于已设置截止时间的通宵审片。"
    end
    if values["deadline"]
      time = Time.iso8601(values["deadline"]) rescue nil
      raise ArgumentError, "截止时间必须是未来的 ISO 8601 时间。" unless time && time > Time.now
    end
    values
  end

  def initialize(options, context)
    @options, @context = options, context
    @calls = @retakes = @estimate = 0
    @deadline = Time.iso8601(options["deadline"]) if options["deadline"]
  end

  Transient = Class.new(StandardError)
  POLL_SECONDS = 3600

  def restore(checkpoint)
    @checkpoint = checkpoint
    usage = checkpoint.state.fetch("usage")
    @calls, @retakes, @estimate = usage.fetch("calls", 0), usage.fetch("retakes", 0), usage.fetch("cost", 0)
  end

  def check
    raise Stop, "canceled" if @context.canceled?
    raise Stop, "deadline" if @deadline && Time.now >= @deadline
  end

  # Each new video gets its own polling window. The user deadline still
  # applies to the whole session, including backoff and resumed runs.
  def await_video(videos, job)
    until_time = Process.clock_gettime(Process::CLOCK_MONOTONIC) + POLL_SECONDS
    check
    until job["state"] == "completed"
      raise ArgumentError, "生成未完成，请查看视频任务。" unless %w[in_progress queued submitting].include?(job["state"])
      wait_before_poll(5, until_time)
      job = read_video(videos, :refresh, job["id"], until_time)
    end
    path = job["outputPath"].to_s
    unless File.file?(path)
      path = read_video(videos, :download, job["id"], until_time)["outputPath"].to_s
    end
    check
    raise ArgumentError, "无法读取生成结果。" unless File.file?(path) && !File.symlink?(path)
    path
  end

  def wait_before_poll(seconds, until_time)
    check
    remaining = until_time - Process.clock_gettime(Process::CLOCK_MONOTONIC)
    raise Transient, "等待视频超时，请恢复审片以继续查询已提交的任务。" if remaining <= 0
    seconds = [seconds, remaining].min
    seconds = [seconds, [@deadline - Time.now, 0].max].min if @deadline
    @context.sleep(seconds)
    check
    raise Transient, "等待视频超时，请恢复审片以继续查询已提交的任务。" if Process.clock_gettime(Process::CLOCK_MONOTONIC) >= until_time
  end

  # Only idempotent reads may be retried automatically.
  def read_video(videos, operation, id, until_time)
    4.times do |attempt|
      check
      begin
        result = videos.public_send(operation, { "id" => id })
      rescue Timeout::Error, IOError, SocketError, SystemCallError
        result = {}
      end
      check
      return result["job"] if result["ok"] && result["job"]
      status = result.dig("error", "httpStatus").to_i
      if (status.between?(400, 499) && ![408, 425, 429].include?(status)) ||
         %w[not_found missing_remote_id not_completed].include?(result.dig("error", "code"))
        raise ArgumentError, "无法读取视频，请核对远端任务和接口配置。"
      end
      break if attempt == 3
      next_poll = Time.iso8601(result.dig("job", "nextPollAt").to_s) rescue nil
      delay = [5 * (2**attempt), result.dig("error", "retryAfter").to_i, next_poll ? next_poll - Time.now : 0].max
      wait_before_poll(delay, until_time)
    end
    raise Transient, "视频状态或下载暂不可用，请恢复审片以继续查询原任务。"
  end

  def reserve!(count, extra = 0)
    check
    raise Stop, "calls" if calls + count > options["maxCalls"]
    total = estimate + extra + count * options["callCny"].to_f
    raise Stop, "budget" if options["budgetCny"] && total.round(6) > options["budgetCny"]
  end

  def spend(kind, reserve: 0)
    check
    video = kind == "retake"
    raise Stop, "retakes" if video && retakes >= options["maxRetakes"]
    price = options[video ? "retakeCny" : "callCny"].to_f
    reserve!(video ? reserve : 1, video ? price : 0)
    @estimate = (estimate + price).round(6)
    video ? @retakes += 1 : @calls += 1
    yield if block_given?
    if @checkpoint
      @checkpoint.state["usage"] = { "calls" => calls, "retakes" => retakes, "cost" => estimate }
      @checkpoint.save
    end
    @context.message = "#{@percent}|#{@version}|#{kind}|#{calls}|#{retakes}"
  end

  def answers
    @checkpoint ? @checkpoint.state.fetch("answers") : {}
  end

  # The debit is durable before the request. A completed answer survives a
  # restart even if later batches in the same round have not run yet.
  def answer(kind, key)
    check
    return answers[key] if answers.key?(key)
    spend(kind)
    response = yield
    if @checkpoint
      answers[key] = response
      @checkpoint.save
    end
    response
  end

  def phase(version, stage, fraction = 0)
    @version = version
    @percent = stage == "package" ? 99 : [((version - 1 + fraction) * 100 / (options["maxRounds"] + 1)).to_i, 99].min
    @context.message = "#{@percent}|#{version}|#{stage}|#{calls}|#{retakes}"
  end
end

class StudioReview
  Unconfirmed = Class.new(StandardError)

  def self.canonical(value)
    case value
    when Hash then value.keys.sort.to_h { |key| [key, canonical(value[key])] }
    when Array then value.map { |item| canonical(item) }
    else value
    end
  end

  def self.digest(value)
    Digest::SHA256.hexdigest(JSON.generate(canonical(value)))
  end

  def initialize(assets:, media:, host:, output:, videos:, generation:, options:, context:, mirror:, critics: StudioCritics,
                 checkpoint_root: nil, request_id: nil, video_store: nil)
    @assets, @media, @output, @videos, @generation = assets, media, output, videos, generation
    @options, @context, @mirror, @video_store = options, context, mirror, video_store
    @meter = StudioReviewBudget.new(options, context)
    @external = options["mode"] != "local"
    @critics = critics.new(assets: assets, host: host, media: media, meter: @meter) if @external
    @checkpoint = StudioReviewCheckpoint.new(checkpoint_root, request_id)
  end

  def await_source(job)
    @meter.phase(1, "waiting")
    @meter.await_video(@videos, job)
  rescue StudioReviewBudget::Stop
    raise ArgumentError, "等待视频时达到截止时间或任务已取消。"
  end

  def run(plan, source: nil)
    FileUtils.mkdir_p(@output)
    @raw, @original = !source.nil?, plan
    critics = @critics.configuration if @critics && @critics.respond_to?(:configuration)
    if @videos && @options["maxRetakes"].positive?
      status = @videos.status
      provider = [status.slice("provider", "apiBase"), status.dig("settings", "videoModel")]
    end
    signature = self.class.digest([plan, @options, critics, provider, source && Digest::SHA256.file(source).hexdigest])
    @checkpoint.open(signature) do
      @state = @checkpoint.state
      if @state["result"]
        @name = @state.fetch("name")
        report = @state["result"].fetch("review")
        checked_path(report["versions"].fetch(report["selected"] - 1))
        return @state["result"]
      end
      @meter.restore(@checkpoint)
      @name, @versions, @stagnant = @state.fetch("name"), @state.fetch("versions"), @state.fetch("stagnant", 0)
      @jobs = @state.fetch("retakes").values.map { |item| item["videoID"] }.compact
      @seen = @versions.to_h { |item| [self.class.digest(item["plan"]), true] }
      if @state["selected"]
        selected = @versions.fetch(@state["selected"] - 1)
        @best = candidate(selected, checked_path(selected))
      end
      Dir.mktmpdir("studio-review-", @output) do |dir|
        @cache = dir
        run_session(source)
      end
    end
  end

  private

  def run_session(source)
    @stop = @state["stop"]
    begin
      iterate(source) unless @stop
    rescue StudioReviewBudget::Stop => e
      @stop = e.message
    rescue Unconfirmed, StudioReviewBudget::Transient, StudioUnderstanding::Error, FFmpegTool::Failed, ArgumentError, SystemCallError,
           HostBridge::RequestFailed, HostBridge::Unsupported => e
      raise unless @best || @candidate
      @stop = "incomplete"
      @resumable = @checkpoint.persistent? && (e.is_a?(StudioReviewBudget::Transient) || e.is_a?(HostBridge::RequestFailed) ||
        (e.is_a?(StudioUnderstanding::Error) && e.message.match?(/HTTP (408|425|429|5\d\d)|请求失败或超时/)))
      @error = if e.is_a?(Unconfirmed) || e.is_a?(StudioUnderstanding::Error) || e.is_a?(StudioReviewBudget::Transient)
                 e.message
               else
                 "检查或返修未完成，请核对素材、服务和任务记录。"
               end
    end
    return { "canceled" => true } if @context.canceled?
    @best ||= @candidate
    raise ArgumentError, "审片在首个版本完成前已停止。" unless @best
    result = deliver
    if @resumable
      result["ok"] = false
      result["error"] = { "code" => "review_interrupted", "message" => @error }
    elsif !result["canceled"]
      @checkpoint.finish(result)
    end
    result
  end

  def candidate(record, path, parts = nil)
    { path: path, plan: record["plan"] || @original, parts: parts, record: record, rank: rank_for(record) }
  end

  def checked_path(record)
    file = record.fetch("file")
    path = File.join(@output, File.basename(file))
    unless file == File.basename(file) && file.start_with?("#{@name}-v") && !File.symlink?(path) &&
           File.file?(path) && Digest::SHA256.file(path).hexdigest == record.fetch("sha256")
      raise ArgumentError, "审片版本已丢失或被修改，已停止恢复以避免误发。"
    end
    path
  end

  def iterate(source)
    loop do
      @meter.check
      version = @versions.size + 1
      if @state["pending"]
        pending = @state.fetch("pending")
        plan, changes = pending["plan"] || @original, pending["changes"]
        path = checked_path(pending)
      else
        plan, changes = @original, []
        if @best
          @meter.phase(version - 1, "repair", 0.9)
          plan, changes, source = repair(@best, version)
          if changes.empty?
            @stop = "manual"
            break
          end
        end
        @meter.phase(version, "render")
        ext = @raw ? File.extname(source).downcase : ""
        ext = ".mp4" unless %w[.mov .webm].include?(ext)
        path = File.join(@output, "#{@name}-v#{version}#{ext}")
        if @raw
          FileUtils.copy_file(source, path)
        else
          renderer = StudioRenderer.new(assets: @assets, cache: @cache)
          renderer.render(plan, path) do |percent|
            @meter.check
            @meter.phase(version, "render", percent * 0.005)
          end
        end
        pending = { "version" => version, "file" => File.basename(path), "sha256" => Digest::SHA256.file(path).hexdigest,
                    "changes" => changes, "reused" => renderer ? renderer.reused : 0 }
        pending["plan"] = plan unless @raw
        @state["pending"] = pending
        @checkpoint.save
      end
      StudioCoverage.check!(plan, @assets, requirements: @options["requirements"]) unless @raw
      @meter.phase(version, "scan", 0.55)
      @meter.check
      probe = StudioFilmProbe.new(path, @raw ? nil : plan, @assets).scan
      check_spelling(probe, plan) unless Array(plan["corrections"]).empty?
      check_subtitles(probe, plan) unless Array(plan["subtitles"]).empty?
      @seen[self.class.digest(plan)] = true
      @mirror.call(path, File.basename(path))
      record = pending.merge("issues" => probe.issues, "info" => probe.info, "levels" => probe.levels,
                             "reviewed" => false, "accepted" => false)
      @candidate = candidate(record, path, renderer && renderer.parts)
      @meter.phase(version, "review", 0.65)
      @meter.check
      @critics.review(probe, plan, record) if @external
      @meter.check
      choose(record)
      @versions << record
      @state.delete("pending")
      @state.fetch("answers").clear
      @state.merge!("selected" => @best[:record]["version"], "stagnant" => @stagnant, "stop" => @stop)
      @checkpoint.save
      break if @stop
    end
  end

  def choose(record)
    record["reviewed"] = true
    rank = @candidate[:rank] = rank_for(record)
    regressions = @best ? regressions_since(@best[:record], record) : []
    record["regressions"] = regressions unless regressions.empty?
    record["accepted"] = regressions.empty? && rank.first.zero? && (!@external || !Array(record["checks"]).empty?)
    if !@best || (regressions.empty? && (rank <=> @best[:rank]) == -1)
      @best = @candidate
      @stagnant = 0
    else
      @stagnant += 1
    end
    if record["accepted"]
      @stop = @external ? "accepted" : "technical"
    elsif @stagnant >= 2 || record["version"] > @options["maxRounds"]
      @stop = @stagnant >= 2 ? "stagnant" : "rounds"
    end
  end

  def regressions_since(previous, current)
    passed = lambda do |record|
      Array(record["checks"]).select { |check| check["status"] == "pass" }.map { |check| check["requirement"] }
    end
    lost = passed.call(previous) - passed.call(current)
    if previous.dig("info", "hasAudio") && !current.dig("info", "hasAudio")
      lost << "原有音轨丢失"
    end
    local = lambda do |record|
      record["issues"].select { |issue| issue["source"] == "local" && issue["level"] == "must" }
        .map { |issue| [issue["rule"], issue["shot"]] }.uniq
    end
    (local.call(current) - local.call(previous)).each do |rule, shot|
      lost << [shot && "第 #{shot} 镜", rule].compact.join(" ")
    end
    lost
  end

  def rank_for(record)
    missing = Array(record["checks"]).count { |s| s["status"] != "pass" }
    required = record["issues"].count { |s| s["level"] == "must" }
    [missing + required, missing, record["issues"].size]
  end

  # Keep the authored wording and start time. Use only empty space before
  # the next cue and never extend a caption across an existing shot boundary.
  def check_subtitles(probe, plan)
    probe.issues.reject! { |item| item["rule"] == "reading" }
    cues = plan.fetch("subtitles")
    cues.each_with_index do |cue, i|
      chars = [cue["text"], cue["translation"]].map { |line| line.to_s.gsub(/\s+/, "").length }.max
      first, last = cue.values_at("startMs", "endMs")
      target = first + (chars * 1000.0 / 12).ceil
      next if target <= last
      shot = probe.shot_at(first)
      limit = [cues.dig(i + 1, "startMs"), probe.timeline.dig(shot - 1, "lastMs"), probe.duration].compact.min
      extend = target <= limit
      probe.issues << { "source" => "local", "rule" => "reading", "level" => extend ? "must" : "advice",
        "firstMs" => first, "lastMs" => last, "shot" => shot, "cue" => i + 1,
        "reason" => "字幕密度超过每秒 12 字，请检查阅读时间。", "action" => extend ? "extend_caption" : "none", "value" => target }
    end
  end

  def check_spelling(probe, plan)
    pairs = plan["corrections"].map { |p| [p["from"], p["to"]] }.to_h
    pattern = Regexp.union(pairs.keys.sort_by { |word| -word.size })
    timed = !Array(plan["subtitles"]).empty?
    entries = timed ? plan["subtitles"] : plan["shots"]
    entries.each_with_index do |entry, i|
      first, last = timed ? entry.values_at("startMs", "endMs") : probe.timeline[i].values_at("firstMs", "lastMs")
      (timed ? %w[text translation] : %w[caption]).each do |field|
        original = entry[field].to_s
        revised = original.gsub(pattern, pairs)
        next if original == revised
        safe = revised.size <= 120 && !revised.match?(pattern)
        probe.issues << { "source" => "local", "rule" => "spelling", "level" => "must",
          "firstMs" => first, "lastMs" => last, "shot" => probe.shot_at(first), "cue" => timed ? i + 1 : nil,
          "field" => field, "value" => revised[0, 120], "action" => safe ? "correct_caption" : "none",
          "reason" => safe ? "按本片纠错表修正字幕。" : "纠错后过长或仍命中纠错词，请手动修改。" }
      end
    end
  end

  def repair(best, version)
    plan = JSON.parse(JSON.generate(best[:plan]))
    changes = []
    softened = {}
    issues = best[:record]["issues"].select { |s| s["level"] == "must" }
    unless @raw
      issues.each do |item|
        shot = plan["shots"][item["shot"].to_i - 1] if item["shot"]
        case item["action"]
        when "seek"
          next unless shot
          shot["startSec"] = item.fetch("value")
        when "fit"
          next unless shot && shot["framing"] == "cover" && !shot["assetId"].empty?
          shot["framing"] = "fit"
        when "gain"
          prior = plan["gainDb"].to_f
          plan["gainDb"] = (prior + item.fetch("value")).clamp(-24, 24)
          next if prior == plan["gainDb"]
        when "correct_caption"
          entry = item["cue"] ? plan["subtitles"][item["cue"] - 1] : shot
          entry[item["field"]] = item["value"]
        when "lower_effects"
          next unless item["source"] == "audio"
          hits = StudioFoley.overlaps(plan, item["firstMs"], item["lastMs"])
          hits.each do |i, j|
            next if softened[[i, j]]
            cue = plan["shots"][i]["effects"][j]
            prior = cue.fetch("gainDb", 0)
            next if prior <= -60
            cue["gainDb"] = [prior - 4, -60].max
            softened[[i, j]] = true
            changes << item.slice("action", "reason").merge("shot" => i + 1, "effect" => j + 1, "value" => cue["gainDb"])
          end
          next
        when "lower_music"
          next if plan["musicId"].to_s.empty? || changes.any? { |c| c["action"] == "lower_music" }
          plan["musicGainDb"] = [plan.fetch("musicGainDb", -14) - 4, -60].max
          plan["duckMusic"] = true
        when "move_caption"
          next if Array(plan["subtitles"]).empty? || changes.any? { |c| c["action"] == "move_caption" }
          plan["captionPosition"] = plan["captionPosition"] == "upper" ? "lower" : "upper"
        when "soften_cut"
          next unless shot && item["shot"] > 1 && shot.fetch("transition", "cut") == "cut"
          shot["transition"] = "black"
        when "extend_caption"
          plan.fetch("subtitles").fetch(item.fetch("cue") - 1)["endMs"] = item.fetch("value")
        else
          next
        end
        changes << item.slice("action", "shot", "cue", "value", "reason")
      end
    end
    return [plan, changes, nil] if !changes.empty? && !@seen[self.class.digest(plan)]

    # Never combine previously rejected local changes with a paid retake.
    plan = JSON.parse(JSON.generate(best[:plan])) unless changes.empty?
    issue = issues.find { |i| i["action"] == "retake" }
    return [plan, [], nil] unless issue && @options["maxRetakes"].positive?
    return [plan, [], nil] if @raw && !@options["allowTextRetake"]
    if !@raw && StudioCoverage.protected?(plan, issue["shot"], requirements: @options["requirements"], assets: @assets)
      return [plan, [], nil]
    end
    shot = plan["shots"][issue["shot"].to_i - 1] unless @raw
    info = best[:record].fetch("info")
    seconds = shot ? shot["durationSec"] : info["durationMs"] / 1000.0
    return [plan, [], nil] if seconds > 15 || (!@raw && (!shot || plan["assetIds"].size >= 40))

    slot = @state.fetch("retakes")[version.to_s]
    resumed = !slot.nil?
    unless slot
      raise ArgumentError, "请配置视频重拍服务。" unless @videos && @videos.status["apiConfigured"]
      audio = @raw || info["hasAudio"] || plan["keepSourceAudio"] || !plan["musicId"].to_s.empty?
      reserve = StudioCritics.required_calls(plan, @options["mode"], info["durationMs"], audio)
      @meter.spend("retake", reserve: reserve) do
        slot = @state["retakes"][version.to_s] = { "requestID" => "#{@name}/retake/#{version}" }
      end
    end
    unless slot["assetID"]
      path = retake(plan, shot, issue, seconds, slot, resumed)
      if shot
        slot["assetID"] = @generation.import_retake(path).fetch("id")
        @checkpoint.save
      end
    end
    if shot
      plan["assetIds"] |= [slot.fetch("assetID")]
      shot["assetId"] = slot["assetID"]
      shot["startSec"] = 0
    end
    [plan, [issue.slice("action", "shot", "reason").merge("videoID" => slot["videoID"])], path]
  end

  def retake(plan, shot, issue, seconds, slot, resumed)
    @meter.check
    if slot["videoID"]
      job = @video_store ? @video_store.find_job(slot["videoID"]) : { "id" => slot["videoID"], "state" => "queued" }
      raise ArgumentError, "无法找到已提交的重拍任务。" unless job
    else
      # VideoService also deduplicates by requestID. A restart between the
      # provider accepting the request and saving videoID must reuse that job.
      job = @video_store && @video_store.jobs.find { |j| j["requestID"] == slot["requestID"] }
      unless job
        # The local video ledger may have been removed after submission.
        # Never turn an unconfirmed paid request into a second purchase.
        raise Unconfirmed, "无法确认上次重拍的提交状态，请先核对视频任务。" if resumed
        dimensions = AspectRatios.video_size(plan["aspectRatio"])
        prompt = [plan["brief"].to_s[0, 1200], shot && StudioDirection.visual(plan, shot), shot && shot["visual"], "请修复以下画面问题：#{issue['reason']}"].compact.join("\n")
        request = { "prompt" => prompt, "duration" => seconds.ceil.clamp(4, 15), "requestID" => slot["requestID"] }.merge(dimensions)
        result = @videos.generate(request, review_only: true)
        job = result["job"]
      end
      raise ArgumentError, "重拍未能提交。" unless job
      slot["videoID"] = job.fetch("id")
      @jobs << slot["videoID"]
      @checkpoint.save
      raise Unconfirmed, "重拍请求结果不明，请先核对视频任务。" if job["ambiguousSubmission"]
      raise ArgumentError, "重拍未能提交。" if result && !result["ok"]
    end
    raise ArgumentError, "已删除的重拍任务不能用于恢复。" if job["deletedAt"]
    @meter.await_video(@videos, job)
  end

  def deliver
    winner = @best.fetch(:record)
    @meter.phase(winner["version"], "package", 0.99)
    accepted = winner["accepted"] && %w[accepted technical].include?(@stop)
    versions = @versions.dup
    versions << @candidate[:record] if @candidate && !@candidate[:record]["reviewed"]
    report = { "limits" => @options.slice("maxCalls", "maxRounds", "maxRetakes", "deadline", "budgetCny", "callCny", "retakeCny"),
      "mode" => @options["mode"], "selected" => winner["version"], "accepted" => accepted,
      "stop" => @stop, "error" => @error, "calls" => @meter.calls, "retakes" => @meter.retakes,
      "estimatedCny" => @options["callCny"] && @meter.estimate, "videoIDs" => @jobs, "versions" => versions }
    report["resumable"] = true if @resumable
    path = checked_path(winner)
    result = { "review" => report, "outputPath" => path }
    result["plan"] = @best.fetch(:plan) unless @raw
    name = @resumable ? "#{@name}-partial-#{SecureRandom.hex(6)}" : @name
    report_path = File.join(@output, "#{name}.json")
    File.write(report_path, JSON.pretty_generate(report))
    result["reportPath"] = report_path
    @mirror.call(report_path, File.basename(report_path))
    files = { "mp4" => path }
    unless @raw
      archive = File.join(@output, "#{name}.zip")
      begin
        parts = @best[:parts]
        unless parts
          # An interrupted process lost its scratch directory. Regenerate
          # local intermediates only, never replace the reviewed master.
          renderer = StudioRenderer.new(assets: @assets, cache: @cache)
          renderer.render(@best[:plan], File.join(@cache, "rebuilt.mp4"))
          parts = renderer.parts
        end
        StudioDelivery.reviewed(@cache, path, parts, @best[:plan], @assets, report, archive)
        @mirror.call(archive, File.basename(archive))
        result["archivePath"] = archive
      rescue StandardError => e
        warn "Studio review archive failed (#{e.class})"
        result["archiveFailed"] = true
      end
    end
    begin
      delivery = File.join(@output, "#{name}-delivery.zip")
      StudioDelivery.public_bundle(path, result["plan"], delivery)
      @mirror.call(delivery, File.basename(delivery))
      files["zip"] = result["deliveryPath"] = delivery
    rescue StandardError => e
      warn "Studio review delivery failed (#{e.class})"
      result["deliveryFailed"] = true
    end
    return { "canceled" => true } if @context.canceled?
    if accepted && !@options["inspectOnly"] && (!@options["deadline"] || Time.now < Time.iso8601(@options["deadline"]))
      result.merge!(StudioOSS.new.publish(files))
    end
    result
  end
end
