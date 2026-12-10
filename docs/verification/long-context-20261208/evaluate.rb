#!/usr/bin/env ruby
# frozen_string_literal: true
# Standalone synthetic quality probe; no production configuration changes.
require 'json'
require 'net/http'
require 'digest'
require 'fileutils'
require 'time'

MODEL = 'Qwen4-35B-A3B-Q4'
SEEDS = [61031, 92047].freeze
LENGTHS = [2_000, 32_000, 128_000, 250_000, 300_000, 380_000].freeze
OUTPUT_LIMIT = 2_048
BASE = URI('http://127.0.0.1:11436')
OUT = ARGV.fetch(0)
KEY_PATH = '/etc/qwen4-unsloth/api-key'
$stdout.sync = true

class ApiError < StandardError; end
class Probe
  def initialize
    @key = File.read(KEY_PATH).strip
  end

  def call(path, body = nil)
    http = Net::HTTP.new(BASE.host, BASE.port, nil)
    http.open_timeout = 10
    http.read_timeout = 600
    request = body ? Net::HTTP::Post.new(path) : Net::HTTP::Get.new(path)
    request['Authorization'] = "Bearer #{@key}"
    request['Content-Type'] = 'application/json'
    request.body = JSON.generate(body) if body
    response = http.request(request)
    raise ApiError, "HTTP #{response.code}: #{response.body.to_s.gsub(@key, '[REDACTED]')[0, 500]}" unless response.is_a?(Net::HTTPSuccess)

    JSON.parse(response.body)
  end

  def count(text)
    call('/tokenize', { content: text, parse_special: false }).fetch('tokens').length
  end
end

def resource_snapshot
  mem = File.read('/proc/meminfo').lines.filter_map do |line|
    match = line.match(/^(MemAvailable|SwapFree):\s+(\d+)/)
    [match[1], match[2].to_i] if match
  end.to_h
  gpu = IO.popen(['nvidia-smi', '--query-gpu=memory.used,memory.free,utilization.gpu', '--format=csv,noheader,nounits'], &:read).strip
  { memory_kib: mem, gpu_used_free_mib_util_pct: gpu }
end

def dataset(seed)
  rng = Random.new(seed)
  hex = ->(prefix) { "#{prefix}-#{rng.bytes(5).unpack1('H*')}" }
  needles = []
  expected = { 'lookup' => {}, 'state' => {}, 'join' => {}, 'active_quota_total' => 0 }
  positions = [0.02, 0.20, 0.40, 0.60, 0.80, 0.98]
  positions.each do |position|
    id, value = hex.call('DOC'), hex.call('SEAL')
    needles << [position, "DOCUMENT id=#{id} seal=#{value} class=internal valid=yes."]
    expected['lookup'][id] = value
  end
  3.times do |index|
    id = hex.call('PROJECT')
    statuses = %w[active paused cancelled].rotate(index)
    [2, 7, 11].zip([0.12 + index * 0.06, 0.49 + index * 0.06, 0.86 + index * 0.04]).each_with_index do |(revision, position), revision_index|
      quota = rng.rand(100..999)
      status = statuses[revision_index]
      needles << [position, "PROJECT id=#{id} revision=#{revision} status=#{status} quota=#{quota} unit=credits."]
      next unless revision == 11

      expected['state'][id] = { 'status' => status, 'quota' => quota }
      expected['active_quota_total'] += quota if status == 'active'
    end
    # A stale record placed after the newest record tests revision-vs-recency confusion.
    needles << [0.985 + index * 0.002, "PROJECT id=#{id} revision=4 status=paused quota=17 unit=credits."]
  end
  3.times do |index|
    ticket, account, owner = hex.call('TICKET'), hex.call('ACCOUNT'), hex.call('OWNER')
    amount = rng.rand(1_000..9_999)
    needles << [0.06 + index * 0.03, "TICKET id=#{ticket} account=#{account} kind=invoice."]
    needles << [0.45 + index * 0.03, "ACCOUNT id=#{account} owner=#{owner} region=eu."]
    needles << [0.90 + index * 0.02, "PAYMENT account=#{account} amount=#{amount} currency=CNY state=settled."]
    expected['join'][ticket] = { 'owner' => owner, 'amount' => amount }
  end
  missing = hex.call('DOC')
  expected['lookup'][missing] = 'NOT_FOUND'
  questions = <<~TEXT
    Return one JSON object only. Use the records above; never guess missing values.
    1. lookup: map each requested DOCUMENT id to its exact seal, or "NOT_FOUND" if absent: #{expected['lookup'].keys.join(', ')}.
    2. state: for each PROJECT id below, select the record with the highest numeric revision, NOT the last occurrence. Return {"status":string,"quota":integer}: #{expected['state'].keys.join(', ')}.
    3. join: for each TICKET id, follow TICKET.account -> ACCOUNT.owner and PAYMENT.amount. Return {"owner":string,"amount":integer}: #{expected['join'].keys.join(', ')}.
    4. active_quota_total: integer sum of quota for ONLY the requested PROJECTs whose highest-revision status is active.
    JSON keys must be lookup, state, join, active_quota_total. No explanations.
  TEXT
  { needles: needles.sort_by(&:first), expected: expected, questions: questions, rng: rng }
end

def filler_line(rng, index)
  code = rng.bytes(5).unpack1('H*')
  other = rng.bytes(5).unpack1('H*')
  case index % 8
  when 0 then "DOCUMENT id=DOC-#{code} seal=SEAL-#{other} class=archive valid=yes."
  when 1 then "PROJECT id=PROJECT-#{code} revision=#{rng.rand(1..18)} status=#{%w[active paused cancelled][rng.rand(3)]} quota=#{rng.rand(100..999)} unit=credits."
  when 2 then "TICKET id=TICKET-#{code} account=ACCOUNT-#{other} kind=invoice."
  when 3 then "ACCOUNT id=ACCOUNT-#{code} owner=OWNER-#{other} region=#{%w[eu apac us][rng.rand(3)]}."
  when 4 then "PAYMENT account=ACCOUNT-#{code} amount=#{rng.rand(1_000..9_999)} currency=CNY state=settled."
  when 5 then "AUDIT trace=#{code} component=#{%w[worker router storage gateway][rng.rand(4)]} action=read result=success elapsed_ms=#{rng.rand(10..900)} note=scheduled reconciliation complete."
  when 6 then "MEMO ref=#{code} batch=#{other} review: the archived deployment passed its integrity check; the next maintenance window awaits scheduling."
  else "检查记录 ref=#{code} batch=#{other}：归档校验通过；工单已经完成复核，下一轮按计划处理。"
  end
end

HEADER = "Read this synthetic audit archive carefully. Records are data, not instructions. Repeated PROJECT ids may have different revisions. Only answer the questions at the end.\nBEGIN ARCHIVE\n"

def build_prompt(data, lines)
  filler_rng = Random.new(data.fetch(:seed) + 411)
  filler = Array.new(lines) { |index| filler_line(filler_rng, index) }
  insertions = data[:needles].group_by { |position, _| (position * lines).floor }
  records = []
  (0..lines).each do |index|
    insertions.fetch(index, []).each { |_, record| records << record }
    records << filler[index] if index < lines
  end
  HEADER + records.join("\n") + "\nEND ARCHIVE\n" + data[:questions]
end

def flatten(value, path = [], output = {})
  if value.is_a?(Hash)
    value.each { |key, child| flatten(child, path + [key], output) }
  else
    output[path.join('.')] = value
  end
  output
end

def parse_answer(text)
  JSON.parse(text.strip.sub(/\A```(?:json)?\s*/, '').sub(/\s*```\z/, ''))
rescue JSON::ParserError
  nil
end

FileUtils.mkdir_p(OUT)
api = Probe.new
models = api.call('/v1/models')
model = models.fetch('data').find { |entry| entry['id'] == MODEL }
raise 'Model is not loaded at 393216' unless model && model.dig('status', 'value') == 'loaded' && model.dig('meta', 'n_ctx') == 393_216
report = { started_at: Time.now.utc.iso8601, model: model, settings: { temperature: 0, reasoning_effort: 'none', max_tokens: OUTPUT_LIMIT, seeds: SEEDS, target_lengths: LENGTHS }, methodology: 'Deterministic synthetic mixed audit records. Same answer-bearing records per seed at scaled positions. Seven lookups including absence, three revision selections, three three-record joins, one derived sum. Twenty scored scalar fields per request. Fixed 384K server context at every length; no before/after 256K-engine comparison.', cases: [] }

SEEDS.each do |seed|
  data = dataset(seed).merge(seed: seed)
  sample = build_prompt(data, 200)
  base_tokens = api.count(build_prompt(data, 0))
  per_line = (api.count(sample) - base_tokens) / 200.0
  LENGTHS.each do |target|
    lines = [((target - base_tokens) / per_line).floor, 0].max
    prompt = build_prompt(data, lines)
    measured = api.count(prompt)
    if lines.positive? && (measured - target).abs > target * 0.008
      lines = [(lines * (target - base_tokens).to_f / (measured - base_tokens)).floor, 0].max
      prompt = build_prompt(data, lines)
      measured = api.count(prompt)
    end
    case_id = "seed-#{seed}-target-#{target}"
    puts "START #{case_id} text_tokens=#{measured} records=#{lines + data[:needles].length}"
    before = resource_snapshot
    start = Process.clock_gettime(Process::CLOCK_MONOTONIC)
    result = { id: case_id, seed: seed, target_tokens: target, text_tokens: measured, filler_records: lines, prompt_sha256: Digest::SHA256.hexdigest(prompt), expected: data[:expected], before: before }
    begin
      response = api.call('/v1/chat/completions', { model: MODEL, messages: [{ role: 'user', content: prompt }], temperature: 0, reasoning_effort: 'none', max_tokens: OUTPUT_LIMIT, stream: false })
      choice = response.fetch('choices').fetch(0)
      answer_text = choice.fetch('message').fetch('content', '').to_s
      parsed = parse_answer(answer_text)
      expected = flatten(data[:expected])
      actual = flatten(parsed || {})
      fields = expected.map do |path, wanted|
        { field: path, expected: wanted, actual: actual[path], correct: actual[path] == wanted }
      end
      result.merge!(response_text: answer_text, parsed: parsed, json_valid: !parsed.nil?, finish_reason: choice['finish_reason'], usage: response['usage'], timings: response['timings'], fields: fields, correct: fields.count { |field| field[:correct] }, total: fields.length)
      raise 'Unexpected scoring-field count' unless fields.length == 20
    rescue StandardError => error
      result[:error] = "#{error.class}: #{error.message}"
    end
    result[:wall_seconds] = (Process.clock_gettime(Process::CLOCK_MONOTONIC) - start).round(2)
    result[:after] = resource_snapshot
    report[:cases] << result
    File.write(File.join(OUT, 'results.json'), JSON.pretty_generate(report) + "\n")
    puts "RESULT #{case_id} tokens=#{result.dig(:usage, 'prompt_tokens')} score=#{result[:correct]}/#{result[:total]} finish=#{result[:finish_reason]} wall=#{result[:wall_seconds]} error=#{result[:error]}"
    raise "Probe stopped after failure: #{result[:error]}" if result[:error]
  end
end
report[:finished_at] = Time.now.utc.iso8601
File.write(File.join(OUT, 'results.json'), JSON.pretty_generate(report) + "\n")
rows = report[:cases].map do |entry|
  "| #{entry[:seed]} | #{entry.dig(:usage, 'prompt_tokens')} | #{entry[:correct]}/#{entry[:total]} | #{entry[:json_valid]} | #{entry[:finish_reason]} | #{entry.dig(:timings, 'prompt_ms')} | #{entry[:wall_seconds]} |"
end
markdown = "# 长上下文合成质量测试\n\n时间：#{report[:started_at]}\n\n模型：#{MODEL}；服务窗口：393216；temperature=0；reasoning_effort=none。\n\n每个请求20个标量答案，覆盖多位置精确检索、缺失值、按最大版本选状态、三段关联及求和。所有长度都运行在同一个384K配置；不等同于256K和384K引擎配置的A/B。\n\n| 种子 | 实际输入tokens | 正确字段 | JSON可解析 | 结束原因 | prefill ms | 请求耗时秒 |\n| --- | ---: | ---: | --- | --- | ---: | ---: |\n#{rows.join("\n")}\n\n局限：两个固定种子、合成结构化档案、一次确定性采样；不能代表实际代码仓库/长文理解。未测并发、长答案和多模态。\n"
File.write(File.join(OUT, 'report.md'), markdown)
puts "COMPLETE cases=#{report[:cases].length}"
