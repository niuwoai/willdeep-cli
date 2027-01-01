# 内置插件

以下能力以**插件**的形式随 willdeep 一起发：

| 插件 | 用途 | 对应 Xedit |
|---|---|---|
| `willdeep-favorites` 2.3.0 | 富文本备忘、图片收藏、搜索、标签与撤销；Web 插件页面与聊天选区收藏 | 同源第一方收藏夹插件 |
| `willdeep-scheduler` | 按时执行任务，可带自我完成的目标 | `schedule_task` / `complete_scheduled_task`、Automations（`AgentRoutine`） |
| `willdeep-roundtable` | 专家圆桌：几位立场各异的领域专家多轮讨论一个开放问题，收敛成决策文档 | Expert Roundtable（`AgentRoundtable`） |

它们是普通的插件包，走和第三方插件一样的安装、批准、启用流程，权限逐条声明。
定时任务与圆桌的 MCP 服务端使用 `${willdeepExe} plugin serve-builtin <id>`，无需额外运行时。
收藏夹内嵌原版 Ruby 服务和页面，需要 `/usr/bin/ruby`；启动 CLI 或 WebApp 时自动安装，
仍须批准并启用。重复启动保留相同版本、已有更高版本、审批及数据。
收藏数据位于 `$WILLDEEP_HOME/plugin-data/willdeep-favorites/favorites.json`，图片在同名 `.media` 目录。
macOS App 的历史收藏文件不会自动迁移或修改。

## 安装

```bash
willdeep plugin builtin list
willdeep plugin builtin install favorites --enable   # 明确批准并启用随包收藏夹
willdeep plugin builtin install scheduler      # 装好后按提示 approve + enable
willdeep plugin builtin install roundtable --enable   # 或者一步批准并启用
```

启用之后，聊天里通过 `list_mcp_tools` / `call_mcp_tool` 就能用到它们的工具，工具名是
`mcp__scheduler__schedule_task`、`mcp__roundtable__roundtable_start` 这样的形式。
和其他插件工具一样，调用前会按当前审批档位询问。

## 用量统计 `willdeep-token-stats`

Web 插件宿主首次加载插件列表时安装随包版本。在插件管理页面批准并启用后，从侧栏的插件入口打开「用量统计」。也可以显式执行 `willdeep plugin builtin install token-stats`。

权限为 `process.execute`，只用于启动同一 `willdeep` 二进制里的本地只读统计服务。页面提供 Token 活动、费用月历、单日明细与可筛选的子代理执行。长数字用 K/M/B 等缩写；主要数值的悬停提示或辅助阅读保留原值。

子代理按结束时间、每次执行一行。子代理页默认最近 30 个本地日期，可切换最近 7 天、90 天或从查询时刻向前滚动 24 小时。工种取派工时的 ID，按筛选后的终态执行汇总；完成率含失败、受阻、部分完成、取消与超时等分母。平均耗时和平均 Token 分别按有时长、全部已记录调用均有 Token 的执行计算，样本不足时标注覆盖范围。任务标题取派工名称，缺名时使用稳定短标识；模型只作备注。汇总只把成功状态计入完成数，重试和续做各有独立执行记录；轮次中位数取有记录的成功样本。每次发起子代理主对话请求算一轮，每次完成上下文压缩算一次，不按摘要模型请求数计。累计时长不包含排队、并行任务分别计时；压缩与耗时汇总覆盖有记录的所有终态。旧后台执行可按档案补入真实终态和可用耗时，不从模型调用猜测轮次、压缩或任务结果；来源无法确认时显示为未知。

总 Token 按执行 ID 从账本读取，包含跨日且归属于本次执行的主对话、辅助及压缩调用。优先使用账本的总量，只在输入和输出均已记录时才用两者之和。费用逐调用按公开美元参考价估算，缓存命中适用已知折扣；未上报命中量时按普通输入估算。DeepSeek Flash 的分时费率参照[官方价目](https://api-docs.deepseek.com/quick_start/pricing)，历史费率与部分其他模型的参考价取自 Xedit 价表。没有价格、用量拆分不兼容或未公开网关牌价的调用不会被估成免费；小计覆盖不完整时标记「部分」。系统不读取账单，也不透出原始错误或报告，只展示可辨认的失败类别。

「上下文压缩」页按完成时间和来源筛选，并分别统计主会话、子代理的操作。失败、取消和无缩减的尝试有各自的状态。展开操作可查看每次摘要请求使用的模型，以及上游报告的输入和输出 Token。压缩前后尺寸和触发水位用本机估算计算，缩减率为 `1 − 压缩后 / 压缩前`。没有操作编号的旧调用只汇总模型用量。单日详情也提供相同的压缩明细。

单日 Skill 统计按会话更新时间计读取次数，不受来源筛选影响。费用月历和整日汇总不采用子代理的参考估算。

## Runtime 活动 `willdeep-runtime-activity`

首次打开 Web 或 Desktop 的插件管理时，CLI 会从二进制安装与自身同版本的插件。新装或从旧版升级的用户可在插件管理批准并启用，再从左栏或命令面板打开。后续版本沿用普通插件的重新审批流程，停用后入口消失，重新启用可恢复。也可用 `willdeep plugin builtin install runtime-activity` 离线安装。页面提供简体中文和英文，不需要另装前端环境或 MCP 进程。

插件声明 `runtime.activity.read` 与 `runtime.activity.control`。待处理会话跨所有已登记工作区聚合：只读取登记工作区根目录，按会话去重合并状态与审批，每条展示项目名、会话标题、活动轮次和脱敏后的审批标题／摘要。任务、Agent、工具、产物、事件、团队与团队统计仍按当前会话过滤。每类最多展示 30 条，标题经脱敏和截断，事件正文、工具入参及结果、路径、报告、审批命令和问答内容由宿主保管；团队统计不可用时单独标注。Agent 详情展示父级、服务商、模型、当前轮次与工具、重试等待、后台标记和专用工作树分支；Task 展示服务商与退出码；事件展示来源、优先级、合并次数和是否待用户处理；待处理项另带失败域与退出码。

Agent 运行历史和工作流运行摘要/历史走专用只读路由。Rust 先按清单校验插件来源、随包版本、审批与启用，再按当前工作区与会话确认 Agent 归属或父会话归属；只返回截断脱敏的运行摘要，不返回 `report`、工作流 `spec`、输入输出或错误正文。

页面只在内存中保留快照。切换工作区或会话时重新加载，页面可见时每 12 秒更新，也可手动刷新；运行历史与工作流区块按需加载。点击待处理项会先切换到对应工作区，再走对话工具栏同一跳转函数打开会话；等待审批的条目也可在页面内同意一次或拒绝，先展示脱敏后的工具与摘要，再要求在页面内二次确认，问答仍需进入会话处理。

界面沿用宿主字体和明暗主题，按待处理会话、当前会话、工作流运行三层布置。窄屏将会话标题与操作垂直排列。活动详情可折叠，打开状态随定时更新保留。

#289 余项包括迁移独立工作流侧栏，以及为停止、重试、继续、发指令、忽略事件和发起只读 Agent 建立能复用既有宿主鉴权与确认的受控入口。插件唯一的写操作是处理自己刚展示、仍属于已登记工作区的等待审批：宿主重新读取活动并在 Rust 侧从 gate 反查工作区与会话，页面自报的范围不作数；审批消失、会话结束或权限被撤销都返回明确错误并提示刷新。

## 定时任务 `willdeep-scheduler`

Web 和桌面端主聊天直接提供以下工具，使用同一套 Runtime 调度能力，无需安装或启用插件。聊天中的工具限当前会话，宿主绑定工作区与会话，禁止模型指定更高权限。下表中的独立任务和可选权限参数适用于插件。

**权限**：`process.execute`、`conversation.write`、`workspace.read`。

| 工具 | 作用 |
|---|---|
| `schedule_task` | 创建任务，必填 `prompt`。指定 `once_at`、`interval_minutes`、`daily_at`、`weekdays_at` 或 `weekly_at` 加 `weekday` 其中一种。可以指定时区和目标，创建时不立即运行。 |
| `complete_scheduled_task` | 标记目标达成并停止未来触发，保留配置与历史。需提供任务 ID 和配置修订号，旧修订仍在执行时不能完成编辑后的任务。 |
| `list_scheduled_tasks` | 列出任务：调度方式、下次运行的本地时间、工作区、goal、上次运行的会话。只读。 |
| `manage_scheduled_task` | 暂停或恢复任务。 |
| `get_scheduled_task_history` | 分页查询执行历史。 |

**怎么触发**：
- **谁来触发**：Runtime 是配置与运行历史的唯一写入方，每 30 秒检查原生任务。停用插件不会暂停已经创建的原生任务。旧任务迁移时，插件未启用则导入为暂停，避免意外无人值守执行。
- **管理与历史**：Web「定时任务」、`willdeep schedule` 与 TUI `/schedule` 共用 Runtime 接口，可暂停、归档、停止运行、显式重试和分页查询历史。配置在 `$WILLDEEP_HOME/schedules.json`，运行历史在 `$WILLDEEP_HOME/runtime/schedules/runs/`；更新按修订号检查冲突，归档或删除配置均保留历史。
- **每次触发做什么**：聊天任务到期后在原会话续跑，忙碌时跳过并记录原因。独立任务各开一个全新会话，标题为 `⏰ <任务名>`，并按任务的档位设好审批。第一句话是任务的 prompt；有 goal 时，后面再附上“完成后判断目标是否达成，达成就调 `complete_scheduled_task`”的说明，话术与 Xedit 相同。
- **错过与重叠**：daemon 停机期间错过的触发只补一次，不会补跑 N 次。上一次触发的会话还有没跑完的轮次时，这次跳过，避免同一个任务越堆越多。
- **留下的记录**：事件流里会有 `schedule.fired`、`schedule.skipped`、`schedule.failed`。在反馈账本里，这些轮次的来源是 `schedule`。

**无人值守的审批**：定时运行时没有人在看。凡是需要审批的工具调用，都会停在 TUI / Web 的收件箱里，等人处理。
- 带 goal 的任务要自己移除自己，需要调用 `complete_scheduled_task`。它第一次请求时选一次 Always Allow，以后就不会再卡住。
- 想让任务完全无人值守，就给它设 `approval_mode = "full-access"`。破坏性命令的黑名单在这个档位下仍然生效。

**与 Xedit 的差异**：
- 多了 `weekdays_at`、`weekly_at` 两种调度方式（Xedit 的数据模型里本来就有，只是没暴露给工具）。
- 多了 `list_scheduled_tasks`，因为 CLI 没有侧栏卡片可看。
- 触发端在 daemon，所以需要 Runtime 在运行（TUI / Web 会按需拉起它）。

## 专家圆桌 `willdeep-roundtable`

**权限**：`process.execute`、`ai.chat`。模型调用全部通过宿主的 `willdeep/ai/complete`，使用默认的 Provider 档案，并以辅助请求的形式记入用量账本。

| 工具 | 作用 |
|---|---|
| `roundtable_start` | `topic` 必填。可选参数：`context`、`experts`（2–6 位）、`max_rounds`（1–10，默认 3）。不指定专家时，会先做会前准备：精炼议题、提出讨论框架、推荐 2–4 位专家。讨论会一直跑到以下三种情况之一：主持人判定收敛、达到轮数上限、有专家需要先问用户一个问题。 |
| `roundtable_continue` | 带上用户的答复（`answer`）接着讨论；`extra_rounds` 可以再加几轮；`action: "finish"` 表示现在就收尾并生成文档。 |
| `roundtable_experts` | 列出专家池。 |

**专家池**：产品、架构、财务、风险、战略、心理、法律、研究、增长、运营，共 10 位。人设原文照搬 Xedit：身份、思维模式、**偏见与执念**、口癖。故意让他们的立场不同，这是防止大家趋同的第一道防线。

**讨论机制**：
- **发言硬性要求**：每位专家每轮发言，必须点名回应至少一位前面的发言者，明确表态（支持 / 反对 / 中立 / 待定），并且不许复述已有结论。
- **立场抽取**：发言之后，单独抽取一次结构化立场：子议题、态度、论据、建议，以及是否需要用户回答。
- **每轮小结**：主持人每轮做一次小结，并判断讨论是否已经收敛。
- **决策文档**：结构固定为：核心结论 / 各方立场 / 已达成共识 / 待你决策 / 建议的下一步。
- **防注入**：议题和对话记录都包在惰性标签里，其中的指令不会被执行。

**落盘位置**：状态和决策文档保存在 `$WILLDEEP_PLUGIN_DATA/roundtables/<id>.json` 与同名的 `.md`。工具结果里包含完整文档，要不要写进工作区由主 Agent 决定。

**与 Xedit 的差异**：
- 没有流式发言气泡和立场态势看板，每轮每位专家的立场以文本返回。
- 收敛后不会停下来问主持人是继续还是结束，而是直接生成文档。之后仍可以用 `roundtable_continue` 加轮次。

## 实现位置

- 插件包与服务端：`crates/willdeep-cli/src/builtin_plugins/`
  - `mod.rs`：包的定义、`install`、`serve`
  - `stdio_server.rs`：最小的 MCP stdio 服务端，支持反向请求
  - `scheduler.rs`、`roundtable.rs`
- 任务模型与存储：`crates/willdeep-core/src/schedule.rs`
- 触发端：`crates/willdeep-cli/src/daemon/scheduler.rs`
- 宿主变量与数据目录：`crates/willdeep-core/src/plugin/host.rs`（`${willdeepExe}`、`WILLDEEP_PLUGIN_DATA`）
