#!/usr/bin/env ruby
# frozen_string_literal: true

# Real PTY + private Runtime. A blocked owned job keeps the finalized paragraph live.
require 'tmpdir'
require_relative 'test/support/tui_tool_visuals_support'

module FinalizedReplyAcceptance
  A = ToolVisualAcceptance
  BODY = "FINALIZED_BODY_READY\n\nSecond paragraph with **bold** and `inline`."
  END_MARKER = 'FINALIZED_TURN_COMPLETE'
  TRACE_STAGES = %w[local_provider_discovery config_load builtin_plugins session_startup splash_screen harness_build finished].freeze
  module_function

  def startup_records(raw)
    raw.scan(/\{[^{}\r\n]*\}/).each_with_object([]) do |candidate, records|
      next unless candidate.include?('"schema":"willdeep.preparation.v1"')
      record = JSON.parse(candidate)
      next unless record['component'] == 'cli_startup'
      A.assert(record.keys.sort == %w[component elapsed_ms schema stage total_ms], 'unexpected startup diagnostic fields')
      records << record
    end
  end

  def body_color(screen, marker)
    y = A.chat_lines(screen).index { |line| line.include?(marker) }
    A.assert(y, "missing visible body: #{marker}")
    x = screen.fetch('lines').fetch(y).index(marker)
    cell = screen.fetch('cells').find { |entry| entry.fetch('y') == y && entry.fetch('x') == x }
    A.assert(cell, "missing color cell: #{marker}")
    cell.slice('fg', 'fg_rgb', 'dim')
  end

  def run_mode(binary, root, output, mode)
    directory = File.join(output, mode)
    FileUtils.mkdir_p(directory, mode: 0o700)
    environment = A.environment(File.join(root, mode))
    trace_enabled = mode == 'full'
    environment['WILLDEEP_TRACE_PREPARATION'] = trace_enabled ? '1' : '0'
    workspace = File.join(root, mode, 'workspace')
    FileUtils.mkdir_p(workspace, mode: 0o700)
    provider, tui, gate, config, started = nil, nil, nil, nil, false
    result = {mode: mode, passed: false, checks: [], cleanup_errors: []}
    begin
      provider = ToolVisualProvider.new
      config, session = A.configure(environment, workspace, mode, provider)
      result[:version] = interaction_command(environment, binary, '--version').strip
      started = true
      interaction_command(environment, binary, '--config', config, 'daemon', 'start')
      A.api(environment, binary, config, 'workspace.register', root: workspace, name: 'Private finalized reply acceptance', access: 'full_access')
      A.api(environment, binary, config, 'workspace.set_approval_mode', root: workspace, approval_mode: 'full_access', confirm_full_access: true)
      tui = ToolVisualPty.new(binary, environment, config, workspace, session)
      tui.wait('resumed private session') { |screen| A.chat(screen).include?('TOOL_VISUALS_READY') }
      startup = startup_records(tui.raw)
      A.assert(provider.requests.empty?, 'model request started before startup check')
      A.assert(startup.map { |record| record.fetch('stage') } == (trace_enabled ? TRACE_STAGES : []), 'startup boundary or disabled switch is incorrect')
      result[:startup_trace] = startup
      result[:checks] << (trace_enabled ? 'startup finishes before the first model request' : 'disabled tracing emits no diagnostics')
      color = body_color(tui.screen, 'TOOL_VISUALS_READY')
      prefix = A.chat_lines(tui.screen).find { |line| line.include?('TOOL_VISUALS_READY') }.split('TOOL_VISUALS_READY', 2).first
      A.submit(tui, provider, 'CHECK_FINALIZED_REPLY', 1)
      gate = ToolVisualCommandGate.new(workspace, 'finalized')
      A.tool(tui, provider, 0, 'finalized-background', 'run_command', command: gate.command, run_in_background: true)
      tui.wait('owned command started') { File.exist?(gate.started) }
      provider.delta(1, BODY)
      provider.finish(1)
      tui.wait('finalized paragraph during background wait') do |screen|
        A.chat(screen).include?('FINALIZED_BODY_READY') && screen.fetch('lines').any? { |line| line.include?('Background running') }
      end
      A.assert(!File.exist?(gate.finished), 'background job ended before the paragraph check')
      A.assert(body_color(tui.screen, 'FINALIZED_BODY_READY') == color, 'finalized body has a nonstandard color')
      rows = A.chat_lines(tui.screen)
      first = rows.find { |line| line.include?('FINALIZED_BODY_READY') }
      A.assert(first.rstrip.delete_suffix('│').rstrip == "#{prefix}FINALIZED_BODY_READY".rstrip, 'finalized body still has spinner or timer decorations')
      A.assert(rows.any? { |line| line.include?('Second paragraph with bold and inline.') }, 'Markdown or paragraph breaks were lost')
      tui.snapshot(directory, '01-finalized-background-wait')
      result[:checks].concat(['normal body color before background completion', 'Markdown and paragraph breaks without spinner or timer', 'background status remains in footer'])
      tui.resize(80, 70)
      tui.wait('normal body after resize') { |screen| A.chat(screen).include?('FINALIZED_BODY_READY') }
      A.assert(body_color(tui.screen, 'FINALIZED_BODY_READY') == color, 'resize changed the finalized body color')
      tui.snapshot(directory, '02-narrow-background-wait')
      result[:checks] << 'normal color survives terminal resize'
      gate.release
      A.request(tui, provider, 3)
      provider.delta(2, END_MARKER)
      provider.finish(2)
      tui.wait('terminal turn completion') do |screen|
        A.chat(screen).include?(END_MARKER) && A.chat(screen).include?('turn finished') && screen.fetch('lines').none? { |line| line.include?('Background running') }
      end
      A.assert(A.chat(tui.screen).scan('FINALIZED_BODY_READY').length == 1, 'finalized paragraph was duplicated')
      A.assert(body_color(tui.screen, 'FINALIZED_BODY_READY') == color, 'committing the paragraph changed its color')
      A.assert(startup_records(tui.raw) == startup, 'conversation extended the startup trace')
      tui.snapshot(directory, '03-turn-completed')
      provider.assert_healthy!
      result[:checks].concat(['conversation does not extend startup timing', 'completion clears background status and commits the paragraph once'])
      result[:passed] = true
    rescue StandardError, Interrupt => error
      result[:error] = "#{error.class}: #{error.message}"
    ensure
      actions = [
        ['capture last frame', -> { tui.snapshot(directory, 'last-frame') if tui&.screen }],
        ['release owned job', -> { gate&.release }], ['close PTY', -> { tui&.close }],
        ['stop private Runtime', -> { interaction_command(environment, binary, '--config', config, 'daemon', 'stop') if started }],
        ['close Provider', -> { provider&.close }]
      ]
      actions.each do |name, action|
        action.call
      rescue StandardError => error
        result[:cleanup_errors] << "#{name}: #{error.class}: #{error.message}"
      end
      result[:passed] &&= result[:cleanup_errors].empty?
    end
    puts "#{mode}: #{result[:passed] ? 'PASS' : 'FAIL'} (#{result[:checks].length} checks)"
    result
  end

  def run(binary, output)
    raise 'output directory must be new or empty' if File.exist?(output) && (!File.directory?(output) || !Dir.empty?(output))
    FileUtils.mkdir_p(output, mode: 0o700)
    root = Dir.mktmpdir('wd-finalized-reply-')
    digest = Digest::SHA256.file(binary).hexdigest
    modes = %w[full compact].map { |mode| run_mode(binary, root, output, mode) }
    unchanged = Digest::SHA256.file(binary).hexdigest == digest
    passed = modes.all? { |mode| mode[:passed] } && unchanged
    report = {passed: passed, binary_sha256: digest, binary_unchanged: unchanged, real_model_requests: false, modes: modes, fixture_root: passed ? nil : root}
    File.write(File.join(output, 'report.json'), JSON.pretty_generate(report))
    lines = modes.flat_map { |mode| ["## #{mode[:mode]}: #{mode[:passed] ? 'PASS' : 'FAIL'}", '', *mode[:checks].map { |check| "- #{check}" }, *(mode[:error] ? ["- Error: #{mode[:error]}"] : []), *mode[:cleanup_errors].map { |error| "- Cleanup: #{error}" }, ''] }
    File.write(File.join(output, 'report.md'), ['# TUI 完整段落真实终端验收', '', "结果：#{passed ? 'PASS' : 'FAIL'}。#{modes.first[:version]}", '', '私有 Runtime、模拟 Provider、真实 PTY 和逐格 VT 颜色解码。未使用真实模型或用户运行时。', '', *lines].join("\n"))
    FileUtils.remove_entry(root) if passed
    passed
  end
end

if $PROGRAM_NAME == __FILE__
  exit(FinalizedReplyAcceptance.run(File.realpath(ARGV.fetch(0)), File.expand_path(ARGV.fetch(1))) ? 0 : 1)
end
