# 审计导出

> 决策记录：`docs/decisions/2026-09-20-experience-baseline-and-model-eval.md` 第 3 项。
> 企业客户要的不是「有审批」，是一份能拿去看的报告：这一轮 Agent 放行了什么、人拍板了什么、
> hook 拦了什么、验证过了没有、每处改动是谁改的、有没有回滚。`willdeep audit export` 就出这一份。

## 用法

```bash
willdeep audit export                                   # 最近一个会话，Markdown 到 stdout
willdeep audit export --session <uuid>                  # 指定会话
willdeep audit export --workspace . --since 2026-09-14  # 一个工作区最近一周的所有会话
willdeep audit export --json --output audit.json        # JSON 落文件
willdeep --language en audit export                     # 报告语言跟全局 --language / agent.language
```

`--since` / `--until` 接受 `YYYY-MM-DD`、`YYYY-MM-DDTHH:MM:SSZ` 或 Unix 时间戳；不带时区偏移，
不存在的日期直接报错，不猜。不给任何范围时取最近一个会话；给了 `--workspace` 或时间就按条件筛，
筛不到输出一份零会话的报告而不是报错，脚本好判。

它只读 `$WILLDEEP_HOME` 下的状态文件：不需要 Runtime 在跑，不调 Provider，也不走
`AgentStore::open`（那条路会把运行中的 Agent 标成中断——审计不能有副作用）。

## 报告里有什么

| 段 | 来源文件 | 怎么归到会话 |
|---|---|---|
| 汇总 | 下面各段的合计 | |
| 会话 | `sessions/<id>.json` | 标题、工作区、模型、创建 / 更新时间、消息数、检查点状态 / 轮次 / token |
| 审批记录 | `approvals.jsonl` | rc22 起每行带 `session_id`；更早的记录按会话时间窗归入，`matched_by` 标 `time_window` |
| 人工裁决 | `runtime/interactions.json` | 经 `runtime/tasks.json` 的 task → session；审批描述按命令审批同一套规则打码 |
| hook 拦截 | 会话记录里的工具结果 | `<hook-denied hook="…">` 标记，点名 hook 与被拦的工具，理由截到 200 字 |
| 验证证据 | 会话检查点 + `runtime/diff-verifications.json` | 检查点里的要求、基线与证据直接带；快照级记录按本会话改过的快照 id 关联 |
| 子 Agent | `runtime/agents.json` | 只列子级：标签 / 档案、状态、verifier 结论、尝试次数、引用核对、起点 commit、worktree 是否已合并 |
| 改动归属 | `runtime/diff-attributions.json` | 记录自带 `session_id`：时间、根 / 子 Agent、工具、文件、快照 |
| 审阅 / 回滚 | `runtime/diff-reviews.json`、`runtime/recovery/<快照>-*` | 按本会话的快照 id |
| 检查点回退 | `runtime/recovery/rewind-<会话>-*`、事件流 `session.rewound` | 按本会话 id |
| 反馈信号 | `feedback/YYYY-MM.jsonl`（[本机反馈账本](FEEDBACK_LEDGER.md)） | 记录自带 `session_id`。只出计数：各信号次数、建议采用率与原样发送率、按 `工具/错误类别` 的失败次数、没结果就停下的运行数、后续输入的粗分类分布、纠正率与「已完成却被纠正」的轮次数（口径见反馈账本文档）；坏行与别的 schema 计入 `summary.feedback_unparsable` |

JSON 的 `schema_version` 为 1，顶层 `summary` 与每个 `sessions[]` 项的字段名和 Markdown 各段一一对应。

## 阅读审批记录

`approvals[].source` 说明规则或决定来自哪里。`outcome` 区分 `review_requested`、`allow`、`allow_once`、`always_allow`、`deny`、`mode_changed` 和 `not_required`。历史记录缺少这一字段时显示 `unknown`。一次操作可能先请求人审，再有一条审批器决定，统计人审频率时应按交互 ID 去重。

子任务的记录归入父会话，`worker_id` 与 `worker_attempt` 标出执行者与尝试次数。`parent-once` 表示已消费一次父授权。`approver` 记录审批器响应，拒绝也可能来自取消或非交互模式。核对人工操作请看 `interactions`，核对实际执行效果请看工具回执与验证证据。日志写入失败每进程提示一次。本地日志可被有写权限的进程修改。

## 口径

- **审批的归入方式要看 `matched_by`。** 有 `session_id` 的记录是确定的；按时间窗归入的旧记录，
  在同一时段并行的两个会话会互相看到对方的——这是旧数据的极限，报告把它们单独计数，不和有键的混在一起。
- **验证计数去重。** 检查点证据和快照级记录常常是同一次验证的两份记录，按（快照，命令）去重后再计数。
- **「没验证」不是「没通过」。** 子 Agent 的 verifier 结论分通过 / 失败 / 未验证三档；验证命令分通过 / 失败 / 失效 / 其它。失效（`invalidated`）表示退出码 0 但检查运行期间它覆盖的文件变了，结果不能当证据，也不是测试失败；从 0.148.0-rc5 起，变的都是命令覆盖不到的文件（另一个会话改了别的包或文档）不算失效。其它是超时或没启动起来。
- **改动归属只认工具调用窗口内真实变化的路径。** 调用前已有的脏文件不算，见 `docs/RUNTIME_DAEMON.md` 的 Diff 一节。
- **「还在工作区」只回答还在不在，不回答是不是当初那一版。** 从 0.148.0-rc4 起，归属记录带每条路径在调用结束时的状态（已跟踪的脏改动、未跟踪、已删除、调用结束时已干净）。导出时对会话工作区跑一次只读的 `git status`：原记录结束时仍脏的路径还在 status 里就是还在，`git restore` 掉或未跟踪文件被挪走就是已不在；工具结束时已经与 HEAD 一致的 `Clean` 路径算「已不在」；唯一例外是 Git 当前仍记录的重命名来源路径，旧位置的删除仍是整次改名的一部分，不会把完整保留的重命名误报成「部分还在」。快照本身不落盘，所以还原之后又改成别的内容，也算「还在」。更早的记录没有状态，报告写「未知」，不拿「路径现在脏着」冒充「当初那份改动还在」。工作区不是 Git 仓库或读不了时写「读不了」，不猜。
- **报告里没有的东西：** 提示词、模型正文、反馈账本里的建议 / 发送原文（即使 `store_text` 打开也不出）、工具入参、凭据（命令按审批同一套规则打码）、子 Agent 的 verifier 命令行（可能带路径参数，留在 Runtime 私有状态里）。

## 已知缺口

- hook 拦截没有独立日志，只能从会话记录里的工具结果反推；hook 自己收到的载荷在 hook 那边。
  从 0.150.0-rc3 起，`approval_resolved` 投递审批器返回决定和判官最终放行（见 [Hooks](HOOKS.md)），
  没有持久送达保证，也不直接并入本导出。人的审批处置与耗时另进反馈账本（`approval_resolved` 信号），
  在「反馈信号」一节里计数；不能把 Hook 的 `approver/deny` 自动认定为人的拒绝。
- 只回滚已跟踪文件的撤销不留回收记录：`git restore` 不进 `runtime/recovery/`，报告的「回滚」段里看不到。从 0.148.0-rc4 起「还在工作区」一列能看出结果（已不在），但看不出是谁还原的、什么时候还原的。未跟踪文件挪进回收区的撤销仍能从目录名反推。
- `runtime/events.ndjson` 还没并进来：它的会话关联靠消息文本，且 `diff-attributions.json`
  只保留最近 1000 条，久远会话的改动归属可能已被裁掉。

## 核验审批日志

```sh
willdeep audit verify
willdeep audit verify --anchor <此前独立保存的-head-值>
```

`signed` 与 `legacy` 分别统计签名记录与历史未签名行。首次签名把已有内容纳入摘要，无法证明旧记录在升级前的真实性。`archives` 是已归档段数。`head` 是最近的 HMAC-SHA256 摘要，可独立保存，后续用 `--anchor` 确认可信前缀仍存在。校验失败时导出停止。保留故障现场和检查点，用可信备份恢复，避免手工删除单个分段。

`missing_receipts` 是已记录开始、尚未见返回记录的操作数。运行中的工具也会计入。`recorded_write_errors` 是本机尽力保存的写入失败累计值，磁盘不可写时这个计数也可能无法更新。运行时每进程首次写入失败会提醒。一个 `action_id` 关联工具尝试、审批来源、人工交互和工具返回，`interaction_id` 区分具体请求。`returned` 说明工具已返回，异步任务仍须查最终状态。

日志采用跨进程文件锁，未发生争用时直接写入。锁被持有时最多重试约 2 秒，超过等待预算会报告写入故障。活跃文件达到 8 MiB 后，下次追加时移到同目录的 `approvals.archive`，保留完整历史。迁移或备份时同步保留活跃文件、归档、`approvals.head` 与私密的 `approvals.key`。仅在可信环境保存密钥，不随导出报告分享。签名启用后，旧版客户端继续追加无签名记录会造成校验失败，应统一升级写入端。
