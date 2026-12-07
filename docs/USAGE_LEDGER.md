# 本机用量账本（willdeep.usage-ledger.v1）

从 0.182.0-rc1 起，新增可选 `server_timing`：保存服务端原生 Prefill、Decode 阶段的 `tokens` 与 `duration_us`，缺失时为 `null`。Chat Completions 目前支持 llama.cpp 兼容的 `timings.prompt_n/prompt_ms/predicted_n/predicted_ms`，毫秒规范化为微秒；不从首字延迟、总请求耗时或计费 Token 推算。流式计时与用量可分块到达，合并后随账本落盘。阶段计数独立于输入缓存和计费输出，不额外累加推理 Token。旧账本按未知处理；Swift 读端继续忽略未识别的可选字段，无需修改既有读取行为。

用量日历仅汇总成功且阶段耗时大于 0 的调用，分别计算 `Σ阶段 tokens × 1,000,000 ÷ Σ duration_us` 和样本覆盖数；两阶段独立，缺计时不作为 0 速度纳入计算。统计插件升级为 `0.6.0-rc1`，新增速度列与口径说明。

从 0.148.0-rc3 起，新增可选 `context_window_tightens` 与 `prefix_cache_break`：前者是这一轮请求发出前窗口被收小的次数，后者为 `true` 表示这一轮的请求前缀与上一轮不同（刚复用一份新的压缩摘要，或已发过的超长工具输出被换成摘录）。两键与其余可选键一样，没发生时写 `null`、不省略；这两个键加进来之前的旧行没有它们，读出时按未知处理，不据此补 0。

从 0.99.0-rc1 起，新增可选 `run_id`：子 Agent 每次新建、续做或重试都记录独立 Run UUID，Agent UUID 继续表示同一个会话身份。旧行没有该字段时按未知读取；不会根据当前 Run 猜历史归属。此字段不包含提示词、回复或工具参数。

同一计量路径同步更新私有 Run 统计，包含正常、失败、取消和压缩调用。输入/缓存/输出与 Provider 报告总量分别保存，预算计量采用 `Usage::billable_tokens()`，不重复加缓存命中。Provider 缺失用量时记录未知调用；宿主突然退出的执行额外标记用量可能不完整。P1 已把家族预算门禁接入 Worker 入队与模型请求；客户端展示和严格在途封顶仍未完成，不能据记录存在宣称预算不会被突破。

> 最后更新：2026-12-08 | 起始版本：v0.81.0-rc1
> **Canonical 规范：Xedit 仓库 `docs/USAGE_LEDGER_DESIGN.md`（`~/Sites/Xedit`）**（行格式 §5.2、实时写入 §6.1、回填 §6.2、不变量 §7、已拍板决策 §16）。本文只写 rs 侧怎么落地、每个字段由哪段代码填，不另立一份规范；两边说法不一致时以 Xedit 那份为准并回头改这里。P1 的 `family_session_id` 是本仓先行增补，Xedit canonical 的字段同步仍待跨仓完成。

## 为什么有它

rs 的会话文件没有时间戳、没有逐条用量，`runtime/events.ndjson` 只覆盖 daemon 回合且字段塞在字符串里，Mac 端的 Token 活动因此一条 CLI 用量都看不到。账本是 rs 在唯一的用量汇合点写的一份公开、版本化的记录：**每次模型调用一行**，daemon 回合与进程内回合走同一个写入口，Mac 只读合并。

## 文件与格式

- 位置：`$WILLDEEP_HOME/usage/YYYY-MM.jsonl`（默认 `~/.willdeep/usage/`），按记录的 **UTC** 月份分片，文件权限 0600。
- 每行一个 JSON 对象，`\n` 结尾，整行小于 4096 字节；以 `O_APPEND|O_CREAT` 打开、一次 `write` 写完，daemon 与多个进程内 CLI 并发写同一文件不会交错。超长时按 `workspace` → 实例与回合 id → `task_id` → `provider`/`model` 的顺序置空再写，计数字段永不丢。
- 只追加，永不改写旧行，不删除、不压缩。
- **可选字段一律输出，未知即 `null`，从不省略键。** 键集为 §5.2 的 23 个，P1 增补可选 `family_session_id`，0.148.0-rc3 再增补 `context_window_tightens` 与 `prefix_cache_break`；旧行缺省为 `null`，Xedit 的 Swift 读取端按未知键忽略。rs 侧单测 `serialized_keys_are_exactly_the_spec_set_and_carry_no_content` 钉死原 26 个键及新增的 `server_timing` 键，且断言没有 `content / prompt / messages / arguments / reasoning` 之类的内容字段。
- 记账是旁路：写线程遇到任何 IO 错误只在 stderr 打一条警告（每个写入器只打一次，免得把 TUI 刷花），不上抛、不重试、不让回合失败或变慢。

## 字段来源（rs 代码映射）

| 字段 | 由谁填 | 说明 |
| --- | --- | --- |
| `schema` | `usage_ledger::SCHEMA` | 固定 `willdeep.usage-ledger.v1` |
| `id` | 实时：`UsageLedgerRecord::new` 的 UUIDv4；回填：`usage_ledger::backfill_id(sequence)` | 回填 id = `uuidv5(BACKFILL_NAMESPACE, "events.ndjson#<sequence>")`，命名空间常量永不改 |
| `ts` | 实时：`ModelCall::settle` 的完成时刻；回填：事件 `timestamp`（秒）× 1000 | RFC 3339 UTC 毫秒，`format_ts` / `parse_ts` |
| `client` / `client_instance` | `harness::usage_ledger_context`：进程内 Terminal 前端 = `cli`、TUI = `tui`；Runtime 任务按 `origin_client` 前缀（`ClientKind::parse_origin`）；Web 端预测与插件页请求 = `unknown` | 回填同样按 `tasks.json` 的 `origin_client`，空值记 `unknown` |
| `execution` | `execute_runtime` 里的 `UsageOrigin` = `daemon`；其余前端（含 Web 桥接子进程）= `in_process` | |
| `kind` | `main`：`Agent::run_inner` 主循环；`subagent`：子 Agent 的主循环（`UsageLedgerScope::for_subagent`）；`compression`：`agent/context.rs::summarize_once`；`auxiliary`：`LedgeredProvider` 包住的 Provider | 见下「挂接点」 |
| `session_id` / `turn_id` / `task_id` | harness 的会话 id；Runtime 任务的 `turn_id` 与 `RuntimeConnection::task_id()` | 回填取 `tasks.json` |
| `family_session_id` | `harness::usage_ledger_context`：当前会话所属委派家族的根 Session；根会话记自身，完整子会话及其 Worker、压缩与辅助调用记父/根 Session | P1 新增；旧行没有该字段时按 `null` 读取，家族统计再回退到 `session_id` |
| `agent_id` | 子 Agent 的 UUID；根 Agent 实时为 `null`，回填取 `tasks.json.agent_id` | |
| `workspace` | harness 解析出的工作区绝对路径 | |
| `provider` / `model` / `local` | `Provider::ledger_identity()` → `ProviderIdentity::from_config`：some.im / anthropic / OpenAI 兼容端点的 host；`local` = 回环地址或显式配置的免鉴权辅助模型（Ollama 等） | 回填拿不到 Provider，`provider` 为 `null`；`model` 取任务 → Runtime 会话 → `agents.json`（子 Agent），都没有就 `null`，不拿当前配置猜历史；`local` 回填记 `false` |
| `input_tokens` / `cache_read_tokens` / `output_tokens` / `total_tokens` | 协议原样上报的 `Usage` | 没报就是 `null`，不估算；`input_tokens` 含缓存命中；回填的 `subagent_usage` 事件本来就不带 `cache_read_tokens` |
| `context_window_tightens` | `Agent::settle_model_call`：自上次落账以来 `tighten_context_window` 成功收小窗口的次数 | 0.148.0-rc3 新增；没发生写 `null`（不是 0），收窗失败（候选为 0）不计；没有 usage 的调用没处可写，计数留到下一次带用量的行 |
| `prefix_cache_break` | `Agent::request_messages_accounted`：首次复用一份新压缩摘要，或已发过的超长工具输出被换成摘录 | 0.148.0-rc3 新增；`true` 表示这一轮前缀与上一轮不同、自动前缀缓存从这里断开，没断开写 `null`；从磁盘恢复的旧摘要不算新断开 |
| `latency_ms` | `ModelCall`：`begin` 到 `settle` | 回填为 `null` |
| `outcome` | `ok` / `error`（含带着部分 usage 的流中断）/ `cancelled`（被抢占，或调用进行中整个 future 被丢弃，由 `ModelCall` 的 `Drop` 补记） | 回填全为 `ok` |
| `event_sequence` | daemon 回合：`RuntimeEventSink::emit_sequenced` 返回的那条 usage 事件在 `events.ndjson` 里的序号；子 Agent 经 `ChildEventSink::emit_sequenced` 转发拿到；进程内为 `null` | 回填为源事件序号 |
| `backfilled` | 实时 `false`，回填 `true` | |

## 挂接点

- `crates/willdeep-core/src/usage_ledger.rs`（记录与格式）、`usage_ledger/sink.rs`（有界通道 + 单写线程，`shared_sink` 按目录共享，`flush_all` 在 `main()` 退出前排空）、`usage_ledger/scope.rs`（`UsageLedgerScope` / `ModelCall` / `LedgeredProvider`）。
- **主回合 / 子 Agent**：`Agent::run_inner` 在每次 `complete_or_preempt` 前 `begin_model_call`，在原来发 `AgentEvent::Usage` 的两处改为 `settle_model_call`——有 usage 时照旧发事件（经 `EventSink::emit_sequenced` 拿序号），没有 usage 也落一行。子 Agent 是同一个 `Agent`，由 `SubagentCatalog::with_usage_ledger` → `SubagentRun.usage_ledger` → `run_once` 挂上派生句柄。
- **压缩**：`agent/context.rs::summarize_once` 每个候选各记一行 `compression`（成功、空摘要、失败都记）。
- **辅助请求**：harness 在构造处用 `UsageLedgerScope::auxiliary` 包好：安全判官、看图兜底、路由分类器（包括复用的主 Provider——包的是新 `Arc`，主循环用的那份不受影响）、标题 / 下一句预测候选；子 Agent 大文件摘要（`subagent/brief.rs`）在 runner 里包；Web 端下一句预测与插件页 AI 请求用 `harness::standalone_usage_ledger`。**被 Agent 主循环使用的 Provider 不能再包**，否则一次调用记两行。
- `EventSink::emit_sequenced` 是新加的带默认实现的方法：宿主不记序号就返回 `None`。包装别的 sink 的实现必须转发它（目前是 `ChildEventSink`）。

## 上下文压缩操作

从 0.177.0-rc1 起，自动和手动压缩在 `usage/compressions/YYYY-MM.jsonl` 追加 `willdeep.compression.v1` 操作记录。一次尝试记录主会话或子代理归属、触发方式、结束时间、结果、估算水位与前后尺寸。失败和协作取消保留前值；手动操作的完成表示压缩结果已生成。自动压缩以前一次有效摘要应用后的请求为基线，前后使用同一估算方式。没有进入压缩流程的直接复用不会生成记录。

模型账本仅在已关联的压缩请求上增补 `compression_id`。分块、归并或兜底模型各自保留原有用量行，操作记录本身不参与 Token 总量和预算。插件按操作结束时间筛选，并用 ID 合并跨日期的模型调用。无操作 ID 的历史调用仍可按位置和模型汇总；缺少的操作次数和前后尺寸保留未知。两种记录都只保存数值和必要的归属标识。

## 历史回填

```bash
willdeep usage backfill --dry-run   # 按本机时区逐日列出调用数与 Token，不写任何文件
willdeep usage backfill             # 写入账本并更新标记
```

- 读 `runtime/events.ndjson` 里 `type` 为 `usage` / `subagent_usage` 的事件（`message` 去掉 `task_id=<uuid> ` 前缀后的 JSON），按 `task_id` 连 `runtime/tasks.json`。一行一行流式读，先按子串筛再解析。
- 去重三道：账本里已有同 `id`；某条实时行（`backfilled=false`）的 `event_sequence` 等于这条事件的序号；事件所属任务还没结束（排队 / 执行中 / 等人）——那一轮正由运行中的 daemon 实时记账，它的行可能还在写线程队列里。反复跑结果逐字节不变（单测 `backfill_joins_tasks_and_is_byte_identical_when_repeated`）。
- daemon 启动时、开始接任务之前自动跑一次（`daemon.rs::run` → `usage_cmd::backfill_on_daemon_start`）。标记 `usage/.backfill-v1.done` 存在就整段跳过，内容是 `{"schema":"willdeep.usage-backfill.v1","max_sequence":N}`。选择「有标记即跳过」而不是每次从标记序号往后补：0.81 起所有 daemon 回合都实时记账，标记之后不会再有需要补的事件；降级到旧版跑过一段再升回来的空档，用手动 `willdeep usage backfill` 补（它不看标记，靠上面三道去重）。失败只警告，下次启动再试。
- 进程内回合在账本上线前的历史无法回填（只有运行级累计、没有时间），如实缺失。

## 测试

- `crates/willdeep-core/src/usage_ledger/tests.rs`：键集与禁用字段、线格式、16 线程 × 1000 行并发追加到同一文件（16000 行全可解析、id 不重复、权限 0600）、共享写线程并发提交、账本不可写时只计失败、账本不可写时回合照常完成、Agent 一次请求一行（`in_process` 与 `daemon` 两种 `execution`，`event_sequence` 对上事件宿主序号）、辅助请求含失败、压缩记 `compression`、被丢弃的调用记 `cancelled`。
- `crates/willdeep-cli/src/usage_cmd/tests.rs`：夹具 `events.ndjson` + `tasks.json` 回填字段、两次回填逐字节相同、与实时行重叠的序号跳过、未结束任务跳过、dry-run 不写盘、daemon 启动只回填一次。
- `crates/willdeep-cli/src/daemon/tests.rs::daemon_turns_link_ledger_lines_to_their_usage_events`：Agent 经真实 `RuntimeEventSink` 跑一轮，账本行的 `event_sequence` 与 `events.ndjson` 中 usage 事件序号逐一对应，随后回填一条不补。
