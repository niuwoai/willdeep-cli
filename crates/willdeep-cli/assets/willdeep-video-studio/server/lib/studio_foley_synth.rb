# frozen_string_literal: true

# Offline foley. One 24 kHz mono stem, mixed in half-second blocks. Every
# voice owns its noise stream, so other voices never advance its clock.
class StudioFoleySynth
  RATE = 24_000
  MS = RATE / 1000
  TAU = 2 * Math::PI
  BLOCK = RATE / 2

  def initialize(events, ms, seed)
    @samples = ms * MS
    counts = Hash.new(0)
    @voices = events.map do |e|
      kind = e.fetch("kind")
      counts[kind] += 1
      # Stable per-kind variation. Do not use the process-random String#hash.
      n = (seed * 1_000_003 + kind.each_byte.reduce(0) { |a, b| a * 31 + b } + counts[kind]) % 2_147_483_646
      Voice.new(e, n + 1)
    end
  end

  def write(path)
    size = @samples * 2
    File.open(path, "wb") do |file|
      file.write(["RIFF", 36 + size, "WAVEfmt ", 16, 1, 1, RATE, RATE * 2, 2, 16, "data", size].pack("a4Va8VvvVVvva4V"))
      last = -1
      0.step(@samples - 1, BLOCK) do |start|
        count = [@samples - start, BLOCK].min
        mix = Array.new(count, 0.0)
        @voices.each { |voice| voice.mix(mix, start) if voice.start < start + count && voice.stop > start }
        mix.map! { |v| (30_000 * Math.tanh(v)).round }
        file.write(mix.pack("s<*"))
        percent = (start + count) * 100 / @samples
        yield percent if block_given? && percent > last
        last = percent
      end
    end
    path
  end

  class Voice
    attr_reader :start, :stop

    def initialize(event, seed)
      @kind, @seed = event.fetch("kind"), seed
      @start = event.fetch("atMs") * MS
      @size = event.fetch("durationMs") * MS
      @stop = @start + @size
      @gain = 10.0**(event.fetch("gainDb") / 20.0)
      @air = @low = @water = @last = @phase = 0.0
      @period = TAU / RATE
      @drops = []
      @tap = 0
      @next_tap = 0
      @buffer = []
      @ambient = %w[rain roomtone].include?(@kind)
      @fade = [(@ambient ? 120 : 12) * MS, @size / 3].min
      @rise = @ambient ? @fade : MS
    end

    def mix(buffer, first)
      offset = [first - @start, 0].max
      finish = [first + buffer.size - @start, @size].min
      out = @start + offset - first
      (offset...finish).each do |i|
        value = case @kind
                when "roomtone" then room(i)
                when "rain" then rain
                when "whoosh" then sweep(i)
                else percussion(i)
                end
        value *= i.fdiv(@rise) if i < @rise
        value *= (@size - i - 1).fdiv(@fade) if @size - i <= @fade
        buffer[out] += @gain * value
        out += 1
      end
    end

    private

    def noise
      @seed = @seed * 48_271 % 2_147_483_647
      @seed / 1_073_741_824.0 - 1.0
    end

    # Ventilation, low mains hum and slow flutter. No DC offset.
    def room(i)
      @low += 0.063 * (noise - @low)
      @air += 0.35 * (noise - @air)
      @last += 0.008 * (@low - @last)
      t = @period * i
      0.057 * (@low - @last) + 0.009 * @air +
        (0.006 * Math.sin(100 * t) + 0.003 * Math.sin(151 * t)) * (1 + 0.16 * Math.sin(0.22 * t))
    end

    # Two coloured noise bands and individual decaying water resonances.
    def rain
      n = noise
      @low += 0.12 * (n - @low)
      @air += 0.69 * (n - @air)
      if n > 0.998 && @drops.size < 6
        @drops << [0.0, @period * (1800 + 1300 * noise), 0.039 + 0.022 * noise]
      end
      value = 0.077 * @low + 0.046 * (@air - @low)
      @drops.each do |drop|
        value += Math.sin(drop[0]) * drop[2]
        drop[0] += drop[1]
        drop[2] *= 0.995
      end
      @drops.delete_if { |drop| drop[2] < 0.0003 }
      value
    end

    # A band of air opens towards the midpoint, then drops in pitch.
    def sweep(i)
      x = i.fdiv(@size)
      peak = Math.sin(Math::PI * x)
      @low += (0.025 + 0.52 * peak**3) * (noise - @low)
      @air += 0.042 * (@low - @air)
      @phase += @period * (85 + 260 * (1 - x))
      peak**2 * (0.29 * (@low - @air) + 0.035 * Math.sin(@phase))
    end

    def percussion(i)
      if i == @next_tap
        @onset = i
        case @kind
        when "footsteps"
          @next_tap += ((458 + noise * 48) * MS).round
          @buffer = foot(@tap.even? ? 1.0 : 0.89)
        when "knock"
          @next_tap = [172 * MS, 416 * MS, -1][@tap]
          @buffer = knock(@tap)
        when "heartbeat"
          @next_tap += (@tap.even? ? 205 : 565) * MS
          @buffer = heart(@tap.even?)
        end
        @tap += 1
      end
      @buffer[i - @onset] || 0.0
    end

    # Heel transient followed by weight transfer, toe and a short scuff.
    def foot(weight)
      pitch = TAU * (94 + noise * 11)
      floor = 0.0
      Array.new(318 * MS) do |s|
        t = s.fdiv(RATE)
        n = noise
        floor += 0.22 * (n - floor)
        heel = Math.exp(-29 * t)
        toe = t <= 0.088 ? 0 : (t - 0.088) * 52 * Math.exp(-35 * (t - 0.088))
        weight * (0.245 * Math.sin(pitch * t + 3 * (1 - Math.exp(-50 * t))) * heel +
          floor * (0.31 * heel + 0.34 * toe) + n * (0.041 * heel + 0.055 * toe))
      end
    end

    # Unequal taps on a wooden panel. The short burst excites several modes.
    def knock(index)
      w = TAU * (177 + noise * 9)
      strength = [0.86, 1.0, 0.72][index]
      Array.new(165 * MS) do |s|
        t = s.fdiv(RATE)
        body = Math.sin(w * t) + 0.58 * Math.sin(w * t * 2.36) + 0.31 * Math.sin(w * t * 4.11)
        strength * (0.245 * body * Math.exp(-37 * t) + 0.15 * noise * Math.exp(-200 * t))
      end
    end

    def heart(strong)
      w = TAU * ((strong ? 57 : 74) + noise * 2.0)
      low = 0.0
      Array.new((strong ? 202 : 165) * MS) do |s|
        t = s.fdiv(RATE)
        low += 0.052 * (noise - low)
        x = w * t + 2.7 * (1 - Math.exp(-44 * t))
        (strong ? 0.32 : 0.205) * (Math.sin(x) + 0.21 * Math.sin(2 * x) + 0.48 * low) *
          (1 - Math.exp(-180 * t)) * Math.exp(-26 * t)
      end
    end
  end
end
