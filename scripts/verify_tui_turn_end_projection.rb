#!/usr/bin/env ruby
# frozen_string_literal: true

# Real Runtime + PTY acceptance for turn-end projection; no real model, user
# HOME, clipboard or Git. Usage:
#   ruby scripts/verify_tui_turn_end_projection.rb BINARY OUTPUT_DIRECTORY
# OUTPUT_DIRECTORY must be new or empty. Failed fixtures/evidence are retained.
require 'tmpdir'
require_relative 'test/support/tui_tool_visuals_support'

class TurnEndProjectionRun
  A = ToolVisualAcceptance
  FILE = 'turn-end-projection.txt'
  STEPS = 5
  REPLY_INDEX = STEPS + 1
  LINES = %w[TURN_END_FIRST_LINE TURN_END_MIDDLE_LINE TURN_END_LAST_LINE].freeze

  def initialize(binary, output)
    @binary, @output = binary, output
    @root = Dir.mktmpdir('wd-tui-turn-end-')
    @report = {passed: false, checks: [], errors: [], cleanup: [],
      binary: binary, binary_sha256_before: Digest::SHA256.file(binary).hexdigest,
      fixture_root: @root, real_model_requests: false, layouts: %w[full compact],
      version: nil,
      scope: 'real Runtime/full+compact PTY; alternating progress, committed edit, /version during a live reply, automatic fold, /tools, click-to-reopen, resume and nonzero exit',
      isolation: 'Private HOME/WILLDEEP_HOME/XDG/temp/workspace; allowlisted child environment; synthetic loopback Provider; OSC52 captured in owned PTY.',
      boundary: 'Synthetic loopback Provider only; no real model or user Runtime. Session-switch, failed-send and manual-expansion persistence are covered by Rust native regressions, not this PTY.'}
  end

  def run
    begin
      %w[full compact].each { |mode| run_mode(mode) }
    rescue StandardError, Interrupt => error
      @report[:errors] << "#{error.class}: #{error.message}"
    ensure
      begin
        @report[:binary_sha256_after] = Digest::SHA256.file(@binary).hexdigest
        unchanged = @report[:binary_sha256_after] == @report[:binary_sha256_before]
        @report[:checks] << {mode: 'binary', name: 'binary SHA256 unchanged', passed: unchanged}
        @report[:errors] << 'binary changed during acceptance' unless unchanged
      rescue StandardError => error
        @report[:errors] << "binary SHA256 after acceptance: #{error.class}: #{error.message}"
      end
      @report[:passed] = @report[:errors].empty? && @report[:checks].all? { |check| check[:passed] } &&
        @report[:cleanup].all? { |item| item[:passed] }
      @report[:checks_passed] = @report[:checks].count { |check| check[:passed] }
      @report[:fixture_retained] = !@report[:passed]
      if @report[:passed]
        begin
          FileUtils.remove_entry(@root)
        rescue StandardError => error
          @report[:passed] = false
          @report[:fixture_retained] = true
          @report[:errors] << "remove private fixture: #{error.class}: #{error.message}"
        end
      end
      write_reports
      puts "TUI turn-end projection: #{@report[:passed] ? 'PASS' : 'FAIL'}; #{@report[:checks_passed]} checks passed"
      puts "Report: #{File.join(@output, 'turn-end-projection.json')}"
      warn "Failed fixture retained: #{@root}" unless @report[:passed]
    end
    @report[:passed]
  end

  private

  def check(mode, name)
    detail = yield
    @report[:checks] << {mode: mode, name: name, passed: true, evidence: detail}
    puts "#{mode}: #{name}: PASS"
    detail
  rescue StandardError => error
    @report[:checks] << {mode: mode, name: name, passed: false, error: "#{error.class}: #{error.message}"}
    raise
  end

  def snapshot(tui, directory, name)
    tui.snapshot(directory, name)
    {screen: File.join(directory, "#{name}.json"), ansi: File.join(directory, "#{name}.ansi"),
      application_frame: tui.screen.fetch('application_frame')}
  end

  def wait_diff(tui)
    tui.wait("committed diff for #{FILE}", seconds: A::WAIT_SECONDS) do |screen|
      A.chat(screen).match?(/#{Regexp.escape(FILE)}\s+\+#{LINES.length}\s+[−-]0(?!\d)/) &&
        A.chat(screen).include?("+#{LINES.last}")
    end
  end

  def diff_rows
    LINES.each_with_index.map do |line, index|
      {old: nil, new: index + 1, body: "+#{line}", color: :green}
    end
  end

  def run_mode(mode)
    directory = File.join(@output, mode)
    FileUtils.mkdir_p(directory, mode: 0o700)
    private_root = File.join(@root, mode)
    environment = A.environment(private_root)
    workspace = File.join(private_root, 'workspace')
    FileUtils.mkdir_p(workspace, mode: 0o700)
    provider, tui, config, started_runtime = nil, nil, nil, false
    provider = ToolVisualProvider.new
    config, session = A.configure(environment, workspace, mode, provider)
    @report[:version] = interaction_command(environment, @binary, '--version').strip
    started_runtime = true
    interaction_command(environment, @binary, '--config', config, 'daemon', 'start')
    A.api(environment, @binary, config, 'workspace.register', root: workspace,
      name: 'Private TUI turn-end acceptance', access: 'full_access')
    A.api(environment, @binary, config, 'workspace.set_approval_mode', root: workspace,
      approval_mode: 'full_access', confirm_full_access: true)
    tui = ToolVisualPty.new(@binary, environment, config, workspace, session)
    tui.wait('private resumed session') { |screen| A.chat(screen).include?('TOOL_VISUALS_READY') }

    A.submit(tui, provider, 'TURN_END_PROJECTION_REQUEST', 1)
    check(mode, 'alternating narration and reads show only the newest step') do
      STEPS.times do |index|
        path = "step-#{index}.txt"
        File.write(File.join(workspace, path), "SAMPLE_#{index}\n", perm: 0o600)
        # read_file has no public path summary. Wait for this distinct streamed
        # note first so a previous read's identical receipt cannot pass the wait.
        note = "PHASE_NOTE_#{index}"
        provider.delta(index, "#{note}\n")
        tui.wait("streaming phase #{index}") { |screen| A.chat(screen).include?(note) }
        result = A.tool(tui, provider, index, "read-#{index}", 'read_file', path: path)
        A.assert(result.include?("SAMPLE_#{index}"), 'missing file contents in tool receipt')
        tui.wait("latest read #{index}") do |screen|
          chat = A.chat(screen)
          chat.include?('✓ read_file') && !chat.include?(note)
        end
        chat = A.chat(tui.screen)
        A.assert(!chat.include?('PHASE_NOTE_') && chat.scan('✓ read_file').length == 1, 'previous progress is still visible')
        A.assert(!chat.include?(path), 'read_file exposed a private path')
      end
      snapshot(tui, directory, '00-latest-step')
    end
    receipt = A.tool(tui, provider, STEPS, 'turn-end-create', 'create_file', path: FILE, content: LINES.join("\n") + "\n")
    A.assert(JSON.parse(receipt).fetch('status') == 'created', 'create_file did not return a committed receipt')
    A.assert(File.read(File.join(workspace, FILE)) == LINES.join("\n") + "\n", 'create_file disk bytes differ')

    check(mode, 'committed edit diff is visible while the turn is still running') do
      wait_diff(tui)
      A.assert_diff(tui.screen, FILE, added: LINES.length, removed: 0, rows: diff_rows)
      A.assert(provider.requests.length == REPLY_INDEX + 1, "turn started an unexpected extra Provider request: #{provider.requests.length}")
      snapshot(tui, directory, '01-running-diff')
    end

    check(mode, '/version shows both versions after one Enter during a live reply') do
      tui.paste('/tools')
      tui.write("\r")
      tui.wait('expanded progress') { |screen| A.chat(screen).include?('tool-call rows expanded') && A.chat(screen).include?('PHASE_NOTE_0') }
      tui.paste('/tools')
      tui.write("\r")
      tui.wait('latest notice stays visible and earlier steps are hidden') do |screen|
        A.chat(screen).include?('Tool-call rows folded') && !A.chat(screen).include?('PHASE_NOTE_')
      end
      provider.delta(REPLY_INDEX, "TURN_END_STREAMING_REPLY\n")
      tui.wait('model reply is streaming') { |screen| A.chat(screen).include?('TURN_END_STREAMING_REPLY') }
      tui.paste('/version')
      tui.wait('exact /version suggestion is visible') do |screen|
        screen.fetch('lines').any? { |line| line.include?('/version') && line.include?('Runtime') }
      end
      tui.write("\r")
      version = @report.fetch(:version).split.last
      tui.wait('CLI and Runtime versions in chat', seconds: 5) do |screen|
        A.chat(screen).include?("CLI #{version} · Runtime #{version}")
      end
      A.assert(A.chat(tui.screen).include?('2 system messages'), 'prior /tools notices did not fold after /version')
      A.assert(provider.requests.length == REPLY_INDEX + 1, '/version triggered a Provider request')
      A.assert(!A.chat(tui.screen).include?('turn finished'), '/version appeared only after the turn finished')
      snapshot(tui, directory, '02-version-during-reply')
    end

    provider.delta(REPLY_INDEX, "TURN_END_FINAL_ANSWER\n")
    provider.finish(REPLY_INDEX)
    check(mode, 'the final result hides the intermediate diff and receipt') do
      tui.wait('turn finished without the diff', seconds: A::WAIT_SECONDS) do |screen|
        chat = A.chat(screen)
        chat.include?('TURN_END_FINAL_ANSWER') && chat.include?('turn finished') &&
          !chat.include?("+#{LINES.first}") && !chat.include?(FILE)
      end
      chat = A.chat(tui.screen)
      A.assert(!chat.include?("+#{LINES.last}"), 'committed diff survived the final result')
      A.assert(!A.chat_lines(tui.screen).any? { |line| line.include?(FILE) }, 'diff file summary survived the final result')
      A.assert(chat.scan('TURN_END_STREAMING_REPLY').length == 1 && chat.scan('TURN_END_FINAL_ANSWER').length == 1,
        'the complete answer must be visible exactly once')
      A.assert(!chat.match?(/PHASE_NOTE_|read_file|create_file|tool calls folded/), 'progress survived the concise final result')
      A.assert(provider.requests.length == REPLY_INDEX + 1, 'final result triggered an unexpected Provider request')
      snapshot(tui, directory, '03-after-final-result')
    end

    check(mode, '/tools restores the receipt and clicking it reopens the committed diff') do
      tui.paste('/tools')
      tui.write("\r")
      tui.wait('original tool receipt') { |screen| A.chat(screen).include?('✓ create_file') }
      chat = A.chat(tui.screen)
      A.assert(chat.scan('✓ read_file').length == STEPS, 'missing original read receipts')
      STEPS.times { |index| A.assert(chat.include?("PHASE_NOTE_#{index}"), "missing original phase #{index}") }
      row = A.chat_lines(tui.screen).index { |line| line.include?('✓ create_file') }
      A.assert(row, 'retained create_file row is outside the captured chat')
      tui.click(4, row)
      wait_diff(tui)
      A.assert_diff(tui.screen, FILE, added: LINES.length, removed: 0, rows: diff_rows)
      A.assert(provider.requests.length == REPLY_INDEX + 1, 'reopening the diff triggered a Provider request')
      snapshot(tui, directory, '04-reopened-diff')
    end

    check(mode, 'a fresh TUI resumes the complete answer with the original steps folded') do
      tui.close
      tui = nil
      tui = ToolVisualPty.new(@binary, environment, config, workspace, session)
      tui.wait('resumed answer') { |screen| A.chat(screen).include?('TURN_END_FINAL_ANSWER') }
      chat = A.chat(tui.screen)
      A.assert(chat.include?('TURN_END_PROJECTION_REQUEST') && chat.include?('TURN_END_STREAMING_REPLY'), 'missing original request or reply')
      A.assert(!chat.match?(/PHASE_NOTE_|read_file|create_file|tool calls folded/), 'completed progress returned on resume')
      resumed = snapshot(tui, directory, '05-resumed')
      tui.paste('/tools')
      tui.write("\r")
      tui.wait('resumed history expands') { |screen| A.chat(screen).include?('✓ create_file') }
      A.assert(A.chat(tui.screen).scan('✓ read_file').length == STEPS, 'missing original reads after resume')
      A.assert(provider.requests.length == REPLY_INDEX + 1, 'resume triggered a Provider request')
      resumed
    end

    check(mode, 'nonzero exit stays visible after a final answer and after resuming') do
      tui.paste('/tools')
      tui.write("\r")
      tui.wait('back to concise history') { |screen| !A.chat(screen).include?('✓ create_file') }
      index = REPLY_INDEX + 1
      A.submit(tui, provider, 'CHECK_EXIT_STATUS', index + 1)
      receipt = A.tool(tui, provider, index, 'failed-command', 'run_command',
        command: 'exit 7', label: 'Check exit status', run_in_background: false)
      A.assert(receipt.start_with?("exit_code: 7\n"), 'expected an actual nonzero process exit')
      tui.wait('live failed command') { |screen| A.chat(screen).include?('✗ run_command') }
      provider.delta(index + 1, "EXIT_STATUS_REPORTED\n")
      provider.finish(index + 1)
      tui.wait('answer after failed command') do |screen|
        A.chat(screen).include?('EXIT_STATUS_REPORTED') && A.chat(screen).include?('turn finished')
      end
      A.assert(A.chat(tui.screen).include?('✗ run_command'), 'failed command disappeared with the answer')
      snapshot(tui, directory, '06-command-failed')
      tui.close
      tui = nil
      tui = ToolVisualPty.new(@binary, environment, config, workspace, session)
      tui.wait('resumed exit status') { |screen| A.chat(screen).include?('EXIT_STATUS_REPORTED') }
      chat = A.chat(tui.screen)
      A.assert(chat.include?('✗ run_command') && !chat.include?('✓ run_command'), 'replayed a failure as success')
      A.assert(!chat.include?('PHASE_NOTE_'), 'prior successful progress returned')
      A.assert(provider.requests.length == index + 2, 'unexpected Provider request after failed command')
      snapshot(tui, directory, '07-resumed-command-failed')
    end
  rescue StandardError => error
    @report[:errors] << "#{mode}: #{error.class}: #{error.message}"
    warn "#{mode}: FAIL: #{error.message}"
  ensure
    actions = [
      ['capture last frame', -> { snapshot(tui, directory, 'last-frame') if tui&.screen }],
      ['save private Provider request evidence', -> { File.write(File.join(directory, 'provider-requests.json'), JSON.pretty_generate(provider.evidence)) if provider }],
      ['close owned PTY/VT decoder', -> { tui&.close }],
      ['stop only private Runtime', -> { interaction_command(environment, @binary, '--config', config, 'daemon', 'stop') if started_runtime }],
      ['close owned loopback Provider', -> { provider&.close }]
    ]
    actions.each do |name, action|
      action.call
      @report[:cleanup] << {mode: mode, action: name, passed: true}
    rescue StandardError => error
      @report[:cleanup] << {mode: mode, action: name, passed: false, error: "#{error.class}: #{error.message}"}
      @report[:errors] << "#{mode} cleanup #{name}: #{error.class}: #{error.message}"
    end
  end

  def write_reports
    File.write(File.join(@output, 'turn-end-projection.json'), JSON.pretty_generate(@report))
    rows = @report[:checks].map { |item| "| #{item[:mode]} | #{item[:name]} | #{item[:passed] ? 'PASS' : 'FAIL'} |" }
    failures = @report[:errors].map { |error| "- #{error.gsub(/\s+/, ' ')}" }.join("\n")
    File.write(File.join(@output, 'turn-end-projection.md'), <<~REPORT)
      # TUI 轮次收尾投影真实 PTY 验收

      版本：#{@report[:version] || '未取得'}。结果：#{@report[:passed] ? 'PASS' : 'FAIL'}；通过 #{@report[:checks_passed]} 项检查。

      | 布局 | 检查 | 结果 |
      |---|---|---|
      #{rows.join("\n")}

      Binary：#{@binary}

      SHA256 前：#{@report[:binary_sha256_before]}

      SHA256 后：#{@report[:binary_sha256_after] || '未取得'}

      取证：full/compact 目录保留运行中、版本回执、最终结果后和点击重开的原始 ANSI、屏幕 JSON（含逐格颜色）与私有 Provider 请求。

      隔离：#{@report[:isolation]}

      边界：#{@report[:boundary]}

      私有夹具：#{@report[:fixture_retained] ? "失败保留于 #{@root}" : '成功后已清理'}。Runtime 清理详情见 JSON 的 cleanup。

      #{failures.empty? ? '无失败项。' : failures}
    REPORT
  end
end

if $PROGRAM_NAME == __FILE__
  unless ARGV.length == 2
    warn 'Usage: ruby scripts/verify_tui_turn_end_projection.rb BINARY OUTPUT_DIRECTORY'
    exit 64
  end
  binary = File.realpath(ARGV.fetch(0))
  raise 'BINARY must be an executable file' unless File.file?(binary) && File.executable?(binary)
  output = File.expand_path(ARGV.fetch(1))
  raise 'OUTPUT_DIRECTORY must be new or empty' if File.exist?(output) && (!File.directory?(output) || !Dir.empty?(output))
  FileUtils.mkdir_p(output, mode: 0o700)
  exit(TurnEndProjectionRun.new(binary, output).run ? 0 : 1)
end
