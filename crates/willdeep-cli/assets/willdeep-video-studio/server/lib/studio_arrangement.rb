# frozen_string_literal: true

# The preset keeps a continuous harmonic clock. Control new note attacks at
# their actual positions (including echoes in the next bar), leaving sounding
# tails intact. Only accents use the independent, sample-accurate edit clock.
class StudioArrangement
  def initialize(cues, rate, bpm, samples)
    @beat = rate * 60.0 / bpm
    @sections = []
    @events = []
    cues.each do |cue|
      role = cue.fetch("role")
      next if @sections.last&.last == role
      @sections << [(cue.fetch("startMs") * rate / 1000.0).round, role]
    end
    @sections.each_with_index do |(first, role), i|
      last = @sections[i + 1]&.first || samples
      section(first, last, role)
    end
    @events.sort_by!(&:first)
  end

  def during(first, last)
    while @events.first && @events.first.first < last
      position, voice, gain = @events.shift
      yield (position - first) / @beat, voice, gain
    end
  end

  # The generators schedule in instrument order, so note positions need not
  # be increasing. Never round a cut to a whole beat to decide which role wins.
  def gain(position, beat, key)
    after = @sections.bsearch_index { |entry| entry.first > position }
    first, role = @sections[(after || @sections.length) - 1]
    voice = key.is_a?(Array) ? key.first : key
    case role
    when "suspense", "narration"
      tense = role == "suspense"
      case voice
      when :string, :pad then tense ? 0.78 : 0.52
      when :bass, :upright then beat % 2 < 0.1 ? 0.5 : 0.0
      when :keys, :pluck, :zither
        # Half-time phrasing, with enough space for intelligible consonants.
        beat % 2 < 0.12 ? (tense ? 0.54 : 0.38) : 0.0
      else 0.0
      end
    when "build"
      last = @sections[after].first if after
      ramp = last ? (position - first).fdiv(last - first) : [(position - first) / (@beat * 8), 1].min
      0.52 + 0.48 * ramp
    when "impact"
      # The accent layer owns the downbeat. Avoid a second, flammed kick.
      [:kick, :soft_kick, :low].include?(voice) ? 0.0 : 1.0
    when "resolve" then 0.0
    else 1.0
    end
  end

  private

  def section(first, last, role)
    case role
    when "suspense"
      pulses(first, last, 2) do |at, _|
        @events << [at, :heart, 0.16]
        echo = at + (@beat * 0.34).round
        @events << [echo, :heart, 0.075] if echo < last
      end
    when "build"
      # Accelerate towards the *next cut*, even when it falls between beats.
      step = 1
      loop do
        at = last - (@beat * step / 4).round
        break if at < first
        strength = (at - first).fdiv(last - first)
        division = strength < 0.5 ? 4 : strength < 0.8 ? 2 : 1
        @events << [at, :roll, 0.055 + 0.13 * strength] if (step % division).zero?
        step += 1
      end
    when "impact"
      pulses(first, last, 1) do |at, n|
        @events << [at, :hit, n.zero? ? 0.58 : (n.even? ? 0.29 : 0.19)]
        @events << [at, :crash, 0.115] if n.zero?
        @events << [at, :roll, 0.12] if n.odd?
      end
    when "resolve"
      # A gently delayed third and a falling answer over a sustained tonic.
      pulses(first, last, 4) do |at, n|
        @events << [at, :home, 0.105 / (1.0 + n * 0.15)]
        [[0, :fifth], [0.78, :third], [1.85, :tonic]].each do |beat, tone|
          onset = at + (@beat * beat).round
          @events << [onset, tone, 0.103 / (1.0 + n * 0.25)] if onset < last - @beat * 0.2
        end
      end
    end
  end

  def pulses(first, last, beats)
    n = 0
    while (at = first + (n * @beat * beats).round) < last
      yield at, n
      n += 1
    end
  end
end
