#!/usr/bin/env ruby
# frozen_string_literal: true

# Real Web/configuration host with an owned model catalog and private TOML.
# Launch via preview_start; no real Provider or user configuration is involved.
require 'tmpdir'
require_relative 'test/support/tui_tool_visuals_support'

class ModelPoolPreviewProvider < ToolVisualProvider
  private

  def serve(client)
    method, path = client.recv(4096, Socket::MSG_PEEK).lines.first.to_s.split
    return super unless method == 'GET' && path.to_s.split('?', 2).first.end_with?('/models')
    client.gets
    while (line = client.gets) && line != "\r\n"
      # Discard this private request's headers; never log authentication data.
    end
    body = JSON.generate(object: 'list', data: %w[model-a model-b model-c].map { |id| {id: id, object: 'model'} })
    client.write("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: #{body.bytesize}\r\nConnection: close\r\n\r\n#{body}")
    client.flush
  rescue IOError, SystemCallError => error
    warn "Model pool fixture catalog: #{error.class}"
  ensure
    client.close unless client.closed?
  end
end

binary = File.realpath(ARGV.fetch(0))
root = Dir.mktmpdir('subagent-model-preview-', File.expand_path('../.build', __dir__))
a = ToolVisualAcceptance
environment = a.environment(root)
workspace = File.join(root, 'workspace')
FileUtils.mkdir_p(workspace, mode: 0o700)
provider = ModelPoolPreviewProvider.new
config, = a.configure(environment, workspace, 'full', provider)
File.open(config, 'a') do |file|
  file.write("\n[subagents.generalist]\nprovider_profile = 'fixture'\nmodel = 'legacy/private'\n")
end
child = nil
begin
  Signal.trap('TERM') { raise Interrupt }
  Signal.trap('INT') { raise Interrupt }
  interaction_command(environment, binary, '--config', config, 'daemon', 'start')
  a.api(environment, binary, config, 'workspace.register', root: workspace,
    name: 'Private model selection acceptance', access: 'full_access')
  a.api(environment, binary, config, 'workspace.set_approval_mode', root: workspace, approval_mode: 'smart')
  child = Process.spawn(environment, binary, '--config', config, '--workspace', workspace,
    '--language', 'zh-CN', '--web', '--listen', '127.0.0.1:19872',
    unsetenv_others: true, chdir: workspace)
  Process.wait(child)
rescue Interrupt
  # The preview owns only this CLI and its private Runtime.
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
