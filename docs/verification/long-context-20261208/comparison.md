# 256K 与 384K 同题对比

384K轮：2026-12-07T22:10:35Z — 2026-12-07T22:16:49Z；256K轮：2026-12-07T22:22:44Z — 2026-12-07T22:24:33Z。

模型仍为Qwen4-35B-A3B-Q4，int8 KV，spec=8/dflash2，temperature=0，reasoning_effort=none，max_tokens=2048。服务窗口由393216改为262144，测试后保留256K配置。

12份提示词逐字节SHA256和标准答案全部匹配；可比较的8次请求，其服务端输入token数也与上一轮一致。共同题目内容分数：384K **131/160**，256K **134/160**。

## 按长度对比

| 目标输入长度 | 384K 第一组 | 256K 第一组 | 384K 第二组 | 256K 第二组 | 384K 合计 | 256K 合计 |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 2000 | 20/20 | 20/20 | 20/20 | 20/20 | 40/40 | 40/40 |
| 32000 | 12/20 | 12/20 | 20/20 | 20/20 | 32/40 | 32/40 |
| 128000 | 13/20 | 15/20 | 17/20 | 17/20 | 30/40 | 32/40 |
| 250000 | 14/20 | 13/20 | 15/20 | 17/20 | 29/40 | 30/40 |

K的配置口径是1024：256K=262144，384K=393216；表中目标输入长度使用十进制整数，最终token数见原始结果。

## 分类表现（仅共同8次请求）

| 字段类型 | 384K | 256K |
| --- | ---: | ---: |
| lookup | 56/56 | 56/56 |
| state | 33/48 | 36/48 |
| join | 38/48 | 39/48 |
| active_quota_total | 4/8 | 3/8 |

从错误变正确的字段：6；从正确变错误：3。字段有相关性，不视为独立样本。

裸JSON输出：384K 1/8，256K 2/8。内容评分与上一轮一致，允许去除Markdown代码围栏后解析JSON；固定前缀缺失仍按严格内容匹配扣分。

## 超窗负例（不计入内容正确率）

| 请求 | 256K结果 |
| --- | --- |
| seed-61031-target-300000 | HTTP 400: {"error": {"type": "invalid_request_error", "message": "request exceeds the context window: prompt (299252 tokens) + max tokens (2048) exceeds the context (262144); requests are never truncated. Send a smaller max_tokens (at most 0 here), or start the server with --fit-max-tokens (or set \"fit-max-tokens\": true in the \"engine\" section or a model entry of the --config file) to shorten it to the room left"}} |
| seed-61031-target-380000 | HTTP 400: {"error": {"type": "invalid_request_error", "message": "request exceeds the context window: prompt (379135 tokens) + max tokens (2048) exceeds the context (262144); requests are never truncated. Send a smaller max_tokens (at most 0 here), or start the server with --fit-max-tokens (or set \"fit-max-tokens\": true in the \"engine\" section or a model entry of the --config file) to shorten it to the room left"}} |
| seed-92047-target-300000 | HTTP 400: {"error": {"type": "invalid_request_error", "message": "request exceeds the context window: prompt (300346 tokens) + max tokens (2048) exceeds the context (262144); requests are never truncated. Send a smaller max_tokens (at most 0 here), or start the server with --fit-max-tokens (or set \"fit-max-tokens\": true in the \"engine\" section or a model entry of the --config file) to shorten it to the room left"}} |
| seed-92047-target-380000 | HTTP 400: {"error": {"type": "invalid_request_error", "message": "request exceeds the context window: prompt (380404 tokens) + max tokens (2048) exceeds the context (262144); requests are never truncated. Send a smaller max_tokens (at most 0 here), or start the server with --fit-max-tokens (or set \"fit-max-tokens\": true in the \"engine\" section or a model entry of the --config file) to shorten it to the room left"}} |

## 逐题性能

| 请求 | 384K输入tokens | 384K prefill秒 | 256K prefill秒 | 384K总耗时秒 | 256K总耗时秒 |
| --- | ---: | ---: | ---: | ---: | ---: |
| seed-61031-target-2000 | 2006 | 0.73 | 0.73 | 4.87 | 2.34 |
| seed-61031-target-32000 | 31993 | 4.1 | 4.72 | 5.96 | 6.11 |
| seed-61031-target-128000 | 127733 | 13.76 | 13.76 | 34.31 | 15.26 |
| seed-61031-target-250000 | 249358 | 28.98 | 29.85 | 36.01 | 31.3 |
| seed-92047-target-2000 | 2015 | 0.51 | 0.45 | 19.53 | 1.85 |
| seed-92047-target-32000 | 31958 | 3.54 | 4.13 | 5.15 | 5.69 |
| seed-92047-target-128000 | 128063 | 13.85 | 13.87 | 15.62 | 15.4 |
| seed-92047-target-250000 | 250243 | 29.13 | 29.09 | 30.88 | 30.57 |

## 回答变化明细

- `seed-61031-target-128000` / `join.TICKET-d940e46579.amount`：标准答案 `8729`；384K `7447` → 256K `8729`。
- `seed-61031-target-128000` / `join.TICKET-62d2bb6cee.amount`：标准答案 `8304`；384K `7633` → 256K `8304`。
- `seed-61031-target-250000` / `state.PROJECT-9cfb726e51.status`：标准答案 `"cancelled"`；384K `"paused"` → 256K `"cancelled"`。
- `seed-61031-target-250000` / `state.PROJECT-9cfb726e51.quota`：标准答案 `786`；384K `17` → 256K `786`。
- `seed-61031-target-250000` / `state.PROJECT-8553526732.status`：标准答案 `"paused"`；384K `"paused"` → 256K `"active"`。
- `seed-61031-target-250000` / `state.PROJECT-8553526732.quota`：标准答案 `694`；384K `17` → 256K `481`。
- `seed-61031-target-250000` / `join.TICKET-d2baefb819.amount`：标准答案 `2413`；384K `2413` → 256K `8890`。
- `seed-61031-target-250000` / `active_quota_total`：标准答案 `839`；384K `839` → 256K `1320`。
- `seed-92047-target-250000` / `state.PROJECT-7bf6027f39.status`：标准答案 `"cancelled"`；384K `"paused"` → 256K `"cancelled"`。
- `seed-92047-target-250000` / `state.PROJECT-7bf6027f39.quota`：标准答案 `973`；384K `881` → 256K `973`。

## 方法与限制

- 使用q4原运行环境和未修改的原始生成器，直接采用基线每题filler_records，不重新估算长度。请求前核对提示词SHA256、标准答案及tokenizer计数；完成后核对usage.prompt_tokens。
- 本机Ruby 3.2.4重建提示词曾出现哈希不一致，未使用这些文本发送对比请求。最终全部请求在q4的Ruby 3.3.8环境重放，并冻结为exact-prompts.jsonl.gz，避免未来生成环境差异。未把哈希差异的具体原因归咎于未经验证的RNG或排序实现。
- 300K/380K四题完整重建并通过原始提示词哈希验证，但超出256K容量，只验证明确的上下文超限HTTP400。它们不以0分加入质量分母，也不截断后冒充原题。
- 两个种子、每个配置一次采样，不足以给出稳定概率或断定少量差异有统计意义。内容分数用于这批合成档案的配对观察，不能代表真实代码任务或开放式长文理解。
- 虽然temperature=0，服务使用推测解码，数值路径与运行状态仍可能改变输出。未为每个窗口进行多轮重复，不把全部差异归因于上下文参数本身。
- 共享机器还运行其他任务，模型服务重启后缓存状态也不同；性能结果只作参考。q4的willdeep-q4-pub Runner保持6GiB限制，本轮未调整该限制。

原始数据：[384K](results.json)、[256K](256k/results-256k.json)；固定题库：[exact-prompts.jsonl.gz](exact-prompts.jsonl.gz)；重放脚本：[replay_256k.rb](replay_256k.rb)。
