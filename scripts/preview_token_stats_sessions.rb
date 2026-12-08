#!/usr/bin/env ruby
# frozen_string_literal: true

# Real plugin assets + real MCP server over a private synthetic ledger.
require 'date'
require 'fileutils'
require 'json'
require 'open3'
require 'securerandom'
require 'socket'
require 'time'
require 'tmpdir'

root = File.expand_path('..', __dir__)
binary = File.realpath(ARGV.fetch(0))
assets = File.join(root, 'crates/willdeep-cli/assets/willdeep-token-stats/ui')
fixture = Dir.mktmpdir('token-stats-sessions-', File.join(root, '.build'))
user = File.join(fixture, 'user')
home = File.join(user, '.willdeep')
ledger = File.join(home, 'usage')
FileUtils.mkdir_p(ledger, mode: 0o700)
environment = {
  'PATH' => '/usr/bin:/bin:/usr/sbin:/sbin', 'HOME' => user, 'USERPROFILE' => user,
  'WILLDEEP_HOME' => home, 'TMPDIR' => fixture,
  'XDG_CONFIG_HOME' => File.join(user, '.config'), 'XDG_CACHE_HOME' => File.join(user, '.cache'),
  'WILLDEEP_LOCAL_DISCOVERY' => '0', 'WILLDEEP_NO_UPDATE_CHECK' => '1',
  'WILLDEEP_TELEMETRY_DISABLED' => '1', 'DO_NOT_TRACK' => '1'
}.freeze

session_a = SecureRandom.uuid
session_b = SecureRandom.uuid
agents = [SecureRandom.uuid, SecureRandom.uuid]
date = Date.today
timestamp = Time.utc(date.year, date.month, date.day, 12).iso8601
rows = [
  [session_a, nil, 'main', 1000, 500],
  [session_a, agents[0], 'subagent', 6000, 3000],
  [session_a, agents[1], 'subagent', 2000, 800],
  [session_b, nil, 'main', 4000, 1200]
]
File.open(File.join(ledger, "#{date.strftime('%Y-%m')}.jsonl"), 'a', 0o600) do |file|
  rows.each do |(session, agent, kind, input, output)|
    file.puts(JSON.generate({schema: 'willdeep.usage-ledger.v1', id: SecureRandom.uuid,
      ts: timestamp, client: 'cli', kind: kind, outcome: 'ok', session_id: session,
      agent_id: agent, model: agent ? 'worker-model' : 'main-model', provider: 'fixture.invalid',
      input_tokens: input, output_tokens: output, total_tokens: input + output}))
  end
end

bridge = "window.willdeep = { executeCommand: async (name, args) => {\n" \
  "  if (name !== 'token-stats.query') throw new Error('Unexpected fixture command');\n" \
  "  const response = await fetch('/query', { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(args) });\n" \
  "  if (!response.ok) throw new Error('Fixture query failed');\n" \
  "  return response.json();\n" \
  "}};\n"

server = TCPServer.new('127.0.0.1', 19873)
workers = []
Signal.trap('TERM') { server.close }
Signal.trap('INT') { server.close }
STDOUT.sync = true
puts 'Token stats sessions preview ready: http://127.0.0.1:19873'

begin
  loop do
    client = server.accept
    workers << Thread.new(client) do |socket|
      begin
        method, path = socket.gets.to_s.split
        path = path.to_s.split('?', 2).first
        headers = {}
        while (line = socket.gets) && line != "\r\n"
          key, value = line.split(':', 2)
          headers[key.downcase] = value.strip if value
        end
        content_type, body, status = 'application/json', '', '200 OK'
        if method == 'POST' && path == '/query'
          args = JSON.parse(socket.read(Integer(headers.fetch('content-length', '0'))))
          request = {jsonrpc: '2.0', id: 1, method: 'tools/call', params: {name: 'query', arguments: args}}
          output, errors, exit_status = Open3.capture3(environment, binary, 'plugin', 'serve-builtin', 'token-stats',
            stdin_data: JSON.generate(request) + "\n", unsetenv_others: true, chdir: fixture)
          raise "Private MCP query failed: #{errors}" unless exit_status.success?
          response = output.lines.map { |entry| JSON.parse(entry) }.find { |entry| entry['id'] == 1 }
          raise 'Private MCP response is missing' unless response
          body = JSON.generate(response.fetch('result'))
        elsif method == 'GET' && path == '/bridge.js'
          content_type, body = 'text/javascript; charset=utf-8', bridge
        elsif method == 'GET' && ['/', '/index.html'].include?(path)
          content_type = 'text/html; charset=utf-8'
          body = File.read(File.join(assets, 'index.html')).sub('<script defer src="./zh-CN.js">',
            '<script src="/bridge.js"></script><script defer src="./zh-CN.js">')
        elsif method == 'GET' && %w[/stats.js /query.js /zh-CN.js /stats.css].include?(path)
          content_type = path.end_with?('.css') ? 'text/css; charset=utf-8' : 'text/javascript; charset=utf-8'
          body = File.read(File.join(assets, File.basename(path)))
        elsif method == 'GET' && path == '/favicon.ico'
          status = '204 No Content'
        else
          status, body = '404 Not Found', JSON.generate(error: 'Unknown fixture route')
        end
        socket.write("HTTP/1.1 #{status}\r\nContent-Type: #{content_type}\r\nContent-Length: #{body.bytesize}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n")
        socket.write(body)
      rescue StandardError => error
        warn "Token stats fixture: #{error.class}: #{error.message}"
      ensure
        socket.close unless socket.closed?
      end
    end
  end
rescue IOError, Errno::EBADF
  # preview_stop closes only this fixture's listener.
ensure
  workers.each { |thread| thread.join(3) }
  FileUtils.remove_entry(fixture) if workers.none?(&:alive?)
end
