#!/usr/bin/env ruby
# frozen_string_literal: true
require_relative 'verify_tui_finalized_reply'

module CliStartupAcceptance
  A = ToolVisualAcceptance
  STAGES = %w[local_provider_discovery config_load builtin_plugins session_startup finished].freeze
  MARKER = 'HEADLESS_STARTUP_TRACE_COMPLETE'
  module_function

  def run(binary, root)
    raise 'fixture directory must be new' if File.exist?(root)
    environment = A.environment(root)
    environment['WILLDEEP_TRACE_PREPARATION'] = '1'
    workspace = File.join(root, 'workspace')
    FileUtils.mkdir_p(workspace, mode: 0o700)
    provider = ToolVisualProvider.new
    config, session = A.configure(environment, workspace, 'full', provider)
    input, output, errors, process, stdout_reader, stderr_reader = nil
    stdout, stderr = String.new, String.new
    report = {passed: false, checks: [], cleanup_errors: [], real_model_requests: false}
    begin
      interaction_command(environment, binary, '--config', config, 'daemon', 'start')
      A.api(environment, binary, config, 'workspace.register', root: workspace, name: 'Private startup acceptance', access: 'full_access')
      input, output, errors, process = Open3.popen3(environment, binary, '--config', config,
        '--workspace', workspace, 'run', '--session', session, '--output', 'json',
        'Check the startup boundary and reply with the fixture marker.', unsetenv_others: true, chdir: workspace)
      input.close
      stdout_reader = Thread.new { stdout << output.read }
      stderr_reader = Thread.new { errors.each_line { |line| stderr << line } }
      deadline = Process.clock_gettime(Process::CLOCK_MONOTONIC) + A::WAIT_SECONDS
      while provider.requests.empty? || FinalizedReplyAcceptance.startup_records(stderr).none? { |record| record['stage'] == 'finished' }
        provider.assert_healthy!
        A.assert(process.alive?, 'CLI exited before its model request')
        A.assert(Process.clock_gettime(Process::CLOCK_MONOTONIC) < deadline, 'startup did not finish while the model response was blocked')
        IO.select(nil, nil, nil, 0.02)
      end
      startup = FinalizedReplyAcceptance.startup_records(stderr)
      A.assert(startup.map { |record| record.fetch('stage') } == STAGES, 'unexpected headless startup stages')
      report[:startup_trace] = startup
      report[:checks] << 'startup finishes before the held model response'
      provider.delta(0, MARKER)
      provider.finish(0)
      status = Timeout.timeout(A::WAIT_SECONDS) { process.value }
      stdout_reader.join
      stderr_reader.join
      A.assert(status.success?, "headless CLI failed: #{stderr}")
      A.assert(JSON.parse(stdout).is_a?(Hash) && stdout.include?(MARKER), 'stdout is not clean final JSON')
      A.assert(FinalizedReplyAcceptance.startup_records(stderr) == startup, 'execution extended startup timing')
      report[:checks].concat(['diagnostics remain on stderr and stdout is valid JSON', 'execution does not append a delayed startup finish'])
      report[:passed] = true
    rescue StandardError, Interrupt => error
      report[:error] = "#{error.class}: #{error.message}"
    ensure
      actions = [
        ['stop owned CLI', -> { InteractionProcess.terminate(process) if process&.alive? }],
        ['join stdout', -> { stdout_reader&.join(3) }], ['join stderr', -> { stderr_reader&.join(3) }],
        ['stop private Runtime', -> { interaction_command(environment, binary, '--config', config, 'daemon', 'stop') }],
        ['close Provider', -> { provider.close }]
      ]
      actions.each do |name, action|
        action.call
      rescue StandardError => error
        report[:cleanup_errors] << "#{name}: #{error.class}: #{error.message}"
      end
      report[:passed] &&= report[:cleanup_errors].empty?
      File.write(File.join(root, 'stdout.json'), stdout)
      File.write(File.join(root, 'stderr.log'), stderr)
      File.write(File.join(root, 'report.json'), JSON.pretty_generate(report))
      File.write(File.join(root, 'report.md'), ['# CLI 启动追踪验收', '', "结果：#{report[:passed] ? 'PASS' : 'FAIL'}", '', *report[:checks].map { |check| "- #{check}" }, *(report[:error] ? [report[:error]] : [])].join("\n"))
    end
    puts "Headless startup trace: #{report[:passed] ? 'PASS' : 'FAIL'}"
    report[:passed]
  end
end

if $PROGRAM_NAME == __FILE__
  exit(CliStartupAcceptance.run(File.realpath(ARGV.fetch(0)), File.expand_path(ARGV.fetch(1))) ? 0 : 1)
end
