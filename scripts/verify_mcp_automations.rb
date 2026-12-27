#!/usr/bin/env ruby
# frozen_string_literal: true

# End-to-end integration test for `willdeep mcp serve` and `--read-only` against
# a real local Runtime Daemon, local Git repo fixture, and stubbed `gh` CLI.
require 'fileutils'
require 'json'
require 'open3'
require 'securerandom'
require 'tmpdir'

ROOT = File.expand_path('..', __dir__)
BIN = ENV.fetch('WILLDEEP_BIN', File.join(ROOT, 'target/debug/willdeep'))

class McpClient
  def initialize(env, cwd, read_only: false)
    args = [BIN, 'mcp', 'serve']
    args << '--read-only' if read_only
    @stdin, @stdout, @stderr, @wait = Open3.popen3(env, *args, unsetenv_others: true, chdir: cwd)
    @next_id = 0
  end

  def notify(method, params = nil)
    msg = { jsonrpc: '2.0', method: method }
    msg[:params] = params unless params.nil?
    @stdin.puts(JSON.generate(msg))
    @stdin.flush
  end

  def request(method, params = nil)
    @next_id += 1
    id = @next_id
    msg = { jsonrpc: '2.0', id: id, method: method }
    msg[:params] = params unless params.nil?
    @stdin.puts(JSON.generate(msg))
    @stdin.flush
    line = @stdout.gets
    raise "MCP server closed stdout unexpectedly (stderr: #{@stderr.read})" if line.nil?
    # Verify strictly valid single-line JSON-RPC frame on stdout.
    parsed = JSON.parse(line)
    raise "mismatched id #{parsed['id']} != #{id}" unless parsed['id'] == id

    parsed
  end

  def call_tool(name, arguments = {})
    resp = request('tools/call', { name: name, arguments: arguments })
    raise "unexpected RPC error for #{name}: #{resp['error']}" if resp['error']

    result = resp.fetch('result')
    text = result.fetch('content').fetch(0).fetch('text')
    [JSON.parse(text), result.fetch('isError')]
  end

  def close
    @stdin.close unless @stdin.closed?
    @stdout.close unless @stdout.closed?
    err = @stderr.read
    @stderr.close unless @stderr.closed?
    status = @wait.value
    raise "MCP server exited with #{status.exitstatus}: #{err}" unless status.success?
  end
end

def run_cmd(env, cwd, *args, input: '')
  out, err, status = Open3.capture3(env, *args, stdin_data: input, unsetenv_others: true, chdir: cwd)
  raise "#{args.join(' ')} failed: #{err}" unless status.success?

  out.strip
end

Dir.mktmpdir('wd-mcp-automations-') do |root|
  home = File.join(root, 'home')
  repo = File.join(root, 'demo')
  ro_repo = File.join(root, 'readonly-demo')
  unregistered = File.join(root, 'unregistered')
  bin_dir = File.join(root, 'bin')
  FileUtils.mkdir_p([home, repo, ro_repo, unregistered, bin_dir], mode: 0o700)

  { 'git' => 'automation_git.sh', 'gh' => 'automation_github.rb' }.each do |name, fixture|
    FileUtils.install(File.join(ROOT, 'scripts/test/fixtures', fixture), File.join(bin_dir, name), mode: 0o700)
  end
  real_git = ENV.fetch('PATH').split(File::PATH_SEPARATOR).map { |d| File.join(d, 'git') }.find { |p| File.executable?(p) }
  raise 'git not found' unless real_git

  env = {
    'HOME' => home,
    'PATH' => [bin_dir, ENV.fetch('PATH')].join(File::PATH_SEPARATOR),
    'WILLDEEP_HOME' => home,
    'WILLDEEP_TELEMETRY_DISABLED' => '1',
    'WILLDEEP_LOCAL_DISCOVERY' => '0',
    'WILLDEEP_WORKSPACE_CHECKPOINTS' => '0',
    'NO_PROXY' => '127.0.0.1,localhost',
    'GIT_CONFIG_GLOBAL' => File::NULL,
    'GIT_CONFIG_NOSYSTEM' => '1',
    'GIT_ALLOW_PROTOCOL' => 'file',
    'LANG' => 'en_US.UTF-8',
    'AUTOMATION_FIXTURE_GIT' => real_git,
    'AUTOMATION_FIXTURE_ROOT' => root
  }

  # Initialize demo repo and readonly repo with bare upstream.
  [repo, ro_repo].each do |dir|
    run_cmd(env, dir, 'git', 'init', '-q', '-b', 'develop')
    File.write(File.join(dir, 'count.py'), "def count(items):\n    return len(items)\n")
    run_cmd(env, dir, 'git', 'add', 'count.py')
    run_cmd(env, dir, 'git', 'config', '--local', 'user.name', 'Fixture')
    run_cmd(env, dir, 'git', 'config', '--local', 'user.email', 'fixture@example.invalid')
    run_cmd(env, dir, 'git', 'commit', '-qm', 'init')
  end
  head = run_cmd(env, repo, 'git', 'rev-parse', 'HEAD')
  File.write(File.join(root, 'head'), head)
  bare = File.join(root, 'upstream.git')
  run_cmd(env, repo, 'git', 'clone', '-q', '--bare', repo, bare)
  run_cmd(env, repo, 'git', 'remote', 'add', 'upstream', bare)
  run_cmd(env, ro_repo, 'git', 'remote', 'add', 'upstream', bare)

  begin
    # 1. Verify unavailable error before daemon starts.
    pre = McpClient.new(env, repo, read_only: true)
    init_resp = pre.request('initialize', { protocolVersion: '2025-06-18', capabilities: {}, clientInfo: { name: 'test', version: '1' } })
    raise "bad serverInfo: #{init_resp}" unless init_resp.dig('result', 'serverInfo', 'name') == 'willdeep-automations'
    pre.notify('notifications/initialized')
    body, is_err = pre.call_tool('automation_overview')
    raise "expected unavailable error, got #{body} (#{is_err})" unless is_err && body.dig('error', 'code') == 'unavailable'
    pre.close

    # 2. Start Runtime Daemon and register read-only workspace.
    run_cmd(env, repo, BIN, 'daemon', 'start')
    reg_ro = JSON.parse(run_cmd(env, ro_repo, BIN, 'api', 'workspace.register', '--params-file', '-', '--ndjson',
                                input: JSON.generate({ root: ro_repo, name: 'RO Demo', access: 'read_only' })))
    raise "ro register failed: #{reg_ro}" unless reg_ro['status'] == 'ok'

    # 3. Writable MCP session: full lifecycle + idempotency + concurrency conflicts + resources.
    client = McpClient.new(env, repo, read_only: false)
    client.request('initialize', { protocolVersion: '2025-06-18', capabilities: {}, clientInfo: { name: 'test', version: '1' } })
    client.notify('notifications/initialized')
    tools = client.request('tools/list').dig('result', 'tools')
    raise "expected 13 tools, got #{tools.size}" unless tools.size == 13

    # Overview sees unregistered ro_repo in available_workspaces.
    ov, err = client.call_tool('automation_overview')
    raise "overview failed: #{ov}" if err
    avail_paths = ov.fetch('available_workspaces').map { |w| w.fetch('path') }
    raise "expected ro_repo in available_workspaces: #{avail_paths}" unless avail_paths.include?(File.realpath(ro_repo))

    # Add repo project via MCP.
    added, err = client.call_tool('automation_add_project', { path: repo })
    raise "add_project failed: #{added}" if err
    project_entry = added.fetch('projects').find { |p| p.fetch('workspace') == File.realpath(repo) }
    raise "added repo missing from overview: #{added}" unless project_entry
    workspace_id = project_entry.fetch('workspace_id')

    # Save global skills.
    g_out, err = client.call_tool('automation_save_global', { skills: ['magpie-style-dev-paradigm'] })
    raise "save_global failed: #{g_out}" if err
    raise "global skills mismatch: #{g_out}" unless g_out.dig('global', 'skills') == ['magpie-style-dev-paradigm']

    # Save repo config with explicit request_id -> idempotent replay & conflict detection.
    cfg = {
      revision: 0, enabled: false, interval_minutes: 60, remote: 'upstream', branch: 'develop',
      approval: 'smart', max_repairs: 2, timeout_secs: 180, token_budget: 0, allow_external: false,
      roles: { triage: {}, implementation: {}, review: {}, diagnosis: {} }, page_size: 10
    }
    req_id = SecureRandom.uuid
    s1, err = client.call_tool('automation_save', { workspace: repo, config: cfg, request_id: req_id })
    raise "save failed: #{s1}" if err
    raise "expected revision 1: #{s1}" unless s1.dig('config', 'revision') == 1 && s1.dig('binding', 'base_sha') == head

    # Replay same request_id + same params -> returns revision 1 without incrementing.
    s2, err = client.call_tool('automation_save', { workspace: repo, config: cfg, request_id: req_id })
    raise "idempotent replay failed: #{s2}" if err
    raise "replay incremented revision: #{s2}" unless s2.dig('config', 'revision') == 1

    # Replay same request_id + different params -> conflict!
    conflict_body, is_err = client.call_tool('automation_save', { workspace: repo, config: cfg.merge(enabled: true), request_id: req_id })
    raise "expected conflict on mismatched replay: #{conflict_body}" unless is_err && conflict_body.dig('error', 'code') == 'conflict'

    # Stale revision (0 instead of 1) with fresh request_id -> conflict!
    stale_body, is_err = client.call_tool('automation_save', { workspace: repo, config: cfg, request_id: SecureRandom.uuid })
    raise "expected conflict on stale revision: #{stale_body}" unless is_err && stale_body.dig('error', 'code') == 'conflict'

    # List single repo view & read MCP resources.
    listed, err = client.call_tool('automation_list', { workspace: repo })
    raise "list failed: #{listed}" if err
    raise "list revision mismatch" unless listed.dig('config', 'revision') == 1

    # A closed issue exercises direct lookup without consulting a model or creating a delivery.
    File.write(File.join(root, 'targeted'), '1')
    selection = { workspace: repo, revision: 1, issue_numbers: [9] }
    [[], [0], [9, 9], [1, 2, 3, 4]].each do |invalid|
      rejected, err = client.call_tool('automation_scan', selection.merge(issue_numbers: invalid))
      raise 'invalid selection accepted' unless err && rejected.dig('error', 'code') == 'invalid_request'
    end
    accepted, err = client.call_tool('automation_scan', selection)
    raise "targeted scan failed: #{accepted}" if err
    100.times do
      listed, err = client.call_tool('automation_list', { workspace: repo })
      raise 'targeted scan unavailable' if err
      break unless listed.dig('scan', 'status') == 'running'
      sleep 0.1
    end
    scan = listed.fetch('scan')
    raise "unexpected targeted scan: #{scan}" unless scan['status'] == 'completed' &&
      scan['issue_numbers'] == [9] && listed['items'].empty? && listed['runs'].empty?

    res_list = client.request('resources/list').dig('result', 'resources')
    res_uris = res_list.map { |r| r.fetch('uri') }
    project_uri = "willdeep://automations/projects/#{workspace_id}"
    raise "missing resources: #{res_uris}" unless res_uris.include?('willdeep://automations/overview') &&
      res_uris.include?('willdeep://automations/skills') && res_uris.include?(project_uri)

    project_res = JSON.parse(client.request('resources/read', { uri: project_uri }).dig('result', 'contents', 0, 'text'))
    raise "resource view mismatch" unless project_res.dig('config', 'revision') == 1

    # Unregistered workspace rejected with forbidden.
    unreg_body, is_err = client.call_tool('automation_list', { workspace: unregistered })
    raise "expected forbidden for unregistered workspace: #{unreg_body}" unless is_err && unreg_body.dig('error', 'code') == 'forbidden'

    # Read-only workspace rejects write delivery approval with forbidden.
    ro_body, is_err = client.call_tool('automation_approve', {
      workspace: ro_repo, revision: 0, number: 1, fingerprint: 'fp', base_sha: head,
      approval: { autonomous: false, files: ['count.py'], test_files: [], command: ['pytest'], expected_failure: 'err', allow_push: false, allow_pr: false, exclusive_writer: false }
    })
    raise "expected forbidden on read-only workspace: #{ro_body}" unless is_err && ro_body.dig('error', 'code') == 'forbidden'

    # Remove project and verify it disappears from tracked projects.
    removed, err = client.call_tool('automation_remove_project', { workspace_id: workspace_id })
    raise "remove_project failed: #{removed}" if err
    raise "project still tracked after removal" if removed.fetch('projects').any? { |p| p['workspace_id'] == workspace_id }

    client.close

    # 4. --read-only MCP server: only 2 tools advertised, mutations rejected, reads & resources work.
    ro_client = McpClient.new(env, repo, read_only: true)
    ro_client.request('initialize', { protocolVersion: '2025-06-18', capabilities: {}, clientInfo: { name: 'ro-test', version: '1' } })
    ro_client.notify('notifications/initialized')
    ro_tools = ro_client.request('tools/list').dig('result', 'tools').map { |t| t.fetch('name') }
    raise "unexpected read-only tools: #{ro_tools}" unless ro_tools == %w[automation_overview automation_list]

    denied, is_err = ro_client.call_tool('automation_save_global', { skills: [] })
    raise "expected read_only denial: #{denied}" unless is_err && denied.dig('error', 'code') == 'read_only'
    denied, is_err = ro_client.call_tool('automation_scan', selection)
    raise 'read-only targeted scan accepted' unless is_err && denied.dig('error', 'code') == 'read_only'

    ro_ov, is_err = ro_client.call_tool('automation_overview')
    raise "read-only overview failed: #{ro_ov}" if is_err
    raise "global skills should remain unchanged" unless ro_ov.dig('global', 'skills') == ['magpie-style-dev-paradigm']

    skills_res = JSON.parse(ro_client.request('resources/read', { uri: 'willdeep://automations/skills' }).dig('result', 'contents', 0, 'text'))
    raise "skills resource mismatch" unless skills_res.dig('global', 'skills') == ['magpie-style-dev-paradigm']
    ro_client.close

    puts 'MCP AUTOMATIONS E2E VERIFICATION PASSED'
  ensure
    system(env, BIN, 'daemon', 'stop', unsetenv_others: true, out: File::NULL, err: File::NULL)
  end
end
