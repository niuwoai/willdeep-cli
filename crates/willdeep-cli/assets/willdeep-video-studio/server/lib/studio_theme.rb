# frozen_string_literal: true

require "digest"

# One musical identity is a five-note contour and a rhythm. They depend only
# on the theme key. The backing's RNG, shot order and episode never enter it.
# Only the performance changes with the scene. Times below are in beats.
class StudioTheme
  MAJOR = [0, 2, 4, 7, 9].freeze
  MINOR = [0, 3, 5, 7, 10].freeze
  RHYTHMS = [
    [0, 0.5, 1, 2, 3], [0, 0.75, 1.5, 2, 2.5], [0, 1, 1.5, 2, 3.25],
    [0, 0.5, 1.5, 2.5, 3], [0, 1, 1.75, 2.5, 3], [0, 0.75, 1, 1.5, 2.5]
  ].freeze
  # register, time stretch, level, repeat period. Leave space between calls.
  DELIVERY = {
    "steady" => [0, 1, 0.158, 8], "narration" => [0, 1.5, 0.037, 16],
    "suspense" => [-12, 1.35, 0.122, 8], "build" => [0, 0.84, 0.128, 4],
    "impact" => [0, 0.88, 0.19, 8], "resolve" => [0, 1.05, 0.154, 12]
  }.freeze

  def self.phrase(name)
    bytes = Digest::SHA256.digest("willdeep-theme-v1\0#{name}").bytes
    # Start on a stable degree, then alternate steps with a small leap.
    degrees = [[0, 2, 3, 5][bytes[0] % 4]]
    3.times do |i|
      choices = [-2, -1, 1, 2].map { |step| degrees.last + step }.select { |v| v.between?(-1, 6) }
      degrees << choices[bytes[i + 1] % choices.size]
    end
    endings = [0, 2, 3, 5].select { |v| (degrees.last - v).abs.between?(1, 3) }
    degrees << endings.fetch(bytes[4] % endings.size)
    RHYTHMS.fetch(bytes[5] % RHYTHMS.size).zip(degrees)
  end

  def initialize(options, rate, samples, transpose)
    @beat = rate * 60.0 / options.fetch("bpm")
    major = %w[calm jazz lofi guofeng].include?(options.fetch("preset"))
    @root = (major ? 60 : 62) + transpose
    @scale = major ? MAJOR : MINOR
    @events = []
    @regions = []
    options.fetch("cues", [{ "startMs" => 0, "role" => "steady" }]).each do |cue|
      name = cue.fetch("theme", options["theme"])
      next if @regions.last && @regions.last[1] == name && @regions.last[2] == cue["role"]
      @regions << [(cue["startMs"] * rate / 1000.0).round, name, cue["role"]]
    end
    @regions.each_with_index do |(first, name, role), i|
      perform(first, @regions[i + 1]&.first || samples, name, role) if name
    end
  end

  # Soften the existing lead when the theme is playing. The drums, sustained
  # chords and bass keep their original clock, even at a mid-beat entrance.
  def backing(position, voice)
    return 1.0 unless [:pluck, :keys, :zither, :third, :fifth, :tonic].include?(voice)
    after = @regions.bsearch_index { |region| region.first > position }
    @regions[(after || @regions.size) - 1][1] ? 0.38 : 1.0
  end

  def during(first, last)
    while @events.first && @events.first.first < last
      at, note, gain, gate = @events.shift
      yield (at - first) / @beat, note, gain, gate
    end
  end

  private

  def perform(first, last, name, role)
    register, stretch, level, period = DELIVERY.fetch(role)
    phrase = self.class.phrase(name)
    # Give the reveal's first heavy kick room, and land on the tonic at
    # the close. Consecutive cuts with matching direction share one phrase.
    origin = first + (role == "impact" ? (0.25 * @beat).round : 0)
    while origin < last
      phrase.each_with_index do |(beat, degree), i|
        at = origin + (beat * stretch * @beat).round
        break if at >= last
        octave, index = degree.divmod(5)
        note = @root + register + octave * 12 + @scale[index]
        gain = level * [1, 0.76, 0.88, 0.79, 0.95][i]
        gain *= 0.7 + 0.3 * (at - first).fdiv(last - first) if role == "build"
        @events << [at, note, gain, last - at]
      end
      if role == "resolve"
        at = origin + (4 * @beat).round
        @events << [at, @root, level * 0.82, last - at] if at < last
      end
      origin += (period * @beat).round
    end
  end
end
