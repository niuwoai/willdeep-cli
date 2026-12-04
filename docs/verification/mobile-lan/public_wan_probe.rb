#!/usr/bin/env ruby
# frozen_string_literal: true

# Disposable acceptance fixture only: no saved device credentials or real workspaces.
require_relative 'relay_pilot'

WSS_ORIGIN = 'wss://j.niuwoai.com'
WINDOW_SECONDS = 300
SYNC_WAIT = 60
ADB = ENV.fetch('ADB', File.join(Dir.home, 'Library/Android/sdk/platform-tools/adb'))
TEST = 'com.willdeep.android.PublicRelayLivePairingTest#publicShortCodeClaimsOverCellularAndRevokes'
RUNNER = 'com.willdeep.android.test/androidx.test.runner.AndroidJUnitRunner'
MTR_ALPHABET = '0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ $%*+-./:'

class PublicWanFixture < Fixture
  def start_gateway
    cli('daemon', 'start')
    @daemon_started = true
    registration = JSON.parse(cli('api', 'workspace.register', '--ndjson', '--params-file', '-',
                                  data: { root: @workspace, name: 'Synthetic acceptance' }))
    @workspace_id = registration.fetch('data').fetch('id')
    @gateway_in, @gateway_out, = child(CLI, 'mobile-public')
    ready = JSON.parse(readline(@gateway_out))
    scope = ready.fetch('base_url')
    raise 'public gateway is not isolated' unless ready['type'] == 'ready' && scope.match?(%r{\Ahttps://127\.0\.0\.1:[1-9][0-9]{0,4}\z})

    @pairing = admin('pair')
    raise 'missing synthetic room' unless @pairing.fetch('relay_room').match?(/\Amtr-[a-f0-9]{32}\z/)
    expiry = Time.iso8601(@pairing.fetch('expires_at'))
    remaining = (expiry - Time.now).ceil
    raise 'incorrect pairing lifetime' unless (WINDOW_SECONDS - 5..WINDOW_SECONDS).cover?(remaining)
  end

  def short_code
    room = [@pairing.fetch('relay_room').delete_prefix('mtr-')].pack('H*')
    route = Base64.urlsafe_decode64(@pairing.fetch('relay_token'))
    claim = Base64.urlsafe_decode64(@pairing.fetch('pairing_token'))
    anchor = Digest::SHA256.digest(Base64.strict_decode64(@pairing.fetch('certificate_der')))
    expiry = [Time.iso8601(@pairing.fetch('expires_at')).to_i].pack('N')
    raise 'invalid fixture credentials' unless [room.bytesize, route.bytesize, claim.bytesize] == [16, 32, 32] && route != claim

    encoded = (room + route + claim + anchor + expiry).bytes.each_slice(2).map do |hi, lo|
      value = lo ? hi * 256 + lo : hi
      first = MTR_ALPHABET[value % 45]
      second = MTR_ALPHABET[value / 45 % 45]
      lo ? first + second + MTR_ALPHABET[value / 2025] : first + second
    end.join
    'MTR1:' + encoded
  end

  def cleanup
    @children.reverse.dup.each do |child_process|
      stop_child(child_process)
    rescue StandardError
      warn 'fixture subprocess cleanup reported an error'
    end
    cli('daemon', 'stop') if @daemon_started
  end

  def probe
    describe('isolated gateway connected to the existing public WSS') { start_gateway }
    describe('the real WSS delivers pinned HTTPS and never needs the inner claim token') do
      _, output, = child(PILOT, 'phone', '--relay', WSS_ORIGIN, '--broadcast-room', @pairing.fetch('relay_room'),
                         input: @pairing.fetch('relay_token') + "\n")
      port = Integer(address(output).split(':').last)
      http(port, pin_for(@pairing)) do |connection|
        health = connection.get('/mobile/health')
        raise 'public WSS could not deliver pinned health' unless health.code == '200' && JSON.parse(health.body)['pairing_allowed']
      end
    end
    @checks
  ensure
    cleanup
  end

  def adb(*args)
    output, status = Timeout.timeout(WAIT) { Open3.capture2e(ADB, '-d', *args) }
    raise "USB command failed: #{args.first}" unless status.success?

    output
  end

  def verify_cellular
    until Process.clock_gettime(Process::CLOCK_MONOTONIC) >= @cellular_deadline
      info = adb('shell', 'dumpsys', 'connectivity')
      active = info[/Active default network:\s+(\d+)/, 1]
      network = active && info.lines.find { |line| line.include?("NetworkAgentInfo{network{#{active}}") }
      return if network && network.include?('CELLULAR') && network.include?('VALIDATED') && !network.match?(/Transports:.*\b(?:WIFI|VPN)\b/)

      sleep 0.5
    end
    raise 'Android default network did not become validated cellular'
  end

  def sync_stage(socket, expected)
    observed = Timeout.timeout(SYNC_WAIT) { socket.gets&.strip }
    raise "phone did not reach #{expected}" unless observed == expected
  end

  def redact(line)
    line.gsub(/MTR1:[0-9A-Z $%*+\-.\/:]+/, 'MTR1:<redacted>')
        .gsub(/Bearer [A-Za-z0-9_\-\.=]+/, 'Bearer <redacted>')
        .gsub(/[A-Za-z0-9_\-]{43,}/, '<redacted>')
        .slice(0, 200)
  end

  def read_instrument_result(pipe)
    result = pipe.read
    @instrument_output = result
    stage = result[/AssertionError: ((?:MTR1 parsing|Pinned TLS handshake|Gateway health|Pairing claim|Paired WebSocket upgrade|Revoked credential upgrade|Unscoped snapshot|Read-only snapshot|Revocation close)\s*(?:failed \([^)]{1,60}\)|did not arrive))/, 1]
    @instrument_stage = stage
    result.match?(/OK \(1 test\)/) && !result.include?('FAILURES!!!')
  end

  def phone
    raise 'USB phone is unavailable' unless adb('get-state').strip == 'device'
    raise 'the signed instrumentation test package is missing' unless adb('shell', 'pm', 'list', 'instrumentation').include?(RUNNER)
    raise 'mobile data is not enabled' unless adb('shell', 'settings', 'get', 'global', 'mobile_data').strip == '1'
    wifi = adb('shell', 'settings', 'get', 'global', 'wifi_on').strip
    raise 'unknown original Wi-Fi state' unless %w[0 1].include?(wifi)

    start_gateway
    control = TCPServer.new(HOST, 0)
    port = control.local_address.ip_port
    reverse = "tcp:#{port}"
    adb('reverse', '--no-rebind', reverse, reverse)
    reversed = true
    if wifi == '1'
      restore_wifi = true
      adb('shell', 'svc', 'wifi', 'disable')
    end
    @cellular_deadline = Process.clock_gettime(Process::CLOCK_MONOTONIC) + WAIT
    verify_cellular
    out, wait = Open3.popen2(ADB, '-d', 'shell', 'am', 'instrument', '-w', '-r', '-e', 'class', TEST,
                            '-e', 'fixturePort', port.to_s, RUNNER, err: File::NULL).then do |input, output, waiter|
      input.close
      [output, waiter]
    end
    result = Thread.new { read_instrument_result(out) }
    client = Timeout.timeout(WAIT) { control.accept }
    describe('phone default transport is validated cellular; USB is only the fixture control channel') do
      # Cellular status is checked inside the Android process before it connects here.
      client.puts(short_code)
      sync_stage(client, 'paired')
    end
    device = admin('devices').fetch('devices')
    raise 'fixture did not pair exactly one device' unless device.length == 1
    device_id = device.first.fetch('id')
    describe('Android read the short code and claimed a read-only device over public WSS') do
      raise 'unexpected default grants' unless device.first.fetch('grants').empty?
      session = admin('create', workspace_id: @workspace_id).fetch('session_id')
      admin('grant', device_id: device_id, session_id: session, send: false)
      client.puts('granted')
      sync_stage(client, 'scoped')
    end
    describe('Mac revocation closed the phone connection and refused re-entry') do
      admin('revoke', device_id: device_id)
      client.puts('revoked')
      sync_stage(client, 'done')
      raise 'phone instrumentation did not pass' unless result.join(WAIT) && result.value && wait.join(WAIT)&.value&.success?
    end
    @checks
  rescue StandardError
    # When the control peer closes on a test assertion, let the runner emit its redacted stage.
    result&.join(30)
    warn(@instrument_stage) if @instrument_stage
    if @instrument_output
      lines = @instrument_output.lines
      classes = lines.filter_map { |line| line[/^\s*([\w.$]+(?:Exception|Error))(?::|$)/, 1] }.uniq
      warn("Failure classes: #{classes.join(', ')}") unless classes.empty?
      lines.grep(/at com\.willdeep\.android\.PublicRelayLivePairingTest/).first(6).each do |line|
        warn(redact(line.strip))
      end
    end
    raise
  ensure
    client&.close
    control&.close
    if wait&.alive?
      begin
        Process.kill('TERM', wait.pid)
      rescue Errno::ESRCH
        # The adb process closed naturally.
      end
      wait.join(WAIT)
    end
    out&.close unless out&.closed?
    begin
      adb('reverse', '--remove', reverse) if reversed
    ensure
      begin
        adb('shell', 'svc', 'wifi', 'enable') if restore_wifi
      ensure
        cleanup
      end
    end
  end
end

if $PROGRAM_NAME == __FILE__
  mode = ARGV.fetch(0)
  raise 'expected --probe or --phone' unless %w[--probe --phone].include?(mode)
  raise 'missing gateway binary' unless File.executable?(CLI)
  raise 'missing pilot connector binary' if mode == '--probe' && !File.executable?(PILOT)

  checks = Dir.mktmpdir('isolated-mobile-wan-') do |dir|
    fixture = PublicWanFixture.new(dir)
    mode == '--probe' ? fixture.probe : fixture.phone
  end
  dir = File.join(ROOT, 'target', 'mobile-public-wan')
  FileUtils.mkdir_p(dir, mode: 0o700)
  name = mode.delete_prefix('--')
  File.write(File.join(dir, "#{name}.json"), JSON.pretty_generate(scope: name, checks: checks) + "\n")
  File.write(File.join(dir, "#{name}.md"), "# Public mobile pairing: #{name}\n\n" + checks.map { |check| "- PASS #{check}\n" }.join)
end
