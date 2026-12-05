#!/usr/bin/env ruby
# frozen_string_literal: true

require 'securerandom'
require 'tmpdir'
require_relative 'test/tui_interaction_fixture'

binary, output = ARGV.first(2).map { |argument| File.expand_path(argument) }
FileUtils.mkdir_p(output)
Dir.mktmpdir('willdeep-maintenance-tui-') do |root|
  home = File.join(root, 'home')
  workspace = File.join(root, 'workspace')
  FileUtils.mkdir_p([File.join(home, 'sessions'), workspace], mode: 0o700)
  env = {
    'PATH' => ENV.fetch('PATH'), 'HOME' => root, 'USERPROFILE' => root, 'WILLDEEP_HOME' => home,
    'TERM' => 'xterm-256color', 'LANG' => 'en_US.UTF-8', 'NO_PROXY' => '127.0.0.1,localhost',
    'SSH_CONNECTION' => '127.0.0.1 65535 127.0.0.1 22', 'WILLDEEP_LOCAL_DISCOVERY' => '0',
    'WILLDEEP_TELEMETRY_DISABLED' => '1', 'DO_NOT_TRACK' => '1', 'WILLDEEP_NO_UPDATE_CHECK' => '1',
  }
  session = SecureRandom.uuid
  path = File.join(home, 'sessions', "#{session}.json")
  history = Array.new(12) do |index|
    {role: index.even? ? 'user' : 'assistant', content: "MAINTENANCE_HISTORY_#{index}"}
  end
  history << {role: 'assistant', content: 'MAINTENANCE_FIXTURE_READY'}
  File.write(path, JSON.generate({version: 1, id: session, title: 'Maintenance fixture', workspace: workspace,
    profile: 'fixture', created_at: 1, updated_at: 1, messages: history, runtime_event_cursor: 0}), perm: 0o600)
  provider = InteractionProvider.new
  config = File.join(home, 'config.toml')
  File.write(config, <<~TOML, perm: 0o600)
    version = 1
    default_provider = 'fixture'
    [agent]
    approval = 'smart'
    max_turns = 4
    safety_judge = false
    auto_title = false
    input_suggestions = false
    small_model_routing = false
    auto_dispatch_read_only = false
    compressor_profile = 'fixture'
    [ui]
    mode = 'compact'
    check_updates = false
    [providers.fixture]
    provider = 'openai-compatible'
    api = 'chat-completions'
    api_base = 'http://127.0.0.1:#{provider.port}/v1'
    api_key = 'fixture-only'
    model = 'fixture'
    context_window = 131072
  TOML
  checks = []
  failure = nil
  tui = nil
  api = lambda do |operation, params|
    stdout, stderr, status = Open3.capture3(env, binary, 'api', operation, '--params-file', '-', '--ndjson',
      stdin_data: JSON.generate(params), unsetenv_others: true)
    envelope = JSON.parse(stdout)
    raise "#{operation}: #{envelope['error']} #{stderr}" unless status.success? && envelope['status'] == 'ok'
    envelope.fetch('data')
  end
  text = ->(screen) { screen.fetch('lines').join("\n") }
  saved = -> { JSON.parse(File.read(path, encoding: 'UTF-8')) }
  request_at = lambda do |index|
    tui.wait("fixture provider request #{index + 1}") { |_screen| provider.requests.length > index }
  end
  list = -> { api.call('session.maintenance.list', {session_id: session}) }
  track_turn = lambda do |count|
    deadline = tui.now + 15
    loop do
      turns = api.call('turn.list', {session_id: session})
      break if turns.length == count && turns.last.fetch('status') == 'completed'
      raise "expected #{count} completed Runtime turns, got #{turns.map { |turn| turn['status'] }.inspect}" if tui.now >= deadline
      tui.pump(0.1)
    end
    tui.pump(0.3)
  end
  type_command = lambda do |command|
    tui.paste(command)
    tui.pump(0.08)
    tui.write("\r")
  end
  propose = lambda do |action, start_index|
    type_command.call("Please propose #{action}")
    request_at.call(start_index)
    provider.tool(start_index, 'propose_session_maintenance', { action: action })
    request_at.call(start_index + 1)
    receipt = provider.requests.fetch(start_index + 1).fetch(:messages).reverse.find { |message| message['role'] == 'tool' }
    raise 'missing model proposal receipt' unless receipt && JSON.parse(receipt.fetch('content')).dig('proposal', 'status', 'state') == 'pending'
    provider.delta(start_index + 1, 'MAINTENANCE_PROPOSAL_READY')
    provider.finish(start_index + 1)
    tui.wait('proposal is shown in the terminal') { |screen| text.call(screen).include?('/session maintenance') }
    list.call.find { |proposal| proposal['action'] == action }.fetch('id')
  end
  begin
    tui = InteractionPty.new(binary, env, config, workspace, session, columns: 120, rows: 34)
    tui.wait('session opened') { |screen| text.call(screen).include?('MAINTENANCE_FIXTURE_READY') }
    compression = propose.call('compress', 0)
    track_turn.call(1)
    raise 'proposal changed the compression generation' unless saved.call.fetch('compression_generation', 0).zero?
    type_command.call('/session maintenance')
    tui.wait('compression confirmation is available') { |screen| text.call(screen).include?('Compress this conversation') }
    checks << 'Model proposes compression without modifying the history'
    type_command.call("/session maintenance confirm #{compression}")
    request_at.call(2)
    provider.delta(2, 'The fixture conversation was compressed while retaining its key facts.')
    provider.finish(2)
    track_turn.call(2)
    raise 'compression did not change generation' unless saved.call.fetch('compression_generation', 0) == 1
    raise 'compression proposal remained pending' if list.call.any? { |proposal| proposal['id'] == compression }
    type_command.call("/session maintenance confirm #{compression}")
    tui.pump(0.4)
    track_turn.call(2)
    raise 'repeat confirmation performed a second model request' unless provider.requests.length == 3
    checks << 'Explicit confirmation compresses once, including repeat confirmation'
    archive = propose.call('archive', 3)
    track_turn.call(3)
    raise 'model archived the conversation before confirmation' if api.call('session.get', {id: session}).fetch('status') == 'archived'
    before = saved.call.fetch('messages')
    type_command.call("/session maintenance confirm #{archive}")
    tui.wait('archive confirmation receipt') { |screen| text.call(screen).include?('Conversation archived; its history is retained.') }
    raise 'session was not archived' unless api.call('session.get', {id: session}).fetch('status') == 'archived'
    raise 'archive rewrote history' unless saved.call.fetch('messages') == before
    checks << 'Explicit confirmation archives without modifying history'
    tui.snapshot(output, 'terminal-evidence')
  rescue StandardError => error
    failure = error.message
    tui.snapshot(output, 'terminal-evidence') if tui&.screen
    raise
  ensure
    tui&.close
    provider.close
    interaction_command(env, binary, '--config', config, 'daemon', 'stop')
    File.write(File.join(output, 'report.json'), JSON.pretty_generate({passed: failure.nil?, checks: checks, failure: failure}))
    File.write(File.join(output, 'report.md'), "# 会话维护端到端验收\n\n通过：#{failure.nil?}。使用隔离 Runtime、合成模型与真实 PTY。\n\n#{checks.map { |row| "- #{row}" }.join("\n")}\n\n#{failure}\n")
    puts "Session maintenance TUI: #{checks.size} checks; passed=#{failure.nil?}"
  end
end
