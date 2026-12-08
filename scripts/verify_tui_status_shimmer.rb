#!/usr/bin/env ruby
# frozen_string_literal: true

# Real PTY + private Runtime. The provider never answers, so the footer stays in
# "Waiting for model"; a second scenario holds an owned run_command job open.
# Usage: ruby scripts/verify_tui_status_shimmer.rb BINARY NEW_OUTPUT_DIRECTORY
require 'tmpdir'
require_relative 'test/support/tui_tool_visuals_support'

module StatusShimmerAcceptance
  A = ToolVisualAcceptance
  BODY_MARKERS = ['Waiting for model', 'Preparing request', 'Running tool'].freeze
  module_function

  # The Activity pane repeats the phase text in full layout; the animated row is
  # the footer, which is the last row containing it.
  def footer(screen)
    lines = screen.fetch('lines')
    y = lines.each_index.select { |index| BODY_MARKERS.any? { |marker| lines[index].include?(marker) } }.last
    A.assert(y, 'working status row is not visible')
    bright = screen.fetch('cells')
      .select { |cell| cell.fetch('y') == y && [11, 14].include?(cell.fetch('fg')) && !cell.fetch('text').strip.empty? }
      .map { |cell| cell.fetch('x') }
    {text: lines.fetch(y), y: y, bright: bright}
  end

  def sample(tui)
    frames = []
    4.times do
      tui.pump(0.14)
      frames << footer(tui.screen)
    end
    frames
  end

  # The elapsed timer and spinner legitimately change; only wording must stay put.
  def stable_text(line)
    line.gsub(/[◐◓◑◒0-9.]+/, '').gsub(/\s+/, ' ')
  end

  def assert_moves(frames, scenario, directory)
    texts = frames.map { |frame| stable_text(frame[:text]) }.uniq
    A.assert(texts.length == 1, "#{scenario}: footer wording changed while awaiting: #{texts.inspect}")
    lit = frames.select { |frame| frame[:bright].any? }
    A.assert(lit.length >= 2, "#{scenario}: highlight never appeared in four frames")
    positions = lit.map { |frame| frame[:bright].join(',') }.uniq
    A.assert(positions.length > 1, "#{scenario}: highlight did not travel: #{positions.inspect}")
  end

  def run_mode(binary, root, output, mode)
    directory = File.join(output, mode)
    FileUtils.mkdir_p(directory, mode: 0o700)
    environment = A.environment(File.join(root, mode))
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
      A.api(environment, binary, config, 'workspace.register', root: workspace, name: 'Private status shimmer acceptance', access: 'full_access')
      A.api(environment, binary, config, 'workspace.set_approval_mode', root: workspace, approval_mode: 'full_access', confirm_full_access: true)
      tui = ToolVisualPty.new(binary, environment, config, workspace, session)
      tui.wait('resumed private session') { |screen| A.chat(screen).include?('TOOL_VISUALS_READY') }

      # 1. Provider request stays open: "Waiting for model" animates.
      A.submit(tui, provider, 'SHIMMER_WAITING_REQUEST', 1)
      tui.wait('waiting for model') { |screen| screen.fetch('lines').any? { |line| line.include?('Waiting for model') } }
      before = tui.frame_serial
      frames = sample(tui)
      assert_moves(frames, 'waiting for model', directory)
      A.assert(tui.frame_serial - before >= 2, 'animation did not emit extra frames within a second')
      tui.snapshot(directory, '01-waiting-model')
      result[:checks].concat(['waiting for model highlights travel across the phase text', 'footer wording is unchanged while the highlight moves', 'visual frames are emitted faster than the 1s refresh'])

      # 2. A foreground owned command keeps the tool phase visible while it runs.
      gate = ToolVisualCommandGate.new(workspace, 'shimmer')
      tui.wait('owned command starts', seconds: A::WAIT_SECONDS) do |screen|
        A.chat(screen).include?('SHIMMER_REPLY_READY') || screen.fetch('lines').any? { |line| line.include?('Waiting for model') }
      end
      provider.tool(0, id: 'shimmer-foreground', name: 'run_command', arguments: {command: gate.command})
      tui.wait('owned command started') { File.exist?(gate.started) }
      tui.wait('running tool footer') { |screen| screen.fetch('lines').any? { |line| line.include?('Running tool') } }
      assert_moves(sample(tui), 'running tool', directory)
      tui.snapshot(directory, '02-running-tool')
      result[:checks] << 'running tool highlights travel across the phase text'

      # 3. Human gate and finish: no highlight, static footer.
      gate.release
      A.request(tui, provider, 2)
      provider.delta(1, 'SHIMMER_REPLY_READY')
      provider.finish(1)
      tui.wait('turn finished') { |screen| A.chat(screen).include?('turn finished') }
      tui.pump(0.2)
      idle = tui.screen
      A.assert(idle.fetch('lines').none? { |line| BODY_MARKERS.any? { |m| line.include?(m) } }, 'idle footer still claims work')
      A.assert(idle.fetch('cells').none? { |cell| [11, 14].include?(cell.fetch('fg')) && !cell.fetch('text').strip.empty? && cell.fetch('y') == idle.fetch('lines').length - 1 }, 'idle footer still animated')
      tui.snapshot(directory, '03-finished')
      result[:checks] << 'finished turn stops the highlight'
      provider.assert_healthy!
      result[:passed] = true
    rescue StandardError, Interrupt => error
      result[:error] = "#{error.class}: #{error.message}"
    ensure
      actions = [
        ['capture last frame', -> { tui.snapshot(directory, 'last-frame') if tui&.screen }],
        ['release owned job', -> { gate&.release }],
        ['close PTY', -> { tui&.close }],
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
    root = Dir.mktmpdir('wd-status-shimmer-')
    digest = Digest::SHA256.file(binary).hexdigest
    modes = %w[full compact].map { |mode| run_mode(binary, root, output, mode) }
    unchanged = Digest::SHA256.file(binary).hexdigest == digest
    passed = modes.all? { |mode| mode[:passed] } && unchanged
    report = {passed: passed, binary_sha256: digest, binary_unchanged: unchanged, real_model_requests: false, modes: modes, fixture_root: passed ? nil : root}
    File.write(File.join(output, 'report.json'), JSON.pretty_generate(report))
    lines = modes.flat_map { |mode| ["## #{mode[:mode]}: #{mode[:passed] ? 'PASS' : 'FAIL'}", '', *mode[:checks].map { |check| "- #{check}" }, *(mode[:error] ? ["- Error: #{mode[:error]}"] : []), *mode[:cleanup_errors].map { |error| "- Cleanup: #{error}" }, ''] }
    File.write(File.join(output, 'report.md'), ['# 状态扫光真实终端验收', '', "结果：#{passed ? 'PASS' : 'FAIL'}。#{modes.first[:version]}", '', '私有 Runtime、模拟 Provider、真实 PTY 和逐格 VT 颜色解码。未使用真实模型或用户运行时。', '', *lines].join("\n"))
    FileUtils.remove_entry(root) if passed
    passed
  end
end

if $PROGRAM_NAME == __FILE__
  exit(StatusShimmerAcceptance.run(File.realpath(ARGV.fetch(0)), File.expand_path(ARGV.fetch(1))) ? 0 : 1)
end
