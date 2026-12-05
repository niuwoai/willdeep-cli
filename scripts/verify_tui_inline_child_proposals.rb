#!/usr/bin/env ruby
# frozen_string_literal: true

require 'securerandom'
require 'tmpdir'
require_relative 'test/tui_interaction_fixture'

binary, output = ARGV.first(2).map { |argument| File.expand_path(argument) }
FileUtils.mkdir_p(output)
checks = []
failure = nil
begin
  %w[full compact].each do |mode|
    Dir.mktmpdir('willdeep-inline-child-') do |root|
      home, workspace = File.join(root, 'home'), File.join(root, 'workspace')
      FileUtils.mkdir_p([File.join(home, 'sessions'), workspace], mode: 0o700)
      env = {'PATH' => ENV.fetch('PATH'), 'HOME' => root, 'USERPROFILE' => root, 'WILLDEEP_HOME' => home,
        'TERM' => 'xterm-256color', 'LANG' => 'en_US.UTF-8', 'NO_PROXY' => '127.0.0.1,localhost',
        'SSH_CONNECTION' => '127.0.0.1 65535 127.0.0.1 22', 'WILLDEEP_LOCAL_DISCOVERY' => '0',
        'WILLDEEP_TELEMETRY_DISABLED' => '1', 'DO_NOT_TRACK' => '1', 'WILLDEEP_NO_UPDATE_CHECK' => '1'}
      session = SecureRandom.uuid
      path = File.join(home, 'sessions', "#{session}.json")
      File.write(path, JSON.generate({version: 1, id: session, title: 'Inline fixture', workspace: workspace,
        profile: 'fixture', created_at: 1, updated_at: 1, messages: [{role: 'assistant', content: 'INLINE_FIXTURE_READY'}]}), perm: 0o600)
      provider = InteractionProvider.new
      config = File.join(home, 'config.toml')
      File.write(config, <<~TOML, perm: 0o600)
        version = 1
        default_provider = 'fixture'
        [agent]
        approval = 'smart'
        max_turns = 4
        auto_title = false
        input_suggestions = false
        small_model_routing = false
        auto_dispatch_read_only = false
        [ui]
        mode = '#{mode}'
        check_updates = false
        copy_on_select = false
        [providers.fixture]
        provider = 'openai-compatible'
        api = 'chat-completions'
        api_base = 'http://127.0.0.1:#{provider.port}/v1'
        api_key = 'fixture-only'
        model = 'fixture'
        context_window = 131072
      TOML
      api = lambda do |operation|
        stdout, stderr, status = Open3.capture3(env, binary, 'api', operation, '--params-file', '-', '--ndjson',
          stdin_data: JSON.generate({parent_session_id: session}), unsetenv_others: true)
        response = JSON.parse(stdout)
        raise "#{operation}: #{response['error']} #{stderr}" unless status.success? && response['status'] == 'ok'
        response.fetch('data')
      end
      pending = -> { api.call('session.child.proposal.list').fetch('proposals') }
      tasks = -> { api.call('session.child.task.list').fetch('tasks') }
      text = ->(screen) { screen.fetch('lines').join("\n") }
      tui = nil
      begin
        tui = InteractionPty.new(binary, env, config, workspace, session, columns: 110, rows: 34)
        tui.wait('session opened') { |screen| text.call(screen).include?('INLINE_FIXTURE_READY') }
        tui.write("Prepare a child proposal\r")
        tui.wait('first model request') { provider.requests.length == 1 }
        provider.tool(0, 'start_session', {title: 'Inspect fixtures', prompt: 'Inspect test evidence only.', context: 'fresh', workspace_mode: 'shared_read_only'})
        tui.wait('inline child choices') { |screen| text.call(screen).include?('Ctrl+T Continue here') }
        tui.wait('parent sees the proposal receipt') { provider.requests.length == 2 }
        raise 'proposal started a child without consent' unless tasks.call.empty?
        provider.delta(1, 'LATER_PARENT_REPLY')
        provider.finish(1)
        screen = tui.wait('proposal precedes the later answer') do |frame|
          page = text.call(frame)
          a, b = page.index('Child conversation proposal'), page.index('LATER_PARENT_REPLY')
          a && b && a < b
        end
        raise 'pre-existing chat was replaced' unless text.call(screen).include?('INLINE_FIXTURE_READY')
        checks << "#{mode}: proposal is inline and follows its tool row, before the later reply"

        tui.paste('kept-draft!')
        tui.write("\x7f")
        tui.wait('typing and Backspace edit the draft') { |frame| text.call(frame).match?(/kept-draft\s/) && !text.call(frame).include?('kept-draft!') }
        raise 'editing dismissed the proposal' unless pending.call.length == 1
        tui.write("\e")
        tui.wait('Escape hides the proposal without editing the draft') do |frame|
          !text.call(frame).include?('Ctrl+T Continue here') && text.call(frame).include?('kept-draft')
        end
        raise 'Escape discarded the durable proposal' unless pending.call.length == 1
        tui.write("\x7f" * 'kept-draft'.length)
        tui.write("/session children proposals\r")
        tui.wait('reopen the proposal') { |frame| text.call(frame).include?('Ctrl+T Continue here') }
        tui.resize(42, 26)
        tui.wait('narrow viewport keeps the choices') do |frame|
          page = text.call(frame).delete('│').gsub(/\s+/, ' ')
          page.include?('Ctrl+Y New session') && page.include?('Ctrl+T Continue here') && page.include?('Esc Later')
        end
        checks << "#{mode}: Backspace preserves the proposal, Esc snoozes it, and 42 columns show all choices"

        if mode == 'full'
          tui.paste('local-draft: ')
          tui.write("\x14") # Ctrl+T: continue here
          tui.wait('continue appends the brief to the composer') do |frame|
            page = text.call(frame).delete('│').gsub(/\s+/, ' ')
            !page.include?('Ctrl+T Continue here') && page.include?('local-draft:') && page.include?('Inspect test evidence only.')
          end
          raise 'continue started a child or automatically submitted a new turn' unless tasks.call.empty? && provider.requests.length == 2
          raise 'continue did not dismiss the proposal' unless pending.call.empty?
          checks << 'full: Continue here keeps the draft and does not submit a turn'
        else
          tui.write("\x19") # Ctrl+Y: start
          tui.wait('child receives its first request') { provider.requests.length == 3 }
          tui.write("\x19")
          raise 'repeat action queued duplicate children' unless tasks.call.length == 1 && pending.call.empty?
          provider.delta(2, 'CHILD_FIXTURE_REPLY')
          provider.finish(2)
          checks << 'compact: explicit Start creates one child, even when the shortcut repeats'
        end
      ensure
        tui&.snapshot(output, mode) if tui&.screen
        tui&.close
        provider.close
        interaction_command(env, binary, '--config', config, 'daemon', 'stop')
      end
    end
  end
rescue StandardError => error
  failure = error.message
  raise
ensure
  File.write(File.join(output, 'report.json'), JSON.pretty_generate({passed: failure.nil?, checks: checks, failure: failure}))
  File.write(File.join(output, 'report.md'), "# 子会话行内卡片终端验收\n\n通过：#{failure.nil?}。使用真实 PTY、隔离 Runtime 和合成模型。\n\n#{checks.map { |row| "- #{row}" }.join("\n")}\n\n#{failure}\n")
  puts "Inline child proposal TUI: #{checks.size} checks; passed=#{failure.nil?}"
end
