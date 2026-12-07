#!/usr/bin/env ruby
# frozen_string_literal: true

# Real Web host on a fresh private HOME; start through preview_start only.
require 'tmpdir'
require_relative 'test/support/tui_tool_visuals_support'

binary = File.realpath(ARGV.fetch(0))
root = Dir.mktmpdir('token-stats-defaults-', File.expand_path('../.build', __dir__))
a = ToolVisualAcceptance
environment = a.environment(root)
workspace = File.join(root, 'workspace')
FileUtils.mkdir_p(workspace, mode: 0o700)
provider = ToolVisualProvider.new
config, = a.configure(environment, workspace, 'full', provider)
child = nil
begin
  Signal.trap('TERM') { raise Interrupt }
  Signal.trap('INT') { raise Interrupt }
  interaction_command(environment, binary, '--config', config, 'daemon', 'start')
  a.api(environment, binary, config, 'workspace.register', root: workspace,
    name: 'Private token statistics acceptance', access: 'full_access')
  a.api(environment, binary, config, 'workspace.set_approval_mode', root: workspace,
    approval_mode: 'smart')
  child = Process.spawn(environment, binary, '--config', config, '--workspace', workspace,
    '--language', 'zh-CN', '--web', '--listen', '127.0.0.1:19870',
    unsetenv_others: true, chdir: workspace)
  Process.wait(child)
rescue Interrupt
  # This preview owns only the child and Runtime under the private HOME.
ensure
  if child
    begin
      Process.kill('TERM', child)
      Timeout.timeout(3) { Process.wait(child) }
    rescue Errno::ESRCH, Errno::ECHILD
      # Already stopped.
    rescue Timeout::Error
      Process.kill('KILL', child)
      Process.wait(child)
    end
  end
  begin
    interaction_command(environment, binary, '--config', config, 'daemon', 'stop')
  ensure
    provider.close
  end
  FileUtils.remove_entry(root)
end
