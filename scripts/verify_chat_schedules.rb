# frozen_string_literal: true
# ruby scripts/verify_chat_schedules.rb /path/to/willdeep /path/to/report-directory
require 'json'
require 'net/http'
require 'fileutils'
require 'rbconfig'

binary, output = ARGV.fetch(0), ARGV.fetch(1)
script = File.join(__dir__, 'management_fixture.rb')
IO.popen({ 'WILLDEEP_FIXTURE_CHAT_SCHEDULE' => '1' }, [RbConfig.ruby, script, binary]) do |fixture|
  begin
    env = JSON.parse(fixture.readline)
    url = env.fetch('web_url')
    raise 'expected isolated fixture' unless env.fetch('root').start_with?('/private/tmp/wdm-') && URI(url).host == '127.0.0.1'
    get = lambda do |path|
      response = Net::HTTP.get_response(URI(url + path))
      raise "GET #{path} returned #{response.code}" unless response.is_a?(Net::HTTPSuccess)
      JSON.parse(response.body)
    end
    raise 'expected empty schedule registry' unless get.call('/api/schedules').fetch('tasks').empty?
    uri = URI(url + '/api/chat/stream')
    request = Net::HTTP::Post.new(uri, 'Content-Type' => 'application/json')
    request.body = JSON.generate(prompt: '每个工作日北京时间早上九点汇总项目进展', workspace: env.fetch('workspace'),
                                 language: 'zh-CN', attachments: [], approval_mode: 'full_access', approval_confirm: true)
    response = Net::HTTP.start(uri.host, uri.port, read_timeout: 45) { |client| client.request(request) }
    raise "chat returned #{response.code}" unless response.is_a?(Net::HTTPSuccess)
    calls = JSON.parse(File.read(File.join(env.fetch('root'), 'provider-requests.json')))
    tools = %w[schedule_task list_scheduled_tasks get_scheduled_task_history manage_scheduled_task complete_scheduled_task]
    raise 'native scheduler tools missing from main chat' unless calls.any? { |call| (tools - call.fetch('tools', [])).empty? }
    tasks = get.call('/api/schedules').fetch('tasks')
    raise 'expected one task created by the model' unless tasks.size == 1
    task = tasks.first.fetch('task')
    sessions = get.call('/api/sessions')
    raise 'wrong conversation' unless sessions.size == 1 && task['origin_session_id'] == sessions.first.fetch('id') && task['continue_in_session']
    raise 'wrong project' unless File.realpath(task.fetch('workspace')) == File.realpath(env.fetch('workspace'))
    raise 'wrong schedule' unless task['enabled'] && task['timezone'] == 'Asia/Shanghai' && task['schedule'] == { 'kind' => 'weekdaysAt', 'hour' => 9, 'minute' => 0 }
    report = { status: 'passed', version: get.call('/health').fetch('version'), checks: %w[native_tools_without_plugin chat_creation settings_visibility session_binding workspace_binding local_time] }
    FileUtils.mkdir_p(output)
    File.write(File.join(output, 'chat-schedules.json'), JSON.pretty_generate(report) + "\n")
    File.write(File.join(output, 'chat-schedules.md'), "# 主聊天定时任务验收\n\n#{report[:version]} 通过。隔离 Runtime 和模拟模型，未安装调度插件。\n\n模拟模型通过主聊天创建工作日 09:00 的任务，管理页接口可见，当前会话、项目和时区均匹配。\n")
    puts JSON.generate(report)
  ensure
    begin
      Process.kill('TERM', fixture.pid)
    rescue Errno::ESRCH
      # The fixture already exited on startup failure.
    end
  end
end
