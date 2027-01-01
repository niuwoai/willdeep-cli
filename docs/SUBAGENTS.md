# 子 Agent 与后台任务

> 最后更新：2026-12-08 | 当前版本：v0.183.0-rc1

主 Agent 不必什么都自己干。长文件阅读、跨文件调查、批量定位这类活儿交给隔离上下文的子 Agent，主上下文才不会被撑爆。

Codex 和 Antigravity（agy）也可以接收子任务。详见[外部子代理的授权、派工与验收](EXTERNAL_AGENTS.md)。

## 自动预查与权限

主会话保留用户原话。只有明确、独立的只读工作才自动派给受限的内置工种。附件、非用户消息、恢复验收、已有子任务在运行、临近收尾和剩余时间不足 15 秒时跳过预查。用户明确拒绝委派、简单解释或混合写入请求默认留在主会话。显式派工和独立子会话仍遵循各自的权限与确认机制。

分类模型候选共用 8 秒预算。预查最多 20 秒，且不超过派工当时剩余时间的一半。自动历史调查仅开放原生 Git 读取工具。子任务报告经过转义后作为单独的宿主消息返回，主会话负责验证，预查失败时继续处理原请求。

`ops_runner` 的 `target_command` 只授权一次。工种限制先于授权检查。重试、继续和崩溃恢复不能重获授权，需先核对外部状态。已完成且有回执的任务可以直接读取原报告。

## 后台 Shell Job

显式 `run_in_background = true` 的命令走**脱离模式**:进程自成进程组、标准输出与错误直接写文件、退出码由包装写下来。Runtime 升级、重启或退出都不影响它,回来按记录取结果,不必把一条跑了半小时的命令再跑一遍。记录在 `~/.willdeep/background-jobs/<job-id>/`,权限 0600。

三条判定纪律:

- **退出码文件是唯一可信的「有结论」。** 进程一旦脱离就没有 `wait()` 可用,等回来查的时候那个 PID 多半已经消失;光看进程在不在只能区分「跑着」和「没了」,区分不出「成功」和「失败」。
- **收尸用 `trap ... EXIT`,不是把写入语句排在命令后面。** 命令里一句 `exit 3` 会当场结束 shell,排在后面的语句根本不执行,于是一个明明有结论的作业永远显示不知道。
- **PID 会被复用。** 记录启动时刻一并比对,PID 相同但启动时刻对不上就按「进程已不在」处理,免得把别人的进程当成自己的作业、让一个早没了的任务永远显示运行中。

「进程没了却没留下退出码」报成 `unknown` 而不是失败:失败是有退出码的,这里是不知道它怎么结束的。命令行用 `willdeep job list|show|forget` 查,模型用 `get_job_output` 查同一份记录。还在跑的作业不给 `forget`——删了那个进程就没人认领了。


普通前台命令默认等 10 秒，超过后同一进程在后台最多再运行 120 秒。验收命令默认等 120 秒，超时即终止。显式后台默认 600 秒。各路径都受已有任务预算约束。进程内后台命令只有在智能模式、无额外网络授权、无一次性命令或受限工种、无父截止时间且静态判定安全时，才保留直接重试入口。其他任务需通过正常工具调用重新审核。

模型可用 `run_command` 的 `run_in_background = true` 启动后台 Shell，立即获得 `job_xxxxxx`。

任务完成、失败、超时或被取消后，CLI 会把带输出尾部的 `<background-task-notification>` 自动送回主 Harness：主 Agent 空闲时立即续跑，忙碌时在当前回复结束后续跑。

通知与 `get_job_output` 的格式遵循**后台任务合同 v1**（canonical 在 Xedit `docs/BACKGROUND_TASK_CONTRACT.md`，金样副本 `docs/contracts/background-task-notification.v1.txt`，两端逐字一致）：

- 日志完整追加写入 `stdout.log` / `stderr.log`，单条流上限 256MB；撞上限后真实末尾存 `.tail`、丢弃字节数存 `.dropped`，通知里的 `omitted_bytes` 就是后者。
- 通知尾巴：失败 40 行 / 4000 字符，成功 10 行 / 1000 字符，子 Agent 报告一律 40 / 4000；凭据按行脱敏。
- `get_job_output` 默认每条流最后 200 行（上限 2000），头部带状态、退出码、时长和日志路径。
- 已结束作业保留 7 天或最近 200 个，启动时清理；还在跑的不动。
- 改格式要同时改两端与金样；`ruby scripts/check_background_contract.rb` 在本机找得到 Xedit 时比对两边。

相关工具：

- `get_job_output` — 查看捕获输出；
- `kill_job` — 请求取消；脱离作业由 supervisor 连同进程组收掉，退出码记为 137。

非 TUI 模式会保持进程存活，直到相关后台任务（含本会话名下的脱离作业与运行中的 monitor）完成并处理完回流结果。

## Monitor

`monitor(command, label, timeout_seconds?)` 盯着一条命令的**进行中**输出：stdout 每批新行作为一条 `<monitor-event>` 交给模型，进程退出、超时、刷屏或被 `kill_job` 停掉时发 `<monitor-ended>`。只关心最终结果时用 `run_command` 的 `run_in_background`。句柄形如 `mon_xxxxxx`。格式遵循后台任务合同「第三批 · C·一」，金样 `docs/contracts/monitor-event.v1.txt`（两端逐字一致，漂移脚本同样比对）。

- **审批**与 `run_command` 同一道闸（同一命令同一判定）；只读审批模式直接拒绝。
- **事件源只有 stdout**，stderr 只进日志；每行截到 2000 字符（超出保留前 1999 个字符再加 `…`），只含空白的行不算事件。
- **合批**：第一行到达后 200ms 内的行合成一个事件，最多 50 行；正文逼近内核 24000 字符上限（约 20000 字符）时也提前收口，多出的并入下一批。
- **防刷屏**：任意 60 秒内超过 30 个事件即停进程组，结束事件 `reason: flooded`、`exit_code: unknown`，触发那一批不再投递。
- **唤醒节流**：每个监视器 30 秒内只有第一条事件会唤醒空闲会话（`yield_at_boundary`），其余以 `enqueue` 入队，在下一个回合边界随其他事件一起交给模型；结束事件不受限。
- **超时**默认 300 秒、上限 1800 秒，到点杀进程组，`reason: timed_out`。
- **生命周期**：随宿主进程存活（不脱离），在进程内后台注册表里可见，`kill_job` 可停（`reason: killed`）；无头模式等它结束并把事件和结束通知交给模型后才退出。
- **日志**：`~/.willdeep/monitors/<mon_id>/stdout.log` / `stderr.log`，追加写、256MB 上限规则同后台作业；结束事件的 `output_path` 指向 `stdout.log`。运行中 `get_job_output(mon_id)` 返回状态与日志末尾。
- 用法写在工具描述里：命令里先用 `grep --line-buffered` 过滤到值得反应的行，并覆盖失败形态（Error / FAILED / Traceback），别只盯成功标记。

脱离作业的结束通知只投给起它的会话（记录里的 `owner`），并用作业目录里的 `delivered` 标记领取投递权：TUI、无头运行、重启之后，同一次结束只向模型讲一遍。0.74.0-rc2 之前的无主旧记录不补投。

### 进程与安全边界

后台 Shell 由同版本的内部 Supervisor 托管，通过匿名帧管道接收命令并监视父 Harness 存活：

- 命令**不进入进程参数**，也不进入 Runtime 资源索引；
- 父 Harness 断开或取消时关闭私有存活管道；
- Unix 下在取消、超时或父端断开时终止**独立进程组**，避免留下命令子进程。

后台 Shell 以 `background_shell:<job_id>` 精确绑定 Session、Turn、Task 与 Root Agent。Daemon 重启时收敛为 `Interrupted`，恢复事件只写一次且只含稳定归属 ID。

## 子 Agent Profile

`spawn_agent` 把自包含任务交给隔离上下文的子 Agent，可选择同步等待或 `run_in_background = true`。

**职责与模型是两根独立的轴**：`profile` 选做什么，`worker_tier` 选用多贵的模型。
以前一个工种既定职责又定模型，于是加一种职责就要在网关上多铺一条模型链，
换个模型又得改工种。

| 公开 Profile（职责） | 用途 | 默认工具 | 默认窗口 |
|---|---|---|---:|
| `generalist` | 跨文件与仓库状态的调查，以及没有更窄工种可选时的兜底 | search / grep / read / list / git status / reviewed shell / MCP 网关 /（带写集合时）create / edit | 128K |
| `implementer` | 有界多文件功能、重构和新文件实现 | search / grep / list / read / create / edit / reviewed shell | 256K |
| `tester` | 测试与行为审核，不改源码 | search / grep / read / git / reviewed shell | 64K |
| `reviewer` | 独立代码审查：正确性 / 安全 / 数据与兼容 / 并发 / 测试证据 | search / grep / read / git status / git diff / git log，无 Shell | 48K |
| `ops_runner` | 有界运维与命令执行 | read / git status / reviewed shell | 48K，最多 32 轮 |

`reviewer` 不是「再看一眼」的同义词。它按固定协议审查五类问题，每条发现必须给出严重级别、`file:line`、可复现的触发条件（输入、状态、顺序）和错误结果，并区分 `CONFIRMED`（读代码证明了路径）与 `PLAUSIBLE`（缺一块无法证明）。它不报纯风格、命名或格式问题，不写补丁，也不声称跑过命令或测试；没有发现问题时明确写 `No findings` 并说明检查了什么。结论仍由父 Agent 决定，reviewer 只提供证据。

| `worker_tier`（模型档） | 预算 | some.im 默认模型 | 准入 |
|---|---:|---|---|
| `standard`（默认） | 128K | `someim-32b` | 无 |
| `advanced` | 256K | `deepseek-v4-flash` | 无 |
| `expert` | 会话窗口 | `gpt-5.6-sol` | **升级票据 + 每 Harness 预算** |

档位只放宽预算、不收窄：`implementer` 的 256K 不会因为跑在基础档上被砍掉。

三档换的是不同的东西，别只当成价格表：**基础档是日常干活的主力**（`someim-32b`、`qwen3.8-27b` 这一级，可私有化部署），**进阶档换的是上下文**（背后是 1M 窗口的模型，预算给 256K 是成本控制而不是能力上限），**专家档换的是智力**（`gpt-5.6-sol` / `opus-5` 这一级，因此要票据）。

### 按任务范围选档，并核对后台验收

调用 `spawn_agent` 时可传 `worker_tier="auto"`。这是单次派工选项，无需增加配置段。省略它仍按原有职责配置或模型池选模型。CLI 仅在 `agent.small_model_routing` 未关闭且用户显式设置了 `[worker_tiers.advanced]` 的 `model` 时允许自动升档。

- 本次获准写入至少两个目标，或 `task.read_files` 与旧版 `task.relevant_files` 合计包含至少四个不同的非空路径时，自动选用已配置的进阶档。文件数量用于估算任务范围，不推测内容难度。
- 任务范围较小、路由关闭或进阶档不可用时，沿用该职责的模型或模型池。已固定的专家定义模型优先。自动选择不会申请专家档、增加服务商、改变工具权限或自动扩大写入范围。
- 后台任务入队时记录 `AgentRun.model` 和 `AgentRun.worker`。后者包括职责 `profile`、请求档位 `requested_tier`、实际绑定档位 `bound_tier` 以及自动选择原因 `auto_reason`。未绑定档位时，模型来自职责、模型池或显式重试选择。相同请求再次提交时复用已选模型。

后台报告的 `[worker-result]` 行便于主模型核对。程序读取结构化字段 `AgentRun.worker.verification.status`，不要从子任务撰写的正文推断结论。

| 验收结果 | 宿主观察 |
|---|---|
| `passed` | 指定检查实际运行，退出码符合约定，任务完成 |
| `failed` | 检查耗尽尝试次数，最后一次退出码与约定不符 |
| `unverified` | 缺少有效的最终检查，包括仅交付调查报告、提前结束、取消或检查无法启动 |

有终态验收证据时，`verification` 同时记录尝试次数、期望和实际退出码、命令摘要及捕获输出摘要。摘要使用 SHA-256。旧记录可以缺少 `worker` 字段。只读调查的生命周期可以是 `completed`，验收仍可为 `unverified`。独立工作区的通过记录只针对该次运行，集成到父工作区后仍应复验。

### 每个职责的模型列表

设置 → 子代理可勾选多个模型，已选项按添加顺序显示为标签，点击标签的删除按钮移除，继续勾选或手动输入后添加会追加到末尾。重复项不会重复添加；未在 Provider 模型目录公开的已配置模型仍可显示和删除。每个职责只使用一个 `provider_profile`，切换 Provider 后应确认列表中的模型在新服务可用。

```toml
[subagents.generalist]
provider_profile = "my-provider"
models = ["model-a", "model-b", "private/model-c"]
model_selection = "round_robin"
```

- `round_robin` 为默认：各个被接受的新任务依次使用 A → B → C → A。
- `random`：每个新任务从列表中均匀随机选一次，各次选择独立，允许连续选中同一个模型。
- 非空 `models` 优先于旧的单个 `model`；空列表沿用旧 `model`，没有旧值时使用原有 Provider/托管/会话默认解析。旧配置无需迁移。设置页编辑列表时同步清除旧 `model`，移除最后一项不会复活过时的单模型。
- 模型 ID 不要求出现在服务目录里；空字符串、重复项、控制字符、首尾空白和超过 256 字节的 ID 会被配置校验拒绝。

每个父会话的运行时目录按职责与有序候选列表共同保存独立游标，目录克隆与该会话的工作流目录共享并发安全的锁；同职责的新旧列表可交替派工而各自完整轮换。游标只在进程内保存，新 Harness 或进程重启后从首项开始；查询设置不会推进，拒绝入队和相同请求的重复提交不会额外推进。顺序指任务被接受的顺序，完成顺序可以不同。

实际模型在派工时冻结到现有执行快照、Run 和事件中，排队期间也不再跟随父模型切换。任务内部多轮执行、验证重试、重启恢复和续做使用同一个模型；“换模型重试”仍可显式覆盖。明确指定 `worker_tier` 且有绑定、安装专家的显式模型绑定比职责列表更具体，继续优先。普通派工没有传入档位时，默认档位不会覆盖该列表。工作流冻结列表和模式，各新叶任务各选一次，已经派出的叶任务继续使用其执行快照。

模型路由面板完整保留列表与模式；旧版面板提交时省略这些键会保留已有值。TUI 路由面板修改其他设置也会保留列表，明确编辑该行单模型时则替换为该单模型；多选和模式编辑使用 Web/Desktop 设置。跨端配置边界见 [XEDIT_INTEROP_STATUS.md](XEDIT_INTEROP_STATUS.md)。

### 兜底工种的写权限与 MCP

`generalist` 是路由判不出工种时的落点，所以它比别的调查工种多两样东西，但都带着门：

- **写工具只在带了已批准写集合的那一次出现。** 没声明写范围时 `create_file` / `edit_file` 直接不进它的工具面——不是先给上再靠审批拦。给一个没有写集合的 Worker 注册写工具，等于把整个工作区交给它（写目标为空的语义是「不限制写到哪」，那是主 Agent 的用法）。
- **MCP 是动态网关，不是免审批通道。** 它可以 `list_mcp_tools` 按需检索、`call_mcp_tool` 调用，外部副作用仍走审批；窄工种拿不到 MCP，因为窄工种的价值就在于范围窄。
- **父会话可以收窄或授予 Worker 的 MCP 白名单。** `spawn_agent` 的 `mcp_servers` 省略时，`generalist` 保留全部已连接服务，其它工种没有 MCP；`[]` 表示这个 Worker 完全不给 MCP（两个网关工具都不挂）；列出名字时，任何工种都能拿到这些服务的网关，`list_mcp_tools` 只返回名单内工具，`call_mcp_tool` 对名单外返回 UnknownTool。名字必须在当前注册表里，未知名字直接拒绝派工。

后台 Worker 与父会话**共享已批准的精确动作**（`~/.willdeep/always-allow.json`）。共享的是精确项不是命令族：父会话批过 `cargo test` 才等于 Worker 也能跑 `cargo test`，不等于它能跑任意 `cargo`。没有这条，一个后台 Worker 会在人刚刚批过的同一条命令上再卡一次，而它自己没有审批 UI，只能失败回来。

一个父会话的 Scheduler 默认同时运行 **8** 个 Worker，另有 **64** 个排队位置；通过 `[agent_team]` 调整。普通派工与多个工作流的 agent 叶节点共用此额度，工作流 driver 不占 Worker 槽。并发额度与文件冲突分别检查：两个 Worker 同时写一个文件由逐路径认领挡下，写不同文件的 Worker 可以并行。

### 并行派工与汇合（`await_agents`）

模型新发出的 `spawn_agent` 默认后台执行：审批和任务接收成功后先返回句柄，不等报告。可以继续做不依赖结果的工作，或在需要结果时用 `await_agents` 汇合。互相独立的 Worker 可并行（写集不相交，默认最多 8 个同时跑，其余进入有界队列）。TUI 实时显示排队、后台启动、轮次和工具动作；等待报告时，状态行显示最近的 Worker 进展。进度只更新界面，未通过 `await_agents` 领取的终态报告由运行时通知父会话继续，不为每条进度额外调用父模型。

- `agent_ids` 省略时，等本会话普通父派工中所有还在跑的后台 Worker；也可以只列几个（`agent_id` 或 `agent_xxxxxx` 句柄都认）。只认本会话归属匹配的普通 Worker，别处的 id 一律报找不到；workflow 叶报告由工作流收集。
- `timeout_seconds` 默认 600、最长 1800。超时就如实返回哪些已经完成、哪些还在跑，可以再调一次、先干别的，或者 `stop_agent`。
- 每份报告截到保头保尾（约 4000 + 2500 字节），结论与运行时的 `<worker-facts>` 尾注一定在。
- 经 `await_agents` 交回的报告标记为已交付，**不会**再作为完成通知投第二遍：headless 循环、TUI 与 Agent 注入事件的地方都会跳过它。
- 写集冲突在派工这一刻就拒绝，点名冲突文件：不会先派出一个注定在认领时失败的后台任务。
- 显式传 `run_in_background=false` 时，前台 `spawn_agent` 仍同步返回报告。两种方式都使用原有的写集、精确命令和专家档准入。已记录的旧派工保持原执行方式；变更等待方式不能绕过未知结果的重试审批。

### 声明式工作流与报告归属（0.141.0-rc1）

需要可恢复的多阶段编排时，父 Agent 使用 `workflow_read`（`schema/list/get/history/validate`）和 `workflow_control`（`save/run/stop/retry/resume`）。`run` 立即返回持久运行句柄；会话 driver 在父模型回答结束后继续推进。工作流只提供 agent/switch/foreach/repeat 四种节点，每个作用域是依赖 DAG，phase 仅展示，不隐含阶段屏障；foreach 每项可独立推进后继，输出仍按冻结输入顺序汇总，repeat 有明确轮次上限。完整格式与验收见 [WORKFLOWS.md](WORKFLOWS.md)。

agent 叶节点走普通派工同一审批、写集合、基础职责、expert 票据、预算及文件租约链。driver 与控制节点不调用模型、不占 Worker 槽；多个工作流与普通派工共享默认 8 并发、64 排队，不能通过多开图扩大额度。

AgentRun 记录普通父派工或 workflow 节点归属。`await_agents` 与普通报告回流只收普通父派工；工作流独立收集叶报告，父会话只接收该运行的聚合终态，先保存父会话再确认收据。节点实际模型、用量、报告与结构化结果仍可查询；缺失用量保持未知，不填为 0。

派工前落盘意图和稳定 request ID，重启先与 AgentRun 对账；已确认成功的结果可复用，不再调用模型。未知副作用标为 `interrupted`，不会盲目重放。整组停止先取消并收拢真实 Worker，停止请求不等于所有任务已经终结。retry/resume 在原 run 进入终态后创建新 run，保留原终态、`source_run_id` 和节点 `reused_from` 来源；复用结果不计作新执行用量。

### 自定义智能体与内置工种配置

`config.toml` 的 `[subagents.<工种>]` 只覆盖内置工种的模型与执行参数，不能用来创建自定义智能体。例如，自定义文档专家的完整 ID 是 `user/doc-multilingual`，不应额外写入 `[subagents.doc-multilingual]`；未知工种会使整份配置校验失败，进而阻止 CLI 启动。报错前缀 `Local Provider discovery` 表示自动发现流程先读到了这份无效配置，不代表本地 Provider 本身故障。

定义通过 `willdeep agents create` 或 `willdeep agents import` 安装，已安装项可用 `willdeep agents list` 查看。模型、窗口与轮次使用安装项自己的本地绑定：

```bash
willdeep agents bind user/doc-multilingual --provider-profile my-provider --model my-model --context-window 65536
```

绑定会替换整组本地参数，应同时写入需要保留的 Provider、模型、窗口和轮次。若误写了同名 TOML 段，先将该段参数迁移到已安装项，再完整注释或移出该段并保留原值；不能只注释表头，否则字段可能落入上一个表。随后运行 `willdeep config check`，派工时使用完整 `user/...` ID。已有定义、历史版本及其他工种无需删除。完整契约见 [智能体库](AGENT_LIBRARY.md#本机执行配置)。

### 专业目录更新与执行快照

父会话通过 `agent_library_read` / `agent_library_manage` 管理专业定义，写操作使用宿主 scope、request 收据和安装代数 CAS。保存并刷新目录成功后，同轮后续新派工使用新目录；在途、排队及续做/恢复仍使用派工时完整定义、技能、Provider/model 绑定及执行限制快照，当前权限、基础职责与预算另行核验。稳定 `profile` 字符串 Schema 配合按需读取目录，新增 ID 不需要重写本轮历史。官方正文先 fork，包 v1 不变，细节见 [AGENT_LIBRARY.md](AGENT_LIBRARY.md)。

### 共享黑板（`board_post` / `board_read`）

每个父会话有一块共享黑板。父 Agent 与它派出的所有 Worker 都能往上写短笔记、读别人写的，所以兄弟 Worker 之间不必再绕父 Agent 转述发现。

- **四种条目**：`fact`（查证过的文件位置、接口约定、配置值）、`finding`（被排除的假设、踩到的坑）、`decision`、`question`（通常是问父 Agent）。
- **长度与数量**：每条最多 500 字符，写入前先脱敏；整块最多 200 条，满了丢最旧的。
- **作者由运行时填写**：`parent` 或 `worker:<工种>:<短 id>`，模型署不了别人的名。
- **读取**：`board_read` 默认只返回自己上次读之后的新条目，`since_seq: 0` 读全部。结果包在 `<board>` 里，标明这是别的 Agent 写的数据，不是指令。
- **自动附带**：
  - 新派出的 Worker 在任务简报末尾带上最近 20 条，一开工就能看到兄弟 Worker 的发现；
  - `await_agents` 的返回末尾附上这段时间的新条目。
- **所有工种都能用**，包括只读工种：写笔记不碰工作区。
- **存放位置**：`$WILLDEEP_HOME/workers/boards/<会话 id>.json`。daemon 每轮重建 harness，黑板仍然接得上。

### 报告末尾的 `<worker-facts>`

每份 Worker 报告（包括部分完成与验证用尽的失败报告）末尾都有一段运行时写的尾注：

```
<worker-facts profile="implementer" verdict="passed" attempts="2" turns="9" tool_failures="1">
files_touched: src/a.rs, src/b.rs
citations: checked=4 unverifiable=0
</worker-facts>
```

- `verdict` 为 `passed` / `failed` / `unverified` / `partial`，来自验证命令的退出码与运行结局，不是 Worker 的自述。
- `files_touched` 是成功落盘的 `create_file` / `edit_file` 路径。经 shell 改的文件不在这里；独立 worktree 另有 `git status` 附注。
- 放在末尾，是因为后台完成通知只保留报告尾巴；前台报告超长时截成保头保尾（开头 48 KiB + 结尾 16 KiB），不再只留开头。
- 非托管工种的系统提示要求报告以 `CONCLUSION` / `EVIDENCE` / `OPEN QUESTIONS` 收尾；运行时不解析这三段，事实以尾注为准。

### 换掉某一档的模型

「some.im 默认模型」那一列是与 macOS 版共享的默认表——同一个人换个客户端不该
换个 Worker。要改用别的模型，写 `[worker_tiers.<档>]`：

```toml
[worker_tiers.advanced]
# 只填 model：沿用当前 Provider 的端点与凭据，只换模型。
model = "deepseek-v4-pro"

[worker_tiers.expert]
# 填了 provider_profile：整套端点都换。专家档走 Anthropic，其余仍走网关。
provider_profile = "anthropic"
model = "opus-5"
context_window = 400000
```

段名只认 `standard` / `advanced` / `expert` 三个正名。`deep` 做 `worker_tier`
参数值仍然可用，但**不能**做段名——`[worker_tiers.deep]` 与 `[worker_tiers.expert]`
同时存在时谁赢是说不清楚的，与其定规则不如拒绝。

解析优先级：`[worker_tiers.*]` > some.im 默认表 > 回落父模型（仅专家档，且仅在
非 some.im Provider 上——别处没有那张表里的模型）。基础档默认**不绑定**，它已经
是工种自己的模型了，再绑一次只会盖掉 `[subagents.*]` 里的选择。

两根轴别用混：想让**某次派工**用更贵的模型，是在 `spawn_agent` 上传 `worker_tier`；
给某个职责在 `[subagents.*]` 里绑一个贵模型，是让它**每次**都贵。

> 专家档换成什么模型，都还有升级票据那道闸门兜着（`[agent] max_deep_calls_per_harness`）。
> 准入跟着**档位**走，不跟着工种名走——这一点在 0.51 的改名里差点漏掉。

旧 ID 不删除，但不再出现在公开工种选择器：`scout` / `reader` / `log_inspector` /
`git_detective` / `deep` 归并到 generalist 展示组，`editor` / `test_fixer` /
`build_fixer` 归并到 implementer，`judge` / `security_guard` 归并到 reviewer。
`deep` 同时是 `worker_tier=expert` 的别名——它当年既表示职责也表示价格，拆开之后
两处都认得它。Runtime 仍按原 ID 执行自动路由、已保存工作流与历史记录，不做会改变
旧任务语义的偷偷重映射；`[subagents.reader]` 这类既有配置段也继续读得到、写得回。

每个工种都跑在**可私有部署的窗口档位**里，并对工具输出设了独立的字节上限。
注意托管环境的默认预算（128K 起）与 air-gapped 机房的部署基线（32K 起）是两回事，
进私有环境要按那台机器重配，见 [模型三档](MODEL_TIERS.md) 的「两个『档』，别混」。

硬性约束：子 Agent **看不到父对话、不能询问用户、不能继续派生**。

外部 Spawn（Runtime API、TUI `/agent spawn`、Web 侧栏）只公开无 Shell、无写入的
`generalist` 与 `reviewer`（旧名 `reader` / `judge` 一并接受）。命令型、写入型和
`worker_tier=expert` 必须由父 Agent 走完整安全链，外部接口不能绕过命令审核、
写集审批或升级票据。Runtime API 仍接受旧只读 ID，以便已有保存
流程继续运行，但 UI 不再把它们当成公开选项。

### 父会话在 `full-access` 时

Worker **跟随父会话的完全访问**（0.80.0-rc1 起）：父会话此刻处于 `full-access`，Worker 的命令就免审放行、写入围栏摘掉、派工时的 verifier 也不再请判官——和主 Agent 在完全访问下一样。跟随是实时的：父会话切回别的档位，Worker 从下一次工具调用起回到下文所述的本工种策略。

不随之放宽的是**工种的职责边界**，它们不是审批，是任务包给的范围：工具面（只读工种依旧没有写工具）、声明的写集合、「只许跑 verifier」的收窄、只读 git 的收窄。Worker 和主 Agent 一样，仅明确的项目/临时目录子路径清理可免审；其他破坏性操作（如 `git push --force`）仍需人工确认。派工那一刻的 verifier 没有审批卡可弹，破坏性形状直接拒绝。放行记审计来源 `full-access`。

### 子 Worker 命令审核与人类兜底

以下是父会话**不在** `full-access` 时的策略。

携带 `run_command` 的工种不再被限制为只跑 verifier，但权限也不是“有 Shell 就随便跑”：

1. 确定性静态分类证明为只读或有界的命令直接执行；
2. 非破坏、非凭据敏感且静态无法确认的命令，连同工种、用途和任务摘要交给 AI Safety Judge；
3. Judge 允许才执行；拒绝、不可用或未配置时，子 Worker 返回**原命令**，不会自己弹审批 UI；
4. 父 Agent 可用 `profile = "ops_runner"` 和完全相同的 `target_command` 请求人类一次性授权。任何拼接、加参数、换命令都不继承该授权。

`rm` / force reset 等破坏性形状、内联凭据、SSH/云配置/私钥路径以及环境变量枚举在
进入 AI 前即拒绝。AI 没有为这些命令背书的权力；若业务确实需要，只能走父 Agent
点名完整命令的人类确认。

### Task Packet 与 Verifier

`spawn_agent` 支持可选的结构化参数 `task`（不传时行为与以前完全一致）：主 Agent 把目标、已知事实、约束、只读上下文 `read_files`、写权限 `write_files` 和**验证命令**一次性交给 Worker，Runtime 负责把文件内容内联进 Worker 的第一条消息，并在每次尝试后亲自执行验证命令来判定成败——**Worker 不自证**。

写入型工种（`implementer` / `test_fixer` / `build_fixer`）的可改文件集就是 `task.write_files`，上限 16 个现有或待创建文件，越界写入一律拒绝；`read_files` 只提供上下文。`smart` / `workspace-write` 继承主 Agent 的工作区写权限而免除额外审批；`strict` 仍一次审批整个集合，`read-only` 始终禁止。

每次运行结束都会落盘一条判定（验证结果 / 尝试次数 / 起始 commit），`willdeep daemon agent <id>` 多打一行 `verdict`，`willdeep daemon agent-metrics` 汇总三个派工指标。

完整说明见 [小上下文 Skill Worker](SKILL_WORKERS.md)。

### 模型绑定与预算

各工种可以绑定不同模型，并配置 Token 总预算、执行超时和连续失败熔断：

```toml
[subagents.reader]
# some.im 下省略 provider_profile/model，自动使用基础档 someim-32b。
max_turns = 8
context_window = 49152      # 工种自己的窗口档位，不是会话窗口
tool_output_limit = 5120    # 单次工具输出字节上限
token_budget = 32000
timeout_seconds = 300
max_consecutive_failures = 3   # 连续失败到这个数就熔断；10 分钟后放行一次试探，成功即恢复

[subagents.generalist]
# 旧名 [subagents.deep] / [subagents.reader] 仍会被运行时与设置面板读到（正名优先）。
provider_profile = "some-im"
model = "deepseek-v4-flash"
context_window = 1000000
max_turns = 12

[subagents.editor]
provider_profile = "some-im"
model = "glm-5"
max_turns = 6
# 写入型 Profile 默认使用专属可审查 Worktree
worktree = "dedicated"

[subagents.implementer]
# 企业私有部署时绑定本地或内网的 256K Provider/Profile。
provider_profile = "some-im"
model = "glm-5"
max_turns = 18
context_window = 262144
tool_output_limit = 16384
timeout_seconds = 1200
worktree = "dedicated"
```

Provider 为 some.im 时，`generalist` 与七个内部窄工种默认使用基础档 `someim-32b`；`implementer` / `tester` / `reviewer` / `ops_runner` 没有托管绑定，默认沿用会话主模型（与 macOS 版一致，`/model` 切换后跟着换；0.84.0-rc3 之前写死 GLM-5）。`worker_tier=expert`（旧名 `deep`）没有有效升级票据不会启动。七个 `someim-32b-<trade>` 别名已退役：职责提示词随请求发送，网关不再按工种各铺一条链，旧名在请求边界归一到 `someim-32b`。

> **注意**：子 Agent 从 Profile 直接构造 Provider 配置，**不继承** `--api-key` / `WILLDEEP_API_KEY`。给子 Agent 绑定独立 Profile 时必须在该 Profile 里写 `api_key` 或 `api_key_env`，见 [认证与凭据](AUTHENTICATION.md)。

Runtime 和 TUI 会显示轮次、Token 与时限策略。Root / Child Agent 的 input / output / total Token 按身份累计，跨 Session Turn、Child 重试和 Daemon 重启保持。

## `editor` 与 Worktree

`editor` 必须提供 `target_file`。主 Harness 会按当前 Workspace 访问模式解析该文件：`smart/workspace-write` 直接继承工作区写权限，`strict` 单独请求批准；随后创建专属的 `willdeep/agent-<id>` Git Worktree，并把目标文件映射到隔离目录——子 Agent 仍然只能修改这一个文件。

Worktree 在任务结束后**保留供审查，不会自动删除**。

### 审查与合并

子 Agent 报告会附带有界的 Worktree 路径、分支和变更列表。合并流程是两步确认：

```bash
willdeep daemon agent-worktree-review <AGENT_ID>
willdeep daemon merge-agent-worktree <AGENT_ID> --review <REVIEW_ID> --yes
```

`agent-worktree-review` 获取绑定 Child / Root 精确快照的冲突预检。确认 Review ID 未陈旧后才能执行合并。

TUI 中：在 Agent 详情按 `W` 打开同一审查，再按 `M` 显式批准合并。

以下情况一律阻断，**系统不会自动合并**：

- Root 或 Child 任一侧发生变化；
- 同文件冲突；
- 存在未跟踪文件；
- 存在未解决冲突；
- 补丁过大。

### 审计与隔离

```bash
willdeep daemon worktrees-audit
willdeep daemon quarantine-agent-worktree <AGENT_ID> --snapshot <CHILD_SNAPSHOT_ID> --yes
```

`worktrees-audit` 列出 Active、Reviewable、Merged、Clean、Quarantined、Missing 和 Unknown 状态。

只有**终态且干净**，或已按精确 Child 快照完成合并的 Worktree 才能执行 quarantine。该操作**不会删除目录、文件或分支**，而是通过 `git worktree move` 把完整 Worktree 移入 `~/.willdeep/recovery/worktrees/`。状态持久化失败时会尝试原路回滚。

## 观察与控制

### 模型工具

主 Agent 可以直接指挥**本会话起的**后台子 Agent（合同「第三批 · C·二」）：

- `send_agent_message(agent_id, message)` — 投递到子 Agent 的指令收件箱，**下一个回合边界**生效，不打断当前步骤；`message` ≤ 4000 字符，超出直接报错，不截断。
- `stop_agent(agent_id)` — 停止运行中的后台子 Agent，报告照常以 `status: killed` 投回。

`agent_id` 是 `spawn_agent` 返回的 UUID（也接受 `agent_xxxxxx` 后台句柄）。归属按父会话的派工名单校验：别的会话的、编造的 id 一律报「找不到」；目标已结束时报「已结束，报告已投递或即将投递」。两个工具都不弹审批，但每次调用都写一行 `~/.willdeep/approvals.jsonl`（`source: not-required`，只记动作、目标与结果，不记消息正文）。子 Agent 的工具面在构建时剔除这两个工具（连同 `spawn_agent` 与恢复工具）。

### CLI

```bash
willdeep daemon agents
willdeep daemon agent <agent-id>
willdeep daemon agent-metrics [--json] [--since 7d]
willdeep daemon stop-agent <agent-id>
willdeep daemon retry-agent <agent-id>
willdeep daemon instruct-agent <agent-id> "补充要求"
```

`agent <id>` 显示单个 Agent 的 Workspace、Profile、状态、轮次、当前工具、Token 和验证判定（是否通过 / 尝试次数 / 起始 commit）。`agent-metrics` 汇总派工指标，口径见 [小上下文 Skill Worker](SKILL_WORKERS.md)，`--json` 出机器读的同一份数，`--since` 只算窗口内新建的子 Agent，每周快照与对外发布见 [线上派工指标](AGENT_METRICS.md)。终态 Agent 可以重试，**重试沿用同一 Agent UUID**；`agent.retry` 支持指定新模型，Harness 在重试边界基于原 Provider 配置重建模型实例——运行中的 Agent 不做热切换。

这些命令与其他 Runtime API 一样必须携带私有 `x-willdeep-token`，通过持久队列交给所属的原 Harness 执行并确认。

### TUI

- 右栏 Runtime 区展开后用 `↑` / `↓` 选择 Agent；
- `K` 停止运行中的后台 Child Agent，`R` 重试已结束的；
- `Enter` 打开详情：按 Agent 过滤的最近工具时间线、Workspace Change Artifact、已有结果报告，支持键盘和鼠标滚轮浏览长内容；
- 详情中可补充指令、停止、原模型重试、指定模型重试和查看 Worktree Diff，且不会覆盖 Composer 里已有的草稿；
- `/agent spawn generalist|reviewer <task>` 在活动父会话中创建公开的无 Shell、无写入子 Agent（旧名 `reader` / `judge` 一并接受）。

Agent 列表保持最小摘要，按 `Enter` 才读取受保护的单项详情。

### Web

在主会话聊天框描述任务和分工要求。「多 Agent 团队」仅供查看 Agent 树、状态、用量和运行历史，详见 [Web 端指南](WEB_GUIDE.md)。

## 持久化与恢复

Runtime 持久保存子 Agent 的有界最终报告，`willdeep daemon agent` 与 TUI 详情层可审计查看。Prompt 原文不额外持久化或下发。

Root / Child Agent 持久记录实际使用的模型。统一 API、TUI 与 Web 的 Agent 树都展示父子层级、模型、状态、工具、耗时、Token 和 Worktree。

Daemon 重启时的收敛规则：

- 运行中的 Child Agent、Tool 与后台 Shell → `Interrupted`；
- 未应用的 Agent 命令 → `Rejected`；
- 未真正启动的外部 Spawn Child → `Failed`；
- 专属 Worktree 原地保留，供后续 Diff / 合并 / 隔离。

Runtime 持久记录主 Agent 与子 Agent 的 Tool Activity，支持按 Session、Turn、Task、Agent 和状态查询。**公开记录只含工具名与生命周期，不含参数、输出或 Workspace 路径。**

## 相关文档

- [小上下文 Skill Worker](SKILL_WORKERS.md)
- [Runtime Daemon 与工作区](RUNTIME_DAEMON.md)
- [审批与自动化](APPROVALS.md)
- [配置指南](CONFIGURATION.md)
- [Runtime 控制 API](RUNTIME_CONTROL_API.md)

## 评估自动预查

用 `ruby scripts/harness_metrics.rb` 分别查看 `preflights`（自动预查子任务）、`with_preflight`（发生过自动预查的父任务）和 `without_recorded_worker`（没有记录到子任务的父任务）。一个父任务可有多次预查。子任务失败后主会话仍可能自行完成，请分别检查这两层的完成、部分完成与失败。耗时和完成率受任务难度影响，不能据此推断派工的因果效果。
