#!/usr/bin/env ruby
# Real PTY startup checks, using isolated sessions and a loopback-only Provider.
require 'pty'
require 'io/console'
require 'tmpdir'
require 'fileutils'
require 'json'
require 'securerandom'
require 'socket'
require 'timeout'

binary = File.expand_path(ARGV.fetch(0))
root = Dir.mktmpdir('wd-session-startup-', '/private/tmp')
home = File.join(root, 'home')
project = File.join(root, 'project')
other = File.join(root, 'other')
fresh = File.join(root, 'fresh')
FileUtils.mkdir_p([File.join(home, 'sessions'), project, other, fresh])
server = TCPServer.new('127.0.0.1', 0)
requests = []
held_metadata = []
metadata_state = :fail
metadata_request = ->(line) { line.start_with?('GET /v1/model-capabilities ', 'GET /v1/models ') }
listener = Thread.new do
  loop do
    socket = server.accept
    line = socket.gets
    if line
      requests << line
      if metadata_request.call(line) && metadata_state == :hold
        # Leave each request unanswered so this case exercises the client deadline.
        held_metadata << socket
        next
      elsif metadata_request.call(line) && metadata_state == :available
        # Give both cold probes a slow but valid response. /models supplies the window.
        sleep(1.25)
        body = JSON.generate(data: [{id: 'fixture', max_model_len: 32_768}])
        socket.write("HTTP/1.1 200 OK\r\nContent-Length: #{body.bytesize}\r\nConnection: close\r\n\r\n#{body}")
      elsif metadata_request.call(line)
        socket.write("HTTP/1.1 503 Service Unavailable\r\nRetry-After: 0\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
      else
        socket.write("HTTP/1.1 500 Fixture rejected unexpected model request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
      end
    end
    socket.close
  end
rescue IOError, Errno::EBADF
end
config = File.join(home, 'config.toml')
File.write(config, "version = 1\ndefault_provider = 'fixture'\n[agent]\napproval = 'strict'\nsandbox = false\nauto_title = false\ninput_suggestions = false\nsmall_model_routing = false\nauto_dispatch_read_only = false\n[providers.fixture]\nprovider = 'openai-compatible'\napi_base = 'http://127.0.0.1:#{server.addr[1]}/v1'\napi_key = 'local-fixture-only'\nmodel = 'fixture'\n")
File.chmod(0600, config)
ids = []
[[project, 'Project A', 'STARTUP_HISTORY_A', 10], [other, 'Project B', 'STARTUP_HISTORY_B', 20], [project, 'Empty session', nil, 30]].each do |workspace, title, text, updated|
  id = SecureRandom.uuid
  ids << id
  session = {version: 1, id: id, title: title, workspace: workspace, profile: 'fixture', created_at: 1, updated_at: updated, runtime_event_cursor: 1, messages: text ? [{role: 'user', content: text}, {role: 'assistant', content: 'Saved response'}] : []}
  File.write(File.join(home, 'sessions', "#{id}.json"), JSON.generate(session))
end
before = Dir[File.join(home, 'sessions', '*.json')].to_h { |p| [p, JSON.parse(File.read(p))['messages']] }
env = {'WILLDEEP_HOME' => home, 'TERM' => 'xterm-256color', 'WILLDEEP_TELEMETRY_DISABLED' => '1', 'WILLDEEP_NO_UPDATE_CHECK' => '1'}
%w[WILLDEEP_API_KEY WILLDEEP_API_BASE WILLDEEP_MODEL OPENAI_API_KEY OPENAI_BASE_URL ANTHROPIC_API_KEY ANTHROPIC_BASE_URL].each { |key| env[key] = nil }
results = []
run_case = lambda do |name, args, actions, expected, chooser, minimum = 0|
  bytes = ''.b
  requests_before = requests.size
  started = Process.clock_gettime(Process::CLOCK_MONOTONIC)
  chosen_at = nil
  early_marker = name == 'slow-metadata' ? 'STARTUP_EARLY_DRAFT' : nil
  # When the draft notice is replaced, some cells in "Ready" can stay unchanged.
  ready_marker = early_marker ? 'Focus:' : 'Ready '
  early_sent = false
  early_echo = nil
  stage = 0
  workspace_args = args.include?('--workspace') ? [] : ['--workspace', project]
  PTY.spawn(env, binary, '--config', config, *workspace_args, '--language', 'en', *args) do |reader, writer, pid|
    reader.winsize = [30, 100]
    begin
      loop do
        elapsed = Process.clock_gettime(Process::CLOCK_MONOTONIC) - started
        if IO.select([reader], nil, nil, 0.03)
          part = reader.read_nonblock(1_000_000, exception: false)
          break if part.nil?
          unless part == :wait_readable
            bytes << part
            chosen_at ||= elapsed if bytes.include?("project's") && bytes.include?('session?')
            writer.write("\e[6;18;9t\e[0n") if part.include?("\e[16t") || part.include?("\e[5n")
          end
        end
        # The terminal emits changed cells, so words can be split by cursor escapes.
        if early_marker && !early_sent && bytes.include?('Preparing')
          writer.write("\e[200~#{early_marker}\e[201~\r")
          early_sent = true
        end
        if early_sent && !early_echo && !bytes.include?(ready_marker) && bytes.include?(early_marker)
          early_echo = elapsed
        end
        relative = elapsed - (chosen_at || 0)
        if stage < actions.length && chosen_at && relative >= actions[stage][0]
          writer.write(actions[stage][1])
          stage += 1
        end
        if bytes.include?(expected) && bytes.include?(ready_marker) && elapsed >= minimum
          raise "#{name}: wrong chooser visibility" unless !!chosen_at == chooser
          raise "#{name}: restored another project's history" if bytes.include?('STARTUP_HISTORY_B') && expected != 'STARTUP_HISTORY_B'
          if name == 'timeout'
            raise 'timeout resumed before 5 seconds' if relative < 4.9
          end
          if name == 'paused-new'
            raise 'paused chooser resumed automatically' if bytes.include?('STARTUP_HISTORY_A')
          end
          if name == 'mcp-warning-resume'
            raise 'MCP warning hid the saved history' unless bytes.include?('STARTUP_HISTORY_A')
            raise 'MCP warning bypassed the system message' unless bytes.include?('System:')
          end
          # Prove crossterm's EventStream still reads input after the startup reader.
          # Paste one event and leave it in the composer without submitting a turn.
          marker = 'STARTUP_INPUT_PROBE'
          writer.write("\e[200~#{marker}\e[201~")
          deadline = elapsed + 4
          loop do
            break if bytes.include?(marker)
            raise "#{name}: main TUI did not receive input" if Process.clock_gettime(Process::CLOCK_MONOTONIC) - started > deadline
            if IO.select([reader], nil, nil, 0.05)
              part = reader.read_nonblock(1_000_000, exception: false)
              bytes << part if part.is_a?(String)
            end
          end
          if name == 'mcp-warning-resume' && bytes.include?('warning: MCP server probe')
            raise 'raw MCP warning leaked to the terminal'
          end
          probes = requests.drop(requests_before).select(&metadata_request)
          raise "#{name}: startup retried a failing metadata GET" unless probes.uniq == probes
          case name
          when 'slow-metadata'
            raise 'expected both metadata requests to remain unanswered' unless held_metadata.size == 2
            raise 'startup must echo a draft within 2 seconds, before Ready' unless early_echo && early_echo < 2
            raise 'Enter during preparation must keep the draft' unless bytes.include?('kept.')
            # Both cold probes retain their five-second deadlines but must overlap.
            raise "startup waited #{elapsed.round(2)}s on unanswered metadata" if elapsed > 8
          when 'prime-metadata-cache'
            raise 'expected both metadata endpoints to be probed' unless probes.size == 2
          when 'warm-metadata-cache'
            raise 'warm metadata startup should not send any probes' unless probes.empty?
          end
          result = {name: name, passed: true, chooser: !!chosen_at, seconds: elapsed.round(2)}
          result[:early_echo_seconds] = early_echo.round(3) if early_echo
          results << result
          break
        end
        raise "#{name}: timed out" if elapsed > 16
      end
    rescue Errno::EIO
      raise "#{name}: TUI exited unexpectedly"
    ensure
      File.binwrite(File.join(root, "#{name}.ansi"), bytes)
      Process.kill('TERM', pid) rescue Errno::ESRCH
      begin
        Timeout.timeout(2) { Process.wait(pid) }
      rescue Timeout::Error
        Process.kill('KILL', pid) rescue Errno::ESRCH
      rescue Errno::ECHILD
      end
    end
  end
end
begin
  run_case.call('timeout', [], [], 'STARTUP_HISTORY_A', true)
  run_case.call('new-key', [], [[0.2, 'N']], 'Hello,', true)
  run_case.call('paused-new', [], [[0.2, "\e[B"], [6, "\r"]], 'Hello,', true)
  # 100x30: centered 90x14 block; action rows are terminal rows 17 and 19.
  run_case.call('mouse-continue', [], [[0.2, "\e[<0;10;17M\e[<0;10;17m"]], 'STARTUP_HISTORY_A', true)
  run_case.call('mouse-new', [], [[0.2, "\e[<0;10;19M\e[<0;10;19m"]], 'Hello,', true)
  run_case.call('single-new', ['--new-session'], [], 'Hello,', false)
  run_case.call('explicit-resume', ['--resume', ids[0]], [], 'STARTUP_HISTORY_A', false)
  run_case.call('fresh-project', ['--workspace', fresh], [], 'Hello,', false)
  system(env, binary, '--config', config, 'config', 'startup', 'latest', out: File::NULL) or raise 'save latest failed'
  run_case.call('preference-latest', [], [], 'STARTUP_HISTORY_A', false)
  system(env, binary, '--config', config, 'config', 'startup', 'new', out: File::NULL) or raise 'save new failed'
  run_case.call('preference-new', [], [], 'Hello,', false)
  run_case.call('override-latest', ['--session-startup', 'latest'], [], 'STARTUP_HISTORY_A', false)
  metadata_state = :hold
  run_case.call('slow-metadata', ['--new-session'], [], 'Hello,', false)
  metadata_state = :available
  run_case.call('prime-metadata-cache', ['--new-session'], [], 'Hello,', false)
  metadata_state = :fail
  run_case.call('warm-metadata-cache', ['--new-session'], [], 'Hello,', false)
  mcp_dir = File.join(home, '.mcp')
  FileUtils.mkdir_p(mcp_dir)
  env['WILLDEEP_PTY_MISSING_MCP_TOKEN'] = nil
  File.write(File.join(mcp_dir, 'probe.toml'), "url = 'http://127.0.0.1:#{server.addr[1]}/mcp'\nbearer_token_env = 'WILLDEEP_PTY_MISSING_MCP_TOKEN'\n")
  run_case.call('mcp-warning-resume', ['--resume', ids[0]], [], 'could not start and was skipped.', false)
  before.each { |path, messages| raise 'saved history changed' unless JSON.parse(File.read(path))['messages'] == messages }
  unexpected = requests.reject(&metadata_request)
  raise "startup issued inference or unexpected requests: #{unexpected.uniq.inspect}" unless unexpected.empty?
  raise 'startup created blank persisted sessions' unless Dir[File.join(home, 'sessions', '*.json')].size == 3
ensure
  system(env, binary, 'daemon', 'stop', out: File::NULL, err: File::NULL)
  server.close
  listener.join
  held_metadata.each(&:close)
  inference = requests.count { |line| !metadata_request.call(line) }
  report = {root: root, cases: results, metadata_requests: requests.size - inference, model_requests: inference, passed: results.size == 15 && inference.zero?}
  File.write(File.join(root, 'report.json'), JSON.pretty_generate(report))
  File.write(File.join(root, 'report.md'), "# Session startup verification\n\n" + results.map { |r| "- #{r[:name]}: PASS (#{r[:seconds]}s)" }.join("\n") + "\n\nModel inference requests: #{inference}\nMetadata GET requests: #{requests.size - inference}\n")
  puts report.to_json
end
