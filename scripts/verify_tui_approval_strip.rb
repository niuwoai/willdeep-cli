#!/usr/bin/env ruby
# frozen_string_literal: true

require 'securerandom'
require 'tmpdir'
require_relative 'test/tui_interaction_fixture'

binary = File.realpath(ARGV.fetch(0))
output = File.expand_path(ARGV.fetch(1))
FileUtils.mkdir_p(output)
checks = []
text = ->(screen) { screen.fetch('lines').join("\n") }

begin
  Dir.mktmpdir('willdeep-approval-strip-') do |root|
    %w[full compact].each do |mode|
      user = File.join(root, mode, 'home')
      home = File.join(user, '.willdeep')
      workspace = File.join(root, mode, 'workspace')
      sessions = File.join(home, 'sessions')
      FileUtils.mkdir_p([sessions, workspace])
      config = File.join(home, 'config.toml')
      provider = InteractionProvider.new
      File.write(config, ['version = 1', "default_provider = 'fixture'", '[agent]',
        "approval = 'strict'", 'auto_title = false', 'input_suggestions = false', 'small_model_routing = false',
        '[ui]', "mode = '#{mode}'", 'check_updates = false', 'copy_on_select = false', '[providers.fixture]',
        "provider = 'openai-compatible'", "api = 'chat-completions'", "api_base = 'http://127.0.0.1:#{provider.port}/v1'",
        "api_key = 'fixture-only'", "model = 'fixture'", 'context_window = 2000000', ''].join("\n"), perm: 0o600)
      session = SecureRandom.uuid
      File.write(File.join(sessions, "#{session}.json"), JSON.generate(version: 1, id: session, title: 'Approval fixture',
        workspace: workspace, profile: 'fixture', created_at: 1, updated_at: 1,
        messages: [{role: 'assistant', content: 'APPROVAL_FIXTURE_READY'}], runtime_event_cursor: 0))
      environment = {'PATH' => ENV.fetch('PATH'), 'HOME' => user, 'USERPROFILE' => user, 'WILLDEEP_HOME' => home,
        'TERM' => 'xterm-256color', 'COLORTERM' => 'truecolor', 'LANG' => 'en_US.UTF-8',
        'SSH_CONNECTION' => '127.0.0.1 65535 127.0.0.1 22', 'WILLDEEP_LOCAL_DISCOVERY' => '0',
        'WILLDEEP_NO_UPDATE_CHECK' => '1', 'WILLDEEP_TELEMETRY_DISABLED' => '1', 'DO_NOT_TRACK' => '1',
        'NO_PROXY' => '127.0.0.1,localhost', 'no_proxy' => '127.0.0.1,localhost'}
      pty = nil
      begin
        pty = InteractionPty.new(binary, environment, config, workspace, session, columns: 100, rows: 24)
        pty.wait('synthetic history') { |screen| text.call(screen).include?('APPROVAL_FIXTURE_READY') }
        pty.paste('#1983#')
        pty.write("\r")
        pty.wait('confirmation sample with live approval strip') { |screen| text.call(screen).include?('Y Allow once') }
        pty.paste('Y N 中文 draft')
        pty.wait('editing without resolving the request') do |screen|
          frame = text.call(screen)
          frame.include?('Y N 中文 draft') && frame.include?('N Deny')
        end
        rows = pty.screen.fetch('lines')
        actions = rows.index { |row| row.include?('N Deny') }
        draft = rows.index { |row| row.include?('Y N 中文 draft') }
        raise 'approval overlaps composer' unless actions && draft && actions < draft
        pty.snapshot(output, "#{mode}-editable-draft")
        pty.click(rows[actions].index('N Deny') + 2, actions)
        pty.wait('approval rejected without clearing draft') do |screen|
          frame = text.call(screen)
          frame.include?('Y N 中文 draft') && frame.include?('Confirmation example: denied') && !frame.include?('N Deny')
        end
        raise 'sample sent to a model' unless provider.requests.empty?
        checks << { mode: mode, passed: true }
      rescue StandardError => error
        checks << { mode: mode, passed: false, error: error.message }
        raise
      ensure
        pty&.close
        provider.close
      end
    end
  end
ensure
  File.write(File.join(output, 'approval-strip.json'), JSON.pretty_generate(checks) + "\n")
  lines = checks.map { |check| "- #{check.fetch(:mode)}: #{check.fetch(:passed) ? 'PASS' : 'FAIL'}" }
  File.write(File.join(output, 'approval-strip.md'), "# TUI approval strip\n\n#{lines.join("\n")}\n")
end
