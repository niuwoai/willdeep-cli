#!/usr/bin/env ruby
# frozen_string_literal: true

# Exercise the real daemon and embedded Web with a local Git fixture, a stub
# GitHub CLI and a loopback model. No user configuration or remote credentials.
require_relative 'verify_session_collaboration'
require 'net/http'
require 'uri'

class AutomationModelFixture < ModelFixture
  GUIDANCE = 'Keep the empty-list regression and verify the two-element example.'
  TESTS = <<~PYTHON
    import unittest
    from count import count

    class CountTests(unittest.TestCase):
        def test_empty(self): self.assertEqual(count([]), 0)
        def test_pair(self): self.assertEqual(count([1, 2]), 2)
  PYTHON
  BRIEF = {
    trigger: '空列表调用 count([])。', current: '报告称结果为 1。', expected: '空列表返回 0。',
    impact: '列表计数与汇总。', references: 'count.py 和 test_count.py', scope: '只改计数函数和对应测试。',
    verification: '用空列表复现，再检查非空列表。', done: '回归测试通过且非空列表行为不变。',
    escalate: '若需要修改调用方，请先确认范围。'
  }.freeze

  def completion(request)
    raise 'tool exposure' unless request.fetch('tools', []).empty?
    raise 'live checkout leaked into model context' if request.to_json.include?('DIRTY_FIXTURE_SENTINEL')

    text = request.fetch('messages').map { |m| m.fetch('content').to_s }.join("\n")
    if request['model'] == 'fixture-incomplete'
      return super.tap { |response| response[:choices][0][:finish_reason] = 'length' }
    end
    if ARGV.include?('--intervention') && text.include?('Implement every listed issue') && !text.include?(GUIDANCE)
      return super.tap { |response| response[:choices][0][:message][:content] = JSON.generate(edits: []) }
    end
    if ARGV.include?('--restart') && text.include?('Implement every listed issue') && !@blocked_once
      @blocked_once = true
      return super.tap { |response| response[:choices][0][:message][:content] = JSON.generate(edits: []) }
    end
    payload = case text
              when /Choose one sandbox test/
                raise 'missing test options' unless text.include?('unittest') && text.include?('count.py')
                { choice: 1 }
              when /Implement every listed issue/
                raise 'incomplete batch' unless ARGV.include?('--intervention') || text.include?('issue-9') || text.include?('/issues/9')
                { edits: [{ path: 'count.py', before: 'return len(items) + 1', after: 'return len(items)' },
                          { path: 'test_count.py', before: 'import unittest', after: TESTS.rstrip }] }
              when /independent reviewer inspecting/
                raise 'missing companion' unless ARGV.include?('--intervention') || text.include?('/issues/9')
                if ARGV.include?('--intervention') && !text.include?(GUIDANCE)
                  raise 'review missing operator guidance'
                end
                if text.include?('Perform static review only')
                  raise 'incorrect evidence' if text.include?('Ran 2 tests')
                  return super.tap { |r| r[:choices][0][:message][:content] = JSON.generate(approved: true, reason: 'Static review accepted the diff.') }
                end
                raise 'missing actual results' unless text.include?('Ran 2 tests') && text.include?('OK')
                @reviews = @reviews.to_i + 1
                @reviews == 1 ? { invalid: true } : { approved: true, reason: 'Both cases pass in the host sandbox.' }
              when /Independently review the actual/
                raise 'missing independent evidence' unless text.include?('AssertionError: 1 != 0') && text.include?('Ran 2 tests') && text.include?('OK')
                raise 'implementation context leaked' if text.include?('fixture diagnosis')
                { approved: true, reason: 'Both empty and nonempty lists have focused coverage.' }
              when /Diagnose the reported failure/
                raise 'missing candidate failure' unless text.include?('AssertionError: 0 != 2')
                { repairable: true, reason: 'fixture diagnosis: return the list length for all inputs.' }
              when /Implement the approved issue/
                if text.include?('fixture diagnosis')
                  { edits: [{ path: 'count.py', before: 'return 0', after: 'return len(items)' }] }
                else
                  { edits: [{ path: 'count.py', before: 'return len(items) + 1', after: 'return 0' },
                            { path: 'test_count.py', before: 'import unittest', after: TESTS.rstrip }] }
                end
              else
                { classification: 'ready', files: %w[count.py test_count.py], brief: BRIEF }
              end
    response = super
    response[:choices][0][:message][:content] = JSON.generate(payload)
    response
  end
end

class DeniedModelFixture < ModelFixture
  def respond(socket)
    return unless socket.gets

    size = 0
    while (line = socket.gets) && line != "\r\n"
      size = line.split(':', 2).last.to_i if line.downcase.start_with?('content-length:')
    end
    socket.read(size)
    body = JSON.generate(error: { message: 'UPSTREAM_BODY_SENTINEL' })
    socket.write("HTTP/1.1 403 Forbidden\r\nContent-Type: application/json\r\nContent-Length: #{body.bytesize}\r\nConnection: close\r\n\r\n#{body}")
  ensure
    socket.close
  end
end

class AutomationProbe
  HOST = '127.0.0.1'
  CONFIG = { revision: 0, enabled: false, interval_minutes: 120, remote: 'upstream', branch: 'develop',
             approval: 'smart', max_repairs: 3, timeout_secs: 300, token_budget: 0, page_size: 10,
             allow_external: false, roles: { triage: {}, implementation: {}, review: {}, diagnosis: {} } }.freeze

  def initialize(root, model, port)
    @root, @model, @port = root, model, port
    @home = File.join(root, 'home')
    @repo = File.join(root, 'demo')
    bin = File.join(root, 'bin')
    FileUtils.mkdir_p([@home, @repo, bin], mode: 0o700)
    { 'git' => 'automation_git.sh', 'gh' => 'automation_github.rb' }.each do |name, fixture|
      FileUtils.install(File.join(__dir__, 'test/fixtures', fixture), File.join(bin, name), mode: 0o700)
    end
    FileUtils.install('/usr/bin/false', File.join(bin, 'agy'), mode: 0o700)
    git = ENV.fetch('PATH').split(File::PATH_SEPARATOR).map { |dir| File.join(dir, 'git') }.find { |exe| File.executable?(exe) }
    @env = { 'HOME' => @home, 'PATH' => [bin, ENV.fetch('PATH')].join(File::PATH_SEPARATOR),
             'WILLDEEP_HOME' => @home, 'WILLDEEP_LANGUAGE' => 'zh-CN', 'WILLDEEP_TELEMETRY_DISABLED' => '1',
             'WILLDEEP_WORKSPACE_CHECKPOINTS' => '0', 'WILLDEEP_LOCAL_DISCOVERY' => '0', 'NO_PROXY' => HOST,
             'GIT_CONFIG_GLOBAL' => File::NULL, 'GIT_CONFIG_NOSYSTEM' => '1', 'GIT_ALLOW_PROTOCOL' => 'file',
             'LANG' => 'en_US.UTF-8', 'AUTOMATION_FIXTURE_GIT' => git, 'AUTOMATION_FIXTURE_ROOT' => root }
    @checks = []
    @http = Net::HTTP.new(HOST, @port, nil)
    @http.read_timeout = 30
  end

  def command(*args, input: '')
    out, error, status = Open3.capture3(@env, *args, stdin_data: input, unsetenv_others: true, chdir: @repo)
    raise "#{args.first} failed: #{error}" unless status.success?
    out.strip
  end

  def prepare
    @config = File.join(@home, 'config.toml')
    File.write(@config, <<~TOML, perm: 0o600)
      version = 1
      default_provider = "fixture"
      [agent]
      auto_title = false
      input_suggestions = false
      [local_model]
      enabled = false
      [providers.fixture]
      provider = "openai-compatible"
      api = "chat-completions"
      api_base = "http://#{HOST}:#{@model.port}/v1"
      api_key = "#{SecureRandom.hex(16)}"
      model = "fixture-model"
    TOML
    if ARGV.include?('--recovery')
      @denied = DeniedModelFixture.new
      provider = File.read(@config).split('[providers.fixture]').last
      File.open(@config, 'a') do |file|
        file.puts '[providers.denied]'
        file.puts provider.sub(":#{@model.port}/v1", ":#{@denied.port}/v1")
      end
    end
    @env['WILLDEEP_CONFIG'] = @config
    command('git', 'init', '-q', '-b', 'develop')
    File.write(File.join(@repo, 'count.py'), "def count(items):\n    return len(items) + 1\n")
    File.write(File.join(@repo, 'test_count.py'), "import unittest\n")
    command('git', 'add', 'count.py', 'test_count.py')
    if ARGV.include?('--pipeline')
      File.write(File.join(@root, 'pipeline'), '1')
      File.write(File.join(@repo, 'VERSION'), "1.2.3-rc3\n")
      command('git', 'add', 'VERSION')
    end
    command('git', 'config', '--local', 'user.name', 'Fixture')
    command('git', 'config', '--local', 'user.email', 'fixture@example.invalid')
    command('git', 'commit', '-qm', 'fixture')
    @head = command('git', 'rev-parse', 'HEAD')
    File.write(File.join(@root, 'head'), @head)
    remote = File.join(@root, 'upstream.git')
    command('git', 'clone', '-q', '--bare', @repo, remote)
    command('git', 'remote', 'add', 'upstream', remote)
    File.write(File.join(@repo, 'count.py'), "# DIRTY_FIXTURE_SENTINEL\n")
    @before = command('git', 'status', '--porcelain')
    @version = command(BIN, '--version').split.fetch(1)
    command(BIN, 'daemon', 'start')
    @started = true
    params = { root: @repo, name: '列表计数', access: 'smart', provider_profile: 'fixture' }
    envelope = JSON.parse(command(BIN, 'api', 'workspace.register', '--params-file', '-', '--ndjson', input: JSON.generate(params)))
    raise 'fixture registration failed' unless envelope['status'] == 'ok'
    @web = Process.spawn(@env, BIN, '--web', '--listen', "#{HOST}:#{@port}", '-w', @repo, '-c', @config,
                         '--language', 'zh-CN', unsetenv_others: true, chdir: @repo)
    wait_for('local Web') do
      @http.get('/health').is_a?(Net::HTTPSuccess)
    rescue SystemCallError
      raise 'Web process exited' if Process.waitpid(@web, Process::WNOHANG)
      false
    end
  end

  def state
    response = @http.get('/api/automations?' + URI.encode_www_form(workspace: @repo))
    raise "GET automations failed: #{response.code} #{response.body[0, 300]}" unless response.is_a?(Net::HTTPSuccess)
    JSON.parse(response.body)
  end

  def post(action, args, id: SecureRandom.uuid, refused: false, origin: "http://#{HOST}:#{@port}")
    body = args.merge(workspace: @repo, request_id: id, action: action)
    response = @http.post('/api/automations', JSON.generate(body), { 'Content-Type' => 'application/json', 'Origin' => origin })
    if refused
      raise "#{action} should be refused, got #{response.code}" unless response.is_a?(Net::HTTPClientError)
      return
    end
    raise "#{action} failed: #{response.code} #{response.body[0, 300]}" unless response.is_a?(Net::HTTPSuccess)
    JSON.parse(response.body)
  end

  def scan
    post('scan', { revision: 1, restart: false })
    view = wait_for('scan') do
      data = state
      data unless %w[running cancelling].include?(data.dig('scan', 'status'))
    end
    raise "unexpected scan: #{view['scan']}" unless view.dig('scan', 'status') == 'completed'
    view.fetch('items').fetch(0)
  end

  def verify_delivery(item)
    grant = { files: %w[count.py test_count.py], test_files: ['test_count.py'],
              command: %w[python3 -m unittest discover], expected_failure: 'AssertionError: 1 != 0',
              allow_push: false, allow_pr: false, exclusive_writer: false }
    args = { revision: 1, number: 7, fingerprint: item.fetch('fingerprint'), base_sha: @head, approval: grant }
    post('approve', args.merge(approval: grant.merge(allow_pr: true)), refused: true)
    post('approve', args.merge(approval: grant.merge(command: %w[python3 script.py])), refused: true)
    raise 'rejected grant started work' unless state.fetch('runs').empty?
    @checks << '在建树及推理前拒绝越权开 PR 和不支持的测试命令'
    id = SecureRandom.uuid
    2.times { post('approve', args, id: id) }
    last_stage = nil
    run = wait_for('local delivery', timeout: CONFIG.fetch(:timeout_secs)) do
      runs = state.fetch('runs')
      raise 'approval replay created duplicate runs' unless runs.size == 1 && runs.first['id'] == id
      stage = runs.first.fetch('stage')
      if stage != last_stage
        warn "Local delivery stage: #{stage}"
        last_stage = stage
      end
      runs.first unless %w[running queued].include?(runs.first['status'])
    end
    raise "delivery failed at #{run['stage']}: #{run['message']}" unless run['status'] == 'completed'
    stages = run.fetch('events').map { |event| event.fetch('stage') }
    raise 'incomplete repair or review' unless run['repairs'] == 1 && stages.count('repair') == 1 &&
      %w[regression verification diagnosis review verified].all? { |stage| stages.include?(stage) }
    sha = command('git', 'rev-parse', '--verify', "refs/heads/#{run.fetch('branch')}")
    raise 'unexpected verified head' unless sha == run['head_sha'] && sha == run['verified'] && sha != @head
    raise 'wrong implementation' unless command('git', 'show', "#{sha}:count.py").end_with?('return len(items)')
    raise 'wrong commit count' unless command('git', 'rev-list', '--count', "#{@head}..#{sha}") == '2'
    @checks << '真实沙箱复现旧版错误，首个候选失败，一轮诊断与修复后通过测试和独立审查'
    post('approve', args, refused: true)
    remote = command('git', 'ls-remote', '--heads', 'upstream').split
    raise 'unexpected remote write' unless remote == [@head, 'refs/heads/develop'] && run['pushed'].empty? && run['pr'].nil?
    raise 'completed brief still offered' unless state.fetch('items').empty?
    @checks << '重复审批未重复派工，核验本地候选提交，未推送或开 PR'
    verify_receipt(args)
  end

  def settled(id)
    wait_for('remote reconciliation', timeout: CONFIG.fetch(:timeout_secs)) do
      run = state.fetch('runs').find { |r| r['id'] == id }
      run unless run.nil? || %w[queued running].include?(run['status'])
    end
  end

  def verify_receipt(args)
    File.write(File.join(@root, 'revised'), '1')
    item = scan
    grant = args.fetch(:approval).merge(allow_push: true, allow_pr: true, exclusive_writer: true)
    id = SecureRandom.uuid
    post('approve', args.merge(approval: grant, fingerprint: item.fetch('fingerprint')), id: id)
    run = settled(id)
    raise "missing pending PR: #{run['message']}" unless run['status'] == 'interrupted' && run['intent'] == 'pr'
    budget = [run['repairs'], run['tokens'], run['head_sha']]
    control = { revision: 1, run_id: id, generation: 0 }
    post('resume', control)
    run = settled(id)
    raise 'unconfirmed intent was lost' unless run['status'] == 'interrupted' && run['intent'] == 'pr'
    post('resume', control, refused: true)
    File.write(File.join(@root, 'visible'), '1')
    post('resume', control.merge(generation: 1))
    run = settled(id)
    raise "unconfirmed receipt: #{run['message']}" unless run['status'] == 'awaiting_ci' && run['pr'] == 12 && run['intent'].nil?
    post('check_ci', control.merge(generation: 2))
    run = settled(id)
    raise "check failed: #{run['message']}" unless run['status'] == 'completed' && run['generation'] == 3
    raise 'unexpected repeated work' unless budget == [run['repairs'], run['tokens'], run['verified']] && File.readlines(File.join(@root, 'writes')) == ["pr\n"]
    @checks << '仅向本地裸仓库推送；模拟建 PR 回执丢失，连续两次恢复只创建一次 PR，按原 SHA 核验模拟 CI，预算不重置'
  end

  def restart_blocked_batch
    run = wait_for('blocked before publication', timeout: 100) do
      record = state.fetch('runs').first
      record if record['status'] == 'blocked'
    end
    raise 'unexpected publication' if run['pr'] || run['intent'] || !run['pushed'].empty?
    params = { revision: run['revision'], run_id: run['id'], generation: run['generation'], restart_builtin: true }
    post('resume', params.merge(generation: run['generation'] + 1), refused: true)
    post('resume', params)
    post('resume', params, refused: true)
    @checks << '阻塞后手动重开，拒绝过期操作和重复请求'
  end

  def verify_batch
    File.write(File.join(@root, 'batch'), '1')
    mode = ARGV.find { |arg| arg.start_with?('--mode=') }&.split('=')&.last || 'smart'
    raise 'invalid verification mode' unless %w[smart custom ci_only skip].include?(mode)
    @report_suffix = "-#{mode}" unless mode == 'smart'
    config = CONFIG.merge(enabled: true, auto_deliver: true, continuous: true, auto_merge: mode != 'skip',
                          issue_scope: 'members', batch_size: 2, delivery_target: 'pr',
                          allow_external: true, builtin_fallback: true, executor_timeout_secs: 15,
                          fallback_route: { executor: 'builtin', profile: 'fixture', model: 'fixture-model' },
                          verification_mode: mode,
                          test_command: mode == 'custom' ? %w[python3 -m unittest discover] : [],
                          roles: CONFIG[:roles].merge(implementation: { executor: 'agy' }))
    if ARGV.include?('--pipeline')
      @report_suffix = '-pipeline'
      config.merge!(develop_pipeline: 'standard', issue_scope: 'label', roles: CONFIG[:roles], builtin_fallback: false)
      post('save', { config: config.merge(issue_scope: 'all') }, refused: true)
      post('save', { config: config.merge(branch: 'main') }, refused: true)
    end
    if ARGV.include?('--recovery')
      config[:recovery_route] = config[:fallback_route]
      config[:roles] = config[:roles].merge(triage: config[:fallback_route].merge(model: 'fixture-incomplete'))
      config[:fallback_route] = config[:fallback_route].merge(profile: 'denied')
      @report_suffix = "#{@report_suffix}-recovery"
    end
    @report_suffix = "#{@report_suffix}-restart" if ARGV.include?('--restart')
    post('save', { config: config.merge(verification_mode: 'custom', test_command: %w[sh test.sh]) }, refused: true)
    post('save', { config: config.merge(verification_mode: 'skip', test_command: [], auto_merge: true) }, refused: true)
    post('save', { config: config.merge(verification_mode: 'ci_only', test_command: [], delivery_target: 'local', auto_merge: false) }, refused: true)
    post('save', { config: config })
    scan
    run = wait_for('automatic batch') { state['runs'].first }
    raise 'not grouped' unless run['numbers'] == [7, 9] && run['automatic']
    @checks << '两条 Issue 共用一次授权、隔离工作树和 PR'
    restart_blocked_batch if ARGV.include?('--restart')
    observed = wait_for('scheduled CI and merge', timeout: 300) do
      data = state
      raise 'duplicate' unless data['runs'].length == 1
      r = data['runs'].first
      raise "unexpected stop: #{r['message']}" if %w[blocked cancelled].include?(r['status'])
      r if r['status'] == 'completed'
    end
    if ARGV.include?('--pipeline')
      raise 'wrong develop head' unless command('git', 'ls-remote', 'upstream', 'refs/heads/develop').split.first == observed['verified']
      raise 'wrong version' unless command('git', 'show', "#{observed['verified']}:VERSION").strip == '1.2.3-rc4'
      log = command('git', 'show', "#{observed['verified']}:CHANGELOG.md")
      raise 'wrong changelog' unless log.scan('## [1.2.3-rc4]').one? && log.include?('#7') && log.include?('#9')
      @checks << '标签限定的全自动交付仅递增一次版本并生成变更记录，CI 等待后通过并复核，模拟远端 develop 指向已验证提交'
    else
      raise 'fallback missing' unless observed['builtin'] && observed['events'].any? { |e| e['stage'] == 'fallback' }
    end
    stages = observed['events'].map { |event| event['stage'] }
    if ARGV.include?('--recovery')
      raise 'backup route not used' unless observed['events'].any? { |e| e['message'].include?('access denied. Trying configured backup model') }
      raise 'provider details leaked' if state.to_json.include?('UPSTREAM_BODY_SENTINEL')
      @checks << '巡检响应截断、外部执行器失败、内置实现返回 HTTP 403 后，已自动通过备用模型继续，执行记录不含上游错误正文'
    end
    if ARGV.include?('--restart')
      raise 'reused checkout' unless stages.include?('restart_builtin') && observed['local_branch'].end_with?('-g2')
    end
    raise 'missing mode' unless observed['verification_mode'] == mode
    raise 'missing review' unless stages.include?('review') && observed['head_sha'] == observed['verified']
    body = JSON.parse(File.read(File.join(@root, 'pr.json'))).fetch('body')
    if %w[smart custom].include?(mode)
      raise 'review interruption was not recovered' unless stages.include?('interrupted') && stages.count('verification') >= 2
      selected = observed['events'].count { |event| event['message'].include?('Selected sandbox test: python3 -m unittest discover') }
      raise 'incorrect selection count' unless selected == (mode == 'smart' ? 1 : 0)
      @checks << '审查返回无效结构后，使用相同测试命令重新验证原提交并独立审查'
    else
      raise 'unexpected test' if observed['events'].any? { |event| event['message'].start_with?('Checking ', 'Selected sandbox test:') && event['stage'] == 'verification' }
      raise 'misleading PR evidence' unless body.include?(mode == 'skip' ? 'Tests skipped' : 'deferred to GitHub CI')
    end
    raise 'incorrect merge state' unless observed['merged'] == config[:auto_merge]
    writes = File.readlines(File.join(@root, 'writes'), chomp: true)
    raise 'unexpected external actions' unless writes == (config[:auto_merge] ? %w[pr merge] : %w[pr])
    raise 'user worktree changed' unless @before == command('git', 'status', '--porcelain')
    @checks << "#{mode} 模式下，内置接手、独立审查和 PR 验证说明符合预期"
    @checks << "模拟 GitHub 操作符合预期（#{writes.join(', ')}），未触碰主工作树"
  end

  def blocked_local_delivery
    item = scan
    id = SecureRandom.uuid
    approval = { autonomous: true, files: [], test_files: [], command: [], expected_failure: '',
                 allow_push: false, allow_pr: false, exclusive_writer: false }
    post('approve', { revision: 1, number: 7, fingerprint: item.fetch('fingerprint'),
                      base_sha: @head, approval: approval }, id: id)
    run = settled(id)
    raise 'expected a blocked local delivery' unless run['status'] == 'blocked' && run['head_sha'].empty?
    { run_id: id, revision: 1, generation: run.fetch('generation') }
  end

  def verify_intervention
    post('save', { config: CONFIG.merge(verification_mode: 'skip', max_repairs: 0) })
    report = post('diagnose', {})
    raise 'incorrect environment report' unless report == {
      'git' => true, 'gh' => true, 'login' => 'ok', 'executors' => { 'builtin' => true }
    }
    @checks << '真实后台检查隔离环境中的 Git、模拟 gh、绑定身份和执行器'
    control = blocked_local_delivery
    summary = state.fetch('scan').fetch('summary')
    expected = { 'reviewed' => 1, 'comments' => 0, 'classification_failed' => [], 'comment_failed' => [], 'cached' => [], 'page' => 1 }
    raise 'incorrect scan outcome' unless expected.all? { |key, value| summary.fetch(key) == value }
    @checks << '巡检结果返回本页分析、缓存、评论与失败统计，交付阻塞不会改写巡检结果'
    held = post('takeover', control)
    run = held.fetch('runs').last
    tree = run.fetch('worktree')
    raise 'missing manual checkout' unless run['status'] == 'manual_hold' && File.directory?(tree)
    raise 'held issue remained visible' unless held.fetch('items').empty?
    post('resume', control, refused: true)
    post('scan', { revision: 1, restart: false })
    wait_for('scan while held') { state.dig('scan', 'status') == 'completed' }
    raise 'held issue returned' unless state['items'].empty? && state['runs'].size == 1
    post('release', control.merge(generation: run.fetch('generation')))
    @checks << '接管后保留工作树、拒绝旧授权、巡检跳过接管项，解除后重新授权'
    retry_with_guidance(blocked_local_delivery)
    raise 'lost held checkout' unless File.directory?(tree)
    raise 'original workspace changed' unless @before == command('git', 'status', '--porcelain')
    raise 'unexpected publication' if File.exist?(File.join(@root, 'writes'))
  end

  def retry_with_guidance(control)
    message = AutomationModelFixture::GUIDANCE
    params = control.merge(guidance: message)
    post('resume', params.merge(guidance: ' '), refused: true)
    post('resume', params)
    post('resume', params, refused: true)
    result = settled(control.fetch(:run_id))
    raise "guided retry failed at #{result['stage']}" unless result['status'] == 'completed'
    raise 'missing verification' unless result['verified'] == result['head_sha'] && !result['verified'].empty?
    raise 'unexpected disclosure or push' if state.to_json.include?(message) || !result['pushed'].empty?
    @checks << '追加指导后在新工作树实现，独立审查接收到要求，仅提交到本地，历史接口不回传原文'
  end

  def verify
    health = @http.get('/health')
    raise 'version mismatch' unless health['x-app-version'] == @version && JSON.parse(health.body)['version'] == @version
    @checks << "CLI、Web 健康检查与版本响应头一致：#{@version}"
    return verify_intervention if ARGV.include?('--intervention')
    raise 'unexpected initial state' unless state['config'].nil? && state['writable']
    post('save', { config: CONFIG }, origin: 'https://unrelated.invalid', refused: true)
    post('scan', { revision: 1, scheduled: true }, refused: true)
    @checks << '拒绝跨站写入和伪造的定时触发'
    id = SecureRandom.uuid
    2.times do
      result = post('save', { config: CONFIG }, id: id)
      raise 'save replay changed revision' unless result.dig('config', 'revision') == 1 && result.dig('binding', 'base_sha') == @head
    end
    post('save', { config: CONFIG.merge(enabled: true) }, id: id, refused: true)
    @checks << '同请求重放不递增修订，异参重放被拒绝'
    item = scan
    count = @model.requests.size
    raise 'incorrect issue or snapshot' unless count.positive? && item.dig('issue', 'number') == 7 && item['base_sha'] == @head && item['classification'] == 'ready'
    raise 'cache miss on unchanged input' unless scan == item && @model.requests.size == count
    raise 'missing cache evidence' unless state.dig('scan', 'summary', 'cached') == [7]
    @checks << '固定基线提取简报，跳过 PR，第二次扫描命中缓存'
    post('reject', { revision: 1, number: 7, fingerprint: 'expired', base_sha: @head }, refused: true)
    verify_delivery(item)
    raise 'Git state changed' unless @before == command('git', 'status', '--porcelain') && @head == command('git', 'rev-parse', 'HEAD')
    raise 'unexpected GitHub operation' if File.exist?(File.join(@root, 'unexpected'))
    @checks << '拒绝过期待办，保留工作区的未提交改动'
  end

  def report(error)
    directory = File.join(ROOT, ARGV.include?('--batch') ? "target/automation-batch#{@report_suffix}" : 'target/automation-verification')
    directory = File.join(ROOT, 'target/automation-intervention') if ARGV.include?('--intervention')
    FileUtils.mkdir_p(directory)
    summary = { passed: !error, checks: @checks, model_calls: @model.requests.size, loopback_only: true }
    File.write(File.join(directory, 'report.json'), JSON.pretty_generate(summary) + "\n")
    lines = ['# 自动化本机验收', '', error ? '未通过' : '通过', '', '真实 Runtime 和 Web，使用本地 Git 仓库、模拟 GitHub 与回环模型。', '']
    File.write(File.join(directory, 'report.md'), (lines + @checks.map { |check| "- #{check}" }).join("\n") + "\n")
    puts JSON.generate(summary)
  end

  def stop
    @denied&.close
    if @web
      begin
        Process.kill('TERM', @web)
        Process.waitpid(@web)
      rescue Errno::ESRCH, Errno::ECHILD
        warn 'Fixture Web had already exited'
      end
    end
    command(BIN, 'daemon', 'stop') if @started
  end
end

if $PROGRAM_NAME == __FILE__
  $stdout.sync = true
  stopping = false
  %w[INT TERM].each { |sig| Signal.trap(sig) { stopping = true } }
  Dir.mktmpdir('wd-automations-') do |dir|
    model = AutomationModelFixture.new
    probe = AutomationProbe.new(File.realpath(dir), model, Integer(ARGV.fetch(0)))
    begin
      probe.prepare
      ARGV.include?('--batch') ? probe.verify_batch : probe.verify
      probe.report(false)
      sleep 0.2 until stopping || ARGV.include?('--assert-only')
    rescue StandardError
      probe.report(true)
      raise
    ensure
      probe.stop
      model.close
    end
  end
end
