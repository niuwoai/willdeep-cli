# frozen_string_literal: true

require_relative "../verify"

# Both executables are real Desktop sidecars. Only the model runs on a fixture.
class RuntimeHandoff
  POLL_WINDOW = 6
  MARKER = "Handoff fixture completed."

  def initialize(old, target, checks)
    @old, @target, @checks = old, target, checks
  end

  def run(root, busy:)
    @provider = InteractionProvider.new
    @env = configure(root, @provider)
    @state = File.join(@env.fetch("WILLDEEP_HOME"), "runtime", "daemon.json")
    connect(@old)
    @original = daemon
    @old_version = versions.fetch("runtime_version")
    require_evidence(@old_version == versions.fetch("desktop_version"), "Invalid baseline Runtime")
    submit(root) if busy
    @service.close
    @reader&.join(5)
    connect(@target)
    @version = until_found("desktop metadata") { available_versions&.fetch("desktop_version") }
    require_evidence(@old_version != @version, "Pass two different versions")
    complete_task if busy
    verify_replacement
    return unless busy

    verify_history
    verify_new_turn
    verify_reconnect
  ensure
    @service&.close
    @provider&.close
    system(@env, @target, "daemon", "stop", out: File::NULL, err: File::NULL) if @env
  end

  private

  def connect(binary)
    @service = DesktopService.new(@env, binary)
    @service.authorize
  end

  def daemon
    JSON.parse(File.read(@state)).slice("pid", "version")
  end

  def versions
    json_response(@service, :get, "/api/desktop/runtime")
  end

  def available_versions
    response = @service.request(:get, "/api/desktop/runtime")
    JSON.parse(response.body) if response.code == "200"
  end

  def submit(root)
    @workspace = workspace_fixture(root)
    register_project(@service, @workspace)
    json_response(@service, :post, "/api/workspaces/approval-mode", body: { path: @workspace, approval_mode: "strict" })
    stream, @reader = @service.stream(:post, "/api/chat/stream", {
      workspace: @workspace, prompt: "Create the approved fixture note, then verify it with ruby test.",
      request_id: SecureRandom.uuid, language: "en"
    })
    @submitted = event(stream, "submitted")
    @session = @submitted.fetch("session_id")
    until_found("initial model request") { @provider.requests.first }
  end

  def expect_original(stage)
    sleep POLL_WINDOW
    require_evidence(daemon == @original && versions.fetch("runtime_version") == @old_version,
                     "Runtime changed during #{stage}")
    @checks << "#{stage}时保留原进程 #{@original.fetch('pid')}"
  end

  def complete_task
    # Two windows may race to schedule the same handoff.
    second = DesktopService.new(@env, @target)
    second.close
    expect_original("任务执行")
    @provider.tool(0, "create_file", { path: "fixture-note.txt", content: "Desktop approved text\n" })
    activity = query("/api/runtime/activity", workspace: @workspace, session: @session)
    gate = until_found("pending approval") do
      json_response(@service, :get, activity).fetch("gates").find { |item| item["kind"] == "approval" }
    end
    expect_original("等待审批")
    require_evidence(!File.exist?(File.join(@workspace, "fixture-note.txt")), "Wrote before approval")
    resume = query("/api/sessions/#{@session}/stream", after: @submitted.fetch("cursor"), language: "en")
    stream, reader = @service.stream(:get, resume)
    require_evidence(event(stream, "resumed").fetch("turn_id") == @submitted.fetch("turn_id"), "Turn changed")
    allow_once(@service, gate, @workspace, @session)
    until_found("model request after approval") { @provider.requests[1] }
    verify_approved_file(@service, @provider, activity, gate, @workspace, @session, request_index: 1)
    @provider.delta(2, MARKER)
    @provider.finish(2)
    event(stream, "completed")
    reader.join(5)
    @checks << "原任务按游标续接，批准后执行完成"
  end

  def verify_replacement
    @replacement = until_found("automatic Runtime replacement") do
      next unless File.exist?(@state) && available_versions&.fetch("runtime_version") == @version

      current = daemon
      current if current.fetch("version") == @version && current.fetch("pid") != @original.fetch("pid")
    rescue Errno::ENOENT
      nil # Between draining the old daemon and publishing the new state.
    end
    @checks << "#{@old_version} → #{@version}，进程 #{@original.fetch('pid')} → #{@replacement.fetch('pid')}"
  end

  def verify_history
    detail = json_response(@service, :get, "/api/sessions/#{@session}")
    require_evidence(JSON.generate(detail.fetch("messages")).include?(MARKER), "Lost reply")
    require_evidence(File.read(File.join(@workspace, "fixture-note.txt")) == "Desktop approved text\n", "Wrong output")
    require_evidence(@provider.requests.length == 3, "Unexpected model replay")
    @checks << "交接后保留历史和文件，模型请求未重复"
  end

  def verify_new_turn
    stream, reader = @service.stream(:post, "/api/chat/stream", {
      workspace: @workspace, prompt: "Reply with ready.", request_id: SecureRandom.uuid, language: "en"
    })
    event(stream, "submitted")
    until_found("first request on replacement Runtime") { @provider.requests[3] }
    @provider.delta(3, "Ready.")
    @provider.finish(3)
    event(stream, "completed")
    reader.join(5)
    require_evidence(daemon == @replacement, "Replacement changed during the next turn")
    @checks << "原窗口在新版 Runtime 上成功执行下一条任务"
  end

  def verify_reconnect
    @service.close
    connect(@old)
    sleep POLL_WINDOW
    require_evidence(daemon == @replacement && versions.fetch("runtime_version") == @version, "Unexpected downgrade")
    @checks << "多窗口触发后只交接一次，旧客户端仍可重连"
  end
end

if $PROGRAM_NAME == __FILE__
  old, target = [0, 1].map { |index| File.realpath(ARGV.fetch(index)) }
  output = File.expand_path(ARGV.fetch(2, "../../.build/desktop/verification"), __dir__)
  FileUtils.mkdir_p(output)
  checks = []
  failure = nil
  begin
    [true, false].each do |busy|
      Dir.mktmpdir("wd-ho-", "/tmp") do |root|
        RuntimeHandoff.new(old, target, checks).run(File.realpath(root), busy: busy)
      end
    end
  rescue StandardError => error
    failure = error.class.name
    raise
  ensure
    lines = ["# WillDeep Desktop Runtime 升级验收", "", *checks.map { |label| "- 通过 · #{label}" }]
    lines << "- 失败 · #{failure}" if failure
    result = { passed: failure.nil?, checks: checks, failure: failure }
    File.write(File.join(output, "handoff.json"), JSON.pretty_generate(result) + "\n")
    File.write(File.join(output, "handoff.md"), lines.join("\n") + "\n")
    puts lines
  end
end
