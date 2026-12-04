#!/usr/bin/env ruby
# frozen_string_literal: true

# Opt-in acceptance test of a real OpenCode installation against a mocked provider.
# ruby scripts/test_opencode_isolation.rb <willdeep binary> <OpenCode binary>
require 'fileutils'
require 'json'
require 'open3'
require 'socket'
require 'timeout'
require 'tmpdir'

PROMPT = 'willdeep synthetic stdin marker'
REPLY = 'willdeep synthetic response'
MODEL = 'fixture-model'
SYNTHETIC_SECRET = 'fixture-only-redaction-canary'

class LoopbackFixture
  attr_reader :port, :requests

  def initialize(mode)
    @mode = mode
    @requests = Queue.new
    @server = TCPServer.new('127.0.0.1', 0)
    @port = @server.addr[1]
    @workers = []
    @thread = Thread.new do
      loop do
        connection = @server.accept
        @workers << Thread.new(connection) do |socket|
          serve(socket)
        rescue Errno::EPIPE, Errno::ECONNRESET => error
          # An auxiliary title request can be cancelled when the main request finishes.
          warn "fixture connection ended: #{error.class}"
        ensure
          socket.close
        end
      end
    rescue IOError => error
      raise unless @server.closed?
      warn "fixture listener stopped: #{error.class}" unless @stopping
    end
  end

  def close
    @stopping = true
    @server.close
    @thread.value
    @workers.each(&:value)
  end

  private

  def serve(socket)
    line = socket.gets
    return unless line

    method, path = line.split
    headers = {}
    while (line = socket.gets) && line != "\r\n"
      key, value = line.split(':', 2)
      headers[key.downcase] = value.strip
    end
    body = JSON.parse(socket.read(Integer(headers.fetch('content-length'))))
    @requests << [method, path, headers, body]
    if @mode == :error
      data = JSON.generate(error: {message: "API_KEY=#{SYNTHETIC_SECRET}", type: 'invalid_request_error'})
      socket.write("HTTP/1.1 400 Bad Request\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: #{data.bytesize}\r\n\r\n#{data}")
    elsif @mode == :timeout
      # No HTTP response until the command cancels the socket.
      socket.read
    else
      socket.write("HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: text/event-stream\r\n\r\n")
      [{delta: {role: 'assistant', content: REPLY}, finish_reason: nil},
       {delta: {}, finish_reason: 'stop'}].each do |choice|
        payload = JSON.generate(id: 'fixture', object: 'chat.completion.chunk', created: 1,
                                model: MODEL, choices: [choice.merge(index: 0)])
        socket.write("data: #{payload}\n\n")
      end
      socket.write("data: [DONE]\n\n")
    end
  end
end


def invoke(env, cli, dir, args, prompt)
  Open3.popen3(env, cli, *args, chdir: dir, unsetenv_others: true, pgroup: true) do |input, output, errors, child|
    out = Thread.new { output.read }
    err = Thread.new { errors.read }
    begin
      Timeout.timeout(35) do
        input.write(prompt)
        input.close
        return [out.value, err.value, child.value]
      end
    rescue Timeout::Error
      begin
        Process.kill('KILL', -child.pid)
      rescue Errno::ESRCH => error
        warn "fixture child already exited: #{error.class}"
      end
      raise 'WillDeep fixture exceeded its wall clock limit'
    end
  end
end


def verify_requests(fixture)
  raise 'no request reached the loopback fixture' if fixture.requests.empty?

  until fixture.requests.empty?
    method, path, headers, body = fixture.requests.pop
    raise 'unexpected provider route' unless [method, path] == ['POST', '/v1/chat/completions']
    raise 'unexpected request model' unless body.fetch('model') == MODEL
    raise 'tool definitions were sent to the provider' unless body.fetch('tools', []).empty?
    raise 'expected adapter placeholder, not inherited authorization' unless headers['authorization'] == 'Bearer willdeep-local'
    raise 'stdin content missing from provider request' unless body.fetch('messages').any? { |m| m['role'] == 'user' && m['content'].to_s.include?(PROMPT) }
  end
end

cli, binary = ARGV.map { |path| File.realpath(path) }
abort 'Pass the tested WillDeep and OpenCode executable paths' unless ARGV.size == 2
abort 'Requires an Apple silicon Mac' unless RUBY_PLATFORM.include?('darwin') && RUBY_PLATFORM.include?('arm64')

results = Dir.mktmpdir('willdeep-opencode-e2e-') do |dir|
  state = File.join(dir, 'state')
  workspace = File.join(dir, 'workspace')
  FileUtils.mkdir_p([state, workspace])
  File.symlink(binary, File.join(dir, 'opencode'))
  # Inherited overrides are synthetic and must not make it to OpenCode.
  env = {'PATH' => dir, 'HOME' => state, 'WILLDEEP_HOME' => state,
         'OPENCODE_CONFIG_CONTENT' => 'synthetic malformed override', 'HTTPS_PROXY' => 'http://127.0.0.1:1'}
  [:success, :error, :timeout].map do |mode|
    fixture = LoopbackFixture.new(mode)
    begin
      args = ['external', 'opencode', '--run', '--opencode-port', fixture.port.to_s,
              '--opencode-model', MODEL, '--workspace', workspace, '--timeout', mode == :timeout ? '4' : '25']
      out, err, status = invoke(env, cli, dir, args, PROMPT)
      receipt = JSON.parse(out)
      case mode
      when :success
        events = receipt.fetch('stdout').lines.map { |line| JSON.parse(line) }
        raise "execution failed: #{err}" unless status.success? && receipt['status'] == 'completed'
        raise 'mocked response missing' unless events.any? { |event| event.dig('part', 'text') == REPLY }
      when :error
        raise 'provider error was not reported' unless !status.success? && receipt['status'] == 'failed'
        raise 'provider error secret leaked' if out.include?(SYNTHETIC_SECRET) || err.include?(SYNTHETIC_SECRET)
        raise 'missing redaction marker' unless receipt.fetch('stdout').include?('[REDACTED]')
      when :timeout
        raise 'process timeout was not reported' unless !status.success? && receipt['status'] == 'timeout'
      end
      verify_requests(fixture)
      raise 'caller directory or home was changed' unless Dir.empty?(workspace) && Dir.empty?(state)
      {scenario: mode, status: 'passed'}
    ensure
      fixture.close
    end
  end
end

puts JSON.pretty_generate(results)
warn "| OpenCode isolation acceptance | Result |\n| --- | --- |\n#{results.map { |result| "| #{result[:scenario]} | #{result[:status]} |" }.join("\n")}"
