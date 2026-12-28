# WillDeep Runtime Control API

> 状态：实施中  
> 协议版本：1.0  
> 当前实现版本：v0.188.2
>
> 最后更新：2026-12-10

### 待发队列（0.115.0-rc3）

- `turn.queue.list`：参数 `session_id`，返回未认领的用户消息，含稳定的 `id`、`session_id`、完整 `text`、`text_preview`、`image_count`、`text_attachment_count`、`can_edit`、`delivery_uncertain`。内部团队控制、会话唤醒和目标恢复消息不对手机暴露。
- `turn.queue.update`：参数 `session_id`、`action`。`edit` 需要 `message_id`、新 `text`、快照 `expected_text`，原位保留附件、来源、顺序和宿主上下文；`remove` / `send_now` 需要 `message_id`；`clear` 只清除该会话未认领的用户消息。
- 自 v0.179.0-rc2 起，`send_now` 解除目标项的暂缓并排到该会话所有未认领轮次之前。空闲时可立即认领，活动轮继续执行，目标项优先进入下一次串行认领。根会话中的纯文本优先项还会在当前轮下一次模型请求前送达：Runtime 先把队列项标为提交中，经 Agent 检查点以带队列 ID 的用户消息写入 Core，保存成功后才出队；检查点失败或重启对账不确定时保留队列项并返回 `delivery_uncertain: true`，客户端应提示检查后再发送。人工等待仍遵循独立任务的依赖检查，原审批或问题由用户继续处理。响应确认队列操作，模型处理状态以轮次事件为准。硬中断当前轮请用 `turn.stop`（TUI `Ctrl+X`）。队列更新与调度认领共享锁，写入失败保留内存原状，过期和跨会话操作被拒绝。
- 修改操作继续经过幂等和 Drain 闸门，手机网关的 Runtime 字面量白名单新增上述两个操作。队列操作的成功响应确认变更已写入持久队列，即使后续通知失败也不会返回该操作未提交。当前轮送达出队后，原 `turn_request_id` 的提交收据仍保留；使用新请求信封重用该 ID 时返回不可重试的 `Conflict`，不会再建轮次。重播原请求信封仍遵循通用幂等规则。

## 1. 目标

本协议是 TUI、Web、Swift App、移动端、自动化脚本与第三方客户端操作同一个 WillDeep Runtime 的稳定边界。Runtime 持有业务状态机；客户端只发送意图、显示结构化状态并按事件游标恢复。

协议定义由 `willdeep-runtime-protocol` crate 唯一维护。服务端和 Rust Client 必须共同依赖该 crate，不得分别复制字符串、错误码或对象枚举。

## 2. 版本与能力协商

客户端连接后的第一步是请求：

```text
GET /v1/capabilities
X-WillDeep-Token: <runtime-local-token>
X-WillDeep-Request-Id: <optional UUID>
```

响应使用统一信封，并返回：

- `protocol_version`：服务端当前协议版本；
- `min_client_protocol_version`：最低兼容客户端协议版本；
- `server_version`：WillDeep 语义化版本；
- `objects`：可观察对象类别；
- `capabilities`：可用功能；
- `operations`：稳定的命名空间操作名；
- `transports`：当前真实可用的传输方式；
- `limits`：事件页、Prompt、附件和 Worktree Patch 等服务端限制。

服务端只声明当前进程实际启用的传输。Unix 客户端优先连接 Runtime 目录内权限为 `0600` 的 Socket；Windows 客户端优先连接拒绝远程连接的随机 Named Pipe。回环 TCP 作为旧状态兼容和诊断回退继续受随机 Token 保护。

私有生命周期端点 `POST /v1/internal/drain` 自 rc54 起仅供 `willdeep daemon upgrade` 使用。它将健康状态切换为 `draining`，原子阻止新的工作生产请求，同时允许停止、审批、回答和只读观察继续；活跃任务归零后旧进程自行退出。替换进程使用新的本地 Token/传输身份接管，长时间观察客户端只有确认身份已更替后才能重连并沿原事件游标续传。rc54 客户端仅为 rc53 保留一次 `POST /v1/drain` 兼容桥；更早且不支持安全 Drain 的 Runtime 必须保持任务原样并要求首次手动迁移，不能悄悄退化为会取消任务的 Shutdown。普通 `POST /v1/internal/shutdown` 仍会取消活跃任务，不能用于版本交接。等待审批或回答的任务会阻止或中止 drain，旧 Runtime 保持可用。升级命令尽可能报告对应任务和会话 ID；可用 `willdeep daemon pending` 按任务 ID 找到待处理项。

### 当前会话维护提议（0.179.0-rc2）

- `session.maintenance.propose` 绑定 `session_id`、`source_turn_id` 和 `action`（`compress` 或 `archive`），只接受当前运行中的 TUI 主会话轮次；不会执行维护。模型工具仅提供动作，身份及幂等键由宿主填写。
- `session.maintenance.list` 按 `session_id` 返回待确认和结果不确定的提议。操作员用 `session.maintenance.confirm` 或 `session.maintenance.dismiss`，参数为 `session_id` 与精确的 `proposal_id`。
- 确认要求来源是最新成功完成轮次、会话无待执行工作、Core 历史边界仍匹配，并重新检查工作区和会话权限。压缩确认的回执是内部压缩轮 ID，不是压缩成功；归档保留历史。重复确认返回原回执，不执行第二次。确认中断且没有回执时不自动重试。

### 完整子会话 P0/P1 与 P2（0.144.0-rc1）

能力声明 `session_children` 外加 `session_children_fork`、`session_children_worktree`、`session_children_model`、`session_children_workers`；客户端应先检查 capability 和 `operations`，旧 Runtime 不支持时保持普通会话可访问，不模拟两次请求创建任务。新增子会话仍为普通 Session/root Agent，Worker Agent/Run 的控制与配额保持独立。

| 操作 | `params` | 结果与限制 |
|---|---|---|
| `session.child.start` | `parent_session_id`、可选 `created_from_turn_id`、`title`、`prompt`、可选 `context` / `through_turn_id` / `workspace_mode` / `worktree_base` / `model` / `notify` / `subscription` / `depends_on` / `forward_current_turn_images` / `attachment_refs` | 通常返回本次 `ChildSessionTask`；若宿主绑定的来源 Turn 为 Web，则返回 `proposal_id` 与 `awaiting_user_start`，确认前不创建 child/assignment/Turn。支持 `fresh|fork`、`shared_read_only|worktree`；P2 字段需先探测对应能力 |
| `session.child.continue` | `parent_session_id`、可选 `created_from_turn_id`、`child_session_id`、`prompt`、可选 `notify` / `subscription` / `depends_on` / `forward_current_turn_images` / `attachment_refs` | 原子会话空闲时创建新 assignment/Turn；保留历史、工作区模式和模型；依赖等待时尚无 Turn |
| `session.child.retry` | `parent_session_id`、可选 `created_from_turn_id`、`assignment_id`、`expected_result_revision` | 仅重试 partial/failed/interrupted/blocked，创建带 `retry_of_assignment_id` 的新任务；原结果保留 |
| `session.child.task.get` | `parent_session_id`、`assignment_id` | 本关系内任务状态及可选结果 |
| `session.child.task.list` | `parent_session_id`、可选 `after` / `limit` | `tasks` 与 `next_cursor`；默认一页 50，分页不影响准入计数 |
| `session.child.task.stop` | `parent_session_id`、`assignment_id` | 校验关系后停止对应 child Turn，不取得无关会话控制权 |

Web 提议确认（0.147.0-rc5）通过 `operations` 探测：`session.child.proposal.list` 接收 `parent_session_id`，返回未开始、未关闭的 `proposals`；`session.child.proposal.start` / `session.child.proposal.dismiss` 接收 `parent_session_id`、`proposal_id` 和外层 `request_id`，仅供用户控制入口，模型工具不暴露这两个操作。开始使用账本保存的参数，复用稳定 assignment 请求身份并重新验证当前准入条件；关闭和开始共用事务锁。提议保留原始发起 Turn 以便追溯，确认可在该 Turn 结束后发生。准备失败的未接受 assignment 保留在列表中，提议的可选 `error` 提供安全错误，后台不反复准备；显式开始清除错误并复用同一请求身份。关闭前先恢复已落盘 Turn，已接受任务不能关闭。自动回报唤醒的确认策略由账本批次成员和来源 Turn 继承，并在领取时持久化复核；模型不能传入或修改该策略。旧 Runtime 缺少提议操作时，私有 Web 返回 HTTP 501。私有 Web 的路由为 `/api/sessions/{id}/children/proposals` 以及 `/{proposal_id}/start`、`/{proposal_id}/dismiss`，需要父会话工作区授权；浏览器不能覆写提议参数。

执行参数的唯一类型定义在 `willdeep-runtime-protocol::child_session`。创建默认 `context=fresh`、`workspace_mode=shared_read_only`、`worktree_base=head`、`notify=on_task_terminal`，也可设 `notify=none`。`context=fork` 必须提供属于父会话且已完成的 `through_turn_id`；`worktree_base=snapshot` 只对 worktree 有效。`model` 必须是父 Session Provider 配置中可用的模型，创建前校验工具/图片能力并记录目标模型窗口；未知字段、未知枚举和非法组合拒绝。Prompt 上限 16,000 个 Unicode 字符，结果摘要上限 2,000 个字符。通知仅覆盖本次 assignment，用户在子会话直接继续聊天不会自动重新订阅旧委派。

`fork` 只复制已完成 Turn 的不可变消息前缀与内联附件，要求压缩代次、消息边界和工具调用闭合；Goal、计划、队列、压缩检查点、执行检查点、通知已读与运行游标不复制。`worktree` 在取得执行槽后创建，默认从已提交 HEAD 建立，`snapshot` 基线冻结父目录已跟踪修改和未跟踪文件并记录补丁摘要；子空间权限最多为 `WorkspaceWrite`，不继承父 `FullAccess`。任务结束保留 worktree 和分支，不自动合并、提交、推送或删除。

写请求携带统一信封 `request_id`；幂等受理以父关系与请求身份、参数指纹为依据，同键异参拒绝。模型工具由宿主绑定 parent、发起 Turn 与稳定请求身份，模型不能自行指定其他会话或私有配置。`parent_session_id` 表示树形归属，任务提出者/创建者与其独立；P1 仍只允许父会话派生一层，不提供兄弟任务提案入口。

结果与 outbox 按 assignment 和最终 Task 形成，旧 assignment 不因 retry 被改写；worktree 结果附带 `workspace`、分支、基线 commit、未跟踪文件数和冻结补丁摘要。父 stop 不取消已受理子任务，但抑制父自动唤醒；宿主结果不解除该抑制。`session.create` / `session.fork` 保持原语义，不隐式启动委派。可写 worktree 子会话可派 Worker，父子共享家族并发/队列和按记录 ID 去重的家族用量；只读子会话仍禁止 Worker，所有子会话都不能创建下一层子会话。使用与限制见 [完整子会话](CHILD_SESSIONS.md)。

P2 增量能力为 `session_children_control`、`session_children_subscriptions`、`session_children_dependencies`，图片转发能力为 `session_children_images`，新参数只能发给支持相应能力的 Runtime。

| P2 操作 | `params` | 结果与限制 |
|---|---|---|
| `session.child.link.get` | `parent_session_id`、`child_session_id` | 当前 Link，含控制状态和 `control_revision` |
| `session.child.takeover` | 同上及 `expected_control_revision` | 仅用户入口；收回父控制与自动投递，不取消已有 Turn |
| `session.child.detach` | 同上及 `expected_control_revision` | 仅用户入口；在接管效果上解除活动树形关系，保留审计、能力和家族归属 |
| `session.child.task.subscription.set` | `parent_session_id`、`assignment_id`、`expected_subscription_revision`、`subscription` | 仅用户入口；修改未消费结果策略，返回 Task；三档为 `none/inbox/auto_wake` |

`start/continue` 增加可选 `subscription` 和 `depends_on`，依赖最多 16 项、只引用已存在的同父 assignment，创建后固定；retry 继续引用旧依赖。Task 返回当前 `control_state/control_revision`、有效 `subscription/subscription_revision`、`depends_on/waiting_on_dependencies`。等待依赖保持 `preparing` 且无 child Turn；所有前置成功后启动，非成功终态使后继 blocked。接管/脱离后父变更操作拒绝，历史查询仍可用。

私有协调账本 schema 升为 2，新 Runtime 读取 schema 1 时先保存迁移备份，旧 Runtime 拒绝 schema 2。API 信封仍为 1.0，通过能力协商增量扩展。`parent_session_id` 保留来源和家族身份，`delegation_detached` 只改变当前会话树投影，不能据此放宽权限或重置预算。具体行为与恢复边界见 [P2 决策](decisions/2026-11-05-child-sessions-p2.md)。

### 转发父会话图片（0.188.0-rc1）

`session.child.start` / `session.child.continue` 新增两个可选字段，均为向后兼容的增量；客户端先检查 `session_children_images` 能力，再发送任一字段：

- `forward_current_turn_images`：布尔值。宿主把它解析为调用该工具的父 Turn；Turn 正在执行时从 Runtime Turn 记录读取原图，因此刚收到的截图不必先落入 Core 历史。缺少来源 Turn 时拒绝。
- `attachment_refs`：最多 12 个小写 64 位 SHA-256 引用，每个引用指向父会话中一条带图片的消息（整条消息附件数组的内容寻址，与 `session.attachments` 相同）。宿主只接受当前父会话的 Turn 记录或 Core 消息；跨会话、重复、格式非法、纯文本消息和无法解析的引用全部拒绝。模型工具参数中没有图片字节字段。

两者合并后按图片内容去重，最多 12 张、合计 10 MiB。图片在创建 child Turn 时写入 `attachments`。目标模型经网关验证 `image_input=false` 且 Provider 不是 some.im 时，创建前返回 `invalid_request`；some.im 继续使用视觉模型描述兜底。提议的 `attachments` 字段返回 `{count, names, error}`，确认时按提议保存的来源 Turn 重新解析，来源 Turn 已结束也可用。重试沿用原 assignment 的转发来源。

`session.peer.send` 新增可选 `attachment_refs`，引用必须属于发送方会话自己的图片消息。目标会话模型必须在网关能力缓存（7 天有效期内）有已验证的图片输入声明（Anthropic 原生方言除外），否则整条消息被拒绝；该检查不触发网络请求。图片随协调消息以 `HostInstruction` 附件投递，仍是同事数据，不构成接收方的操作者授权。若目标会话在注入前被切换为无图片能力的模型，Provider 会显式报错，Runtime 不会静默丢图。收件箱与发送回执只返回 `attachment_count` / `attachment_names`，不返回图片字节或项目路径。模型、Web 与手机入口都不能直接传图片字节。

## 3. 稳定对象

协议覆盖以下对象：

1. `runtime`
2. `workspace`
3. `session`
4. `agent`
5. `turn`
6. `tool`
7. `task`
8. `approval`
9. `question`
10. `artifact`
11. `event`
12. `kernel`（事件内核里的入向信号，与 `event` 方向相反：`event` 是 Runtime 向外报告发生了什么，`kernel` 是外界向主 Agent 投递的通知）

对象 ID 必须稳定且不可由客户端伪造父子关系。Session、Root Agent、Turn、Execution Task 与 Child Agent 的身份语义继续遵循 [`RUNTIME_SESSION_PROTOCOL.md`](RUNTIME_SESSION_PROTOCOL.md)。

## 4. 操作命名

统一入口使用 `<namespace>.<method>`，例如：

```text
runtime.capabilities
runtime.status
workspace.register
workspace.ensure
workspace.set_approval_mode
workspace.activate
workspace.remove
session.create
session.create_registered
session.list
session.search
session.rename
session.update_model
session.update_reasoning_level
session.update_approval_mode
session.fork
session.rewind
session.archive
session.delete
session.export
agent.spawn
agent.prompt
agent.wait
agent.retry
approval.resolve
event.list
event.stream
kernel.list
kernel.get
kernel.ignore
turn.submit
turn.steer
turn.list
turn.queue.list
turn.queue.update
turn.stop
task.diagnostics
tool.list
tool.get
artifact.list
artifact.get
diff.snapshot
diff.content
diff.review
diff.revert
```

`session.create_registered` 从 0.171.0-rc1 起声明。参数只允许 `{ id, workspace_id }`（均为 UUID），返回 `RuntimeSession`。仅在已注册工作区以宿主默认配置创建独立后台会话；不接受路径、Provider、模型或权限覆盖，不自动登记工作区。仍走控制面幂等和排空闸门。观察创建结果使用原会话 ID 查询 `session.get`，不依赖再提交一次创建操作。

`workspace.set_approval_mode` 持久化用户选择的工作区审批档位，参数为 `root`、`approval_mode` 与可选 `confirm_full_access`（缺省为 `false`）。档位为 `strict` / `smart` / `workspace_write` / `full_access`；`read_only` 是管理员设置的工作区策略，不在可选枚举中。Runtime 在 WorkspaceStore 同一互斥区读取当前记录、拒绝 `read_only`、检查 Full Access 二次确认，并且只更新 `access`、`approval_mode_configured` 与 `updated_at`。只读冲突返回 `ErrorCode::Conflict` 和 HTTP 409。管理员仍可通过 `workspace.register` 显式更改档位及其他注册字段。

`session.update_reasoning_level`（0.147.0-rc1）设置或清除会话的逻辑思考等级，客户端先检查能力响应的 `operations` 是否包含该操作。参数类型为 `UpdateSessionReasoningLevelParams`：

```json
{
  "id": "00000000-0000-4000-8000-000000000000",
  "reasoning_level": "deep"
}
```

`reasoning_level` 为 `null` 时清除覆盖并跟随 Provider 默认；非空值必须是当前 Session Provider 可用的等级（配置映射里的名字，或未配置映射时的内置 `low` / `medium` / `high` / `xhigh`），名称为 1–64 个 ASCII 字母、数字、`_` 或 `-`。未知字段或非法等级返回 `invalid_request`，不存在的 Session 返回 `not_found`。操作按统一写请求处理幂等，成功返回含可选 `reasoning_level` 的 `RuntimeSession`，先持久化再发布 `session.reasoning_level_updated` 事件。

等级只作用于保存后领取的任务，已领取的 `SubmitTask` 保持原快照；重开空会话也从 Runtime 元数据恢复。清除覆盖不要求当前 Provider 仍有等级映射。旧 Runtime 缺少该可选字段时按 `null` 读取。Web 的回环适配端点为 `POST /api/sessions/{id}/reasoning-level`，请求体为 `{ "reasoning_level": "deep" }` 或 `{ "reasoning_level": null }`，成功返回 HTTP 204，并校验会话工作区访问范围。

`session.update_approval_mode` 切换会话审批档位，`approval_mode` 取 `strict` / `smart` / `workspace_write` / `full_access`（`read_only` 仅是工作区策略，不接受）：

```json
{
  "id": "00000000-0000-4000-8000-000000000000",
  "approval_mode": "smart"
}
```

`session.fork` 的结果带 `started_by`，由服务端写成源会话 ID，请求体没有这个字段。

先持久化到 Runtime 会话，再立即改写这个会话正在跑的任务的档位句柄，事件 `session.approval_mode_updated` 记录生效的任务数。工作区策略为 `read_only` 时仍按只读执行。`RuntimeSession` 公共对象随之带可选字段 `approval_mode`，旧版 Runtime 不发。

`agent.spawn` 的稳定参数为：

```json
{
  "session_id": "00000000-0000-4000-8000-000000000000",
  "prompt": "Inspect the repository structure",
  "profile": "reader",
  "label": "structure reader"
}
```

`agent.retry` 只接受已经进入终态且可重试的后台 Child Agent。可选 `model` 表示在重试边界重建同一 Provider 的模型实例；运行中的 Agent 不热切模型：

```json
{
  "id": "00000000-0000-4000-8000-000000000003",
  "model": "qwen3-coder-plus"
}
```

成功响应是状态为 `queued` 的 `RuntimeAgent`，其中 `id` 可直接传给 `agent.get` 或 `agent.wait`。当前公开 Spawn 固定后台执行，Profile 只公开无 Shell、无写入的 `reader`、`judge`；旧只读 ID 仅为保存流程兼容继续接受。它不接受 Parent ID、Task ID、Workspace、工具权限、`target_file`、`target_command` 或前台执行开关。命令/写入工种及 `deep` 只允许父 Agent 经安全链发起。

内嵌 Web 的同源适配端点为 `POST /api/runtime/agents/spawn`。浏览器请求额外携带当前选择的 `workspace`，服务端先以启动白名单与 Runtime 注册表交叉验证 Workspace，再确认 `session_id` 属于该 Workspace 且存在活动 Turn；随后只把经过边界校验的 `session_id`、`prompt`、只读 `profile` 和可选 `label` 转交统一 `agent.spawn`。该适配层不接受 Parent ID、Task ID、Child ID、路径、工具权限或写 Profile，成功返回 HTTP `202` 与公开 Agent 摘要。

`mobile.status` / `mobile.enable` / `mobile.disable`（0.82.0 起）管理 Runtime 托管的手机中继，参数都是空对象：

- `mobile.status` 返回 `MobileRelayStatus`：`enabled`（持久开关）、`connected`、`phone_active`（最近 60 秒有手机请求）、`last_phone_command_at`、`relay_host`。不含 room 与 token。
- `mobile.enable` 打开中继并落盘开关，返回 `MobileRelayEnabled { status, pairing_url }`。`pairing_url` 明文带 relay token，调用方只应渲染成二维码；Rust 类型的 `Debug` 会遮掉它。
- `mobile.disable` 关闭中继并落盘，返回 `MobileRelayStatus`。

这三个是设值语义（重复调用结果相同），因此**不进幂等缓存**：缓存会把响应体写进 `idempotency.json`，而 `mobile.enable` 的响应里有 token。凭据文件权限不对等失败会返回可照做的文案（不含本机路径），而不是笼统的 `internal Runtime error`。旧 Runtime 回 `unsupported_operation`，客户端据此提示先 `willdeep daemon upgrade`。

手机中继网关本身是 Runtime 进程内的一个受限客户端：它把手机命令映射到 `session.list`、`session.get`、`session.create`、`workspace.list`、`task.list`、`task.get`、`approval.list`、`approval.resolve`、`question.list`、`question.answer`、`turn.submit`、`turn.stop` 这张**字面量**白名单，经与 HTTP handler 共用的分发入口执行，认证之外的闸门（Drain、幂等、参数校验、公共投影）一个不少。详见 [手机中继](MOBILE.md)。

操作名一旦发布不得在同一协议主版本中改变语义。新增操作向后兼容；删除或改变字段含义需要提升协议主版本。

`kernel.*` 读写事件内核的日志（`~/.willdeep/agent-events/`），**不碰任何一个进程的内存**：跑 Agent 的可能是别的进程，日志是两者之间唯一的共享事实，代价是结果最多落后一次刷盘（秒级）。`kernel.ignore` 只把「还等着人」这个标记摘掉，事件留在日志里，**它不批准任何操作**——审批仍然要在它被提出的地方回答。

`kernel.list` / `kernel.get` 返回 `PublicKernelEvent`：**事件正文不在里面**。body 可能是外部消息、工具输出或 Worker 报告全文，与 Prompt 同级私有；公共 DTO 只带一个按命令审批同规则打码、截断到 120 字符的标题摘要，够回答「这是哪一条」，不够替代读原文。字段是白名单，新增字段不会自动顺流到浏览器。

`turn.submit` 的可选 `origin_client` 记下**是哪一端提交的这一轮**,`RuntimeTask` 原样带出来。审批与提问据此弹回发起端:同一个会话可能同时开在终端和浏览器里,按会话判定的话两处都会弹,谁先答谁算数,另一边只看到问题凭空消失。标识按**界面**分而不是按进程分——终端里用 `/webapp` 起的 Web 与终端同进程,共用一个 ID 就等于没分。旧 Daemon 不产出该字段(读回来是 `null`),此时回落到按会话判定,老任务不至于没人管。

`turn.steer` 把用户在本轮进行中说的话送进该会话正在跑的任务：参数 `session_id` 与 `message`（1 到 16384 字节），Runtime 按会话找到在途任务，塞进它的收件箱，Agent 主循环在下一次调模型前以用户消息注入，不打断手上的活。返回 `{ "delivered": bool, "task_id": <uuid|null> }`；没有在途任务不算错，`delivered` 为假，客户端自行排队等本轮结束。任务结束时收件箱里没赶上的插话以 `task.output` `{"type":"steer_undelivered","text":…}` 交回客户端。属于变更类操作，不算产出新工作。

`runtime.status` 返回类型化健康状态、版本、PID、运行时间和事件头；安全升级排空期间状态为 `draining`。`workspace.remove` 与 `session.delete` 返回 `{ id, status }` 结构化结果，其中状态分别为 `removed` 与 `deleted`，客户端无需解析任意 JSON 文本。

### 本机自动化

`automation.save` 的 `config.verification_mode` 支持 `smart`（默认）、`custom`（必须提供 `test_command` 参数数组）、`ci_only`（要求交付目标为 `pr` 并授权创建 PR）和 `skip`（要求 `auto_merge=false`）。其他模式请省略命令或传空数组。旧配置没有该字段且命令非空时按 `custom` 处理。自主交付记录中的 `verification_mode` 表示该次任务的策略，`verified` 表示通过该策略下的独立审查，不代表 GitHub CI 通过。

通过 `operations` 判断 Runtime 是否支持 `automation.*`。直接调用需要已认证的本机 Unix socket 或 Windows 命名管道，并在 `params` 同时提供登记的绝对路径 `workspace` 和项目 UUID `workspace_id`。视图中的 `writable` 表示工作区写权限，只读仍可巡检或停止任务。`verification_programs` 列出本机隔离环境可用的测试程序，空列表表示无法批准由宿主执行测试命令的交付。Web 适配层按路径补全项目 UUID，使用 `GET /api/automations?workspace=…`，写请求使用 `POST /api/automations`，JSON 中的 `action` 为下表操作名去掉 `automation.` 后的部分，`request_id` 为请求 UUID。管理入口限制在本机，未加入手机中继白名单。

| 操作 | 除工作区外的参数 | 行为 |
| --- | --- | --- |
| `automation.list` | 无 | 查询当前权限、配置、仓库绑定、巡检进度、简报和运行记录 |
| `automation.save` | `config`，首次保存时 `revision` 为 0 | 绑定仓库，校验模型及限制，成功后配置修订递增 |
| `automation.scan` | `revision`、`restart`，可选 `issue_numbers` | 定向巡检要求 restart 为 false。阻塞和中断批次重新评估，自动动作沿用当前配置 |
| `automation.cancel_scan` | `scan_id` | 仅取消匹配的在途巡检 |
| `automation.reject` | `revision`、`number`、`fingerprint`、`base_sha` | 忽略当前版本的本地简报 |
| `automation.comment` | 同上，另带 `body` | 对待澄清的未认领 Issue 复查当前内容和写权限，发布评论并记录 URL |
| `automation.approve` | 与 reject 相同，另带 `approval` | 核验文件、测试和授权。选择 `autonomous` 时使用外部实现和独立审查，发布权限不得超过项目设置 |
| `automation.cancel` | `revision`、`run_id`、`generation` | 停止后续派工，保留已产生的变更和待对账意图 |
| `automation.resume` | 同上，可选 `restart_builtin: true` | 明确续期，沿用原授权和剩余预算。重开仅限未发布且授权范围有效的阻塞或中断自动修复，会保留旧工作树并重新验证 |
| `automation.check_ci` | `revision`、`run_id`、`generation` | 针对已批准的 PR 候选检查 CI，确认失败后才可在授权内修复 |

`config.recovery_route` 是可选的备用内置路由，包含 `executor`、`profile`、`model`。仅允许可写工作区、内置执行器及未设置 Token 硬上限的配置。策略拒绝不切换。

项目字段 `auto_comment`、`auto_deliver` 缺省关闭，`delivery_target` 缺省 `local`，另可选择 `push`、`pr`。手动与定时巡检共用这些选项。

评论请求结果未知时先核对 GitHub 和本机回执，避免重复发言。其他写请求发生传输错误时使用同一 ID 和原始参数重试。重复受理返回最新视图，异参拒绝。启动响应只表示受理，完成状态从 `automation.list` 查询。恢复和检查 CI 每次递增 `generation`，旧页面不能控制新一轮工作。已批准的动作仅限单个 Issue，不包含合并、打标或发布。详见[自动化方案](AUTOMATIONS_PLAN.md)。

### 工作流与专业智能体管理（0.141.0-rc1）

Runtime 协议主版本仍为 1.0，新增操作通过 `operations` 能力列表协商。工作流 DTO 来自 `willdeep-runtime-protocol::workflow`；旧客户端可继续使用原会话操作，不要求其识别新节点类型。智能体包仍是 v1，本机安装状态/收据不属于包。

所有 `workflow.*` 请求都携带 `parent_session_id`，服务端从父 Session 解析 Workspace 和存储范围，不接受调用方自定父子归属或文件目录。

| 操作 | 附加 params | 结果 |
| --- | --- | --- |
| `workflow.schema` | 无 | `{schema, example}`，返回 DSL 格式与例子 |
| `workflow.list` | 无 | `{definitions, runs}`，父会话定义与运行 |
| `workflow.history` | 无 | `{runs}`，该父会话历史 |
| `workflow.get` | `run_id` | `{workflow}`，持久完整运行 |
| `workflow.validate` | `spec` | `{valid, definition_id}`，不保存 |
| `workflow.save` | `spec` | `{valid, definition_id}`，同 ID 内容不可变 |
| `workflow.run` | `definition_id`、`request_id`，可选 `input/limits` | `{workflow}`，立即返回持久句柄 |
| `workflow.stop` | `run_id`、`request_id` | `{workflow}`，请求停止并收拢 Worker |
| `workflow.retry` / `workflow.resume` | `run_id`、`request_id` | `{workflow}`，新运行关联源 run，保留旧终态 |

run/stop/retry/resume 的 `params.request_id` 必须与统一 ApiRequest 的 `request_id` 一致。run 的 UUID 同时作为新 run ID；重放使用原参数与 UUID，不能换 UUID 试探第一次是否成功。示例请求信封如下；定义需先保存，父会话需已存在。

```json
{
  "protocol_version": "1.0",
  "request_id": "00000000-0000-4000-8000-000000000001",
  "operation": "workflow.run",
  "params": {
    "parent_session_id": "00000000-0000-4000-8000-000000000000",
    "definition_id": "review-v1",
    "input": {},
    "request_id": "00000000-0000-4000-8000-000000000001"
  }
}
```

save/run/stop/retry/resume 为变更类操作，run/retry/resume 同时是工作生产操作，受幂等及 Drain 闸门约束；draining 时仍可 stop 和只读查询。新工作还核验父 Session 的归档状态和 Workspace/会话只读策略。外部请求只做持久准入和控制 Turn 排队，不在全局幂等锁内等待模型或审批；同会话执行器取得执行权后 driver 才推进。对话内启动使用已持有执行权的当前宿主。

停止回包可能仍为 `stopping`；客户端继续查询真实终态，不能把受理当成全部取消。重启按持久 request ID 对账 AgentRun，未知副作用为 `interrupted`，等待明确恢复。retry/resume 仅接受终态源运行，返回新 ID 和 `source_run_id`；成功节点保留 `reused_from`，不算新模型用量。节点、Schema/引用限制及恢复验收见 [WORKFLOWS.md](WORKFLOWS.md)。

Web 同源适配端点 `POST /api/workflows/{operation}` 先验证父 Session 属于 Web 工作区 allowlist，再转交鉴权 Runtime。状态沿既有 EventLog 发布 `workflow.updated`，客户端按会话和 run ID 过滤，取持久快照后按游标恢复。模型、结果、报告与用量属于显式工作流查询的受授权数据，不能因新 DTO 而自动进入手机或公共分享白名单。

专业管理复用 `agent_library.*` 命名空间，新增 `agent_library.get/create/update`，并沿用 list/history/fork/bind/enable 等入口。读取 get/history 传 `id`；create/update 传 `definition`（可用 definition_text），create 要求目标不存在，update 必须提供安装前置修订。写操作还需要 `request_id` 和 `expected_scope`；读取结果中的 `scope` 用于后续写入，CLI/聊天适配器由宿主捕获与绑定，原始 Runtime 客户端不得自造账号 scope。

| 操作 | 管理 params 要点 |
| --- | --- |
| `agent_library.create` | `definition`，可选本机 `binding`，无 expected_revision |
| `agent_library.update` | `definition`、`expected_revision` |
| `agent_library.fork` | 源 `id`、`new_id`、源安装 `expected_revision` |
| `agent_library.bind` | `id`、`binding`、`expected_revision` |
| `agent_library.enable` | `id`、布尔 `value`、`expected_revision` |

`expected_revision` 是刚读取的整数 `installation_revision`，不是正文 SHA。回执分别返回 `definition_revision`、`installation_revision`、`saved`、`replayed`、账户 scope 和 `target_scope`；list 每项携带 local/private 安装身份，get 与写回执用 `target_scope`。原始客户端应将目标库身份随 CAS 一起带回。聊天宿主自动记录、注入并校验已读目标，拒绝后来同修订号安装遮蔽旧目标造成的覆盖；同 ID 异参收据冲突、过期安装代数、账号/库切换及无前置版本的旧覆盖请求明确拒绝。创建检查、CAS、scope 与收据在同一存储锁内提交。本机绑定和启停推进安装代数，不改正文 hash；官方正文必须先 fork，回滚沿用显式历史 SHA。

父会话工具 `agent_library_read` / `agent_library_manage` 和 `workflow_read` / `workflow_control` 保持稳定 Schema，写操作受既有授权与审计控制，不给 Worker。聊天管理成功后刷新当前专业目录，回执含 `applied/catalog_refreshed`；`saved_not_applied` 表示已保存但刷新失败，使用同 request ID 重试刷新。在途和续做/恢复 Worker 保留原快照。完整字段及兼容读取规则见 [AGENT_LIBRARY.md](AGENT_LIBRARY.md)。本机确定性假模型下的 API/E2E、崩溃恢复与共享背压已实际运行，环境、命令和覆盖边界见 [验收报告](verification/0.141.0-rc1.md)。

## 5. 响应信封

成功响应：

```json
{
  "status": "ok",
  "data": {},
  "meta": {
    "protocol_version": "1.0",
    "server_version": "0.21.0-rc62",
    "request_id": "00000000-0000-0000-0000-000000000000"
  }
}
```

错误响应：

```json
{
  "status": "error",
  "error": {
    "code": "stale_snapshot",
    "message": "snapshot changed; fetch a new review",
    "retryable": false
  },
  "meta": {
    "protocol_version": "1.0",
    "server_version": "0.21.0-rc62"
  }
}
```

稳定错误码包括：`invalid_request`、`unauthorized`、`forbidden`、`not_found`、`conflict`、`stale_snapshot`、`unsupported_operation`、`unsupported_protocol`、`rate_limited`、`unavailable`、`internal`。

`POST /v1/api` 的完整 JSON 请求体上限为 16 MiB，包含 Base64、正文、JSON 转义及信封开销。超限返回 HTTP 413 和 `invalid_request`，请求未分派，因此不返回 `request_id`。`turn.submit` 仍单独校验最多 12 个附件、合计 10 MiB 的附件字段，以及 1 MiB 的正文。

## 6. 事件与流

- 历史事件使用全局单调 `sequence` 和显式 `after` 游标；
- NDJSON 每行必须是完整 UTF-8 JSON 对象；
- SSE `id` 对应事件序号，断线以最后已应用 ID 恢复；
- Web 适配端点 `GET /api/sessions/{session_id}/stream?after=<sequence>&language=<language>` 只接受已在 Web 启动白名单内的 Session；服务端从 Runtime Session 推导活动 Turn、Task、Workspace 与 Task 事件起点，并将客户端游标限制在该起点和当前事件头之间；
- 客户端必须按序去重，不得从终端文本猜测 Tool、Approval 或 Agent 状态；
- 慢客户端从持久事件日志追赶，不能拖慢 Runtime 执行。

## 7. 安全与脱敏

- 所有控制端点必须显式校验随机 Runtime Token；
- API Key、Provider Secret、Runtime Token 永不进入 DTO、事件或错误字段；
- Prompt、附件正文和工具参数默认仅在明确需要的目标操作中返回。唯一例外是 `RuntimeTask.prompt_excerpt`（0.55.0-rc1 起的**有意边界移动**）：提交时按命令审批同一套凭据规则打码、空白压平、截断到 120 字符的提示词前缀，作为任务标识进入 `task.list` / `task.get`——只有 UUID 的任务在 Inbox 和列表里认不出是谁。完整提示词与附件正文仍不进任何公共 DTO 或事件，旧 Daemon 不产出该字段，客户端须容忍 `null`；
- `agent.spawn` 只接受活跃 `session_id`、Prompt、标签与只读 Profile；父 Agent、Task、Workspace 和 Child ID 由服务端绑定，客户端路径、写目标、`editor` 与未知 Profile 均拒绝；
- `RuntimeTool` 只公开稳定 ID、Session/Turn/Task/Agent 归属、工具名、状态和起止时间；Tool 索引不保存参数、输出正文、Workspace 路径或内部错误；
- `task.diagnostics` 是唯一读取失败工具参数与输出摘要的 Runtime 操作，专供本机排查「哪条命令、为什么失败」：Runtime 调用方必须持有本机 Token。手机中继不转发该操作；Web 浏览器也不能直接调用 Runtime 操作，只能在用户展开详情后请求独立的回环适配端点。该适配端点先校验 Session 工作区在 Web allowlist 内，再校验 Task 属于该 Session 且状态为失败或中断，只返回错误摘要、失败域与失败工具材料，并对凭据脱敏及限制长度。公共事件流仍只投影 `task.output` 的 `arguments` / `output` 和 `error=` 后缀的安全处理结果，不携带原始诊断；
- 失败工具写入持久事件日志前，参数与输出按命令审批同一套凭据规则打码，并截断为有上界的首尾摘要，避免整段 stdout 进日志；
- `RuntimeTask.failure_domain` 在失败时可取 `provider`、`policy`、`tool`、`harness` 或 `internal`，成功与旧记录为 `null`；未知未来值由旧客户端解码为 `unknown`，字段不包含内部错误正文；
- Web Runtime Activity 列表适配层只投影 Task 的公开关联 ID、状态、Profile、耗时、退出码和失败域；Workspace、Prompt（含 `prompt_excerpt`）、命令、参数、输出、错误正文、报告、路径、模型、配置与 PID 不进入该列表响应；失败详情走单独的回环、会话绑定适配端点，凭据脱敏并受长度限制；
- Web SSE 恢复请求不能选择 Workspace、Turn、Task 或 Agent；`after` 只表示客户端最后已应用序号，恢复不会新建 Turn、重复 Provider 请求或更改 Harness 状态；
- Workspace Change `RuntimeArtifact` 由内容指纹确认的 Diff Attribution 生成，只公开归属、来源快照和变更项数量；路径与内容必须另走受授权的精确 Diff API；
- Session 收养只接受稳定 ID、Workspace、Profile 与模型等公开字段；配置文件路径由 Runtime 从 Core Session 私有存储恢复，`CreateSessionParams` 拒绝客户端夹带 `config`；
- 文件路径按调用方权限裁剪；公开能力响应不得包含任何用户路径；
- `fields` 错误上下文只允许稳定字段名和非敏感值；
- Workspace 权限由服务端注册表覆盖，客户端字段不能扩大权限；
- 破坏性或可改变工作区状态的调用必须携带精确快照/请求 ID，并经过现有审批策略。

## 8. 私有 Harness 传输

以下能力不是公开协议，不进入能力协商、跨语言夹具或 `willdeep-runtime-client`：

- 完整内部 Task 提交，包括私有配置引用和服务端覆盖的 Workspace 策略；
- Harness 等待 Approval/Question 的长连接 Interaction；
- 原 Harness 轮询及回执 Agent stop/retry/instruct/spawn 命令；
- 带私有配置引用的 Session 创建；
- Daemon drain 与 shutdown 生命周期。

这些端点统一位于 `/v1/internal`，同时要求 Runtime Token 和 `X-WillDeep-Internal-Transport: 1`。内部标记不是第二个秘密，只用于协议分层和防止误调用；真正的认证仍由随机 Runtime Token、本机绑定与本地传输权限承担。缺少或伪造标记时返回 404，不暴露内部端点语义。

内部 Client 仅存在于 CLI crate，不从共享 Rust Client 导出。rc54 仍可对 rc53 的旧 drain/shutdown 路径执行一次升级兼容；新 Runtime 接管后所有内部调用必须使用新路径。

## 9. 迁移顺序

1. [x] 协议 crate、版本、对象类别、操作名、能力、错误码和响应信封；
2. [x] 受 Token 的能力协商端点；
3. [x] `willdeep api` JSON/NDJSON 统一入口；
4. [x] Runtime、Workspace、Session、Agent、Turn、Tool、Task、Approval、Question、Artifact、Event 与 Diff Review 共享 DTO；
5. [x] Rust Client Library；覆盖全部公开操作、能力协商、NDJSON、本地传输，以及 Runtime、Workspace、Session、Agent、Turn、Task、Approval、Question、Tool、Artifact、Event、Diff Review 和 Worktree Review/Merge/Audit/Quarantine 类型化方法；
6. [x] TUI/Web/CLI 从手写 HTTP 调用迁移到 Client；全部公开 Workspace、Session、Turn、Event、Agent、Task、审批、问答、Tool、Artifact、Diff 与 Worktree 客户端调用已经统一，不再以 404 回退旧资源路由；进程内 Harness 的完整任务提交、Interaction 挂起恢复、Agent 命令队列和 Daemon 生命周期已提取为带内部标记的 `/v1/internal` 私有传输，公开 Runtime Client 不暴露这些操作；
7. [x] Unix Socket 与 Windows Named Pipe；
8. [-] Swift FFI、移动端和自动化兼容验证；已提供覆盖全部 11 类公开对象的固定 JSON decoder 夹具，客户端适配层与端到端双读待完成。

## 10. 跨语言兼容夹具

[`public-api-v1.json`](../crates/willdeep-runtime-protocol/fixtures/public-api-v1.json) 是协议 `1.0` 的固定 decoder contract fixture。它包含统一响应信封，Runtime、Workspace、Session、Agent、Turn、Tool、Task、Approval、Question、Artifact、Event 十一类公开对象，以及 Runtime 状态、对象修改结果、Workspace 注册、Session 删除、Agent Spawn/Prompt/Wait、审批、提问和事件查询契约；不包含认证凭据、工具参数、输出正文或本机路径。

Swift、Android 和第三方客户端应在 CI 中逐项解码 `responses`，并至少断言：

1. `protocol_version` 的主版本受支持；
2. 未知的可选能力和操作不会导致整个能力响应解码失败；
3. UUID、可空字段、snake_case 枚举和 64 位时间/序号保持精度；
4. `status=error` 与 `status=ok` 使用显式分支处理；
5. 夹具更新需要与 Rust 协议测试、版本号和 Changelog 同批提交。

## 11. Rust SDK

`willdeep-runtime-client` 是 CLI、TUI 与 Web 桥接使用的共享客户端，DTO 与信封来自 `willdeep-runtime-protocol`，事件流按游标续传；新操作可先通过通用操作入口调用，不代表已经有同名类型化方法。两个 crate 的版本跟随 `willdeep` 发行版本，根 Cargo.toml 的 protocol/client 两处内部依赖 version 要求都与工作区当前版本同步，不能遗留旧预发布线。CI 负责打包验证；本轮未执行 `cargo publish --dry-run`，也未发布到 crates.io。

```bash
willdeep daemon start
cargo run -p willdeep-runtime-client --example submit_turn -- /path/to/workspace "总结这个项目的风险"
cargo run -p willdeep-runtime-client --example tail_events -- 0
```

连接方式（读 `runtime/daemon.json`、优先本机传输）、错误模型与升级交接时的重连约定见
[`crates/willdeep-runtime-client/README.md`](../crates/willdeep-runtime-client/README.md)；
不想常驻 Runtime 的一次性作业用 CLI，见 [`CI_INTEGRATION.md`](CI_INTEGRATION.md)。
