# frozen_string_literal: true

# Exercise the real Web server with a private temporary home and a loopback
# fixture. No cloud, developer profile or production credential is used.
require 'json'
require 'net/http'
require 'securerandom'
require 'socket'
require 'tmpdir'
require 'timeout'
require 'minitest/autorun'

class WebGatewaySetupTest < Minitest::Test
  HOST = '127.0.0.1'
  BIN = ENV.fetch('WILLDEEP_BIN', File.expand_path('../../target/debug/willdeep', __dir__))
  MODEL = 'demo/chat'

  def gateway
    server = TCPServer.new(HOST, 0)
    @base = "http://#{HOST}:#{server.addr[1]}"
    worker = Thread.new do
      loop do
        socket = server.accept
        begin
          respond(socket)
        ensure
          socket.close
        end
      end
    rescue IOError, Errno::EBADF
      raise unless server.closed?
    end
    yield
  ensure
    server&.close
    worker&.join(3)
  end

  def respond(socket)
    path = socket.gets&.split&.at(1)
    authorized = false
    while (line = socket.gets) && !line.strip.empty?
      authorized = true if line.strip.downcase == "authorization: bearer #{@key}"
    end
    allowed = authorized || @public
    status = allowed ? '200 OK' : '401 Unauthorized'
    data = case path
           when '/api/hello' then { name: 'magpie' }
           when '/v1/models' then { data: [{ id: MODEL }] }
           when '/api/tags' then { models: [{ name: MODEL }] }
           else raise 'unexpected probe route'
           end
    body = JSON.generate(allowed ? data : {})
    socket.write("HTTP/1.1 #{status}\r\nContent-Type: application/json\r\nContent-Length: #{body.bytesize}\r\nConnection: close\r\n\r\n#{body}")
  end

  def start_web
    port = TCPServer.open(HOST, 0) { |socket| socket.addr[1] }
    @http = Net::HTTP.new(HOST, port, nil)
    @origin = "http://#{HOST}:#{port}"
    @pid = Process.spawn(@env, BIN, '--web', '--listen', "#{HOST}:#{port}", '-w', @workspace,
                         unsetenv_others: true, chdir: @workspace, in: File::NULL, out: File::NULL, err: File::NULL)
    Timeout.timeout(45) do
      loop do
        response = @http.get('/health')
        if response.is_a?(Net::HTTPSuccess)
          assert_equal JSON.parse(response.body).fetch('version'), response['X-App-Version']
          break
        end
        sleep 0.15
      rescue SystemCallError
        raise 'Web server exited before startup' if Process.waitpid(@pid, Process::WNOHANG)

        sleep 0.15
      end
    end
  end

  def stop_web
    return unless @pid

    Process.kill('TERM', @pid)
    Process.wait(@pid)
  rescue Errno::ESRCH, Errno::ECHILD
    warn 'Gateway fixture Web process already stopped'
  ensure
    @pid = nil
  end

  def call(method, path, code = 200, body = nil)
    headers = { 'Origin' => @origin, 'X-WillDeep-Credentials' => '1', 'Content-Type' => 'application/json' }
    response = @http.send_request(method, path, body && JSON.generate(body), headers)
    assert_equal code, response.code.to_i, "#{method} #{path}"
    return if code == 204

    refute response.body.include?(@key), 'secret echoed'
    JSON.parse(response.body)
  end

  def check_gateway(name)
    path = "/api/setup/local/#{name}"
    catalog = call('GET', path)
    assert catalog.fetch('requires_key')
    request = { base: catalog.fetch('base'), api_key: @key }
    call('POST', path, 403, request.merge(base: 'http://127.0.0.1:1/v1'))
    call('POST', path, 401, request.merge(api_key: 'incorrect'))
    assert_equal [MODEL], call('POST', path, 200, request).fetch('models')
    revision = call('GET', '/api/settings/providers').fetch('revision')
    choice = request.merge(model: MODEL, revision: revision)
    call('PUT', path, 401, choice.except(:api_key))
    call('PUT', path, 204, choice)
    call('PUT', path, 409, choice)
    refute File.read(File.join(@env['WILLDEEP_HOME'], 'config.toml')).include?(@key), 'plaintext config'
    stop_web
    start_web
    assert call('GET', '/api/setup').fetch('ready')
    settings = call('GET', '/api/settings/providers')
    assert_equal "#{name}-gateway", settings.fetch('default_provider')
    assert_equal 'vault', settings.fetch('providers').first.fetch('credential_source')
  end

  def check_public_gateway(name)
    path = "/api/setup/local/#{name}"
    catalog = call('GET', path)
    refute catalog.fetch('requires_key')
    assert_equal [MODEL], catalog.fetch('models')
    revision = call('GET', '/api/settings/providers').fetch('revision')
    call('PUT', path, 204, { base: catalog.fetch('base'), model: MODEL, revision: revision })
    stop_web
    start_web
    assert call('GET', '/api/setup').fetch('ready')
    settings = call('GET', '/api/settings/providers')
    assert_equal name, settings.fetch('default_provider')
    assert_equal 'gateway', settings.fetch('providers').first.fetch('credential_source')
  end

  %w[magpie ollama].product(%w[public protected]).each do |name, mode|
    define_method("test_#{name}_#{mode}") do
      @public = mode == 'public'
      @key = SecureRandom.hex
      gateway do
        Dir.mktmpdir('wd-gateway-') do |home|
          @workspace = File.join(home, 'project')
          Dir.mkdir(@workspace)
          @env = { 'WILLDEEP_HOME' => home, 'HOME' => home, 'PATH' => ENV.fetch('PATH'),
                   'WILLDEEP_TELEMETRY_DISABLED' => '1', 'NO_PROXY' => HOST,
                   'MAGPIE_ADDR' => @base, 'OLLAMA_HOST' => @base }
          begin
            start_web
            @public ? check_public_gateway(name) : check_gateway(name)
          ensure
            stop_web
            system(@env, BIN, 'daemon', 'stop', unsetenv_others: true, out: File::NULL, err: File::NULL)
          end
        end
      end
    end
  end
end
