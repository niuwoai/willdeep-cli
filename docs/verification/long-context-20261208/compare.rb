#!/usr/bin/env ruby
# frozen_string_literal: true
require 'json'

old_path, new_path, markdown_path, summary_path = ARGV
abort 'Usage: compare.rb BASELINE_JSON REPLAY_JSON REPORT_MD SUMMARY_JSON' unless summary_path
old = JSON.parse(File.read(old_path, encoding: 'UTF-8'))
new = JSON.parse(File.read(new_path, encoding: 'UTF-8'))
raise 'Replay unfinished' unless new['finished_at']
raise 'Wrong context pair' unless old.dig('model', 'meta', 'n_ctx') == 393_216 && new.dig('model', 'meta', 'n_ctx') == 262_144
raise 'Settings changed' unless old['settings'] == new['settings']
raise 'Case count changed' unless old.fetch('cases').length == new.fetch('cases').length
old_index = old.fetch('cases').to_h { |entry| [entry.fetch('id'), entry] }
pairs = new.fetch('cases').map do |entry|
  baseline = old_index.fetch(entry.fetch('id'))
  raise "Prompt mismatch #{entry['id']}" unless entry['prompt_sha256'] == baseline['prompt_sha256'] && entry['identical_prompt']
  raise "Oracle mismatch #{entry['id']}" unless entry['expected'] == baseline['expected']
  raise "Tokenization mismatch #{entry['id']}" unless entry['text_tokens'] == baseline['text_tokens']
  if entry['expected_rejection']
    raise "Unexpected capacity result #{entry['id']}" unless entry['capacity_rejected']
  else
    raise "Replay failed #{entry['id']}" if entry['error']
    raise "Rendered token count mismatch #{entry['id']}" unless entry.dig('usage', 'prompt_tokens') == baseline.dig('usage', 'prompt_tokens')
  end
  [baseline, entry]
end
common = pairs.reject { |_, entry| entry['expected_rejection'] }
negative = pairs.select { |_, entry| entry['expected_rejection'] }
changes = common.flat_map do |baseline, entry|
  previous = baseline.fetch('fields').to_h { |field| [field['field'], field] }
  entry.fetch('fields').filter_map do |field|
    before = previous.fetch(field['field'])
    next if before['actual'] == field['actual']

    { id: entry['id'], field: field['field'], expected: field['expected'], before: before['actual'], after: field['actual'], before_correct: before['correct'], after_correct: field['correct'] }
  end
end
categories = %w[lookup state join active_quota_total].to_h do |category|
  counts = [0, 1].map do |side|
    fields = common.flat_map { |pair| pair[side].fetch('fields').select { |field| field['field'].split('.').first == category } }
    { correct: fields.count { |field| field['correct'] }, total: fields.length }
  end
  [category, { baseline_384k: counts[0], replay_256k: counts[1] }]
end
bare = lambda do |entry|
  JSON.parse(entry.fetch('response_text'))
  true
rescue JSON::ParserError
  false
end
summary = {
  baseline_window: 393_216, replay_window: 262_144,
  comparable_requests: common.length, matched_prompt_hashes: pairs.length,
  baseline_correct: common.sum { |baseline, _| baseline['correct'] },
  replay_correct: common.sum { |_, entry| entry['correct'] },
  total_fields: common.sum { |_, entry| entry['total'] },
  improved_fields: changes.count { |field| !field[:before_correct] && field[:after_correct] },
  regressed_fields: changes.count { |field| field[:before_correct] && !field[:after_correct] },
  correct_negative_controls: negative.length,
  baseline_bare_json: common.count { |baseline, _| bare.call(baseline) },
  replay_bare_json: common.count { |_, entry| bare.call(entry) },
  categories: categories, changes: changes
}
lines = [
  '# 256K 与 384K 同题对比', '',
  "384K轮：#{old['started_at']} — #{old['finished_at']}；256K轮：#{new['started_at']} — #{new['finished_at']}。", '',
  '模型仍为Qwen4-35B-A3B-Q4，int8 KV，spec=8/dflash2，temperature=0，reasoning_effort=none，max_tokens=2048。服务窗口由393216改为262144，测试后保留256K配置。', '',
  "12份提示词逐字节SHA256和标准答案全部匹配；可比较的8次请求，其服务端输入token数也与上一轮一致。共同题目内容分数：384K **#{summary[:baseline_correct]}/#{summary[:total_fields]}**，256K **#{summary[:replay_correct]}/#{summary[:total_fields]}**。", '',
  '## 按长度对比', '',
  '| 目标输入长度 | 384K 第一组 | 256K 第一组 | 384K 第二组 | 256K 第二组 | 384K 合计 | 256K 合计 |',
  '| ---: | ---: | ---: | ---: | ---: | ---: | ---: |'
]
common.group_by { |_, entry| entry['target_tokens'] }.sort.each do |target, rows|
  ordered = rows.sort_by { |_, entry| entry['seed'] }
  scores = ordered.flat_map { |baseline, entry| ["#{baseline['correct']}/20", "#{entry['correct']}/20"] }
  lines << "| #{target} | #{scores.join(' | ')} | #{rows.sum { |baseline, _| baseline['correct'] }}/40 | #{rows.sum { |_, entry| entry['correct'] }}/40 |"
end
lines += ['', 'K的配置口径是1024：256K=262144，384K=393216；表中目标输入长度使用十进制整数，最终token数见原始结果。', '',
          '## 分类表现（仅共同8次请求）', '',
          '| 字段类型 | 384K | 256K |', '| --- | ---: | ---: |']
categories.each do |category, values|
  a, b = values.values_at(:baseline_384k, :replay_256k)
  lines << "| #{category} | #{a[:correct]}/#{a[:total]} | #{b[:correct]}/#{b[:total]} |"
end
lines += ['', "从错误变正确的字段：#{summary[:improved_fields]}；从正确变错误：#{summary[:regressed_fields]}。字段有相关性，不视为独立样本。", '',
          "裸JSON输出：384K #{summary[:baseline_bare_json]}/8，256K #{summary[:replay_bare_json]}/8。内容评分与上一轮一致，允许去除Markdown代码围栏后解析JSON；固定前缀缺失仍按严格内容匹配扣分。", '',
          '## 超窗负例（不计入内容正确率）', '',
          '| 请求 | 256K结果 |', '| --- | --- |']
negative.each do |_, entry|
  lines << "| #{entry['id']} | #{entry['error'].to_s.gsub('|', '\\|').gsub("\n", ' ')} |"
end
lines += ['', '## 逐题性能', '', '| 请求 | 384K输入tokens | 384K prefill秒 | 256K prefill秒 | 384K总耗时秒 | 256K总耗时秒 |', '| --- | ---: | ---: | ---: | ---: | ---: |']
common.each do |baseline, entry|
  lines << "| #{entry['id']} | #{entry.dig('usage', 'prompt_tokens')} | #{(baseline.dig('timings', 'prompt_ms') / 1000.0).round(2)} | #{(entry.dig('timings', 'prompt_ms') / 1000.0).round(2)} | #{baseline['wall_seconds']} | #{entry['wall_seconds']} |"
end
lines += ['', '## 回答变化明细', '']
changes.each do |field|
  lines << "- `#{field[:id]}` / `#{field[:field]}`：标准答案 `#{JSON.generate(field[:expected])}`；384K `#{JSON.generate(field[:before])}` → 256K `#{JSON.generate(field[:after])}`。"
end
lines += ['', '## 方法与限制', '',
          '- 使用q4原运行环境和未修改的原始生成器，直接采用基线每题filler_records，不重新估算长度。请求前核对提示词SHA256、标准答案及tokenizer计数；完成后核对usage.prompt_tokens。',
          '- 本机Ruby 3.2.4重建提示词曾出现哈希不一致，未使用这些文本发送对比请求。最终全部请求在q4的Ruby 3.3.8环境重放，并冻结为exact-prompts.jsonl.gz，避免未来生成环境差异。未把哈希差异的具体原因归咎于未经验证的RNG或排序实现。',
          '- 300K/380K四题完整重建并通过原始提示词哈希验证，但超出256K容量，只验证明确的上下文超限HTTP400。它们不以0分加入质量分母，也不截断后冒充原题。',
          '- 两个种子、每个配置一次采样，不足以给出稳定概率或断定少量差异有统计意义。内容分数用于这批合成档案的配对观察，不能代表真实代码任务或开放式长文理解。',
          '- 虽然temperature=0，服务使用推测解码，数值路径与运行状态仍可能改变输出。未为每个窗口进行多轮重复，不把全部差异归因于上下文参数本身。',
          '- 共享机器还运行其他任务，模型服务重启后缓存状态也不同；性能结果只作参考。q4的willdeep-q4-pub Runner保持6GiB限制，本轮未调整该限制。', '',
          '原始数据：[384K](results.json)、[256K](256k/results-256k.json)；固定题库：[exact-prompts.jsonl.gz](exact-prompts.jsonl.gz)；重放脚本：[replay_256k.rb](replay_256k.rb)。', '' ]
File.write(markdown_path, lines.join("\n"), encoding: 'UTF-8')
File.write(summary_path, JSON.pretty_generate(summary) + "\n", encoding: 'UTF-8')
puts JSON.generate(summary.reject { |key, _| key == :changes })
