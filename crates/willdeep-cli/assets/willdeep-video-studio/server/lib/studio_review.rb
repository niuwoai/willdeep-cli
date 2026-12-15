# frozen_string_literal: true

require "time"
require_relative "host_bridge"
require_relative "aspect_ratios"
require_relative "studio_critics"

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
    deadline: { type: "string" }, budgetCny: { type: "number" }, callCny: { type: "number" }, retakeCny: { type: "number" }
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
    @poll_until = Time.now + 3600
  end

  def check
    raise Stop, "canceled" if @context.canceled?
    raise Stop, "deadline" if @deadline && Time.now >= @deadline
  end

  def await_video(videos, job)
    until job["state"] == "completed"
      raise ArgumentError, "生成未完成，请查看视频任务。" unless %w[in_progress queued submitting].include?(job["state"])
      raise Stop, "deadline" if Time.now > @poll_until
      @context.sleep(5)
      check
      result = videos.refresh("id" => job["id"])
      raise ArgumentError, "无法确认视频状态。" unless result["ok"]
      job = result.fetch("job")
    end
    check
    job = videos.download("id" => job["id"])["job"] if job["outputPath"].to_s.empty?
    raise ArgumentError, "无法读取生成结果。" unless job && File.file?(job["outputPath"].to_s) && !File.symlink?(job["outputPath"])
    job["outputPath"]
  end

  def spend(kind)
    check
    video = kind == "retake"
    raise Stop, "retakes" if video && retakes >= options["maxRetakes"]
    raise Stop, "calls" if !video && calls >= options["maxCalls"]
    # Do not buy a replacement if even the minimum visual + final
    # assessment cannot fit the remaining call/estimated-cost allowance.
    raise Stop, "calls" if video && calls + 2 > options["maxCalls"]
    price = options[video ? "retakeCny" : "callCny"].to_f
    next_cost = (estimate + price).round(6)
    reserve = video ? 2 * options["callCny"].to_f : 0
    raise Stop, "budget" if options["budgetCny"] && (next_cost + reserve).round(6) > options["budgetCny"]
    @estimate = next_cost
    video ? @retakes += 1 : @calls += 1
    @context.message = "#{@percent}|#{@version}|#{kind}|#{calls}|#{retakes}"
  end

  def phase(version, stage, fraction = 0)
    @version = version
    @percent = stage == "package" ? 99 : [((version - 1 + fraction) * 100 / (options["maxRounds"] + 1)).to_i, 99].min
    @context.message = "#{@percent}|#{version}|#{stage}|#{calls}|#{retakes}"
  end
end

class StudioReview
  def initialize(assets:, media:, host:, output:, videos:, generation:, options:, context:, mirror:, critics: StudioCritics)
    @assets, @media, @output, @videos, @generation = assets, media, output, videos, generation
    @options, @context, @mirror = options, context, mirror
    @meter = StudioReviewBudget.new(options, context)
    @external = options["mode"] != "local"
    @critics = critics.new(assets: assets, host: host, media: media, meter: @meter) if @external
    @versions, @seen, @jobs = [], {}, []
    @name = "studio-review-#{SecureRandom.hex(12)}"
  end

  def await_source(job)
    @meter.phase(1, "waiting")
    @meter.await_video(@videos, job)
  rescue StudioReviewBudget::Stop
    raise ArgumentError, "等待视频时达到截止时间或任务已取消。"
  end

  def run(plan, source: nil)
    FileUtils.mkdir_p(@output)
    Dir.mktmpdir("studio-review-", @output) do |cache|
      @cache = cache
      @raw = !source.nil?
      @original = plan
      begin
        iterate(plan, source)
      rescue StudioReviewBudget::Stop => e
        @stop = e.message
      rescue StudioUnderstanding::Error, FFmpegTool::Failed, ArgumentError, SystemCallError, HostBridge::RequestFailed, HostBridge::Unsupported => e
        raise unless @best || @candidate
        @stop = "incomplete"
        @error = e.is_a?(StudioUnderstanding::Error) ? e.message : "检查或返修未完成，请核对素材、服务和任务记录。"
      end
      return { "canceled" => true } if @context.canceled?
      @best ||= @candidate
      raise ArgumentError, "审片在首个版本完成前已停止。" unless @best
      deliver
    end
  end

  private

  def iterate(plan, source)
    changes = []
    stagnant = 0
    (1..@options["maxRounds"] + 1).each do |version|
      @meter.check
      @meter.phase(version, "render")
      extension = @raw && %w[.mov .webm].include?(File.extname(source).downcase) ? File.extname(source).downcase : ".mp4"
      path = File.join(@output, "#{@name}-v#{version}#{extension}")
      if @raw
        FileUtils.copy_file(source, path)
      else
        renderer = StudioRenderer.new(assets: @assets, cache: @cache)
        renderer.render(plan, path) do |percent|
          @meter.check
          @meter.phase(version, "render", percent * 0.005)
        end
      end
      @meter.phase(version, "scan", 0.55)
      @meter.check
      probe = StudioFilmProbe.new(path, @raw ? nil : plan, @assets).scan
      sha = Digest::SHA256.file(path).hexdigest
      @seen[Digest::SHA256.hexdigest(JSON.generate(plan))] = true
      @mirror.call(path, File.basename(path))
      record = { "version" => version, "file" => File.basename(path), "sha256" => sha, "issues" => probe.issues,
        "info" => probe.info, "levels" => probe.levels, "changes" => changes, "reused" => renderer ? renderer.reused : 0,
        "reviewed" => false, "accepted" => false }
      @versions << record
      @candidate = { path: path, plan: plan, parts: renderer && renderer.parts, record: record }
      @meter.phase(version, "review", 0.65)
      @meter.check
      @critics.review(probe, @original, record) if @external
      @meter.check
      record["reviewed"] = true
      rank = rank_for(record)
      record["accepted"] = rank.first.zero? && (!@external || !Array(record["checks"]).empty?)
      if !@best || (rank <=> @best[:rank]) == -1
        @best = @candidate.merge(rank: rank)
        stagnant = 0
      else
        stagnant += 1
      end
      if record["accepted"]
        @stop = @external ? "accepted" : "technical"
        break
      end
      if stagnant >= 2 || version > @options["maxRounds"]
        @stop = stagnant >= 2 ? "stagnant" : "rounds"
        break
      end
      @meter.phase(version, "repair", 0.9)
      plan, changes, source = repair(@best)
      if changes.empty?
        @stop = "manual"
        break
      end
    end
  end

  def rank_for(record)
    missing = Array(record["checks"]).count { |s| s["status"] != "pass" }
    required = record["issues"].count { |s| s["level"] == "must" }
    [missing + required, missing, record["issues"].size]
  end

  def repair(best)
    plan = JSON.parse(JSON.generate(best[:plan]))
    changes = []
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
        else
          next
        end
        changes << item.slice("action", "shot", "value", "reason")
      end
    end
    key = Digest::SHA256.hexdigest(JSON.generate(plan))
    if !changes.empty? && !@seen[key]
      @seen[key] = true
      return [plan, changes, nil]
    end
    issue = issues.find { |i| i["action"] == "retake" }
    return [plan, [], nil] unless issue && @options["maxRetakes"].positive?
    return [plan, [], nil] if @raw && !@options["allowTextRetake"]
    shot = plan["shots"][issue["shot"].to_i - 1] unless @raw
    seconds = shot ? shot["durationSec"] : best[:record].dig("info", "durationMs") / 1000.0
    return [plan, [], nil] if seconds > 15 || (!@raw && (!shot || plan["assetIds"].size >= 40))
    path = retake(plan, shot, issue, seconds)
    if shot
      asset = @generation.import_retake(path)
      plan["assetIds"] << asset["id"]
      shot["assetId"] = asset["id"]
      shot["startSec"] = 0
    end
    [plan, [issue.slice("action", "shot", "reason").merge("videoID" => @jobs.last)], path]
  end

  def retake(plan, shot, issue, seconds)
    raise ArgumentError, "请配置视频重拍服务。" unless @videos && @videos.status["apiConfigured"]
    @meter.spend("retake")
    dimensions = AspectRatios.video_size(plan["aspectRatio"])
    prompt = [plan["brief"], shot && shot["visual"], "请修复以下画面问题：#{issue['reason']}"].compact.join("\n")
    request = { "prompt" => prompt, "duration" => seconds.ceil.clamp(4, 15),
      "requestID" => "#{@context.job_id}/retake/#{@meter.retakes}" }.merge(dimensions)
    result = @videos.generate(request, review_only: true)
    job = result["job"]
    @jobs << job["id"] if job
    raise ArgumentError, "重拍未能提交。" unless result["ok"] && job
    @meter.await_video(@videos, job)
  end

  def deliver
    winner = @best.fetch(:record)
    @meter.phase(winner["version"], "package", 0.99)
    accepted = winner["accepted"] && %w[accepted technical].include?(@stop)
    report = { "limits" => @options.slice("maxCalls", "maxRounds", "maxRetakes", "deadline", "budgetCny", "callCny", "retakeCny"),
      "mode" => @options["mode"], "selected" => winner["version"], "accepted" => accepted,
      "stop" => @stop, "error" => @error, "calls" => @meter.calls, "retakes" => @meter.retakes,
      "estimatedCny" => @options["callCny"] && @meter.estimate, "videoIDs" => @jobs, "versions" => @versions }
    path = @best.fetch(:path)
    result = { "review" => report, "outputPath" => path }
    result["plan"] = @best.fetch(:plan) unless @raw
    report_path = File.join(@output, "#{@name}.json")
    File.write(report_path, JSON.pretty_generate(report))
    result["reportPath"] = report_path
    @mirror.call(report_path, File.basename(report_path))
    files = { "mp4" => path }
    unless @raw
      archive = File.join(@output, "#{@name}.zip")
      begin
        StudioDelivery.reviewed(@cache, path, @best[:parts], @best[:plan], @assets, report, archive)
        @mirror.call(archive, File.basename(archive))
        files["zip"] = result["archivePath"] = archive
      rescue StandardError => e
        warn "Studio review archive failed (#{e.class})"
        result["archiveFailed"] = true
      end
    end
    return { "canceled" => true } if @context.canceled?
    if accepted && !@options["inspectOnly"] && (!@options["deadline"] || Time.now < Time.iso8601(@options["deadline"]))
      result.merge!(StudioOSS.new.publish(files))
    end
    result
  end
end
