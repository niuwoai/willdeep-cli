# frozen_string_literal: true

require "tmpdir"
require_relative "studio_assets"
require_relative "studio_music_cues"
require_relative "studio_arrangement"
require_relative "studio_theme"

# Self-contained score used by the original studio tutorial. Render one bar at a
# time, retaining note tails between bars. No sound fonts, network or subprocess.
class StudioScore
  RATE = 44_100
  TAU = 2.0 * Math::PI
  PRESETS = { "tutorial" => [120, "教程"], "calm" => [84, "舒缓"], "pulse" => [132, "动感"],
              "jazz" => [108, "爵士摇摆"], "lofi" => [78, "Lo-fi"], "guofeng" => [92, "国风"],
              "suspense" => [88, "悬疑"], "cinematic" => [96, "电影感"] }.freeze
  CHORDS = [[50, 57, 62, 65, 69, 76], [46, 53, 58, 62, 65, 69],
            [41, 53, 57, 60, 65, 69], [48, 55, 60, 64, 67, 74]].freeze
  PROPERTIES = {
    cues: StudioMusicCues::SCHEMA, theme: StudioMusicCues::THEME,
    seed: { type: "integer", minimum: 0, maximum: 999_999 },
    preset: { type: "string", enum: PRESETS.keys }, bpm: { type: "integer", minimum: 70, maximum: 160 },
    durationSec: { type: "number", minimum: 3, maximum: 300 }
  }.freeze

  def self.validate(args)
    style = args.fetch("preset", "tutorial")
    raise ArgumentError, "请选择有效的本地配乐风格。" unless PRESETS.key?(style)
    bpm = args.fetch("bpm", PRESETS[style].first)
    duration = args["durationSec"]
    raise ArgumentError, "速度需要在 70 至 160 BPM 之间。" unless bpm.is_a?(Integer) && bpm.between?(70, 160)
    raise ArgumentError, "配乐时长需要在 3 至 300 秒之间。" unless duration.is_a?(Numeric) && duration.between?(3, 300)
    seed = args.fetch("seed", 0)
    raise ArgumentError, "版本号应为 0 至 999999 的整数。" unless seed.is_a?(Integer) && seed.between?(0, 999_999)
    options = { "seed" => seed, "preset" => style, "bpm" => bpm, "durationSec" => duration.round(3) }
    options["theme"] = StudioMusicCues.theme!(args["theme"]) if args.key?("theme")
    options["cues"] = StudioMusicCues.validate(args["cues"], (duration * 1000).round) if args.key?("cues")
    options
  end

  def initialize(options)
    @options = self.class.validate(options)
    @style, @bpm, seconds = @options.values_at("preset", "bpm", "durationSec")
    @samples = (seconds * RATE).round
    @bar = 240.0 / @bpm
    @variant = @options.fetch("seed")
    @transpose = @variant.zero? ? 0 : [-3, -2, 2, 3, 5, 0][@variant % 6]
    @themed = @options["theme"] || @options["cues"]&.any? { |cue| cue.key?("theme") }
    # A named series stays in key as the accompaniment seed changes.
    @transpose = 0 if @options["theme"]
    @tones = {}
  end

  def generate(assets, context)
    Dir.mktmpdir("studio-score-") do |dir|
      kind = @options["cues"] ? "剧情配乐" : "本地配乐"
      name = "#{kind}-#{PRESETS.fetch(@style).last}-#{@bpm}bpm-v#{@variant}.wav"
      path = File.join(dir, name)
      write(path) do |progress|
        return { "canceled" => true } if context.canceled?
        context.message = progress
      end
      asset = assets.import_stock(path, name, @options.merge("kind" => "audio", "provider" => "studio-score"))
      { "asset" => asset }
    end
  end

  def write(path)
    @seed = 76_443 + @variant
    @notes = Random.new(@variant)
    @mix = []
    @theme = StudioTheme.new(@options, RATE, @samples, @transpose) if @themed
    @story = StudioArrangement.new(@options["cues"], RATE, @bpm, @samples) if @options["cues"]
    @accent = false
    File.open(path, "wb") do |file|
      file.write(["RIFF", 36 + 2 * @samples, "WAVEfmt ", 16, 1, 1, RATE, RATE * 2, 2, 16, "data", @samples * 2].pack("a4Va8VvvVVvva4V"))
      start = 0
      index = 0
      while start < @samples
        finish = [((index + 1) * @bar * RATE).round, @samples].min
        @mix.fill(0.0, @mix.length...((@bar + (@story ? @bar + 0.5 : 3)).ceil * RATE))
        @bar_start = start
        arrange(index, finish == @samples)
        @accent = true
        @story&.during(start, finish) { |beat, voice, gain| accent(beat, voice, gain) }
        @theme&.during(start, finish) { |beat, note, gain, gate| melody(beat, note, gain, gate) }
        @accent = false
        pcm = @mix.shift(finish - start)
        pcm.each_index do |j|
          fade = [1.0, (@samples - start - j).fdiv(RATE)].min
          pcm[j] = (30_000 * Math.tanh(1.45 * pcm[j]) * fade).round
        end
        file.write(pcm.pack("s<*"))
        start = finish
        index += 1
        yield(start * 100 / @samples) if block_given?
      end
    end
  end

  private

  def noise
    @seed = @seed * 16_807 % 2_147_483_647
    @seed / 1_073_741_824.0 - 1
  end

  def play(beat, length, key = nil, gain = 1.0, gate = nil)
    offset = (beat * @bar * RATE / 4).round
    if @story && !@accent
      gain *= @story.gain(@bar_start + offset, beat, key)
      return if gain.zero?
    end
    gain *= @theme.backing(@bar_start + offset, key.first) if @theme && key.is_a?(Array)
    wave = @tones[key] if key
    unless wave
      wave = Array.new((RATE * length).floor) do |i|
        t = i.fdiv(RATE)
        yield(t) * [(length - t) / 0.025, 1].min
      end
      @tones[key] = wave if key
    end
    if gate && gate < wave.length
      # Smooth the release into a cut without changing the cached timbre.
      release = [gate, (0.055 * RATE).round].min
      (gate - release).times { |i| @mix[offset + i] += gain * wave[i] }
      (gate - release...gate).each { |i| @mix[offset + i] += gain * wave[i] * (gate - i) / release }
    else
      wave.each_index { |i| @mix[offset + i] += gain * wave[i] }
    end
  end

  def w(note)
    TAU * 440 * 2.0**((note - 69) / 12.0)
  end

  def pluck(note, beat, gain)
    omega = w(note)
    play(beat, 1.5, [:pluck, note], gain) do |t|
      a = omega * t
      (Math.sin(a) + 0.32 * Math.sin(2 * a) * Math.exp(-12 * t) + 0.11 * Math.sin(3.003 * a)) *
        Math.exp(-3.9 * t) * [1, t / 0.004].min
    end
  end

  def melody(beat, note, gain, gate)
    omega = w(note)
    # Warm mallets, a brighter plucked string or soft electric keys. No
    # noise or shared random state so the backing stays reproducible.
    bright = %w[guofeng tutorial pulse].include?(@style)
    keys = %w[jazz lofi].include?(@style)
    play(beat, 1.7, [:melody, note], gain, gate) do |t|
      x = omega * t
      attack = [1, t / (bright ? 0.006 : 0.018)].min
      body = Math.sin(x) + 0.2 * Math.sin(x * 1.003)
      shimmer = if keys
                  0.32 * Math.sin(x + 0.85 * Math.sin(x * 2))
                elsif bright
                  0.42 * Math.sin(2.002 * x) + 0.18 * Math.sin(3.01 * x)
                else
                  0.26 * Math.sin(2 * x) + 0.13 * Math.sin(3.002 * x)
                end
      attack * Math.exp((bright ? -3.7 : -2.55) * t) * (body + shimmer * Math.exp(-5 * t))
    end
  end

  def accent(beat, voice, gain)
    case voice
    when :heart, :hit
      play(beat, 0.72, voice, gain) do |t|
        pitch = voice == :heart ? 62 : 49
        phase = TAU * pitch * t + 9 * (1 - Math.exp(-55 * t))
        (Math.sin(phase) + 0.17 * Math.sin(2 * phase)) * Math.exp(-10 * t) * [1, t / 0.002].min
      end
    when :roll
      play(beat, 0.23, nil, gain) do |t|
        (0.54 * noise + Math.sin(TAU * 158 * t + 3 * (1 - Math.exp(-34 * t)))) *
          Math.exp(-21 * t) * [1, t / 0.002].min
      end
    when :crash
      play(beat, 1.2, nil, gain) do |t|
        noise * Math.sin(23_400 * t) * Math.exp(-5 * t) * [1, t / 0.004].min
      end
    else
      major = %w[jazz guofeng calm lofi].include?(@style)
      root = (major ? 36 : 38) + @transpose
      if voice == :home
        [0, 12, 19, major ? 28 : 27].each do |interval|
          note = root + interval
          omega = w(note)
          length = @bar + 0.42
          play(beat, length, [:home, note], gain) do |t|
            (Math.sin(omega * t) + 0.25 * Math.sin(omega * 1.003 * t)) *
              [1, t / 0.09, (length - t) / 0.55].min * Math.exp(-0.48 * t)
          end
        end
      else
        note = root + { fifth: 31, third: major ? 28 : 27, tonic: 24 }.fetch(voice)
        pluck(note, beat, gain)
      end
    end
  end

  def arrange(k, last)
    # Change order, key and melodic phrasing without disturbing the drum clock.
    # Keep preset 0's tutorial arrangement identical to the 24-second demo.
    @phrase = (@variant.zero? ? 0 : @notes.rand(8))
    @rotation = @options["theme"] ? @variant % 4 : (@variant / 6) % 4
    case @style
    when "jazz", "lofi" then keys(k, last)
    when "guofeng" then strings(k)
    when "suspense", "cinematic" then underscore(k, last)
    else arpeggio(k, last)
    end
  end

  def arpeggio(k, last)
    calm = @style == "calm"
    pulse = @style == "pulse"
    chord = CHORDS[(k + @rotation + (calm ? 2 : 0)) % 4].map { |n| n + @transpose }
    chord[1, 4].each do |note|
      omega = w(note)
      play(0, 2.5, [:pad, note]) do |t|
        0.07 * (Math.sin(omega * t) + 0.5 * Math.sin(1.0029 * omega * t)) * [1, t / 0.22].min * Math.exp(-0.85 * t)
      end
    end
    8.times do |i|
      beat = i * 0.5
      note = chord[[2, 3, 4, 3, 5, 4, 3, 4][(i + @phrase + (k % 2) * 2) % 8]]
      if (calm && i.even?) || (!calm && (i != 5 || pulse))
        pluck(note, beat, calm ? 0.09 : 0.125)
        pluck(note, beat + 0.75, 0.027)
      end
      if !calm && k.positive? && !last
        play(beat, 0.082) { |t| 0.065 * noise * Math.exp(-62 * t) * Math.sin(32_000 * t) }
      end
    end
    (pulse ? [0, 1.5, 2.5, 3.5] : [0, 2.5]).each do |beat|
      omega = w(chord.first - 12)
      play(beat, 0.72, [:bass, chord.first]) { |t| 0.19 * Math.sin(omega * t) * [1, t / 0.015].min * Math.exp(-3 * t) }
    end
    return if calm

    (pulse ? [0, 1, 2, 3] : [0, 2, 3.5]).each do |beat|
      play(beat, 0.25, :kick) { |t| 0.37 * Math.sin(TAU * (48 * t + 2.1 * (1 - Math.exp(-48 * t)))) * Math.exp(-17 * t) }
    end
    return if k.zero?

    [1, 3].each do |beat|
      play(beat, 0.16) { |t| (0.11 * noise + 0.08 * Math.sin(TAU * 186 * t)) * Math.exp(-32 * t) }
    end
  end

  # Swung ninth chords, a walking bass and a lightly brushed offbeat.
  # The Lo-fi arrangement uses slower chord attacks, pitch flutter and a
  # deliberately late backbeat instead of the walking line.
  JAZZ = [[38, 53, 60, 64, 69], [43, 53, 59, 64, 69], [36, 52, 59, 62, 67], [45, 55, 61, 65, 70]].freeze
  LOFI = [[41, 57, 60, 64, 67], [40, 55, 59, 62, 67], [38, 53, 57, 60, 64], [43, 53, 57, 60, 64]].freeze

  def keys(k, last)
    jazz = @style == "jazz"
    chords = jazz ? JAZZ : LOFI
    c = chords[(k + @rotation) % 4].map { |n| n + @transpose }
    pattern = jazz ? (k.even? ? [0, 1.67, 3] : [0.67, 2.67]) : [0, 2.58]
    pattern.each do |beat|
      c.drop(1).each_with_index do |note, i|
        electric(note, beat + i * 0.014, 0.073, jazz)
      end
    end
    [0, 1, 2, 3].each do |beat|
      if jazz || beat.even?
        note = c.first + (jazz ? [0, 7, 12, 7][beat] : 0)
        omega = w(note)
        play(beat, 1.12, [:upright, note]) do |t|
          0.21 * (Math.sin(omega*t) + 0.27*Math.sin(2*omega*t)) * Math.exp(-3.7*t) * [1, t/0.008].min
        end
      end
      next if last && beat == 3
      play(beat + (jazz ? 0.66 : 0.54), 0.22) { |t| noise * 0.035 * Math.exp(-22*t) }
      if beat.odd?
        play(beat + (jazz ? 0 : 0.045), 0.21) { |t| (noise * 0.08 + 0.07*Math.sin(1220*t)) * Math.exp(-28*t) }
      elsif !jazz
        play(beat, 0.34, :soft_kick) { |t| 0.34 * Math.sin(315*t + 7*(1 - Math.exp(-60*t))) * Math.exp(-13*t) }
      end
    end
    [0.66, 1, 2.66, 3.66].each_with_index do |beat, i|
      next if (i + k) % 3 == 2 || (!jazz && i.odd?)
      electric(c[1 + (k + @phrase + [2, 1, 3, 2][i]) % 4] + 12, beat, 0.097, jazz)
    end
  end

  def electric(note, beat, gain, jazz)
    omega = w(note)
    play(beat, jazz ? 1.1 : 2.4, [:keys, note], gain) do |t|
      x = omega * t + (jazz ? 0 : 0.24 * Math.sin(23 * t))
      (Math.sin(x + 0.6 * Math.sin(2*x) * Math.exp(-8*t)) + 0.16*Math.sin(2*x)) *
        [1, t/0.009].min * Math.exp((jazz ? -4.5 : -1.9)*t)
    end
  end

  def strings(k)
    scale = [60, 62, 64, 67, 69, 72, 74, 76, 79]
    base = [0, 3, 4, 1][(k + @rotation) % 4]
    [0, 2.5].each_with_index { |beat, i| pluck(scale[base + i] - 12 + @transpose, beat, 0.19) }
    phrase = [[3, 4, 5, 7, 6, 4], [5, 3, 2, 3, 1, 0], [4, 5, 7, 8, 7, 5], [3, 2, 1, 3, 1, 0]]
    [0.0, 0.5, 1.25, 2, 2.25, 3.25].each_with_index do |beat, i|
      note = scale[phrase[(k + @phrase) % 4][i]] + @transpose
      omega = w(note)
      play(beat, 1.9, [:zither, note], i == 3 ? 0.18 : 0.14) do |t|
        a = omega * (t - 0.0016 * (1 - Math.exp(-23*t)))
        (Math.sin(a) + 0.42 * Math.sin(2.002*a)*Math.exp(-3*t) + 0.27*Math.sin(4.01*a)*Math.exp(-6*t)) *
          Math.exp(-2.8*t) * [1, t/0.003].min
      end
      pluck(note, beat + 0.47, 0.025)
    end
  end

  def underscore(k, last)
    dark = @style == "suspense"
    root = (dark ? [38, 39, 38, 34] : [38, 34, 41, 36])[(k + @rotation) % 4] + @transpose
    chord = dark ? [0, 12, 19, 25] : [0, 7, 12, (k % 4 == 0 ? 15 : 16), 26]
    chord.each do |interval|
      note = root + interval
      omega = w(note)
      length = @bar + 0.45
      play(0, length, [:string, note], dark ? 0.047 : 0.063) do |t|
        x = t * omega + 0.08*Math.sin(28*t)
        (Math.sin(x) + 0.47*Math.sin(x*1.003) + 0.25*Math.sin(2*x)) *
          [1, t/0.48, (length - t)/0.53].min * (0.74 + 0.23*Math.sin(3*t))
      end
    end
    (dark ? [0, 0.36, 2, 2.36] : [0, 3]).each do |beat|
      play(beat, 0.85, :low) { |t| 0.32*Math.sin(280*t + 5*(1-Math.exp(-36*t)))*Math.exp(-8*t) }
    end
    rhythm = dark ? [0.75, 1.5, 3.5] : [0, 0.5, 1.5, 2, 2.5, 3.5]
    rhythm.each_with_index do |beat, i|
      note = root + 12 + chord[(i + k + @phrase) % chord.size]
      pluck(note, beat, dark ? 0.067 : 0.119)
      pluck(note, beat + 0.35, 0.032) unless last
    end
  end
end
