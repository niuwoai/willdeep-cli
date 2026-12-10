#!/usr/bin/env ruby
# frozen_string_literal: true
# Replay the exact 384K baseline prompts at a 256K server window.
require 'json'
require 'digest'
require 'fileutils'
require 'time'

output_dir, baseline_path, source_path = ARGV
abort 'Usage: replay_256k.rb OUTPUT_DIR BASELINE_JSON ORIGINAL_EVALUATE_RB' unless source_path
source = File.read(source_path, encoding: 'UTF-8')
marker = "\nFileUtils.mkdir_p(OUT)\n"
raise 'Original evaluator definition boundary not found' unless source.include?(marker)
# Reuse the unchanged generator/client definitions, without running its main program.
eval(source.split(marker, 2).first, TOPLEVEL_BINDING, source_path, 1)

baseline = JSON.parse(File.read(baseline_path, encoding: 'UTF-8'))
raise 'Wrong baseline context' unless baseline.dig('model', 'meta', 'n_ctx') == 393_216
raise 'Incomplete baseline' unless baseline['finished_at'] && baseline.fetch('cases').length == 12
raise 'Output directory already contains a result' if File.exist?(File.join(output_dir, 'results-256k.json'))
FileUtils.mkdir_p(output_dir)
api = Probe.new
model = nil
last_status = nil
120.times do
  models = api.call('/v1/models')
  model = models.fetch('data').find { |entry| entry['id'] == MODEL }
  raise 'Wrong configured context' unless model && model.dig('meta', 'n_ctx') == 262_144
  status = model.dig('status', 'value')
  if status != last_status
    puts "MODEL status=#{status} context=#{model.dig('meta', 'n_ctx')}"
    last_status = status
  end
  break if status == 'loaded'

  sleep 2
end
raise 'Model did not finish loading' unless model.dig('status', 'value') == 'loaded'
report = {
  started_at: Time.now.utc.iso8601,
  model: model,
  baseline_sha256: Digest::SHA256.file(baseline_path).hexdigest,
  generator_sha256: Digest::SHA256.hexdigest(source),
  settings: baseline.fetch('settings'),
  methodology: 'Exact replay using baseline filler_records; prompt SHA256 and expected answers must match before every request. Same request parameters and scoring. Inputs over 262144 are negative capacity controls, excluded from quality comparison.',
  before: resource_snapshot,
  cases: []
}

baseline.fetch('cases').each do |old|
  data = dataset(old.fetch('seed')).merge(seed: old.fetch('seed'))
  prompt = build_prompt(data, old.fetch('filler_records'))
  digest = Digest::SHA256.hexdigest(prompt)
  raise "Prompt differs: #{old['id']}" unless digest == old.fetch('prompt_sha256')
  raise "Answers differ: #{old['id']}" unless data[:expected] == old.fetch('expected')
  measured = api.count(prompt)
  raise "Tokenizer differs: #{old['id']}" unless measured == old.fetch('text_tokens')
  expected_rejection = old.dig('usage', 'prompt_tokens') + OUTPUT_LIMIT > 262_144
  result = {
    id: old.fetch('id'), seed: old.fetch('seed'), target_tokens: old.fetch('target_tokens'),
    text_tokens: measured, filler_records: old.fetch('filler_records'), prompt_sha256: digest,
    baseline_prompt_sha256: old.fetch('prompt_sha256'), identical_prompt: true,
    expected: data[:expected], baseline_correct: old.fetch('correct'),
    expected_rejection: expected_rejection, before: resource_snapshot
  }
  puts "START #{result[:id]} text_tokens=#{measured} exact_prompt=true expected_rejection=#{expected_rejection}"
  start = Process.clock_gettime(Process::CLOCK_MONOTONIC)
  begin
    response = api.call('/v1/chat/completions', {
      model: MODEL, messages: [{ role: 'user', content: prompt }], temperature: 0,
      reasoning_effort: 'none', max_tokens: OUTPUT_LIMIT, stream: false
    })
    choice = response.fetch('choices').fetch(0)
    text = choice.fetch('message').fetch('content', '').to_s
    parsed = parse_answer(text)
    expected = flatten(data[:expected])
    actual = flatten(parsed || {})
    fields = expected.map do |path, wanted|
      { field: path, expected: wanted, actual: actual[path], correct: actual[path] == wanted }
    end
    result.merge!(response_text: text, parsed: parsed, json_valid: !parsed.nil?,
                  finish_reason: choice['finish_reason'], usage: response['usage'],
                  timings: response['timings'], fields: fields,
                  correct: fields.count { |field| field[:correct] }, total: fields.length)
    result[:unexpected_acceptance] = true if expected_rejection
    raise 'Different rendered prompt token count' unless response.dig('usage', 'prompt_tokens') == old.dig('usage', 'prompt_tokens')
    raise 'Wrong number of scored fields' unless fields.length == 20
  rescue ApiError => error
    result[:error] = error.message
    result[:capacity_rejected] = expected_rejection && error.message.start_with?('HTTP 400:') && error.message.match?(/context|token|window|length/i)
  rescue StandardError => error
    result[:error] = "#{error.class}: #{error.message}"
  end
  result[:wall_seconds] = (Process.clock_gettime(Process::CLOCK_MONOTONIC) - start).round(2)
  result[:after] = resource_snapshot
  report[:cases] << result
  File.write(File.join(output_dir, 'results-256k.json'), JSON.pretty_generate(report) + "\n")
  puts "RESULT #{result[:id]} score=#{result[:correct]}/#{result[:total]} baseline=#{result[:baseline_correct]}/20 rejected=#{result[:capacity_rejected]} wall=#{result[:wall_seconds]} error=#{result[:error]}"
  if result[:error] && !result[:capacity_rejected]
    raise "Unexpected replay failure: #{result[:id]}: #{result[:error]}"
  end
end
report[:finished_at] = Time.now.utc.iso8601
report[:after] = resource_snapshot
File.write(File.join(output_dir, 'results-256k.json'), JSON.pretty_generate(report) + "\n")
puts "COMPLETE cases=#{report[:cases].length} comparable=#{report[:cases].count { |item| !item[:expected_rejection] }} negative_controls=#{report[:cases].count { |item| item[:capacity_rejected] }}"
