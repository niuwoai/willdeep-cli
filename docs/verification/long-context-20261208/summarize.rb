#!/usr/bin/env ruby
# frozen_string_literal: true
require 'json'

input, output = ARGV
abort 'Usage: summarize.rb results.json report.md' unless input && output
report = JSON.parse(File.read(input, encoding: 'UTF-8'))
cases = report.fetch('cases')
groups = cases.group_by { |entry| entry.fetch('target_tokens') }.sort.to_h
bare_json_cases = cases.select do |entry|
  begin
    JSON.parse(entry.fetch('response_text'))
    true
  rescue JSON::ParserError
    false
  end
end

def ratio(fields)
  "#{fields.count { |field| field['correct'] }}/#{fields.length}"
end

def category_fields(entries, category)
  entries.flat_map { |entry| entry.fetch('fields', []).select { |field| field['field'].split('.').first == category } }
end

lines = [
  '# q4 长上下文实际效果测试', '',
  "测试时间：#{report['started_at']} — #{report['finished_at'] || '尚未完成'}。", '',
  "模型：`#{report.dig('model', 'id')}`；服务窗口：#{report.dig('model', 'meta', 'n_ctx')} tokens；KV int8，生产推理模式 reasoning_effort=none，temperature=0，单请求最大输出 2048 tokens。", '',
  '## 结果', '',
  '| 目标长度（十进制 tokens） | 实际输入范围 | 种子一 | 种子二 | 精确检索/缺失值 | 版本状态字段 | 跨段关联字段 | 派生求和 |',
  '| ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |'
]
groups.each do |target, entries|
  actual = entries.filter_map { |entry| entry.dig('usage', 'prompt_tokens') }
  span = actual.empty? ? '无数据' : "#{actual.min}–#{actual.max}"
  scores = report.dig('settings', 'seeds').map do |seed|
    entry = entries.find { |item| item['seed'] == seed }
    entry ? "#{entry['correct']}/#{entry['total']}" : '未执行'
  end
  fields = %w[lookup state join active_quota_total].map { |category| ratio(category_fields(entries, category)) }
  lines << "| #{target} | #{span} | #{scores.join(' | ')} | #{fields.join(' | ')} |"
end
lines += ['', "完成请求：#{cases.count { |entry| !entry['error'] }}/#{cases.length}；去除Markdown代码围栏后JSON可解析：#{cases.count { |entry| entry['json_valid'] }}/#{cases.length}；原始响应直接为裸JSON：#{bare_json_cases.length}/#{cases.length}。全部20字段正确的请求：#{cases.count { |entry| entry['correct'] == 20 }}/#{cases.length}；同时满足裸JSON及20字段全对：#{bare_json_cases.count { |entry| entry['correct'] == 20 }}/#{cases.length}。表内得分是内容字段得分，没有把代码围栏问题混入内容正确率。", '', '同一请求内字段相关，不能当作独立样本计算置信度。', '',
          '## 性能与原始请求', '',
          '| 种子 | 实际输入 tokens | 输出 tokens | 得分 | 结束原因 | prefill 秒 | prefill tokens/秒 | 总耗时秒 | 命中缓存 tokens |',
          '| ---: | ---: | ---: | ---: | --- | ---: | ---: | ---: | ---: |']
cases.each do |entry|
  prefill = entry.dig('timings', 'prompt_ms')
  prefill = (prefill / 1000.0).round(2) if prefill
  lines << "| #{entry['seed']} | #{entry.dig('usage', 'prompt_tokens')} | #{entry.dig('usage', 'completion_tokens')} | #{entry['correct']}/#{entry['total']} | #{entry['finish_reason']} | #{prefill} | #{entry.dig('timings', 'prompt_per_second')} | #{entry['wall_seconds']} | #{entry.dig('usage', 'prompt_tokens_details', 'cached_tokens') || 0} |"
end
lines += ['', '## 各位置检索', '', '目标记录约位于档案记录数的 2%、20%、40%、60%、80%、98% 处。它们不是精确的 token 百分位；正文行长有差异。', '',
          '| 种子 | 输入 tokens | 2% | 20% | 40% | 60% | 80% | 98% | 不存在的键 |',
          '| ---: | ---: | --- | --- | --- | --- | --- | --- | --- |']
cases.each do |entry|
  lookup = category_fields([entry], 'lookup').map { |field| field['correct'] ? '对' : '错' }
  lines << "| #{entry['seed']} | #{entry.dig('usage', 'prompt_tokens')} | #{lookup.join(' | ')} |"
end
prefix_only = cases.flat_map { |entry| entry.fetch('fields', []) }.count do |field|
  !field['correct'] && field['field'].end_with?('.owner') && field['actual'].is_a?(String) && field['expected'] == "OWNER-#{field['actual']}"
end
lines += ['', "固定前缀遗漏：#{prefix_only}个负责人字段实际给出正确的编号主体，但省略了OWNER-前缀；严格得分仍计错。这属于输出规范错误，不应全部解释为未检索到事实。", '', '## 错误明细', '']
cases.each do |entry|
  wrong = entry.fetch('fields', []).reject { |field| field['correct'] }
  next if wrong.empty? && !entry['error']

  lines << "### #{entry['id']}"
  lines << ''
  lines << "请求错误：#{entry['error']}" if entry['error']
  wrong.each do |field|
    lines << "- `#{field['field']}`：应为 `#{JSON.generate(field['expected'])}`，实际 `#{JSON.generate(field['actual'])}`。"
  end
  lines << ''
end
lines += ['## 测试设计与结论边界', '',
          '- 两个固定种子，每组都以约2K紧凑输入作为基础能力对照，再测32K、128K、250K、300K、380K。这里K采用1000，不是1024；总服务窗口393216。输入长度使用服务tokenizer校准，并以实际响应usage.prompt_tokens为最终口径。',
          '- 同一种子的目标事实、答案和关联层数保持不变，位置随档案长度缩放；填充是多样化的中英审计记录及同结构干扰项，不是重复单句。随着长度上升干扰记录也增多，因此测的是“长度+干扰规模”的综合负载，不能单独归因于位置编码。',
          '- 每请求20个标量字段：6个多位置随机键精确检索+1个不存在键、3个项目的状态和额度共6字段、3个工单经账户关联到负责人和支付额共6字段、1个按最大revision筛选active项目后求和。旧版本故意出现在新版本之后。',
          '- 目标随机标识符和值独立生成，标准答案只保留在判分端。响应按JSON解析并逐字段精确比较，原始输出、标准答案、耗时和前后资源采样见results.json。',
          '- 所有请求均运行在同一个384K服务配置上；这不是256K引擎配置与384K引擎配置的A/B，不能据此断言扩容本身造成退化。无更高精度KV对照，不能归因于int8 KV。',
          '- 合成结构化档案与随机标识符检索不能代表真实代码理解、自然长文总结、多轮agent、长答案、图片或并发能力。两个种子仅用于初筛，不代表稳定概率。',
          '- 运行期间共享主机还在执行GitHub Actions；Runner已按用户要求限制为6 GiB。请求耗时包含可能的排队与资源竞争，不能当作独占性能基准。', '',
          '复现脚本：[evaluate.rb](evaluate.rb)；原始数据：[results.json](results.json)；内存排查及Runner限制：[memory-investigation.md](memory-investigation.md)。', '']
File.write(output, lines.join("\n"), encoding: 'UTF-8')
groups.each do |target, entries|
  puts JSON.generate(target_tokens: target, scores: entries.map { |entry| [entry['seed'], entry['correct'], entry['total']] }, categories: %w[lookup state join active_quota_total].to_h { |category| [category, ratio(category_fields(entries, category))] })
end
