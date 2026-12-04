#!/usr/bin/env ruby
# frozen_string_literal: true

require 'base64'
require 'digest'
require 'fileutils'
require 'json'
require 'net/http'
require 'openssl'
require 'open3'
require 'securerandom'
require 'socket'
require 'timeout'
require 'tmpdir'

ROOT = File.expand_path('../../..', __dir__)
WAIT = 15
HOST = '127.0.0.1'
MAX_FRAME = 96 * 1024
CLI = File.expand_path(ENV.fetch('WILLDEEP_BIN', 'target/debug/willdeep'), ROOT)
PILOT = File.expand_path(ENV.fetch('MOBILE_TEST_RELAY_BIN', 'target/debug/examples/mobile_pairing_test_relay'), ROOT)
BROADCAST_FIXTURE = ENV['MOBILE_BROADCAST_FIXTURE']&.then { |path| File.expand_path(path, ROOT) }
PUBLIC_GATEWAY = ENV['MOBILE_PUBLIC_GATEWAY'] == '1'
REPORT_NAME = if PUBLIC_GATEWAY
                'mobile-public-gateway'
              elsif BROADCAST_FIXTURE
                'mobile-broadcast-pilot'
              else
                'mobile-relay-pilot'
              end
REPORT_DIR = File.join(ROOT, 'target', REPORT_NAME)

class Fixture
  def initialize(path)
    @home = File.join(path, 'willdeep')
    @workspace = File.join(path, 'workspace')
    Dir.mkdir(@home, 0o700)
    Dir.mkdir(@workspace, 0o700)
    @env = {
      'HOME' => @home, 'WILLDEEP_HOME' => @home, 'PATH' => '/usr/bin:/bin',
      'WILLDEEP_TELEMETRY_DISABLED' => '1',
      # Defense in depth: even a test that incorrectly ran a model could not use a real provider.
      'WILLDEEP_API_BASE' => 'http://127.0.0.1:9/v1', 'WILLDEEP_MODEL' => 'fixture-model',
      'OPENAI_API_KEY' => 'synthetic-fixture',
    }
    @children = []
    @checks = []
    @host_capability = SecureRandom.urlsafe_base64(32)
    @phone_capability = SecureRandom.urlsafe_base64(32)
  end

  def cli(*args, data: nil)
    input = data.nil? ? '' : JSON.generate(data)
    output, status = Timeout.timeout(WAIT) do
      Open3.capture2(@env, CLI, *args, stdin_data: input, err: File::NULL, unsetenv_others: true)
    end
    raise "fixture CLI failed: #{args.first}" unless status.success?

    output
  end

  def child(*args, input: nil)
    stdin, stdout, waiter = Open3.popen2(@env, *args, err: File::NULL, unsetenv_others: true)
    @children << [stdin, stdout, waiter]
    if input
      stdin.write(input)
      stdin.close
    end
    [stdin, stdout, waiter]
  end

  def readline(io)
    Timeout.timeout(WAIT) { io.gets || raise('fixture exited before readiness') }
  end

  def address(io)
    prefix, endpoint = readline(io).split
    raise 'invalid listening address' unless prefix == 'ready' && endpoint&.match?(/\A127\.0\.0\.1:[1-9][0-9]{0,4}\z/)

    endpoint
  end

  def admin(action, **fields)
    id = SecureRandom.uuid
    @gateway_in.puts(JSON.generate(fields.merge(id: id, action: action)))
    @gateway_in.flush
    reply = JSON.parse(readline(@gateway_out))
    raise "gateway did not execute #{action}" unless reply['ok'] && reply['id'] == id

    reply.fetch('data')
  end

  def describe(label)
    yield
    @checks << label
    puts "PASS #{label}"
  end

  def stop_child(process)
    stdin, stdout, waiter = process
    stdin.close unless stdin.closed?
    stdout.close unless stdout.closed?
    if waiter.alive?
      begin
        Process.kill('TERM', waiter.pid)
      rescue Errno::ESRCH
        # This fixture already exited.
      end
      begin
        Timeout.timeout(WAIT) { waiter.join }
      rescue Timeout::Error
        begin
          Process.kill('KILL', waiter.pid)
        rescue Errno::ESRCH
          # Exited between TERM and KILL.
        end
        waiter.join(WAIT)
      end
    end
  ensure
    @children.delete(process)
  end

  def through_relay(phone_capability: nil)
    room = BROADCAST_FIXTURE ? ['--broadcast-room', @public_room || "mt-pilot-#{SecureRandom.hex(16)}"] : []
    phone_capability ||= @public_route_token || (BROADCAST_FIXTURE ? @host_capability : @phone_capability)
    unless PUBLIC_GATEWAY
      host = child(PILOT, 'host', '--relay', @relay, '--gateway', @gateway_endpoint, *room,
                   input: @host_capability + "\n")
      raise 'pilot host did not register' unless readline(host[1]).strip == 'ready host'
    end

    phone = child(PILOT, 'phone', '--relay', @relay, *room, input: phone_capability + "\n")
    yield Integer(address(phone[1]).split(':').last)
  ensure
    stop_child(phone) if phone
    stop_child(host) if host
  end

  def pin_for(pairing)
    certificate = OpenSSL::X509::Certificate.new(Base64.strict_decode64(pairing.fetch('certificate_der')))
    OpenSSL::X509::Store.new.tap { |store| store.add_cert(certificate) }
  end

  def http(port, store)
    net = Net::HTTP.new(HOST, port, nil)
    net.use_ssl = true
    net.cert_store = store
    net.verify_mode = OpenSSL::SSL::VERIFY_PEER
    net.open_timeout = WAIT
    net.read_timeout = WAIT
    net.start { |connection| yield connection }
  end

  def claim(connection, token)
    request = Net::HTTP::Post.new('/mobile/pair/claim')
    request['Content-Type'] = 'application/json'
    request.body = JSON.generate(pairing_token: token, device_name: 'Isolated relay fixture')
    connection.request(request)
  end

  def websocket(port, store, device_token)
    tcp = Socket.tcp(HOST, port, connect_timeout: WAIT)
    context = OpenSSL::SSL::SSLContext.new
    context.set_params(verify_mode: OpenSSL::SSL::VERIFY_PEER, cert_store: store)
    tls = OpenSSL::SSL::SSLSocket.new(tcp, context)
    tls.sync_close = true
    tls.hostname = HOST
    Timeout.timeout(WAIT) do
      tls.connect
      tls.post_connection_check(HOST)
      key = Base64.strict_encode64(SecureRandom.random_bytes(16))
      tls.write("GET /mobile/ws HTTP/1.1\r\nHost: #{HOST}:#{port}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n" \
                "Sec-WebSocket-Key: #{key}\r\nSec-WebSocket-Version: 13\r\nAuthorization: Bearer #{device_token}\r\n\r\n")
      status = Integer(tls.gets.split.fetch(1))
      headers = {}
      while (line = tls.gets) && line != "\r\n"
        name, value = line.split(':', 2)
        headers[name.downcase] = value&.strip
      end
      if status == 101
        expected = Base64.strict_encode64(Digest::SHA1.digest(key + '258EAFA5-E914-47DA-95CA-C5AB0DC85B11'))
        raise 'invalid websocket handshake' unless headers['sec-websocket-accept'] == expected
      end
      yield tls, status
    end
  ensure
    tls&.close
    tcp&.close unless tcp&.closed?
  end

  def next_opcode(tls)
    header = Timeout.timeout(WAIT) { tls.read(2) }
    header && (header.getbyte(0) & 15)
  end

  def snapshot(tls)
    id = SecureRandom.uuid
    message = JSON.generate(type: 'session.list', id: id, payload: {})
    raise 'fixture message too large' if message.bytesize > 125

    mask = SecureRandom.random_bytes(4).bytes
    bytes = message.bytes.each_with_index.map { |value, index| value ^ mask[index % 4] }
    tls.write(([0x81, 0x80 | bytes.length] + mask + bytes).pack('C*'))
    16.times do
      header = tls.read(2)&.unpack('CC') || raise('missing state snapshot')
      opcode, len = header[0] & 15, header[1] & 127
      len = tls.read(2).unpack1('n') if len == 126
      len = tls.read(8).unpack1('Q>') if len == 127
      raise 'unexpected frame size' if len > MAX_FRAME

      payload = tls.read(len)
      next unless opcode == 1

      frame = JSON.parse(payload)
      return frame.fetch('payload') if frame['type'] == 'state.snapshot' && frame['id'] == id
    end
    raise 'missing correlated state snapshot'
  end

  def run
    cli('daemon', 'start')
    daemon_before = cli('daemon', 'status')[/pid=(\d+)/, 1] || raise('fixture daemon missing')
    registration = JSON.parse(cli('api', 'workspace.register', '--ndjson', '--params-file', '-',
                                  data: { root: @workspace, name: 'Relay Fixture' }))
    workspace = registration.fetch('data').fetch('id')
    _, broker_out, = if BROADCAST_FIXTURE
                       child(BROADCAST_FIXTURE, input: '')
                     else
                       child(PILOT, 'relay', '--lifetime-secs', '120',
                             input: [@host_capability, @phone_capability, ''].join("\n"))
                     end
    @relay = "ws://#{address(broker_out)}"
    @gateway_in, @gateway_out, = if PUBLIC_GATEWAY
                                  child(CLI, 'mobile-public', '--relay-origin', @relay)
                                else
                                  child(CLI, 'mobile-lan', '--bind', "#{HOST}:0")
                                end
    gateway_url = JSON.parse(readline(@gateway_out)).fetch('base_url')
    @gateway_endpoint = gateway_url.delete_prefix('https://')
    describe('relay and real scoped gateway start in isolation') do
      raise 'gateway URI missing' unless @gateway_endpoint.start_with?("#{HOST}:")
    end

    pairing = admin('pair')
    if PUBLIC_GATEWAY
      @public_room = pairing.fetch('relay_room')
      @public_route_token = pairing.fetch('relay_token')
      raise 'invalid public room' unless @public_room.match?(/\Amtr-[a-f0-9]{32}\z/)
      raise 'public route token must differ from the claim token' if @public_route_token == pairing.fetch('pairing_token')
    end
    expiry = Time.iso8601(pairing.fetch('expires_at'))
    raise 'wrong expiry' unless (295..300).cover?((expiry - Time.now).ceil)

    store = pin_for(pairing)
    if BROADCAST_FIXTURE
      describe('same room with a different route token cannot reach the inner TLS gateway') do
        through_relay(phone_capability: @phone_capability) do |port|
          denied = false
          begin
            http(port, store) { |conn| conn.get('/mobile/health') }
          rescue OpenSSL::SSL::SSLError, Errno::ECONNRESET, Errno::EPIPE, EOFError
            denied = true
          end
          raise 'different room token was not isolated' unless denied
        end
      end
    else
      describe('phone role cannot use host transport credentials') do
        port = Integer(@relay.split(':').last)
        Socket.tcp(HOST, port, connect_timeout: WAIT) do |socket|
          key = Base64.strict_encode64(SecureRandom.random_bytes(16))
          socket.write("GET /v1/test/phone HTTP/1.1\r\nHost: #{HOST}:#{port}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n" \
                       "Sec-WebSocket-Key: #{key}\r\nSec-WebSocket-Version: 13\r\nAuthorization: Bearer #{@host_capability}\r\n\r\n")
          raise 'wrong relay role did not return 401' unless readline(socket).split[1] == '401'
        end
      end
    end

    if PUBLIC_GATEWAY
      describe('multiple TLS connections share one public room without mixing streams') do
        through_relay do |first_port|
          http(first_port, store) do |first|
            raise 'first stream unavailable' unless first.get('/mobile/health').code == '200'
            through_relay do |second_port|
              http(second_port, store) do |second|
                raise 'second stream unavailable' unless second.get('/mobile/health').code == '200'
              end
            end
            raise 'first stream lost after second closed' unless first.get('/mobile/health').code == '200'
          end
        end
      end
    end

    device = token = nil
    describe('pinned HTTPS health and one-time five-minute claim through relay') do
      through_relay do |port|
        http(port, store) do |conn|
          health = conn.get('/mobile/health')
          raise 'expected pairing health' unless health.code == '200'
          payload = JSON.parse(health.body)
          raise 'missing native health response envelope' unless payload['ok'] && payload['pairing_allowed'] && payload.fetch('data')['pairing_allowed']
          first = claim(conn, pairing.fetch('pairing_token'))
          raise 'gateway claim refused' unless first.code == '200'

          result = JSON.parse(first.body)
          device = result.fetch('device_id')
          token = result.fetch('device_token')
          native = result.fetch('data')
          raise 'missing native claim response envelope' unless result['ok'] && native.fetch('device').fetch('id') == device && native.fetch('device_token') == token
          raise 'claim did not invalidate the code' unless claim(conn, pairing.fetch('pairing_token')).code == '401'
        end
      end
    end

    describe('paired device has no default session access over tunneled WSS') do
      through_relay do |port|
        websocket(port, store, token) do |tls, status|
          raise 'WSS connection refused' unless status == 101
          state = snapshot(tls)
          raise 'unpaired scope exposed' unless state['museterm_lan'] && state['sessions'].empty? && !state['can_send']
        end
      end
    end

    session = admin('create', workspace_id: workspace).fetch('session_id')
    admin('grant', device_id: device, session_id: session, send: false)
    describe('only the authorized session is visible, still read-only') do
      through_relay do |port|
        websocket(port, store, token) do |tls, status|
          raise 'authorized WSS connection refused' unless status == 101
          state = snapshot(tls)
          raise 'session scope or authorization mismatch' unless state['sessions'].map { |row| row['id'] } == [session] && !state['can_send']
        end
      end
    end

    describe('revoking the device closes its live tunnel and refuses re-entry') do
      through_relay do |port|
        websocket(port, store, token) do |tls, status|
          raise 'authorized WSS connection refused' unless status == 101
          raise 'missing pre-revoke snapshot' unless snapshot(tls)['sessions'].map { |row| row['id'] } == [session]
          admin('revoke', device_id: device)
          raise 'revoking the device left its existing tunnel open' unless next_opcode(tls) == 8
        end
      end
      through_relay do |port|
        websocket(port, store, token) { |_, status| raise 'revoked WSS reconnected' unless status == 401 }
      end
    end
    describe('relay pilot did not replace or stop the fixture Daemon') do
      raise 'fixture daemon was replaced' unless cli('daemon', 'status')[/pid=(\d+)/, 1] == daemon_before
    end
    @checks
  ensure
    @children.reverse_each do |process|
      begin
        stop_child(process)
      rescue StandardError
        # Keep cleaning up the remaining fixtures and the temporary Daemon.
      end
    end
    begin
      cli('daemon', 'stop')
    rescue StandardError
      # The temporary Daemon may already have exited with its last client.
    end
  end
end

require 'time'

if $PROGRAM_NAME == __FILE__
  raise 'build local CLI and pilot binaries first' unless File.executable?(CLI) && File.executable?(PILOT)
  raise 'public gateway fixture requires MOBILE_BROADCAST_FIXTURE' if PUBLIC_GATEWAY && !BROADCAST_FIXTURE
  raise 'broadcast fixture is not executable' if BROADCAST_FIXTURE && !File.executable?(BROADCAST_FIXTURE)
  checks = Dir.mktmpdir('museterm-mobile-relay-pilot-') { |dir| Fixture.new(dir).run }
  FileUtils.mkdir_p(REPORT_DIR, mode: 0o700)
  kind = if PUBLIC_GATEWAY
           'production mobile-public CLI and existing cdnproxy broadcast handler'
         elsif BROADCAST_FIXTURE
           'existing cdnproxy broadcast handler with pilot adapters'
         else
           'independent pilot relay'
         end
  report = { scope: "#{kind} on loopback with inner TLS and a real isolated gateway; no native apps or WAN", checks: checks }
  File.write(File.join(REPORT_DIR, 'result.json'), JSON.pretty_generate(report) + "\n")
  File.write(File.join(REPORT_DIR, 'result.md'), "# MuseTerm relay pilot\n\n#{report[:scope]}\n\n" + checks.map { |step| "- PASS #{step}\n" }.join)
end
