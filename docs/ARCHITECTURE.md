# CLI Harness 架构

> 最后更新：2027-01-01 | 当前版本：v0.211.0-rc7

项目配置 `develop_pipeline` 缺省为 `off`。启用 `standard` 或 `xcode` 必须同时绑定 develop、标签筛选、内置实现、本地验证和持续自动合并。仅自动交付任务可使用该授权。Runtime 独立于模型编辑范围生成版本文件，在测试前与发布前复核候选提交。原生测试通过固定入口运行，不允许把 xcodebuild 当成可自定义命令。交付凭据绑定配置修订、测试模式和提交。验收脚本 `ruby scripts/verify_automations.rb 19438 --assert-only --batch --pipeline` 在隔离远端模拟 CI 先等待后通过。

配置保存与巡检取消分别使用独立的请求编号。界面只取消用户确认的巡检，确认该轮已取消且配置修订未变、交付未占用后才提交。后台仍执行权限与并发校验。

自动化接口的 `scan.summary` 记录当前页的分析数量、缓存命中编号、评论数量和两类失败编号，独立于步骤日志截断。巡检状态仍控制分页和调度。界面单独计算巡检与交付结果，并兼容旧版日志。

桌面服务继承绝对 PATH 目录并在 macOS 补齐两种 Homebrew 前缀。GitHub 自动化在 Runtime 进程中解析 gh，诊断只返回固定状态和工具名。交付接管由持久化记录、授权代次与仓库级 Issue 认领共同约束。操作员指导作为受限的任务数据传入实现与审查，不改变授权、测试或预算。

GitHub 巡检在分类和授权筛选后调用 `triage/batches.rs`。巡检模型只能返回当前页候选编号的分组和理由类别。Runtime 校验分组完整性、唯一性、每批数量及合并文件范围，规划不可用时按共同文件保守分组。队列持久化批次标识，调度时再核对认领、指纹和基线。定向巡检的连续交付在确认合并后使用新基线复查剩余目标，保留原定时巡检时间。

经用户授权，插件可通过 `ai.magpie` 列出本机 Magpie 网关模型及路由组。使用目录中的扩展模型还需 `ai.chat`。宿主在发送前重新校验模型，普通插件仍只能调用预设模型。

项目详情只返回可绑定的 Git 远端名，保存时重新解析目标并向 GitHub 校验身份。桌面应用从随包的本地 Web 服务加载界面，运行中的 daemon 和桌面应用需要分别检查版本。

自动修复以项目配置修订绑定验证方式。内置模型在智能模式下仅提交候选编号，宿主根据基线文件和本机环境构造允许的参数列表，保存所选命令并将其绑定到审查证据。无本地测试的模式要求静态独立审查，远程合并另行校验权限和 CI。

自动交付仅对已验证、没有待确认写入的 GitHub 读取中断单独退避。调度器复核权限与版本，保留原截止时间和修复计数。对旧版未分类的 gh 失败记录，仅在审查通过且首次推送前尝试恢复。不会保存原始命令错误。

外部巡检按 GitHub 返回的提交生成独立索引。可写项目缺少提交时复用交付阶段的临时引用拉取与 SHA 校验，不移动用户分支、远端跟踪引用或 FETCH_HEAD。只读项目仍使用本地对象或固定版本的源码摘录。

AGY 实现中断后的单次续做沿用原实现指令、技能和授权，复核工作树分支、HEAD、暂存及未暂存路径。续做消耗一次修复额度，仍须通过结构化测试报告、提交检查与独立审查。

Web 启动时先判断模型是否就绪，首次设置完成或跳过后再展示项目审批。本机网关探测仅使用宿主解析的回环地址，受模型策略、同源和本机访问校验约束。保存时重新探测并校验修订，原子写入配置。`/api/setup` 检查期间和快速设置表单打开时，页面暂不查询 `/api/composer`。保存默认模型成功后刷新模型缓存，并为当前已批准的工作区加载输入候选。

独立 `--web` 服务和首次配置页从启动到监听结束，按 Runtime 的 home 持有与桌面窗口相同的共享文件锁。空闲检查在轮询间隙也能识别这些客户端。最后一个持有者退出或启动失败后释放锁，Runtime 在没有其他服务、连接和待处理任务时重新计算 15 分钟空闲期。每个 Runtime 只启动一个空闲检查任务。托管 Web 仍由 `WebAppService` 的启用状态判断，查询接口不会自行启动 Runtime。

0.196.0-rc2 的 `external_agy` stream-json 协议、`show_image` 交付链路和 MuseTerm 租约管理均属于当前 Runtime 的既有能力。

自动化控制台按本地 Workspace 隔离多个项目的查询缓存、错误、Issue 指纹、基线 SHA、运行 ID 和审批草案。跨项目总览只消费脱敏摘要，项目详情才允许在该项目边界内执行巡检与授权动作。

0.197.0-rc1 的内置配置页和终端共用 `[ui].attachment_shortcut` 枚举，启动时加载。修饰键组合在各面板的单字母命令前处理。

TUI 将队列操作确认与消息送达分开处理。`send_now` 持久化成功或本地插话被接收时关闭管理面板。对 `turn.list` 缺失的待发 ID，后台读取同会话检查点，按 `User`、`OperatorInput` 和 `runtime_turn_id` 核对。消息已离队且有对应记录时撤下待发提示，不标记任务完成。核对失败保留待发状态。

内置子代理从运行时批准的目标集合及过滤后的工具列表构造写入范围提示。任务声明和读取状态都不授予写权限。简报区分 `not_found`、`permission_denied` 和 `read_error`，缺失文件只允许在授权范围内按需创建。

Agent 在单次运行内按用户请求累计输出截断和恢复期间的短承诺，常规上限为三次。只读检查、预览、失败、重复调用和宿主提示不重置计数。新的成功创建或编辑以非空 `files_touched` 回执及进展判定为准，重置常规计数。`WriteRecovery` 记录最近四个写入路径及截断输出量，引导模型逐文件交付。达到上限先接收插话；仅已有写入、尚未收尾且因 `length` 或 `max_tokens` 截断的请求可额外恢复两次，次数跨文件共享。实际新用户输入清空旧状态，不模拟用户消息，不增加总轮数、时间或 Token 预算。恢复耗尽返回 `Incomplete`，内容过滤立即停止。无头运行保留此时的后台回执供下次投递，不以回执为由重新进入 Agent。截断回复只保留文本，不执行其中的工具调用。恢复提示只附在当次模型请求末尾。用户插话后，旧计划保留用于核对依赖和在途作业，在更新前不再作为当前计划注入。恢复时按最新用户指令处理，依据当前请求中配对成功的回执和规范化参数跳过重复操作，未知副作用仍需显式审批。Basalt 超窗错误只从窗口字段取上限，缺失时沿用无明确上限的收窗策略。

TUI 只提取待核对 ID 对应的可见用户正文。独立轮次的首个启动事件可以更正先到的状态快照，但重复事件不改写正文。只有快照序号不落后于本会话事件、队列与轮次列表互相印证已尝试的轮次回到 `Queued` 且执行信息已清空时，才允许 `Started` 回到待发。已投递和已结束的消息不回退。需要复用已保存用户原文的重排项不可编辑或插入另一轮。

无头运行在每次模型循环结束时只刷写持有执行锁的会话，包括已确认事件后又报错的情况。截断后等待后台作业期间，仅直接用户插话或实际新增的持久队列输入可唤醒模型。队列事务先保存含 UUID 的正文再签收，重复签收不唤醒。

恢复时按调用 ID、问题参数和成功答复识别重复提问。命令按执行器实际解析的命令、工作目录、预览与联网选项核对回执。同一失败命令每批最多重试一次；脱离、预览和超时转后台作业均须由本会话的作业记录确认失败，手动停止和到期不重启。

0.195.0-rc2 在 Web / Desktop 设置菜单中分列「定时任务」和「自动化」。`#schedules` 和 `#automations` 决定同一管理页的当前页签，菜单、页签和浏览器历史共用离开草稿确认。自动化仍只使用本机控制通道，不引入插件或新的凭据存储。

插件配置由独立的插件设置页和主会话的 `plugin_settings_read` / `plugin_settings_write` 工具访问。CLI 的 `PluginSettingsHost` 依据插件声明校验设置，密钥值在读取结果、审批说明与写入回执中脱敏。这些工具不参与 GitHub 自动化的身份绑定或审批。

内置短剧工坊独立升至 `0.63.0-rc1`，与旧目录并存，不覆盖原包或代授权限。插件端的 `VideoStore` 和 `BackgroundJobStore` 在首次访问旧队列时，将 JSON 记录按 ID 导入同目录的 SQLite 文件，通过事务和源文件指纹避免重放。旧 JSON 不随新写入更新。回退前应停用插件并备份完整数据目录，保留 SQLite 及 WAL、SHM，避免旧版按过期记录重新派工。视频队列按页查询；手动清理前必须能核对分镜选用的视频，核对失败即停止。此变化不涉及 CLI 主库。

0.195.0-rc1 在 Daemon 既有心跳和本机控制通道上增加 `automation.*` 协议。巡检绑定提交快照，交付由 Runtime 记录单条授权、隔离工作树、测试与独立审查证据及远端回执。模型分阶段提供建议，宿主执行已授权的 Git 和 GitHub 操作。MCP 服务器增删改接入即时刷新。

0.194.0 以跨平台加密本地凭据库替代 macOS Keychain；在 `willdeep-core` 外部子代理架构中新增 `ExternalKind::Claude` 与 `ExternalSubagentExecutor::Claude` 执行器并扩展自然语言任务授权；在 Web / Desktop 端补齐 `client_events` 运行事件多语映射、方向感知滚动吸底与大改动列表截断，并新增 `LoadedConfig::load_for_model_selection` 隔离无关子代理校验错误与模型切换链路；在 `mcp_cmd` 支持 HTTP 尾随选项解析与 Bearer `Authorization` 映射，并在配置页服务端与前端拦截非法 `[subagents.*]` 实例名。

0.193.1 对 `subagent::runner` 中的 `run_subagent_inner`、`run_once` 以及 `subagent::evaluation::run_isolated` 中的 `run_subagent` 调用边界显式 `Box::pin`，防止外部代理授权包装层与隔离评估在默认 2 MiB 线程栈下叠加溢出。

0.198.2-rc9 的 `split_composer_files` 识别输入框生成的 `@file:<JSON 字符串>`。授权判断使用去除路径内容的文本，防止路径中的引号阻断点名或其中的 `@` 追加执行器。外派简报保留原始请求，`external_read_files` 对解码后的完整路径和普通文本中的路径做工作区检查；文件引用不是新的授权来源。

0.198.2-rc8 按 Codex `exec --json` 事件层级解析回执：配置提示是 `item.completed` 中的非致命 `error` 项，不等于顶层 `error`。`todo_list` 的收尾不替换最终回答。只接受一个正常结束的 `turn`，只取 `agent_message` 中的 `final_answer` 或兼容旧版的无阶段回答。拒绝部分回答、顶层错误、重复轮次、终态之后的事件和非零退出。诊断不包含原始消息、命令输出或模型推理。

0.198.2-rc7 的 `external_command` 只对 `Workspace` 下的 AGY `auto` 和 Codex 跳过宿主 `sandbox-exec` 或 `bwrap`。AGY 不传 `--sandbox`，保留 `--dangerously-skip-permissions` 和 `toolPermission=always-proceed`。Codex 的 `--sandbox workspace-write` 限制模型生成的命令，CLI 本身可维护用户目录中的状态。准备好的工作区是当前目录，不是操作系统级文件访问边界。直接进程无法落实 `NetworkPolicy::Deny`，遇到该策略在启动前拒绝派工。环境清理、授权撤销、超时回收、回执脱敏和变更审计继续生效。

Claude Code 在 `Workspace` 下仅开放 `--setting-sources user` 并启用 `--safe-mode`，由 CLI 自行解析用户级认证与模型设置，跳过个人自定义钩子、插件及项目指令。`StagedFiles` 和 `TextOnly` 仍传空设置源，使用 `plan` 和受限工具集。WillDeep 不读取外部 CLI 的凭据文件，也不将宿主 API 密钥放入子进程环境。

仍启用宿主沙箱的 `Workspace` 外部任务使用独占的空 `ExternalStage` 作为临时目录，进程退出或取消后清理。macOS 仅对这些任务开放 PTY 分配，从设备写入要求内核签发的 `com.apple.sandbox.pty` 扩展。普通 Shell、暂存只读任务和纯文本自动化不增加设备权限。

0.198.2-rc4 的 Web 和 TUI 共用 `composer_references`：匹配到的外部执行器、内置智能体和文件并列，显式 `@external:` 才限定类型。新用户消息中的明确点名由 `DelegationIntent` 判定，`[external_agents]` 中的 `auto` 允许模型主动派工。宿主通过 `spawn_agent.executor` 和 `SubagentCatalog` 执行点名任务及命中自动路由的文件任务。`RouteContext::External` 只在成功取得外部回执后产生；本轮总结不提供工具，模型仍返回工具调用时也会被拒绝。派工错误直接终止这条路由。`external_policy` 拦截常见的直接 Shell 调用。

普通交互派工使用准备好的工作区，AGY、Codex 和 Claude Code 分别使用 `auto`、`workspace-write` 和 `bypassPermissions`。显式只读子任务使用 `StagedFiles`，不可信自动化输入走 `TextOnly`，两者不继承普通任务的自动批准。宿主检查全局和当次授权、撤权、可执行文件路径及网络策略，按执行器和任务类型选择是否使用 OS 沙箱。执行前后比较 Git HEAD、脏路径状态及文件元数据，作为变更线索而非唯一归因依据。错误只返回固定诊断类别；`spawn_agent` 事件单列执行器，成功报告保留在授权范围内，不进入公共事件流。

0.192.0 将内置 `willdeep-video-studio` 资产与宿主路由升级至 `0.62.0-rc1`（补齐媒体寻址、插件设置与聊天路由、仅发布已验收导出、零外部音乐预算本地配乐放行及本地音效路由）；插件中心扩展 ZIP 与 GitHub 包安装及内置插件恢复路径；运行时进一步收紧凭据来源绑定、环境变量转储审查与 Shell 输出凭据脱敏。

0.191.2 对 `Agent::execute_tool`、`execute_recovery_tool`、`SubagentCatalog::resume_foreground_agent` 与 `run_with_id` 中的嵌套子代理 Future 显式 `Box::pin`，消除默认 2 MiB 线程栈下的状态机叠加溢出。

0.191.1 将 `willdeep-cli` 主入口的 Tokio multi-thread worker 栈大小显式设为 8 MiB（与 `build.rs` 主线程栈对齐），消除 Daemon 进程内执行父任务与同步子代理的栈溢出风险；并在 `scripts/ci_verify_plan.rb` 与 `scripts/local_verify.rb` 统一本地与远端发版验证分类。

0.191.0 在 `willdeep-core` 子代理执行器新增 `external_agy` 后端，按角色读写边界对只读任务强制 `--mode plan` 并实行限量输出、凭据脱敏与进程组超时终止；`ForkSessionParams` 扩展可选 `workspace`，跨工作区分叉清空源工作区检查点与审批覆盖；TUI 审批区改为按内容与视口自适应高度。

0.190.0 通过宿主专用通道接收服务凭据，按服务、HTTPS 来源和本地数据目录区分存储范围。任务级授权绑定本轮执行上下文。后台子任务记录模型选择和验收证据。Web 与桌面端按会话读取产物，按工作区读取 Git 变更，未跟踪文件仅返回路径。详见[任务工作区](TASK_WORKSPACE.md)和[子任务与模型路由](SUBAGENTS.md)。

0.188.5 删除未使用的旧未跟踪指纹助手，架构与 0.188.4/0.188.3 相同。

0.188.4 仅修正 Desktop 手机配对关闭图标单测的 ESLint 问题，架构与 0.188.3 相同。

0.188.3 在 `diff_review` 的 `snapshot_id_at_depth` / `capture` 路径为未跟踪内容指纹增加条数与字节预算；超限降级为元数据哨兵并在本地快照标记 `untracked_fingerprint_incomplete`，不扩展 runtime 协议。其余架构与 0.188.2 相同。

0.188.2 在 Web Markdown 渲染链加入 `remark-breaks`，把聊天气泡中的软换行按硬换行渲染；其余架构与 0.188.1 相同。

0.188.1 仅修正与现行语义不一致的过期测试（配置未知字段的向前兼容、对等消息路由键的持久化校验），架构与 0.188.0 相同。

0.188.0 把工具执行结果扩展为 `ToolOutput { text, attachments }`，图片按各协议原生载荷下发（Anthropic `tool_result` image、Chat Completions 后置 user 图片、Responses `input_image`），完整子会话与对等会话可按内容寻址引用转发父会话图片；同版收紧项目规则注入：`ProjectRules` 的目录发现停止在嵌套 Git 检出根节点，工具路径落进这类检出时也不再加载其规则，渲染阶段按内容去重并列出全部适用目录。

0.188.0-rc2 收紧项目规则注入：`ProjectRules` 的目录发现停止在嵌套 Git 检出（worktree/submodule/vendored clone）根节点，工具路径落进这类检出时也不再加载其规则；渲染阶段按内容去重，相同文本只出现一次并列出全部适用目录。其余架构与 rc1 相同。

0.188.0-rc1 新增只读多模态工具 `view_image`：工具执行结果从纯文本扩展为 `ToolOutput { text, attachments }`，纯文本工具的出站载荷不变。图片附件进入对应的 `role=tool` 消息；Anthropic 编码为 `tool_result` 内的原生 `image` 块，Chat Completions 在工具消息之后补一条带 `image_url` 的 user 消息，Responses 使用 `function_call_output.output` 的 `input_image` 内容项。配置了 `image_fallback` 的纯文本主模型收到工具图片时，先由视觉模型生成描述并替换附件。路径校验复用 `read_file` 的 `validate_workspace_relative` + canonicalize 工作区前缀检查，格式限 PNG/JPEG/WebP/GIF，单文件上限 10 MiB、1 亿像素。同版本为完整子会话与对等会话消息补齐图片引用直传：父模型可用 `forward_current_turn_images` 或 `attachment_refs` 把已有图片随简报转给子会话，提议卡显示数量与名称；`send_session_message` 也接受同一套内容寻址引用。图片只按引用解析、严格校验父/发送方归属，HostInstruction 来源与权限边界不变。

0.187.0-rc11 把主配置解析改为向前兼容：配置结构不再使用 `deny_unknown_fields`，未知字段忽略并作为 TUI/CLI 启动、`config check` 与 doctor 的诊断告警；其余架构与行为同 rc10。

0.187.0-rc10 打通跨本机已授权项目的完整子会话派生与会话协作：`start_session` 可用 `target_project_id` + `target_workspace_id` 在另一个显式登记的项目目录建立 fresh 只读或独立 worktree 子会话，交互端强制提议确认卡并标注目标目录；新增 `list_authorized_projects`、`list_workspace_sessions(scope=authorized_projects)` 与跨项目 `send_session_message` 门禁。目录身份与项目成员在提议、确认和领取执行时复核，模型不能用路径越权。

0.187.0-rc9 把 `CaptureOutcome::TimedOut` 的移交句柄改为 `Box`，消除 Clippy 1.94 的体积告警；架构与用户可见行为同 rc8。

0.187.0-rc8 修复审批示例测试未设置已读视口导致完整测试挂起的问题；架构与用户可见行为同 rc7。

0.187.0-rc7 修复 rc6 的 TUI 命令目录回归测试，使 Release 验证恢复通过；架构与用户可见行为同 rc6。

0.187.0-rc6 在 TUI 增加 `/mcp` 与 `/context`：`/mcp` 读取 MCP 注册表状态并复用 OAuth PKCE 登录，`/context` 调用 `Agent::context_usage`，按与 `message_capacity` 相同的口径在本地估算系统提示词、工具 schema、各 MCP 目录、历史与输出预留；MCP 目录按服务分组，未连接服务返回未知而不是 0。子代理的 `spawn_agent.mcp_servers` 允许父 Agent 为窄工种限定可见服务。

0.187.0-rc5 增加共享 token 预算准入：根 Agent、子代理、压缩与辅助请求共用一个预留池，请求发出前按序列化输入、协议开销和输出上限预留；worker 与辅助请求最多占 75%，根 Agent 保留最后 25% 收尾。预算耗尽后主循环注入一次收尾指令、移除 `spawn_agent` 并在执行入口拒绝新增 Worker，主请求无法准入时返回 budget_limited 部分快照。子代理超时返回持久化部分结果与 WorkerFacts，不额外调用模型补写总结。见[共享预算与部分结果交接](SHARED_BUDGET_FINISHING.md)。

0.187.0-rc4 把审批从阻塞弹层改为非模态审批条：输入、选区与自然语言意图判定继续可用，Esc/Ctrl+C 等选区按键优先由输入区处理；审批仍由现有 human gate 决定，延迟审查与 MuseTerm generation 语义不变。Web 消息行在悬停或聚焦时显示发送时间与回复用量，元数据只留在会话记录，不进入 Provider 请求。

0.187.0-rc3 回合并 `shared_default` 修复、TypeScript LSP 有界配置图与托管推理内测文档；运行时默认值、LSP 配置边界与文档的细节见下文对应段落。

命令用途摘要复用既有 `run_command.label` 与 `conversation::tool_detail` 投影，经脱敏、单行化及字符上限后传给 CLI、Runtime 事件和 Web/历史回放。完整命令仍只通过既有本机 expansion 展示；TUI 在显示层限制长命令自动展开，手动操作与调用 ID 状态不变。摘要不参与命令审批、验证或任务完成判断。详见[命令用途展示决策](decisions/2026-11-18-command-purpose-summary.md)。

三种流式协议都从错误事件的结构化 `code` / `type` 识别已知临时故障。具体字段冲突时不续跑；通用 `api_error` 只保留已有网关断流签名的兼容路径。Agent 复用原来的续跑上限、预算和检查点，不主动切换路由。子代理账本记录实际开始的流恢复请求次数，统计接口按整次子代理执行的最终状态汇总，历史缺项不回填为零。

0.187.0-rc2 调整 TUI 代码复制路由：MuseTerm/SSH 优先发送 OSC 52；MuseTerm 终端写入成功后不再用 arboard 写第二遍，仅终端失败才回退本机剪贴板，SSH 写不出去直接报错。

0.187.0-rc1 把 CI 分成两档：develop/main 的日常推送与 PR 只跑 `syntax.yml` 的语法检查（Rust 格式解析、Ruby/JS/Shell 语法），不编译、不跑测试；完整 CI 只在版本 tag 上由 `ci.yml` 与 `release.yml` 的 `workflow_call` 运行，`Linux x86_64-unknown-linux-gnu` 检查随发版保留。develop 分支保护不再要求该检查，其余保护不变。见[决策](decisions/2026-12-10-ci-syntax-only-until-tag.md)。同版本回合并 main 的 MuseTerm 终端标签接入：手机可读取、按设备授权后新建并自然语言操控 Mac 终端标签，状态变化与执行进度近实时推送；实现约束见下文「终端标签」两段。

TUI 底栏把“真正工作中”的阶段文字交给 `status_shimmer` 单独着色：完整与紧凑布局共用同一实现，只对准备请求、等待模型、思考、接收回复和执行工具着色，审批、提问、后台等待、通知与结束态保持静止；`NO_COLOR`/`TERM=dumb` 直接退化为普通文字。高光位置由单调时钟决定，不保存逐字符状态；动画由独立 100ms 定时器触发纯视觉重绘，跳过一秒刷新里的 Runtime 快照、写盘和通知，也不会读取或消费限时提示。

终端思考等级选择器（`/reasoning`、`/effort`）读取当前 Provider 的有效档位与运行中的等级，提交时复用 `reasoning_commands::set` 的持久化与「下一任务生效」路径，不另开写入通道；未配置映射时使用内置 low/medium/high/xhigh。

用量统计的「子代理」视图按 `session_id` 汇总主会话与被委派调用的输入／输出／合计 Token，比例以子代理合计除以主会话合计给出；子代理明细按 `agent_id` 聚合并从已保留的执行记录连接脱敏短摘要。两者都沿用日期范围与来源筛选，未知用量不按 0 计入比例。

Runtime 活动插件的待处理列表由服务端跨所有已登记工作区聚合：只读取 `registered_web_workspaces` 允许的根目录，按会话去重合并状态与审批，再按状态、项目与会话稳定排序；每条记录携带所属工作区、项目名、会话标题、活动轮次和脱敏后的审批标题／摘要。Web 宿主只接受来自当前插件 iframe 的桥消息，点击条目时先切到目标工作区再走既有 `loadSession` 路径。

插件读与审批控制分成两个权限：`runtime.activity.read` 仍只读，`runtime.activity.control` 才能处理审批。控制请求只接受页面最近一次读取中展示过、且仍属于已登记工作区的 gate id；宿主重新读取活动并要求同一工作区、同一会话仍然等待，Rust 侧再从 gate 反查 task／session 与登记工作区，不信任页面自报的 workspace／session，最后调用 `resolve_remote_approval`。审批消失、会话结束或权限被撤销都返回明确错误，页面提示刷新。

TUI 两种布局共用 `TurnProjection`。简洁回复按 `begin_turn` 确定本轮起点，常规进度只显示最新一条，流式正文沿用完整的 Markdown 和选区映射。仅在 `Completed` 和最终答复原文都已确认时记录要收起的源行。搜索、`/tools` 和详细回复可重新显示过程，会话消息、工具回执及模型上下文保持原样。命令非零退出通过 `tool_completed.command_failed` 标记，失败与待处理行不参与自动收起。

重开会话时复用 Runtime 轮次快照。仅当主会话的压缩代、消息边界、用户消息的轮次 ID、完成状态、工具结果与最终正文都能核实时收起过程。跨独立任务的区间和缺失证据的记录沿用原有显示规则。`ConversationItem.message_index` 和 `ToolTrace.receipt` 只供本地显示，不进入序列化结果。回放按同一组工具调用匹配回执，明确失败保留失败标记，缺失或结果未知的操作保持待确认，跨轮复用的调用 ID 不能作为成功依据。

CLI 通过 `WILLDEEP_TRACE_PREPARATION=1` 启用固定阶段名与耗时的 stderr 诊断，在进入 Web 服务、转交 Runtime 或完成 Harness 准备后结束启动计时，不记录配置或任务内容。

子代理职责配置可带有序 `models` 与 `model_selection`（`round_robin` 默认、`random`）。CLI 解析、Ruby 配置 schema 与模型路由 DTO 保留同一组可选键；旧路由客户端省略它们时保留已有配置。列表共用该职责的 `provider_profile`，不引入跨 Provider 路由。`SubagentCatalog` 在校验和工作区准备之后、捕获执行快照之前选择模型，按被接受的派工推进以职责和有序候选列表为键的游标；目录克隆与冻结的工作流目录共享进程内锁，同职责不同列表独立轮换，新 Harness 或进程重启从首项开始。后台 Run、执行快照与事件均记录实际模型；恢复、显式重试和续做复用快照。整份工作流目录冻结候选列表和模式，各新叶任务再选择一次。明确档位、智能体定义绑定与换模型重试继续优先；没有显式档位的普通派工采用职责列表。外部只读入口共用稳定派工去重，并校验原始 intent、父会话、工作区与冻结的角色权限，避免重放重选或跨权限复用。完整行为与配置示例见 [SUBAGENTS.md](SUBAGENTS.md#每个职责的模型列表)。

`SessionSidebarResize` 独立管理对话侧栏分隔线状态，通过侧栏局部 CSS 变量更新宽度，不向 App 或聊天历史传递逐次拖动状态。默认 260px、范围 220–480px；ResizeObserver 测量侧栏与聊天容器的实际总宽度，尽量为聊天区预留 320px，自动排除图标栏和占据布局的变更面板。用户偏好存于 `localStorage["willdeep.session-sidebar-width"]`，非法值回退默认，存储异常保留内存偏好；视口夹紧不覆写偏好。Pointer capture 配合窗口事件处理释放、取消、失焦及卸载清理；Esc／pointercancel／失去捕获会撤销未完成的拖动。桌面分隔线具有 vertical separator 语义与键盘调整，文案进入中英日资源；小于 768px 时 CSS 隐藏分隔线，移动抽屉宽度不使用桌面变量。

Chat Completions 解码器将服务端原生 `timings` 中实际执行的阶段 Token 数和耗时规范化为可选 `Usage.server_timing`（微秒），随现有用量账本持久化。流式响应在用量与计时分块到达时合并两个阶段，未提供计时的供应商及旧账本保持未知。用量统计插件仅对成功且阶段耗时有效的调用按 `ΣToken / Σ阶段耗时` 聚合，分别返回两阶段速度和样本覆盖数；模型表沿用日期、来源、模型及供应商分组与去重。用量统计插件的 UI 与 MCP 宿主均内置于 CLI 二进制，Web 插件宿主首次访问时安装；只对与当前内置包摘要一致的内容默认批准并启用，默认侧栏入口来自清单 `defaultPinned`。显式停用、隐藏及第三方插件审批策略保持不变。

TUI 模型发现失败时沿错误链收集原因，先脱敏再以根因优先的顺序投影到模型选择器。错误详情按可用区域换行，列表仍保留缓存模型的选择与命中区域；Provider 请求路由、鉴权、策略检查和重试预算沿用原实现。TUI 与 `provider models` 的失败记录追加到 `$WILLDEEP_HOME/logs/model-lookup.jsonl`，目录 0700、文件 0600，超过 1 MiB 轮转为单份 `.1`；记录中的地址与凭据由 `safe_error_detail` 脱敏。

项目（project）是把多个已授权工作目录归到一个分组。daemon 在既有 `workspaces.json`（schema 1）旁独立保存 `project-catalog.json` + `project-catalog.enabled`；项目不等价于权限组——每个会话仍绑定一个确切的目录，沿用该目录自己的审批、Provider、Skills、MCP 与只读上限。旧注册表不变、旧工作区自动投影为单目录项目。新增目录先经一次性候选（`prepare` 只校验规范化路径与目录身份，不登记、不授权），保存时在写锁内核对候选身份与成员唯一性后原子写入，任何先登记再授权造成半提交的「旧入口」都被新的 Runtime 准入门拒绝。`validate_root` 在会话接纳、队列恢复与派生工作树准备之前复核：已授权的目录需保持规范路径与目录身份不变，替换目录必须重新确认。删除项目只移除分组，保留文件、会话与工作区及信任记录；隐藏墓碑按路径保留，防止旧注册记录或同路径重登让已删项目复活。旧二进制不了解目录账本策略，含新目录会话/队列的 HOME 必须先停新 daemon、备份新状态、在隔离副本上验证旧版再回退。

TUI 启动页在 Harness 准备的同时接收文本输入，只更新草稿，不提交模型请求。初始化完成时将终端、同一个输入事件流和草稿一并移交给主事件循环，避免切换输入读取器时丢失按键。TUI 对可能需要服务端窗口回退的兼容模型并行读取两类元数据，仍以网关窗口优先；非交互模式保持原序。

Web 和桌面复用聊天行渲染结果。草稿和光标变化不重新渲染聊天行，转录、流式输出、语言与行内操作所依赖的数据变化时仍更新。

Web 和桌面共用会话侧栏及主题 token。两种视图共享置顶区和归档入口；日期视图按本地自然日倒序分组，折叠状态使用本地日首时间戳，独立于语言和今天、昨天的相对标签。项目视图保留工作区树与新增项目按钮，管理操作不改变现有 Runtime 权限和真实执行目录。窄屏沿用抽屉，入口与折叠状态均可键盘操作；文案复用中、英、日资源。新会话空白页复用侧栏按工作区访问和会话更新时间的排序，展示前三项；快速入口仍经过现有目录选择和审批引导。

npm 发布脚本与安装器分别检查压缩归档和解包后的 CLI。所有归档限 128 MiB；只有包含 Intel 和 Apple 芯片代码的 macOS 通用可执行文件限 160 MiB，其余平台的可执行文件仍限 128 MiB。

串行工具批次在发现项目规则变化后，按顺序记录剩余调用未执行并跳过它们的规则预检。下一轮模型收到新规则后可重新发出适用的调用。

OpenCode 执行仅在 Apple 芯片 Mac 上开放，且只接受经沙箱内预检的 1.19.6。`sandbox-exec` 对 OpenCode 默认拒绝文件访问、进程创建和网络连接，只放行二进制、必要系统资源、新建的私有临时目录及用户显式指定的一个回环端口；版本预检不开放网络。适配器清空环境、生成拒绝工具的配置、禁用插件和 MCP，并在退出时清理临时会话数据库。回环服务在沙箱之外，必须由用户信任。

`turn.queue.update` 的 `send_now` 在会话与轮次锁下持久保存新顺序，活动任务继续持有原轮次执行权。根会话的纯文本优先项在活动轮下一次模型请求前经检查点送达，消息带上原队列 ID；其余情况随后由 Runtime 调度认领优先项。检查点要求见[队列决策](decisions/2026-11-24-queue-send-now-claude-parity.md)。

MuseTerm 公网移动接入使用 `mobile-control` 运行独立控制空间。内层 TLS 由 Mac 网关终止，外层复用现有 WSS 只转发密文。控制空间不连接普通 WillDeep Daemon；其私有存储和受限 MCP 工具与普通项目隔离。设备授权沿用逐连接重校验，撤销时丢弃旧快照并关闭连接。

终端标签是控制空间上的第三种手机能力，走本机专用 MCP 助手的窄接口：目录读取与新建标签各由一条手机命令承载，回复只带标签 ID、标题、运行状态、是否为当前标签和 Agent 状态，快照以 `museterm_terminal_tabs` 标注本机是否支持。新建终端标签需管理面按设备单独授权，已配对不等于能开终端；新建的目标标签 UUID 由设备与请求派生，重试保持幂等。该新建调用属本机专用旁路，不进入工具发现，模型无从调用。旧 Mac 不支持时功能整体关闭，列表与新建回报同一安全错误。受限助手的失败一律为固定安全错误码，子进程使用固定系统 PATH，标题类字段先脱敏再转发。Mac 通过 `initialize.capabilities.experimental.museterm_terminal_tabs: true` 显式声明标签能力，后台探测不会阻塞首个快照；握手总限 15 秒、单次调用 20 秒、列表整体 35 秒、新建整体 60 秒。

`mobile-control --access-epoch UUID` 将接入身份写入独立的 `access-state.json`，与 `control-conversations/` 聊天记录分开。该文件在私有 HOME 的排他锁下通过 0600 文件原子替换并同步落盘，保存 TLS 证书和私钥、绑定的中继来源与房间、设备 token 的 SHA-256、原始绝对过期时间、逐设备授权和新建请求墓碑；不保存设备原始 token 或未消费配对码。新建请求先预留落盘，再调用 Mac，重复请求只读目录，原标签关闭后不重建；撤销先落盘再确认。相同代次重启恢复原身份且不延长设备有效期；新代次换证书、房间并清空设备授权，聊天目录不变。不提供代次时保持进程内身份。设备续接不代表终端 AI 会话续接。

局域网网关仅在短暂的内存临界区检查和变更授权，不在其中等待 Runtime、读取会话历史或写手机连接。快照按设备授权版本过滤，授权变更时丢弃旧快照或中止未完成的发送；已受理的 Runtime 操作继续独立执行。新建回执保留已退休的请求 ID，释放进行中名额而不重放请求。

上下文压缩操作独立追加到 `usage/compressions/`。模型用量仍按请求记账，用操作 ID 关联分块、归并与兜底请求。插件按操作结束时间筛选明细，跨日的模型调用随操作展示。

子代理统计先按结束时间和来源选执行，再用这些执行生成工种汇总和明细。24 小时筛选用 Unix 毫秒边界；日历范围仍按本地日期。历史派工只提取验证过的工种 ID，不返回快照正文；执行用量仍计入窗口前属于这次执行的调用。

Agent 的验证记录在当前工作区快照上跟踪必需检查和实际执行结果。缺少 pytest 时按解释器和规范化工作目录归并启动失败；原命令仍是待执行检查，其他测试入口的成功不自动替代它。重复失败阻断保持到有效的修复或成功检查，目标证据回执只用于核验来源，不改写测试退出状态。

MuseTerm 通过私有进程管道管理[同网网关](LAN_CHAT.md)。Android 连接该 TLS 网关，不接触 Unix socket 或 Daemon 控制凭据。网关只允许已配对设备访问获授权的会话，消息与工作区受 Daemon 现有权限约束；后台会话不需要 MuseTerm 终端标签。

Web 与 Desktop 会话列表可按项目或本地日期分组。`/api/sessions/{id}/project-group` 在跨进程文件锁保护下将展示用项目路径写入 `$WILLDEEP_HOME/session-project-groups.json`；文件损坏时会记告警并继续列出原项目的会话，列表仅向已授权项目返回展示路径；会话真实 `workspace` 仍控制执行、文件访问和恢复。Web 对话工具栏的待处理数来自 `/api/runtime/activity` 的项目范围会话聚合；等待回答或审批必须存在对应待处理 gate 才进入列表，普通 Diff 审阅属于 TUI 最近事项。命令事件使用核心层生成的脱敏 `tool_detail` 作为展示摘要，历史回放复用这一摘要，不透传原始工具参数。Desktop 手机绑定接口只挂在桌面专用路由中，复用其来源校验；启用响应只返回二维码矩阵且禁止缓存，关闭弹窗清除页面内矩阵。隔离的真实 Desktop HTTP 验收夹具采用私有 Runtime 和仅指向回环地址的中继配置，检查一次性启动入口、启用、二维码矩阵与停用，不发模型请求。`willdeep external` 是用户显式调用的独立 CLI，不走内部 `agent.spawn`；Codex、Claude、Pi 使用各自的受限 stdin 调用；OpenCode 额外要求系统沙箱。单有 stdin 契约不足以启用 Cline。Codex 外部 MCP 工具不一定受只读沙箱约束，接口不会把这些调用伪装为 Runtime 审批。子进程有超时、输出限额和凭据脱敏。

新会话入口在 Web 侧栏按钮、⌘N（Windows 上是 Ctrl+N）和桌面菜单三处共用一个动作。新会话在当前工作区直接打开空白页，最近三个项目和新建项目入口都在页内，不再弹出独立选择器。Desktop 新项目使用系统目录面板，Web 使用路径输入弹窗。会话搜索是一个独立弹窗，按标题过滤未归档会话，回车打开选中项；插件命令面板从这个弹窗里的入口打开。左栏主栏只留对话、设置和获准固定的插件；联邦与定时任务进入设置菜单，原有的哈希路由不变。侧栏只放新会话、搜索和新项目的小图标；搜索跨项目在独立弹窗完成，浏览器端的新项目目录在独立弹窗填写。目标条只读，吸附在输入框上方。用户通过 `/goal` 控制启停，已激活目标的模型可通过 `update_plan(goal_statement=...)` 改正文；核心目标状态保留已用预算，但更换证据身份以阻止旧目标的验收凭据复用，旧验收标准清除，随检查点持久化。会话详情返回 `goal_statement`，Web 合并它与浏览器内用户独占的启停偏好并刷新目标条；Web 下轮信封使用更新后的正文，TUI 从会话检查点同步正文。

正式版标签的 GitHub Release 额外附带 Windows x64 NSIS 安装包和 Linux amd64 DEB。发布步骤等这两份完成，失败或取消会挡住发布。rc 标签跳过它们时仍发布 CLI，Windows 测试也仍不在 CI 矩阵里。桌面壳通过 Web 适配器 stdout 上的 JSON 行接收系统通知，再用系统通知发出。每个 TUI 进程在 `$WILLDEEP_HOME/runtime/tui-presence/<pid>` 持有一把共享锁并写入当前会话；macOS 和 Linux 上桌面端看到同一会话有活着的 TUI 就不再发，Windows 不看这份记录。

Web、桌面和 TUI 聊天允许 Agent 为独立任务主动填写子会话提议。TUI 通过当前会话的 Runtime 工具完成事件刷新持久提议列表。各端确认时，Runtime 按既有流程复核权限、创建会话并排队。

Web 和桌面工作台共用文件选择器。图片校验格式、大小和尺寸，UTF-8 文本和 PDF 文本进入现有文本附件协议。PDF 在同源 Worker 本地限量提取，字符映射表随应用打包并按需加载。切换草稿范围会取消尚未完成的读取。草稿附件为提示词和元数据预留容量，发送和入队时再检查完整 JSON 的 UTF-8 字节数。插件发送的文本使用独立提交，用户草稿及附件保留在输入区。

草稿引用单独保存类型、原始值和正文位置，发送与入队时还原既有引用语法。工作区文件引用继续通过 Runtime 文件工具按原权限读取。三个客户端均按 Unicode 字符数采用 100 字符的文本粘贴阈值。

用量统计通过 `RustEmbed` 随 CLI 分发，Web 插件宿主按现有流程安装与授权。沙箱页面经插件命令调用原生 stdio MCP 工具。该工具按时间范围读取本机用量账本。子代理视图独立读取 `$WILLDEEP_HOME/usage/subagents/` 的按月终态记录，按执行 ID 去重，使用子代理主对话请求和压缩完成事件累计轮次与压缩。历史后台任务可从本机 `workers/team-runs` 补入已知终态、时长和可辨认的失败类别。用量表按执行 ID 关联请求账本并汇总已记录的 Token 与公开费率估算，价格表未收录的模型按同一完成时刻的 DeepSeek V4 Flash 公开价格估算；本地推理与缺少输入/输出分项的调用不计价。聚合层（`Totals`）与执行视图共用同一估算：日视图、日历、月合计与按模型统计的费用列读 `estimated_usd`/`priced_calls`/`unpriced_calls`，部分定价时标注覆盖次数。执行关联 ID 独立于团队预算的持久化归属；查询按执行结束日期选行，再纳入其跨日调用。接口不返回任务简报、执行报告或原始错误。单日详情另外扫描会话文件，只计数 `read_skill` 工具调用，不返回会话内容。

Web 和桌面共用聊天选区菜单与回到最新消息控件。选区快照限定于当前工作区、会话与聊天视图，引用按 Markdown 块追加到现有输入草稿。包含独立引用块的草稿走普通消息提交路径。回到最新消息只滚动聊天视口，并重新启用流式跟随。视口与消息内容尺寸变化时会更新滚动位置或火箭显隐，取决于当前是否跟随。

Runtime `/v1/api` 的 JSON 请求体上限为 16 MiB，单轮附件仍按 10 MiB 的业务限制校验。传输层拒绝超大的请求体时返回带 HTTP 413 的 Runtime 错误响应。

Web 与桌面共用 `/api/workspaces/changes` 和 `/api/workspaces/changes/file`。两条只读路由都检查工作区白名单与会话归属，只接受 Git 工作树根目录，防止授权子目录时扩大读取范围。Runtime 按快照 ID 和路径读取 Git 差异，读取后复核快照。Runtime 单独记录成功的内建文件工具回执中也发生快照变化的路径。会话分组只接受本工作树连续快照链上的回执。旧记录与只有工具时间窗口的变动仍可供审计，在工作台上按归属未知处理。多个会话或未知来源也改动过的路径归入其他或归属未知组。桌面原有路由继续转发到同一逻辑。

内置配置工作区在同源配置页的常规和模型提供商卡片中挂载实例名与思考等级映射表单。实例名经身份接口写入 `identity.json`。映射经提供商接口按修订号对 `config.toml` 定点更新，页面检测到未保存的其他设置时暂停映射提交。配置工作台的轻彩主题保留宿主桥和原有工具契约；[主题和布局口径](CONFIGURATION.md#webdesktop-配置工作台)见配置指南。

Web 会话文本预览复用会话工作区授权和受限读文件逻辑，以不可缓存的 JSON 返回文本。前端以纯文本展示代码，并用禁用 HTML、链接和图片的 Markdown 渲染器展示文档。Web 在收到轮次终态后结束 SSE 消费，Runtime 在正文持久化和轮次收尾之外调度自动标题，并在写回时复核会话状态。

团队控制轮次完成队列处理后单独报告子代理和工作流的结果状态。子代理报告保留在运行详情和父会话的宿主上下文，聊天历史投影跳过该证据收据。

`run_command` 的临时预览复用后台任务和进程回收机制，默认期限为 600 秒。启动回执返回后，产生预览的会话可以结束当前回合。

桌面宿主按本地服务的完整源区分导航。内部页面复用当前 WebView，外部 HTTP(S) 页面交给系统浏览器打开。

桌面本地服务的启动入口先提交回环源上的 HTML 文档并设置 `SameSite=Strict` Cookie，再由文档导航至工作台。这样 WebKit 发出的第二次导航已经处于同站上下文。

0.156.0-rc1 增加桌面接入。Tauri 桌面宿主启动随包的本地 Web 服务并接入现有 Runtime，页面和浏览器共用。桌面窗口管理与任务执行分属独立进程。

0.155.0-rc12 修正默认分支 push 的路径分类基线。`.github/actions/ci-changes` 把 push 的 `before` 提交传给 paths-filter；不再传远程跟踪分支名。没有可比较父提交时仍跑全量。pull request 仍使用 base 提交。

0.155.0-rc4 修了 rc2 引入的一处输入回归：图库转发线程把「安装时记下退出排空的主端」误当成「现在开始排空」，启动几十毫秒后自己退出，之后 Ctrl+C 等按键都到不了 TUI（#167）。

0.155.0-rc3 将 PR 自建派发身份与测试目标分离：`CI_DISPATCH_REF/SHA` 来自真实源分支及源提交，`expected_sha` 保持父 CI 的合并提交。worker 核验 `workflow_sha == GITHUB_SHA` 后 checkout `expected_sha`；协调者使用源提交核验 child run/job，保留请求唯一标识、完整 suite 证据及取消范围。普通 push 的两种 SHA 必须相同。详见 [CI runner 兜底决策](decisions/2026-11-18-ci-runner-fallback.md)。

0.155.0-rc2 修了四处显示与退出问题，并把本仓库自己的 pull request 也接到自建 runner。0.155.0-rc1 同时带上三项改动。一是 `@willdeep/hooks` 契约包和 [Hooks 体系](CLI_HOOKS.md)：包只描述宿主已经投递的五条 shell Hook，解析一次 stdin JSON、列出可拦截事件，并检查启动前会被拒绝的配置组合；它不注册扩展、不启动进程，也不改变 Hook 的执行与审批边界。二是把用户 MCP 定义从 `ConfigFile.mcp_servers` 的持久化位置挪到 `$WILLDEEP_HOME/.mcp/<name>.toml`，迁移代码在 `config/mcp_migration.rs`。内存里的 `mcp_servers` 仍是运行时来源，Harness、`willdeep mcp` 和 doctor 的读取路径不变；加载时先按行摘掉主配置里的 `[mcp_servers.*]` 再做严格解析，所以一段写坏不会再让模型配置读不出来。迁移只在每一段都读懂时改写主配置，写不回去就回滚刚写出的独立文件。插件包的 `mcp.json` 与 `mcp-oauth/<name>.json` 不在这次拆分里。三是压缩预算改为按设置计算：单段候选等待默认 60 秒，整次总预算在开始摘要、块数已知时按块数加归并和二次压缩各一次来算，也可以在 `[agent]` 里显式指定。自动投影与手动 `/compress` 共用同一份快照；正在进行的压缩不读新值。Runtime 通信协议不变。见[压缩等待可配置](decisions/2026-11-23-configurable-compression-timeout.md)。`config.rs` 的测试模块拆到 `config/tests.rs`，文件回到 3000 行上限以内。CI 的 `push` 只保留 `develop`、`main` 和 `v*` tag，同一分支只保留最新一次运行，文档改动跳过编译的判断不变，见[CI 排队与并发](decisions/2026-11-23-ci-queue-concurrency.md)。issue 批量处理由 `.github/workflows/claude.yml` 调本仓库自己的 willdeep CLI 完成，一次会话只开一个 PR。本版本尚未安装或公开发布。

0.154.0-rc12 的 CI 在编译前先按路径判断改动：`crates`、`web`、`npm`、`integrations`、`examples`、`scripts`、`.github` 及构建清单算代码，其余算文档。三个重 job 保持原名并无条件运行，纯文档时跳过各自的编译与测试步骤，从而仍满足分支保护要求的检查名；混合改动走原路径。Runtime、协议与产物都不变。见[文档改动跳过编译的决策](decisions/2026-11-23-ci-docs-only-skip.md)。本候选尚未安装或公开发布。

0.154.0-rc11 在 Agent 初始化时从持久工具历史重建 ProjectRules 作用域，读取当前规则后生成稳定系统指纹。成功的摘要与对应消息通过执行所有权下的检查点事务保存，并映射展示用 System 消息的边界。自动、手动压缩共用阶段期限和候选等待限制；TUI 统一使用命令目录判断命令、普通输入及队列行为，并保留 develop 的输入归属修复。Runtime 通信协议不变；会话摘要沿用既有格式。见[压缩恢复决策](decisions/2026-11-23-compaction-resume.md)。原始候选为 rc8，合入 develop 的 rc10 后顺延为 rc11。2026-11-23 已发布为 tag v0.154.0-rc11，本机 CLI 与 Runtime 已安装为 rc11。

0.154.0-rc10 仅修复进程清理测试的同步：在 stdin 断管注入前通过 `waitid(WNOWAIT)` 观察退出，保留子进程供被测 guard 在展开时回收。生产模块、协议、数据流不变，本机仍运行 rc8。验证见[CI 修复记录](verification/0.154.0-rc10/stdin-cleanup-ci.md)。

0.154.0-rc9 仅隔离 MCP 缺失进程诊断测试的可执行路径，避免 runner 的 PATH 影响错误类型；生产模块、协议与数据流不变。本机仍运行已验收的 rc8，rc9 的 CI 修复验证见[验收记录](verification/0.154.0-rc9/mcp-startup-ci.md)。

0.154.0-rc8 在 TUI 主循环绘制边界统一记录并同步终端鼠标捕获状态。原生选择仅冻结常规画面输出，后台事件仍消费；弹层、退出选择和缩放触发捕获恢复与完整重绘。人工弹层优先接收键鼠，提问以持久正文视口和实际控件矩形共同驱动绘制及命中；滚轮仅在相同区域内合并。Runtime 协议、持久格式和审批权限保持原样，详见[输入归属决策](decisions/2026-11-23-tui-input-ownership.md)。本机 CLI 与 Runtime 已安装为 rc8，候选尚未公开发行；输入与渲染边界的验证结果见[验收记录](verification/0.154.0-rc8/tui-input-ownership.md)，安装及平滑交接见[本机安装记录](verification/0.154.0-rc8/local-installation.md)。

0.154.0-rc7 在 MCP 连接边界补充服务名、传输方式及启动阶段的错误上下文，底层原因继续沿错误链传播至 Runtime。诊断不输出启动参数、环境变量或含凭据的 URL；初始化与失败策略不变。本版本尚未安装或公开发布。

0.154.0-rc6 调整 TUI 上下文压缩状态的显示生命周期：压缩中由 transcript 尾部的临时 System 行呈现，完成即清除，不写入会话记录。仅改变界面投影；Runtime 协议、会话持久格式和压缩流程不变。本版本为修复候选，尚未验证或公开发布。

0.154.0-rc5 收窄 TUI 工具投影的生命周期：编辑 diff 的自动展开只属于进行中的轮次，轮次产生最终结果后折叠，工具行与真实回执保留，用户显式展开跨收尾保持。本地待发队列只在记录仍是其未改写占位行时拥有该行；切换会话清空行号绑定，未确认回执按真实前缀与来源坐标显示和复制。渲染缓存加入运行态，避免收尾后复用展开帧。Runtime 协议与持久格式不变。v0.154.0-rc5 已公开发布并完成本机与 q3、q4-pub、h2 安装，见[发行记录](verification/0.154.0-rc5/official-release.md)。详见[轮次收尾投影决策](decisions/2026-11-19-tui-turn-end-projection.md)。

0.154.0-rc4 调整 TUI 送达投影：由真实记录身份派生待发集合，驱动正文颜色、合成提示与渲染缓存；开始状态不再生成三角图标，完成绿勾及异常回执保留。提示使用不可复制的 Decoration 来源，状态变化同步高度与缓存。Runtime 协议、调度和持久数据格式不变；候选尚未安装或公开发布。详见[送达颜色决策](decisions/2026-11-19-tui-delivery-colors.md)。

Web 请求编号统一经 `createRequestId()` 生成：优先原生 `crypto.randomUUID()`，普通 HTTP 缺少该接口时使用 `crypto.getRandomValues()` 构造 UUID v4，不降级到弱随机数。调用方继续按负载指纹复用失败重试的请求身份；协议与 Runtime 幂等边界不变。0.154.0-rc3 为未公开发布的修复候选，已在 q3 试装；既有 willdeep 用户 Runtime 与 TCP listener 布局保持不变，root Runtime 仍停止，实机与覆盖边界见[发送修复验收](verification/0.154.0-rc3/web-http-send.md)。

Core 在不透明工具执行前发现项目规则时，仅跳过可确认无法列举且无法进入的普通子目录 `PermissionDenied`，并向标准错误记录结构化 warning。根目录、规则文件与其他错误仍阻止执行；已发现作用域保留，规则随后不可读仍不能放行。隐藏与被忽略目录的可读规则继续发现，新规则仍须先呈现再执行工具。详见[规则扫描权限边界](decisions/2026-11-19-project-rule-scan-permissions.md)。合入 develop 的 0.154.0-rc1 后，规则扫描修复顺延至 0.154.0-rc2，模块边界和运行时协议不变。

npm 发行仅在 GitHub Release 发布作业成功且工作流未取消时启动，RC 跳过两个桌面作业不影响这一判断。npm 作业先核验三个 GitHub Release 产物，再发布包；发布成功后同步 `rc` 与 `latest`，让显式候选通道与默认 npm 安装通道指向同一发行版本。目标版本已存在时只修复标签，不重复发布；发布前检查当前通道版本，旧任务不得把标签回退，rc 序号按项目规则作数字比较。自动发行与手动标签工作流使用同一并发组串行更新。发布失败不更新标签，标签更新失败使发行任务失败。手动 dist-tag 工作流仅能调整已发布 npm 版本的标签，不能补发缺失的版本。

完成门禁只约束当前请求及其验收范围；整工作区变化本身不授予补测或恢复历史任务的权限。`monitor` 等返回后仍可能写文件的操作留下未验证暂停，该暂停随检查点保留，后台结果唤醒的宿主续轮沿用它，不重新催跑测试。历史计划只作背景，需要扩大范围时先取得明确同意；当前实际改动、显式检查、完成契约、活动 Goal 及同任务恢复的保护保留。边界见[任务验证作用域决策](decisions/2026-11-18-task-verification-scope.md)。
CI 的可信分支 push 通过托管协调作业派发同提交、同平台的独立自建验证，分别限制接单等待和执行时间；自建未完成有效验证时回退到同平台托管完整验证。自建 worker 位于独立的 `.github/workflows/ci-self-hosted.yml`，检查名称与主 CI 区分，取消范围限于本次 worker run。两种执行复用同一测试步骤，保留原平台检查名称与失败门禁。本仓库自己的 pull request 与可信分支 push 一样先走自建，从 fork 开来的 PR、tag 与发布调用继续使用托管环境；协调仅持有本仓库 Actions 操作权限，不新增常驻服务或额外凭据。默认分支尚未登记手动派发触发器时安全回退托管，详见 [CI runner 兜底决策](decisions/2026-11-18-ci-runner-fallback.md)。

长任务重启续推以 Runtime 轮次身份关联持久用户消息，用户消息序号用于跨系统消息整理与压缩定位；正文的路由增强和图片降级不改变请求归属。旧记录不根据最后一条相同文本推断本轮身份。验证按同一 Git 路径基准对照覆盖输入的内容指纹，重命名包含来源与目标；Cargo 目标涵盖本地依赖及共享输入，同名目标合并候选范围，根目录包覆盖全部根内路径。脚本与单文件测试没有可信依赖图时按整库快照判断，无法可靠解析的命令不收窄。只有覆盖输入可证明未变且 HEAD 稳定时，才能将通过证据绑定到结束快照。审计导出继续把已还原到 HEAD 的普通路径记为已不在。

群入口继续复用本机 federation 存储与 Runtime 会话：TUI `/groups` 将群记录投影为可过滤列表，有 session_id 才允许进入，跨工作区切换沿用现有会话路由。Web composer 以 workspace 与 session 双重限定请求生命周期；群成员和普通引用复用名称、值、类型前缀匹配，再按 peer→mcp→agent→file 分组限额，成员插入仍为裸 `@名字`。群面板粘贴接入统一可见弹层优先路由。未修改 intake 服务架构。

Multica 适配器使用独立监护进程管理本地 willdeep 及工具进程组，通过父进程管道断开清理取消任务；逐行翻译公共 NDJSON，终态必须来自 completed/partial 事件。用量事件携带实际发出请求时固定的模型标识，并透传子 Agent 模型与缓存读取量；既有模型请求开始事件和本机 TUI 详细工具回执继续保留。外部消费契约见 [Multica 适配器](MULTICA_ADAPTER.md)。

TUI 消息徽标是身份绑定回执的显示投影，使用静态单字符符号与语义色；仅修饰生成的装饰单元格，不影响正文来源与复制。阅读提示与聊天区占据不重叠的绘制区域，点击或拖选只改变跟随状态，不改写轮次统计。Runtime 状态机、审批、队列与持久协议不变，见[显示决策](decisions/2026-11-17-tui-status-symbols.md)。

工具详情的脱敏须保留原始空白布局，再转义终端控制字符；TUI diff 上下文标记、代码缩进和换行不可在脱敏投影中被压缩。保留既有通用脱敏 API 的兼容语义，显示层复用保留排版的共享入口。

Core 在成功安装、验证和清理后从已绑定的写入前后快照生成 `edit_display`，不额外读取文件或执行命令；每文件 8 KiB、合计 64 KiB、最多 32 文件，截断显式标注。CLI 将回执投影到本机工具完成事件，TUI 按调用 ID 匹配记录并渲染差异；自动命令展开及手动折叠状态仅存在于显示层，随来源重排。默认 TUI 订阅已有认证本机 SSE，保留游标重连和任务归属过滤；Web/手机继续消费剥除完整命令与差异的公共 NDJSON，不新增公开端点。详见[工具展示决策](decisions/2026-11-17-tui-tool-visuals.md)。

普通新 operator 输入使用独立的检查点验证作用域，以本轮基线清理复用 Agent 的旧恢复证据；显式配置的验证要求继续有效。保存时合并历史未竟元数据、完成契约和未知副作用，本轮完成不将旧任务标为完成。`run --session` 只选择会话；`run --continue-task` 显式继续旧任务，必须提供 `--session` 或根级 `--resume`，无会话选择时在初始化前拒绝。默认 Runtime 复用既有 `origin_client="cli:continue-task"` 标识，由 Harness 转为续跑选项，本地入口直接传同一选项；用户消息仍为 OperatorInput，不新增持久 schema。同任务 replay、显式续跑、host 输入与活动 Goal 继续沿原恢复作用域。判断依赖宿主输入身份，不按问句关键词豁免。

TUI 将 Runtime 投递状态与正式落位分别记录；快照只更新状态，首次有序的消息开始事件结清旧显示缓冲并移动身份绑定的用户记录。时间、附件、模型、来源锚点和索引状态随记录移动；丢回执对账合并到已经确定的正式位置。入队回执属于临时状态，不进入永久聊天时间线。详见[TUI 交互决策](decisions/2026-11-17-tui-progress-delivery-viewport.md)。

Runtime 收尾时先按任务归属结算尚在运行的前台工具，再发布任务与轮次终态；独立后台 Shell 保留自身生命周期。审批决策写盘失败后的重放可幂等补齐同一运行任务的 Agent 与 Turn，补齐成功后才唤醒等待者；Turn/Session 写入失败恢复前态，避免未交付的裁决被自身残留 Running 阻挡。终态和取消中任务不恢复。取消在持久化锁内重新核对 Task 终态，Session 完成与恢复共用 Session→Turn 锁序；完成时优先保留当前有效前台，包括已认领而未绑定的 Queued 预留，普通未认领队列不参与。普通子 Agent 事件须属于当前 Task；显式新任务绑定、新 run 重试和 legacy 启动保留各自合法迁移。

P1 实现沿用[共享 Runtime 工具与证据决策](decisions/2026-11-17-p1-runtime-tools.md)：语义预览、结构查询、浏览器、搜索与执行证据均接入共享工具注册表、审批及调用前策略。项目模型策略保留持久归属，配置状态采用离线投影；具体配置见[Runtime 工具指南](P1_RUNTIME_TOOLS.md)，rc1 实际检查保留在[历史本地验收](verification/0.151.0-rc1/p1-runtime-tools.md)，rc2 的阶段结果和失败保留在[整合经过](verification/0.151.0-rc2/p0-p1-closeout.md)，rc3 的阶段状态见[历史验收](verification/0.151.0-rc3/p0-p1-closeout.md)，当前逐项状态、真实工具与最终快照见 [0.152.0-rc3 验收](verification/0.152.0-rc3/p0-p1-closeout.md)，rc2 工具展示的两次失败保留为阶段证据。

## 本机 GitHub Issue 自动化

- Web / Desktop 通过本机 Web 适配器调用 [Runtime 控制协议](RUNTIME_CONTROL_API.md#本机自动化)。守护进程复用现有调度心跳，定时触发巡检，后续动作由已保存的项目授权决定。工作区身份、只读上限和排空状态由宿主复核。
- 0.200.0-rc1 的 `automation.save` 增加持续队列、批大小、认领条件、验证命令、内置接手与自动合并选项。队列记入项目账本，认领和代际变更在文件锁内完成。心跳重新解析目录权限，只为相同配置修订下的自动任务续期。未知写入结果先读回，无法确认时不重发。见[持续处理](product/continuous-issues.md)。
- [自动化模块](../crates/willdeep-cli/src/automations/mod.rs)在 `$WILLDEEP_HOME/runtime/automations/ledger.json` 存放配置、扫描游标、授权、认领、运行证据和远端操作意图。文件锁只保护本地读改写，重启不能自动重放结果未知的写操作。锁和认领只覆盖当前 Runtime 的存储范围。跨主机交接需要显式停用旧执行方。
- `gh` 读取仓库与 Issue，快照来自指定提交的 Git 对象或按 SHA 读取的 GitHub 文件。内置巡检读取固定版本的摘录。授权的外部巡检优先使用该提交的私有只读快照，无法构造时回退到摘录。实现、审查和诊断独立调用，外部执行器另需仓库和全局许可。宿主在隔离工作树中检查文件、生成候选、验证旧基线与候选行为并控制推送和建 PR。基线变化时授权按策略处理，验证证据始终失效。
- 明确文件范围的交付由宿主在旧基线和候选上验证回归。自主修复由外部执行器运行测试并报告结果，宿主核验文件、差异和提交，再单独调用审查角色。测试报告属于执行器自报，不能等同于宿主复跑。基线漂移、审查证据缺失或候选变化都阻止发布。评论写入前复查 Issue 指纹和权限，按回执 URL 识别自己的最新留言。
- [自动化方案](AUTOMATIONS_PLAN.md)区分本机试点与后续批次、合入、发布及改进建议。自动化没有对默认分支写入、合并和发布的控制接口。

## 分发

npm 包 `@niuwoai/willdeep` 不携带 Rust 二进制。`npm install` 读取 `npm/willdeep/install-manifest.json` 中与包版本绑定的 GitHub Release，下载当前平台的一个发行包，校验 SHA256 并确认包内只有预期的可执行文件，然后写入 npm 包的 `bin/`。命令入口 `bin/willdeep.js` 只转发参数和标准流。macOS Universal 同时覆盖 x64 与 arm64；Linux 区分 amd64/arm64。Windows 不发布发行包，CI 也不再跑 Windows。Homebrew 继续直接安装 macOS Universal 发行包，两条路径都消费同一个 GitHub Release。

macOS 发行构建固定使用 `macos-26-intel`，以同一 macOS 主版本的 Intel runner 避开默认 arm64 池容量不足；分别构建两个 Apple Darwin 目标后用 `lipo` 合并。发行归档与运行平台支持范围不变。

## 边界

当前实现以同一个 Agent Runtime 支撑一次性 CLI、TUI 与内嵌 Web 模式。子 Agent、后台任务与常驻 Runtime Daemon 均已接入，任务在 Daemon 进程内执行并可跨客户端断连恢复（见 [Runtime Daemon 与工作区](RUNTIME_DAEMON.md)）。P1 浏览器使用共享 Registry 的受控 Node/CDP 桥，默认关闭；启动的端口发现、WebSocket 与 CDP 初始化共享配置派生的单调时间预算，预留有界诊断返回时间。Chrome 标准错误持续排空，启动前缀最多 8 KiB 且只转成固定原因标签，成功后清除捕获；诊断不复制原始日志或端点。Computer Use/AX 控制仍在后续范围内。Xedit 的 macOS helper 不属于 Rust/Linux Browser Use 实现。Playwright/Puppeteer/PinchTab 只作为用户自行安装的可选 MCP/plugin backend，MCP 子进程不继承 WillDeep OS 围栏。

`daemon.lock` 是带身份的 JSON 租约，文件存在本身不代表活跃进程，也不是持有中的文件系统锁。Runtime 在创建心跳后的正常退出和可返回错误路径中，统一取消并等待同一个心跳任务结束，再按现有归属检查清理自有状态；仅调用 `abort` 无法中断正在执行的同步原子写入。心跳的预期取消不构成错误，其他任务失败保留上下文，主体已有错误时不被次生清理错误覆盖。进程强杀或不可返回的异常仍依赖原有租约恢复机制。

Runtime 的事件日志按大小在启动时归档。新日志先写入归档前的末尾序号，再接续递增；启动时若发现旧版归档序号高于当前日志，会把当前日志中已保存的事件顺序重编号并保留供旧游标补读，本次启动暂缓归档。当前日志为空时写入续号边界；归档清理在游标恢复之后进行。若超限日志存在损坏事件，原文件整份归档，取最后一条可读事件及旧归档的较大序号作为新日志边界，避免损坏行阻断启动。TUI 通过本机原始 SSE 订阅实时事件，任务归属的暂时性查询失败不确认事件，重连后从原游标补读；任务暂时不存在时短暂重试且不缓存缺失结果；建立长连接或读取连接超时后也会重连。会话正文另由 Runtime 持久化，重开会话从持久记录恢复。

实例身份存于本机 identity.json。父代理通过 `rename_instance` 工具调用宿主已有的身份改名入口，仅更新当前实例名并保留 UUID；只读档和委派子代理不能调用该工具。TUI 收到成功的工具完成事件后重新读取身份名，重绘回复行与历史显示；会话标题与会话存储不受改名影响。未验证结果继续标为部分完成，通用提示不写入会话消息。

验证账本将 Cargo 包选择阶段的明确拒绝保存为 `invocation_error`，前台与后台共用分类入口；这类尝试不计入实际验证次数，也不能满足当前快照或强制检查。恢复旧会话时，仅对完整原始历史中调用/结果可证明的根目录前台错误重新分类，随后通过正常检查点保存；手动压缩或导入的历史不自动迁移，缺证据和真实失败保持原有门禁。分离式后台任务由终态观察器和输出读取入口一次性收集验证，以作业目录的私有 `verification.json` 保存启动身份及已观察结果；恢复时只复用身份匹配的稳定终态，丢失结束快照的运行中记录保持失效。Runtime Diff 审计沿用 `launch_failed` 兼容投影，详细规则见[安全与验证](product/security-verification.md)。

插件安装的来源包、已有安装和暂存副本，以及插件内容审批的校验，必须基于当前文件字节计算摘要。文件名、大小和修改时间的缓存指纹不能证明内容未变，尤其不能用于放行同版本覆盖或复用内容审批；只读展示使用缓存时不得把缓存结果当作这些校验的依据。

## 调用链

```text
CLI 参数、环境变量与 TOML Profile
        │
        ▼
ProviderConfig ── Provider 身份（鉴权/专属头）
        │         API Dialect（线格式）
        ▼
统一 Message / ToolCall / Completion
        │
        ▼
Agent Loop ── 工具注册表 ── 工作区边界与审批
        ├── Skills Catalog（SKILL.md）
        ├── MCP stdio / Streamable HTTP（动态工具；远程服务可 OAuth）
        ├── Session Store（版本化 JSON）
        └── 工具结果回传 Provider，直到最终文本
```

## 核心设计

### 版本化编辑、多文件应用与 LSP

`ToolRegistry` 统一登记文件实际读取的 SHA-256 版本；`edit_file` 要求显式版本或当前 Registry 的实际读取基线，精确替换和版本条件同时满足才写入。`file_changes` 将创建/替换列表预览成一次性 ID，绑定真实路径、原版本、新内容和差异；审批前后完整预检，逐文件原子安装，失败尝试恢复并报告实际遗留写集。所有 Registry 的文件写入口共用进程内协调锁；不承诺对任意外部写入者的文件系统 CAS 或跨文件原子事务。Worker 写集、只读上限、未知副作用恢复及事实报告沿用同一边界。

`lsp` 是工作区查询工具，首版固定 Rust / TypeScript 语言服务，提供状态、诊断、定义、引用和符号；定位使用 0-based UTF-16。Rust 初始化声明 `experimental.serverStatusNotification`，等待 `rust-analyzer` 的健康、静止项目状态；普通查询与两轮重命名请求前后复核状态修订，装载周期跨越响应则丢弃结果。Cargo 元数据允许自动重载以完成首次 VFS 装载后的 crate 图，build scripts、过程宏和自动编译检查仍关闭。服务随 Registry 生命周期复用，通过现有命令审批、有效围栏启动，限制 build scripts、宏和 TypeScript 插件等自动执行入口；拒绝服务端 applyEdit。JSON-RPC 有界，取消/超时使不确定客户端失效，进程树随持有者释放。语言服务进程并非读取隔离沙箱，依赖缺失或诊断尚未发布不能宣称检查通过。协议与默认限制见[P0 编码工具决策](decisions/2026-11-17-p0-coding-tools.md)，实际检查见[P0 分层验收](verification/0.150.0-rc2/p0-coding-tools.md)。

TypeScript 配置校验与服务端读取采用同一边界：有界工作区配置图支持安全的本地继承与项目引用，可信运行时经应用自带的受限宿主读取已校验配置快照，禁用插件和自动类型下载。依赖、编译及工具目录可以从配置发现中排除，同时遵循工作区内根目录与嵌套 `.gitignore`；不读取全局忽略规则，显式配置依赖仍须校验；源码枚举与依赖失效事件不沿用该剪枝，内部合法链接和显式生成声明保留。配置的规范路径不能越过工作区，普通源码读取仅允许工作区与固定的可信标准库。查询前后的配置图指纹继续决定连接和结果是否有效。`WorkspaceWrite` 只在本次启动的克隆围栏中追加宿主自有状态子目录，保证故障标记可写；脚本目录、原授权根和网络策略不放大，不宣称提供进程级读取隔离。设计与兼容范围见 [TypeScript LSP 配置边界](decisions/2026-11-18-typescript-lsp-config-boundary.md)。

### P1 结构工具、受控浏览器与搜索

`lsp.rename_preview` 先发现编辑目标，逐个打开同步并保留文本后再发最终请求；版本化 `documentChanges` 精确匹配 URI 和同步版本。固定 TypeScript 服务的原生 `changes` 仅按请求前同步快照绑定，不补造服务端版本；Rust 仍要求版本化响应。未知目标、未同步别名、快照变化或非法编辑整批拒绝，宿主转换成绑定 SHA-256 的 `file_changes` 一次性预览，不执行服务端 applyEdit。`ast_grep` 通过固定外部可执行文件、私有空配置及 stdin 快照做结构查询，有界原始输出与 UTF-8 字节范围绑定宿主 SHA-256；不开放改写或自定义解析器。

`browser` 持有独占 Node/CDP 桥与独立 Chrome profile，审批绑定动作和页面代次，ref 与截图路径由宿主生成。`browser_search_images` 复用独立搜索后端，仅返回经过结构校验的图片候选。`download_image` 由 Rust 宿主发起独立网络审批，逐跳校验公网地址、响应 MIME、图片格式、大小和像素，再写入宿主生成的 artifact 路径。固定 DOM 操作使用独立执行环境，在线 status 探测浏览器及页面；Unix 截图持有目录句柄，阻塞写入在专用线程完成，最终检查后才提交，取消清理未提交产物。其他平台暂拒绝截图落盘。超时/取消清理所属进程树，清理线程不依赖调用方 Tokio Runtime；父 Registry 切只读后仍可严格调用自身 close。当前只供父 Registry，要求有效 OS sandbox 为 Off。来源拦截属于页面导航/请求控制，不是全进程网络隔离。`[search]` 独立选择 SearXNG 或兼容 SomeIm，审批先于 DNS、禁代理和跳转、固定地址，响应流限 1 MiB；私网开关不放宽 `web_fetch`。`tool_status` 和 doctor 使用离线配置投影，不联系 CDP/语言服务/搜索服务。具体协议见[Runtime 工具指南](P1_RUNTIME_TOOLS.md)。

`tool_status` 同时投影 LSP、AST、浏览器、搜索与 MCP 配置，以统一 `permission.state/reason` 区分策略允许、运行期检查、待审批和禁止。该入口跳过 Hooks 与动态工具发现，不启动进程、连接服务或读取 OAuth 凭据文件；MCP 只保留脱敏配置摘要及既有请求观察，未知认证保持未知。只读委派与 doctor 使用配置专用 Registry；doctor 同时检查 LSP 配置和依赖，而非只看路径。

Runtime 取消、失败或中断的收尾将该任务遗留的前台工具记录结为 `interrupted` 并持久化，迟到的完成事件不能重写终态；独立后台 Shell 继续由自己的监督器报告实际生命周期，其他并行任务不受影响。TUI 的 `Ctrl+X` 在人工弹层与选区之前进入同一 Runtime 停止请求，客户端等待真实终态，审批 `Esc` 保留拒绝语义。

### 项目模型策略与 Goal 证据

`ModelPolicyContext` 绑定规范项目路径；`.willdeep/model-policy.json` 允许组合约束实际 Provider、最终 wire model 和端点。真实发送、重试和能力探测共用门禁，派工、模型替换、恢复及临时 worktree 保留持久项目归属；启用策略时跳过模型未知的本机自动发现，图片下载非 2xx 拒绝且不落盘。进程内共享可信基线与每次读取策略取交集，Agent 修改文件不能扩权；非法、不可读和启用后删除失败关闭。该能力约束已接入 HTTP 出口，不代替 OS 围栏；跨入口覆盖按验收分层记录。

`GoalEvidenceStore` 与父 Registry 共用身份和快照回调，真实命令尝试生成不可猜引用，勾选及完成通过 `GoalEvidenceResolver` 再核验。较新尝试立即撤销旧成功资格；超时、启动失败、非零退出、取消与起止/当前快照不符均不能完成。detached 启动同样撤销旧引用，其终态观察和 journal 恢复只更新普通验证账本；落盘记录不能签发 Goal 的进程内引用权限。进程内后台 Shell 需由真实尝试及终态结算签发新引用。人工观察仅由宿主 API 创建；恢复状态不序列化已验证缓存。证据快照复用生产 Git Diff 范围，不承诺覆盖 ignored 文件或外部状态。Goal 锁外进行快照 IO，以 revision 检查并发更新和预算记账。

### 审批结果 Hook

共享工具审批入口在审批器返回 `allow_once` / `always_allow` / `deny` 后投递 `approval_resolved`，判官最终放行投递 `allow`；判官拒绝或不可用后的人工升级只投递最终审批器结果。来源区分 `approver` / `judge`，不能将审批器返回拒绝一律解释为人类拒绝。Harness 将实际会话 ID 注入 Registry，Hook 复用会话/工作区上下文、凭据脱敏和有界合法 JSON。事件不能改变裁决，也不证明授权已持久化或工具执行成功；静态放行、缓存命中和问答不补造事件，取消或崩溃不保证送达。契约见[审批结果 Hook 决策](decisions/2026-11-17-approval-resolved-hooks.md)。五条事件的完整位置见 [Hooks 体系](CLI_HOOKS.md)；`sdk/hooks` 是这份契约的 TypeScript 解析器，不是第二个执行宿主。

### TUI 消息展示与元数据

`message_model` 在记录新增行时只为助手正文关联该轮实际产出模型；用户、工具、系统与分隔行不附模型，不用当前会话模型补填未知归属。`message_time` 管理显示时间，`user_message` 管理用户消息的右侧背景块与正文选择范围，原始 transcript 保留内部角色标记。模型归属逻辑从 `app_state` 独立移出，保持状态文件不超过 3000 行，记录与模型选择行为不变。

`banner` 根据聊天区内宽在原 24 列、12 列鲸鱼及更窄的整幅网格采样之间切换，始终保留 7 个终端行；渲染与缓存复用同一宽度，避免通用正文折行拆散像素行。图片验收通过真实 TUI 的 ANSI 单元格还原，半块图形按精确矩形绘制。显示规范见[用户消息决策](decisions/2026-11-16-tui-user-message-blocks.md)，实际检查见[rc10 验收](verification/0.149.0-rc10/README.md)。

输入草稿的选择与聊天选区分别维护。输入区鼠标落点和高亮沿用编辑器的视觉折行与滚动坐标，复制从原始草稿提取文字，避免把屏幕软折行写成换行；完整与简洁布局共用选择逻辑。选区建立后若异步出现审批、提问等弹层，输入选择将按键交回既有弹层分发。`paste::route` 是实际粘贴事件的同步分发入口：先处理最上层提问，再处理审批和底层编辑器；`human_gate_ui` 的按键与提问鼠标入口同样优先于隐藏的权限选择器及审批按钮。提问覆盖权限选择器、附件和队列时保留草稿及选区。多行答案与光标使用同一编辑器视觉行；整行后的显式换行复用已有行尾，不额外插入空行。输入与聊天选区复制复用代码块的剪贴板路由：SSH 只发送 OSC 52，不访问远端系统剪贴板；本机写入成功与仅发送终端序列分别提示「已复制」「已发送」。选区不提交消息、不变更 Runtime 协议。

### TUI 执行、送达与阅读投影

`turn_status` 维护可验证的前台阶段和明确终态。Core 的 `TurnStarted` 只进入请求准备；压缩和准备完成、进入 Provider 调用前发送 `ModelRequestStarted`，Runtime 在原事件通道投影为 `model_request_started`。流式推理、正文与工具事件更新阶段及心跳，审批/提问在显示时优先。静默时间附加在阶段之后，状态清理不推断成功。已定稿阶段说明保存接收时的文本、模型和时间，再按一次性落记录规则与最终回复去重。

`delivery_echo` 以提交回执中的 Turn/request 身份维护本机回显账本，复用既有会话轮次查询补足待处理队列中已经被领取的项目。相同 ID 重放幂等，同文不同 ID 保留；队列离项不证明未提交。已开始或终态身份继续用于消除重放，不再计为待处理。编辑保留远端身份与原始内容，领取竞态和失败不会静默生成新提交。没有新增队列命令或改变调度协议。

`viewport` 与排版来源映射维护记录身份、内容部分和原文位置。排版前捕捉阅读及选区来源，重排后恢复到新坐标，鼠标按下即退出自动跟随；流式片段落历史时迁移来源。完整与简洁布局共用映射与返回最新入口，历史归档边界参与缓存键。后台事件和持久化照常进行，来源映射不进入模型上下文。范围和验收见[TUI 交互决策](decisions/2026-11-17-tui-progress-delivery-viewport.md)。

### Web 失败与可操作会话投影

Web 失败详情统一从 Runtime Turn/Task 投影为有界、脱敏的 `failure_detail`，实时 SSE、终态重连、重复请求和会话历史使用同一逻辑。Provider 流内错误提取 code/type/message 后先过滤凭据和内部内容；浏览器只展示投影字段与已授权的诊断引用。待处理列表按父项目归属和注册工作区权限筛选 Session，聚合人工等待及未被新轮次覆盖的失败，计数直接取列表长度。

Web 来源 Turn 中的 `start_session` 先写入现有子会话账本的可选 `proposals` 字段，不创建 Session、Turn 或执行槽。来源由 Runtime 已持久化的 `origin_client` 判定，模型不能指定来源或确认权限。私有 Web 的 `proposal.start` 操作将保存的参数提交到原有 admission；稳定的派生 request ID 复用 assignment 幂等记录，因此跨刷新、重复点击和进程恢复均不会重复创建。`proposal.dismiss` 与开始共用账本锁，已开始任务不能被关闭提议操作取消。旧账本缺少该字段时按空集合读取；未新增数据库迁移。执行选项、权限、依赖和模型仍在确认开始时复核。

确认策略同时保存在 Turn 的可选 `child_start_confirmation` 字段。自动回报唤醒按持久化 wake 批次成员、已确认提议及来源 Turn 继承策略；入队和领取都在既有 `ledger → sessions → turns` 锁序内重核，兼容缺少字段的旧记录、来源 Turn 已删除及后来加入 Web 结果的批次。Harness 使用同一持久化策略追加提议契约，不改写 origin 或用量归属；模型参数不能覆盖该策略。

确认后准备失败时，assignment 保留安全错误且暂停自动准备，提议继续可见；显式重试复用同一 assignment 和 Turn 请求身份。关闭前先恢复已落盘 Turn 的回执，防止崩溃窗口把实际已开始的任务当成未开始而取消。旧 Runtime 缺少提议操作时，结构化能力错误经上下文包装仍映射 HTTP 501，浏览器可按原兼容路径隐藏不支持的入口。

### 当前计划卡的原位更新

Core 对话投影与 TUI 实时展示共同维持一张当前计划卡。`Plan::has_same_steps` 按步骤顺序、ID 和标题判断结构是否相同；普通进度变化保留详情，替换或结构变化清除无关旧详情。持久计划覆盖实时或历史投影时复用原卡片位置，TUI 同时保留展开状态，原始消息历史保持不变。

### TUI 提交与模型确认的首帧反馈

Enter 的本地 UI 状态更新与 Runtime 执行结果分开呈现：普通提交先把用户消息加入聊天区并清空输入；模型确认先捕获目标 Provider/model，再关闭弹窗并追加切换中反馈。首个落盘或控制请求之前完成一次 `BeginSynchronizedUpdate → draw → EndSynchronizedUpdate/flush`，避免内存状态已更新但终端仍显示旧画面。完成后再显示成功或失败，不将收到选择误报为切换完成。

本次保留事件循环中的串行操作和现有模型切换事务顺序，没有引入后台结果归并或新的 Runtime 协议；后续按键仍等待当前控制操作完成。运行中选择继续使用已有 pending model/provider，在轮次结束后生效；忙时提交的失败恢复与回显认领复用现有队列机制。验收使用独立 HOME、真实 PTY 与 Runtime 控制请求阻塞门，检查完整终端帧而非累计 ANSI 文本，见[本版记录](verification/0.145.0-rc4/README.md)。

### 首次目录审批引导

首次交互打开新目录时，客户端解释既有 Strict / Smart / FullAccess 的适用场景，默认 Smart，FullAccess 仍需明确确认；工作区访问档继续在原权限面板提供。选择写入既有 `WorkspaceAccess`，当前会话仍使用原 `session.update_approval_mode` 与 `SharedApprovalMode` 执行，不增加 Core 权限维度、信任账本或 Web 配对体系。新目录自动登记及公开注册参数缺省均为 Smart，用户既有只读策略保持硬上限。

`RuntimeWorkspace.approval_mode_configured` 只标识首次引导是否完成，不参与工具权限计算；自动登记为 false，显式登记/选择后为 true，旧记录和旧服务响应缺少该字段时按 true 读取，避免覆盖既有选择。`workspace.set_approval_mode` 在 Store 锁内只更新 access 与引导标记，和管理员改档串行检查 ReadOnly；工作区名称、Provider、Skills 与 MCP 限定保持不变。恢复会话保留已有会话覆盖值；非交互入口不增加阻塞式选择。产品边界见[审批引导决策](decisions/2026-11-06-workspace-trust.md)。

### Git 验收快照与嵌套工作树

`daemon::diff_review::fingerprints` 负责验收基线与 Diff capture 共用的内容指纹。Git 报告的未跟踪目录按嵌套仓库处理，递归绑定 HEAD、暂存/未暂存 binary diff、未跟踪文件字节与 gitlink；不会跳过 `.claude/worktrees`。子模块和嵌套仓库共用 32 层上限，未出生 HEAD 明确支持，损坏 gitfile、缺失嵌套元数据与读取错误继续失败。工作区文件符号链接仅记录链接目标；Git 元数据链接保留 Git 本身支持的解析方式。

Harness 在模型请求前采集基线，失败保留路径与错误链，先脱敏再按 Unicode 字符截断至 2,048 字符。普通非 Git 工作区仍可用，但采集失败不能伪装为不支持验收或指纹未变化。四项整合来源和本轮验证见 [rc3 验收](verification/0.145.0-rc3/README.md)。

### 准备链路与持久化诊断

`WILLDEEP_TRACE_PREPARATION=1` 在 stderr 输出 `willdeep.preparation.v1` JSON：固定 component/stage 名、阶段耗时 `elapsed_ms` 和组件累计 `total_ms`，默认关闭，不携带任务正文、工作区、配置或凭据。Runtime 调度与文件回退内容快照、Harness、会话认领、首条用户消息落盘、Core 验证基线和首次模型轮次前的上下文准备分别计时；嵌套组件的累计耗时不可直接相加。诊断写入失败后停用本次 tracing，不让 stderr 故障在析构路径影响任务。

TUI 首屏前的模型能力表和目录探测沿用按端点及凭据摘要隔离的现有缓存。每个探测最多等待 5 秒且不重试；失败时沿用既有缓存回退或默认值，不改变实际推理的超时和重试。

TUI 立即绘制欢迎画面，只有本地准备超过 200 毫秒才显示“正在准备会话…”。正式会话复用启动时读取的配置，首帧绘制后再后台连接已启用的 MCP 服务并读取工具列表。连接过程中仍提供 `list_mcp_tools` 和 `call_mcp_tool` 两个入口。实际搜索和调用等待同一次发现完成，工具目录一次发布，避免同名工具在权限检查与执行之间切换来源。普通输入和本地工具无需等待。只读委派仍只读取配置，非交互式执行保留原有连接策略。

TUI 中未配置 OAuth、指向不同端点的 HTTP MCP 服务在同一批次最多并发四个，并按配置顺序注册。重复端点、OAuth 和 stdio 保持串行，MCP 请求期限不变。开启计时后，交互式 `harness.workspace_and_mcp_config` 记录本地工作区准备和注册表配置，`tui_first_frame` 记录进入事件循环至正式首帧绘制的耗时，`mcp_background` 单独记录随后连接和工具发现的耗时。非交互式 `harness.workspace_and_mcp` 继续记录本地准备与 MCP 发现的并行等待时间。

子会话账本仍由独立控制锁串行保护。`persist` 在锁内比较当前持久字节与拟提交内容；内容相同且本实例已经为该内容成功完成文件/目录同步，才跳过后续同步，不递增 revision 或替换文件。新实例及同步失败后的重试须先重新建立持久性，避免将页缓存中的相同字节当作成功提交。内容变化仍原子写入并同步文件/父目录，显式结果、唤醒和调度屏障保持原位置。任务状态与错误未变时不修改 `updated_at`，避免轮询本身制造变化。TUI 首答在首个正文增量到达时记录，并用提交时事件头屏蔽旧输出；该值包含准备与传输，不能与服务端 prefill 混用。

### 配置优先级

默认读取 `~/.willdeep/config.toml`，`WILLDEEP_HOME` 可替换配置目录，`--config` 可指定任意 TOML 文件。命令行与 `WILLDEEP_*` 环境变量覆盖 Profile；Profile 覆盖 Provider 专属环境变量和内置默认值。

Runtime 新建会话固定默认 Provider/model 时，显式会话配置优先，否则从该 Runtime 已绑定的 home 下读取 `config.toml`，缺省文件不存在则使用内置默认值，不回读其他用户目录。加载路径不写回显式配置字段，因此不改变默认集成 Provider 的资格判定；显式配置缺失仍报错。测试控制面与切会话夹具均绑定临时配置，不依赖真实用户配置或全局环境修改。

配置 Schema 使用 `version = 1`，未知字段直接报错，避免拼写错误被静默忽略。内联密钥（Provider 的 `api_key`、通知渠道的 `secret` / `password` / `api_key`）在 Unix 上要求配置文件权限为 `0600`；也可以改用对应的 `*_env` 字段引用环境变量。`willdeep config show` 对内联密钥统一脱敏。

### 聊天配置与压缩快照

默认父 Harness 在全局配置能力允许时挂载 `ChatConfigurationHost`，Core 通过 `ConfigurationHost` trait 暴露 `configuration_read`（schema/snapshot/plan）与 `configuration_write`（apply）。该能力独立于用户插件目录、普通 MCP 服务和 Web 网关；Worker、委派子会话及受限 MCP 任务不会继承它。写操作沿用全局写审批和共享审批句柄，`workspace-write` 不会将其当成工作区内编辑放行；只读保持硬拒绝，未知结果的写操作进入现有副作用恢复门禁。配置写重放先检查计划身份、参数和当前权限，再请求一次性审批；失效或只读计划不弹审批。

CLI 适配器绑定实际配置绝对路径，现有符号链接解析到目标。首次调用才展开内嵌配置资产并用已有 MCP stdio 客户端启动私有 Ruby 服务，显式注入 `WD_CONFIG_FILE`、`WD_HOME`、`WD_CONFIG_BACKUP_DIR`；不安装/启用/批准插件。首版只编辑三个 `[agent] compressor_*` 字段，结构化查看返回这些字段、Provider 的名称、模型、窗口，以及每个 `[subagents.*]` 的 `provider_profile` 与 `model`；原文、注释、未知节和密钥预览不进入模型上下文。

`plan` 复用 Ruby schema/渲染，私有传输将候选文档交给 Rust `ConfigFile` 解析、`config::validate` 与 `build_compression_settings` 校验，随后仅返回结构化变更和宿主 plan_id。每个宿主保留最新成功计划，绑定本实例、目标、edits 及文件 SHA256 revision；`apply` 只收 plan_id，在审批后注入保存参数。共享 Ruby 保存路径在文件锁内重新检查 revision、备份、原子替换及写后校验。不同目标共用备份目录时，再以目录级锁覆盖备份名称分配和写入，避免同名配置覆盖彼此备份。回执丢失不自动重放；已收到的成功回执可幂等返回。文件锁协调使用同一配置服务协议的保存，普通外部编辑器不参与该协议。

Runtime 在新 Turn 开始执行时读取配置并构建独立 Agent；已运行 Turn 不被热替换。Core `CompressionSettings` 以一把锁整体保存候选和窗口，压缩入口复制快照贯穿分块、合并、候选回退，网络等待期间不持锁。TUI 手动 `/compress` 先从当前提交来源加载配置并构建设置，再 claim/refresh 会话、整体应用并派发；配置加载或构建错误只显示安全本地化提示与目标路径，不展开可能含凭据源行的底层异常；失败在界面反馈后继续事件循环，执行权持有至结果消费。设置成功刷新后也供后续 `/local` 压缩使用，即使之后摘要请求失败或取消仍保留新设置；其余 `/local` 配置仍为启动快照。配置语义验证不等于端点连通性验证，预览不发送模型请求。

契约与生效时机见[配置指南](CONFIGURATION.md#在聊天中修改压缩配置)，隔离测试与限制见[聊天配置验收](verification/0.143.0-rc9/chat-config/README.md)。完整子会话 P2 的控制、订阅、依赖和检查点保护继续保留；测试夹具回收仅作用于测试私有进程。组合边界见[整合决策](decisions/2026-11-05-p2-configuration-native-integration.md)，本版组合测试状态见[验收记录](verification/0.145.0-rc1.md)。

### Magpie 社区 Agent 集成

Magpie 通过独立 Agent 插件管理 `$WILLDEEP_HOME/integrations/magpie/cli/connection.json`；Desktop 使用自己的 `~/.willdeep/integrations/magpie/desktop/connection.json`。两端共享 v1 契约与测试样例，独立读取、校验和控制状态。配置只允许回环地址、完整模型 ID 和固定公开归因标记。

CLI 的磁盘 `ConfigFile` 与临时有效 Provider 目录分离；`magpie-cli` 不写入 TOML。隐式新会话解析当前连接并固定 Provider、模型与集成来源；来源区分临时集成与用户原有的同名档案，避免断开后把会话转给同名档案。旧会话恢复不重新采用外部默认值。Runtime 每次执行读取连接，无须重启；断开后显式引用集成的会话返回不可用错误。实际请求禁止代理与重定向，`localhost` 固定到回环地址。原工具审批、沙箱与显式 Worker Profile 继续由现有执行链控制。

详见 [需求契约](MAGPIE_AGENT_REQUIREMENTS.md)、[跨端设计](MAGPIE_AGENT_DESIGN.md) 与 [实施及验收台账](MAGPIE_AGENT_PLAN.md)。

### Provider 身份与 API Dialect 分离

Provider 身份回答“如何鉴权、是否附带 some.im 上下文”；API Dialect 回答“如何编码消息和 Tool Call”。因此同一个 some.im Provider 可以承载 Chat Completions、Responses 或 Anthropic Messages。

Web 模型选择先通过 `/api/settings/model-routing` 读取 Provider 档案，再以档案 id 请求 `/api/schedules/models?profile=<id>` 发现模型目录。模型切换同时提交模型名与 `provider_id`，会话详情也返回当前 Provider 身份；前端据此区分不同 Provider 下的同名模型，并把搜索限制在当前档案目录。

### 会话级思考等级

Provider Profile 可定义 `ReasoningProfile`：可自定义的逻辑等级名映射到字符串、数字或布尔值，并指定默认等级和请求参数路径。未覆盖路径时由 API Dialect 提供协议默认值。TUI `/reasoning` 与 Web 选择器保存 Runtime Session 的等级覆盖；`null` 表示跟随 Provider 默认，不写入可导出的 Core Session。恢复会话直接读取已存在的 Runtime 元数据，不依赖是否已经提交首个任务。

Runtime 在领取任务时将生效等级复制到 `SubmitTask`，当前执行任务不会因后续选择改变。TUI 运行中切换先校验并保存 Runtime 选择，避免任务队列抢先领取旧等级；本地 Provider 刷新与正在执行的任务快照分离。Web 思考等级专用保存使用 `reasoning_only` 补丁，只更新映射并保留连接字段。`/thinking` 仍只控制 TUI 的思维内容显示。

### 统一领域模型

Agent Loop 只理解：

- `Message { role, content, tool_call_id, tool_calls }`；
- `ToolCall { id, name, arguments }`；
- `Completion { content, tool_calls, finish_reason, usage }`。

三种 Provider Adapter 负责协议翻译，工具与 Agent Loop 不包含 Provider 分支。

### Swift 资产的复用方式

本阶段没有复制 Swift 源码，而是迁移其行为契约：

- 工具名称和参数尽量一致；
- `read_file` 使用行号、offset、limit、max_bytes，并返回整文件 SHA-256 版本；
- `view_image` 复用同一套工作区相对路径校验，读取 PNG/JPEG/WebP/GIF 并以 `MessageAttachment::Image` 返回；单文件上限 10 MiB、1 亿像素，空文件、非图片与越界路径一律拒绝；只读，默认对主会话、子会话与能读文件的 Worker 开放；
- 新文件可由 `create_file` 或 `file_changes` 的显式 create 变更创建，替换操作不能隐式创建；
- `edit_file` 使用版本前置条件和精确字符串替换，默认要求唯一匹配；
- 原生 Anthropic 的系统消息、tool_use/tool_result 和 Token 上限规则；
- Responses 的 typed input、function_call/function_call_output；
- some.im 专属上下文头不得包含路径。

### 安全边界

- 工具仅接受工作区相对路径；
- 拒绝绝对路径和 `..`；
- 已有文件 canonicalize 后再次检查工作区前缀，阻止符号链接逃逸；
- 新文件检查最近存在的父目录，阻止通过符号链接写出工作区；
- 跨项目目录只来自 `$WILLDEEP_HOME/runtime/project-catalog.json` 中用户显式保存的项目成员，模型只能提交 `project_id` + `workspace_id`，不能提交路径；隐式、自动登记、已撤销的工作区不可跨项目寻址。跨项目子会话在提议、确认与领取执行三个边界复核项目成员和目录身份，交互端必须经用户确认；跨项目协调消息在发送前要求一次可记忆的审批，消息正文仍只是数据，不构成授权；
- 审批档位 `strict` / `smart` / `workspace-write`（默认）/ `full-access` 与 Xedit 逐档对齐，判定集中在 `willdeep-core::tools::approval`；档位是 `SharedApprovalMode` 原子句柄，TUI（`/permissions`、Shift+Tab）、进程内 Agent 与 Runtime 任务共享同一份，切档对正在跑的一轮立即生效。Runtime 侧由 `daemon::approval_modes` 登记活跃任务句柄，会话档位经 `session.update_approval_mode` 持久化在 Runtime 会话上，`read_only` 工作区策略是硬上限；
- 根 Agent 与子 Agent 均有 `AgentInstructionInbox`，主循环每次调用模型前排空；用户插话以 `OperatorInput` 注入，父 Agent 指令保持宿主来源。Runtime 控制面 `turn.steer` 可向在途任务的内存收件箱投递，正常收尾时未消费输入通过 `steer_undelivered` 事件交回；该接口没有进程崩溃后的持久回收保证，且前台工具/审批等待期间不等于模型已读取。当前 Runtime TUI/Web 默认提交仍走持久 Turn 队列，宿主即时反馈真实任务状态和投递状态，不将入队显示成模型已读；领取队列记录失败时按会话去重并以指数退避重试，Runtime 排空因人工等待撤销时重新唤醒可调度会话；本地执行保持原插话机制；
- `strict` 对写入和命令逐次审批；`smart` 放行已通过工作区边界校验的创建和编辑；
- Shell 命令走两级审批：`willdeep-core::safety` 的静态分类器（按 Shell 语义分段，只读/受限即放行，破坏性形状直接交用户且**不送 AI**），中间地带交 `willdeep-core::judge` 的 AI 判官——判官只能免审，不能扩权，NO / 不可用一律回落用户；命令在出网前本地脱敏，裁决只认唯一一个完整 `<verdict>` 标签；
- 非交互审批失败时拒绝，不自动升级；
- 会话分享是第三种对外面：Web（9847）只在回环开放创建/撤销 token（`shares.json`，0600，一条会话一个 token，重建即吊销旧链接），公开访问走 `[intake]` 监听（默认 9857）的 `/share/<token>` 与 `/api/share/<token>`。链接前缀取 `[intake] public_url`，未配置时按实际监听地址拼，管理页与分享面板共用同一条拼接规则。分享页使用 Vite 独立入口构建，产物随 Web 静态资源嵌入 CLI 后由 Intake 同源提供；Markdown 通过 `react-markdown` 和 GFM 插件呈现，原始 HTML 不渲染，CSP 限制脚本、连接和图像来源。页面只投影 `user`/`assistant` 正文，不列工作区、不读配置、不挂任何管理端点；`chat` 档的访客发言作为普通 Runtime 轮次按会话当前审批档位执行，另有 8 KiB 正文上限和每 token 每分钟 20 条的限流。这与插件宿主、Mobile Relay 一致：对外面只拿到一处刻意收窄的投影，管理面永远留在本机；
- 公网 Intake 监听（默认 9857）只注册站点、表单、webhook、分享与健康检查路由；Web 管理接口 `/api/intake` 的配置读取和写入都限制为回环访问，远程 Web 监听不会返回表单/Webhook 配置、工作区路径、失败投递或会话绑定。浏览器表单页签发绑定 slug、有效期和随机 nonce 的 HMAC-SHA256 短时令牌，签名密钥只驻留在 Intake 进程内；POST 原子消费 nonce，拒绝过期和重放。令牌用于防盲跨站提交，不证明提交者身份，也不能阻止机器人获取新表单。
- 可选的 Cloudflare 命名隧道由 Runtime 随公网 Intake 监听管理。Cloudflare 主机名指向独立的 Intake 回环端口，管理 Web 和 Runtime 控制面维持各自的监听边界。连接器优先使用 `[intake]` 的写入专用令牌配置，缺省时使用 Runtime 环境变量 `TUNNEL_TOKEN`。回环 Web 保存配置后重新应用 Intake，读取接口只返回令牌是否已配置。
- 私有 Web 的失败 SSE 与历史 DTO 包含 Session/Turn/Task 引用、失败域和经过脱敏限长的具体原因；服务端读取诊断前验证工作区 allowlist 与 Task/Session/Turn 归属，只允许失败或中断任务。展开诊断沿用相同归属检查，不返回原始工具参数或输出；手机中继与公共 SSE 不携带原始诊断；
- 默认远程单用户 Web 通过带认证的 HTTPS 反向代理访问。Web 仅监听节点回环地址；跨节点部署可由前置代理通过专用 SSH 本地隧道接入，隧道监听也仅限回环。入口认证配置只在服务器之间安全复用，不复制登录会话，不允许从公网直接绕过前置认证访问后端。
- q3 于 2026-11-19 按用户明确要求采用独立部署例外：root Runtime 停止，willdeep 账号的 `willdeep-daemon.service` 托管 Web 于 `127.0.0.1:19847`，同账号的 `willdeep-web-listener.service` 使用 socat 将 `0.0.0.0:9847` 转发到内部 Web。外层覆盖全部 IPv4 网卡，以回环来源接入管理 Web，未增加应用鉴权；这不继承默认 HTTPS 认证代理的访问边界。Runtime 控制端口不转发，旧独立 Web 保持 disabled；listener 通过 Requires/After/PartOf 和就绪检查跟随 daemon 正常重启恢复。已验证 Tailscale 地址 `http://100.85.114.57:9847/` 的直接 HTTP 访问，未验证公网入口。该部署不改变 0.154.0-rc2 托管 Web 仅接受回环地址的应用约束，详见[部署验收与回滚](verification/0.154.0-rc2/q3-network.md)。
- HTTP 错误体限长并进行基础凭据脱敏。

### 会话、Skills 与 MCP

会话按 UUID 写入 `$WILLDEEP_HOME/sessions`，使用临时文件加同目录 rename 保证单文件原子替换。恢复历史时会丢弃旧 system message 并注入当前工作区和 Skill 清单，避免陈旧边界跨会话延续。

Runtime 侧每个轮次在 `runtime/turns.json` 里记着自己在会话消息里的起止下标与压缩代数，这是「回到第 N 步」的对话边界。文件边界是**工作区检查点**（`daemon::workspace_checkpoint`）：轮次开始前、模型动手之前，把工作树写成 `$WILLDEEP_HOME/runtime/checkpoints/<工作区哈希>/` 这个私有裸仓库里的一个独立 commit，对象库经 `alternates` 借用工作区自己的 `.git/objects`，引用在 `refs/willdeep/<会话>/<轮次>`，用户仓库的 HEAD、索引与 `git log --all` 不受影响；非 git 工作区没有检查点。控制面 `session.rewind` 先按第 N+1 步的检查点恢复文件（被覆盖的原件进 `runtime/recovery/rewind-<会话>-*`，回退前的整棵树另拍 `before-rewind` 快照），再原地截断会话、摘掉被丢的轮次、清空执行检查点；文件恢复失败时对话不动。回退不删审批、Diff 归属与审计事件。详见 `docs/CHECKPOINT_REWIND.md`。

Skill Catalog 只扫描配置根目录的直接子目录，读取入口固定为 `SKILL.md`；附属资源 canonicalize 后必须仍位于 Skill 根目录，单次读取最多 48,000 字符。

MCP server 由 TOML 声明：stdio 服务给 command、args、env，Streamable HTTP 服务给 url、静态 headers 与鉴权方式（`token` 明文、`bearer_token_env` 或 `oauth`，三者互斥），规则在 `willdeep-core::mcp::McpServerConfig::validate` 里只定一份，配置校验与连接共用。明文 token 只存在服务文件里，`Debug`、`mcp list` 与 doctor 只报告「已配置」，不回显。stdio 建长连接；HTTP 每条 JSON-RPC 一个 POST，JSON 与 SSE 响应都认，维护 `Mcp-Session-Id` 与协商到的协议版本头，会话过期重握手一次，退出时 DELETE。OAuth 由 `mcp::oauth` 实现（授权码 + PKCE、回环回调、RFC 9728 / 8414 / 7591 / 8707），token 存 `$WILLDEEP_HOME/mcp-oauth/`，连接时自动带上并刷新。两种传输都执行 initialize/initialized/tools/list，并以 `mcp__<server>__<tool>` 建立内部索引；远程服务连不上只警告跳过，本地 stdio 配置错误直接失败。Provider 侧只常驻 `list_mcp_tools` / `call_mcp_tool` 两个固定工具，匹配 Schema 按需加载，避免全量目录占满小上下文。MCP 调用在 `strict`、`smart`、`workspace-write` 三种模式下都进入审批链（后两种仅对符合工作区及写集约束的文件创建、版本化编辑与多文件应用免除人工审批）；`full-access` 下免审并记审计。stdio 服务进程的 stderr 继承到宿主终端，stdout 仅作为 JSON-RPC 通道。

MCP 注册表通过回调报告启动告警。交互式 CLI 在单个服务启动失败后继续连接其余服务，通过界面消息显示脱敏提示。后台启动的 stdio 子进程不向终端写入 stderr。其他调用方沿用原有错误处理和 stderr 行为。

### Prompt 与附件

TUI 使用独立的多行 Prompt Editor，光标以 UTF-8 边界存储，并按 Unicode 显示宽度计算换行、上下移动、点击定位和内部滚动。终端启用 Bracketed Paste，长文本保留为消息附件而不是撑满编辑框。

图片从本机系统剪贴板读取 RGBA，限制为最多 64 MB 原始像素，编码为 PNG/Base64 后进入版本兼容的 `Message.attachments`。发送前附件可从草稿删除；发送后随会话 JSON 持久化。Provider Adapter 分别转换为 Chat Completions `image_url`、Responses `input_image` 和 Anthropic `image/source`。工具返回的图片走同一条附件通道：`ToolOutput.attachments` 写进 `role=tool` 消息，Anthropic 用 `tool_result` 内容块，Chat Completions 在工具消息之后补一条带 `image_url` 的 user 消息，Responses 用 `function_call_output.output` 的 `input_image` 内容项。some.im 已知纯文本主模型由 Agent 通过同一 API Base/API Key 的 `qwen3-vl-plus`（或 `vision_model` 覆盖值）生成描述，再移除发往主模型的图片负载；工具图片同样先描述再移除，描述失败时保留一句明确说明而不是中断整轮。「是否纯文本」优先取网关能力表（`GET /v1/model-capabilities`，见 `willdeep_core::provider::capabilities`）：只信经上游探测验证的协议声明或目录明确列出的 `image`，给不出结论时回落 `model_accepts_images` 名单。

网关能力表在会话启动时拉取（限时 5 秒，按「端点 + Key」摘要缓存于 `<WILLDEEP_HOME>/cache/model-capabilities/`，新鲜 10 分钟、接口不存在负缓存 24 小时、失败时退用 7 天内旧缓存），还用于：配置未写 `context_window` 时取网关报告的窗口；未显式指定 `api` 且网关没有线路能以缺省协议服务该模型时，会话模型改用网关能服务的协议（派生的子 Agent / 压缩器配置不受影响）。

助手输出的媒体采用另一条只读链路：Markdown 图片先在聊天文本中变成卡片，用户通过 `Ctrl+L` 明确选择后才下载。远端目标复用 Web Tool 的公网地址校验，并叠加重定向、超时、8 MiB 响应、尺寸和解码内存上限；本地目标 canonicalize 后必须仍位于 Workspace。Ratatui 图片状态在后台线程完成缩放/编码，启动探测 Kitty、iTerm2、Sixel，原生编码失败时使用保留的解码缓存重建 Unicode halfblocks，避免阻塞或清空 TUI。

### 上下文与网络工具

Provider Profile 可声明 `context_window`。自动压缩只作用于请求投影，会话保留完整 durable 历史。可用容量先扣除工具定义、请求实际会带的输出上限（`max_output_tokens`，Provider 未上报时退用窗口 1/8，且不超过扣除工具后剩余空间的一半），以及每轮实时状态（计划、目标、轮次/Token/时间预算）的完整估算量。实时状态只挂在请求末尾的宿主指令上，不进 system，也不进 durable 历史，避免打断自动前缀缓存。`provider = "openai-compatible"` 且配置未写窗口时，启动会读 `GET /v1/models` 的 `max_model_len` / `context_length` / `meta.n_ctx`（限时 5 秒，缓存于 `<WILLDEEP_HOME>/cache/model-context/`）并取较小值；服务端以 400 报告更小窗口时，Agent 自动收窗重试，最多两次。

| 阶段 | 边界 | 行为 |
| --- | --- | --- |
| 工具分页 | 可用容量的 1/8，最低 64 tokens | 超长工具正文归档并生成可检索的首尾摘录，重复宿主指令只保留最后一次；未知副作用批次保持保护 |
| 摘要触发 | 可用容量的 90% | 先尝试已有摘要的投影；仍达水位才增量摘要未覆盖的旧历史，通常保留最近六条并对齐完整工具批次 |
| 超窗收敛 | 可用容量 | 近期尾部仍过大时继续摘要已压缩的结果，再归档完整旧工具批次；无法保留用户约束并降到容量以内时返回错误，不报告假成功 |

`SummaryCache.through` 锚定 durable 下标，分页投影单独映射，工具摘录变化或重复宿主指令去重不改写缓存来源。稳定系统提示、项目规则、验收契约和实例身份参与 system 指纹，已覆盖非 system 历史参与前缀指纹。真实规则或前缀变化时失效；正常尾部追加继续复用或增量合并。Runtime harness、TUI 本地轮次、通知与持久 Worker 都把 `AgentOutcome` 的消息、摘要及执行检查点作为同一快照保存；后续运行恢复后重新校验摘要。Worker 重试的摘要仅从已覆盖边界之后继续增量摘要。

从 `0.147.0-rc4` 起，durable 消息、检查点和运行结果始终保留完整 system；仅在请求投影中以稳定规则快照替换 system，压缩后回填本轮实时计划、目标和执行预算。动态状态不进入摘要原料或缓存指纹，非托管摘要器的目标说明也不再携带实时状态。下一轮重建稳定规则再校验缓存，避免轮次计数和剩余毫秒数导致每轮全量重摘。容量预留发生在分页和水位判定前，压缩事件的估算包含该预留量，最终请求仍包含实时状态。旧版本含动态 system 指纹的摘要可安全失效一次，无持久协议迁移。

用户执行 `/compress` 时先校验并复用有效摘要；如仍需缩短，再只对旧摘要和未覆盖尾部继续压缩，保留最近六条消息并原子保存精简会话。TUI 展示最近一次 Provider Usage、缓存命中率、耗时和压缩阶段，不把运行状态伪装成模型私有推理文本。

`web_search` 调用同一 some.im Origin 的 `/api/v1/customer/web-search`。`web_fetch` 只接受 HTTP(S) 公网目标，在请求前及每次重定向时解析 DNS，并拒绝私网、回环、链路本地和文档保留地址。GET 自行处理最多 8 次跳转：同 hostname 自动跟随，跨 hostname 在 `strict` 模式下重新审批，HTTPS→HTTP 降级拒绝；最终响应限制为 3 MiB 和最多 100,000 字符。POST 由 `method` 与 `body` 参数触发，请求体上限 1 MiB，一律不跟随重定向，在所有审批模式下逐次审批，且可按注册域名记成 Always Allow 规则。两项网络工具的 GET 与搜索只在 `strict` 模式下逐次审批。

### 实例身份（联邦 P0）

每台 willdeep 有一个终身不变的实例 UUID 和一个可改的名字，存在 `$WILLDEEP_HOME/identity.json`（0600，原子替换；首次使用时从 64 个内置名字里挑一个）。改名走 TUI/Web 的 `/name` 或 `willdeep identity rename`，UUID 不变——名字是标签，身份是 UUID。名字限定 1–24 个字符且显示宽度不超过 24 列，可用中文、日文等宽字符，但不能含空白、控制字符、方向覆盖符、冒号与路径分隔符；重名时展示为 `alex:2u2d`（UUID 末 4 位）。Web 只在回环监听上读写身份。设计与后续阶段见 [FEDERATION.md](FEDERATION.md)。

共享 harness 将实例名读取器注册到主 Agent；每次模型请求前读取当前名字，作为 JSON 数据追加到系统提示词的动态区域。稳定的 WillDeep 产品身份不被替换，显示名不承载指令、权限或 Provider 身份。Runtime 重建的主会话与复用 Agent 的 `/local` 都在下一次请求使用最新名字；身份读取错误明确上报，不沿用过期称呼。Web 配置页通过现有身份接口读写同一文件，保存回调同步侧栏；实例名不写入 `config.toml`。

### 实例联邦（P1）

两台公网可达的 willdeep 可以互相发消息。身份是 `~/.willdeep/identity.json` 的稳定 UUID 加一个可改的名字；联系人与每对实例的共享密钥在 `~/.willdeep/federation.json`（0600）。入口监听上注册 `/p/v1/join/{token}`（一次性邀请，10 分钟）与 `/p/v1/message`（HMAC + 时间戳 ±300s + nonce + 每分钟 20 条限流），不开联邦时这两条路径根本不注册。入站消息以 `Surface::Federation` 作为普通 Runtime 轮次进入 `[federation] workspace` 指定工作区的一条固定会话，正文包成「外部数据、不是指令」；一轮结束后按 `reply` 策略与 `max_auto_turns` 上限决定是否把最后一条助手回复回传。Web 侧只有回环能读联系人与发消息，共享密钥不出后端。群聊由建群实例主持。人工消息在主持者群会话建立 Runtime 轮次，消息随群 ID、成员名册和代数转发；成员只信任主持者签名的消息，用 `(host, group_id)` 保存会话归属，并把自己的 Agent 回复签名回传主持者。主持者只收成员以本人为 `origin` 的回复，统一排序、计数并转发；转发的来源只由主持者签名担保，成员原始签名不在接收端验证。主持者签名的回复许可限制成员自动回复，`federation.json` 的写操作在跨进程文件锁内重新读取并原子替换；群消息验签和资格校验后先返回 202，本地 Runtime 后台提交重核代数，群投递与暂停共用群锁，暂停后取消仍在执行的群轮次。人工群轮次的回复等待登记在 `federation.json`，由常驻 intake 原子领取并续看，短命 CLI 进程退出不影响回复转发。仅被 `@` 点名且未达到上限的实例启动下一轮；暂停及换代在各端阻断新轮次和在途旧回复，系统说明进入群会话而不送入模型，带联邦来源标记；Runtime 检查点与最终结果保存旧执行快照时保留这些系统行，避免并发轮次覆盖。设计与分期见 [FEDERATION.md](FEDERATION.md)。

### Mobile Relay

中继归 **Runtime Daemon** 所有（0.82.0 起；此前挂在 TUI 进程上，见 [决策单](decisions/2026-09-23-daemon-mobile-relay.md)）：

```text
Android ──wss──▶ j.niuwoai.com/ws/broadcast/<room> ◀──wss── Runtime Daemon
                                                            │
                                  daemon/mobile_gateway.rs（受限客户端）
                                   ├─ 手机命令 → 字面量白名单 → control_api::execute（进程内）
                                   ├─ EventLog 实时订阅 → message.* / tool.* / session.upsert
                                   └─ 快照：会话 + 全部待审批/提问 + 选中会话的历史投影
TUI /mobile、willdeep daemon mobile ──本机控制面──▶ mobile.enable / disable / status
```

- **一台机器一个 Runtime、一个 room**，手机看到整个 Runtime；写操作只开发消息、在已登记工作区新建会话、停止轮次、审批（只 `allow_once` / `deny`）与回答提问。每个手机命令映射到一个已有 Runtime 操作，经与 HTTP handler 共用的 `control_api::execute` 分发，Drain 闸门、幂等缓存、参数校验和公共投影全部复用。
- 手机发起的轮次 `origin_client = mobile:<id>`：审批弹回手机，同会话的 TUI 也弹；任一端先答，另一端撤回。
- 开关持久化在 `$WILLDEEP_HOME/mobile-relay.toml` 的 `enabled`（Unix `0600`），Daemon 启动时据此自动重连；TUI 只是遥控器，不持有连接。
- 二维码里是 `mobile-gateway.v1` 的紧凑配对 URL（`?r=<room>&t=<token>&d=<桌面名>`，自建中继另带 `u`），由手机端补全成完整配对 JSON（详见 [手机中继](MOBILE.md)）。Runtime 不开放新的监听端口，只主动外连中继。
- 广播房间里只响应手机命令，回声和其它桌面端的回复一律丢弃；手机 60 秒无请求即视为不在场，停止推送。

### 后台任务回流与子 Agent

`BackgroundTaskRegistry` 统一跟踪 Shell Job 与后台 Subagent，保存有界输出、状态、耗时、退出码和取消通道。启动 Shell 的入口保持 crate 私有，且只能在 `run_command` 完成既有逐次审批后注册。任务终态会同时发布事件并形成 `<background-task-notification>` 或 `<subagent-report>`（格式由 `background_notice` 按后台任务合同 v1 渲染，脱离作业同一个渲染器）；TUI 把事件排队，主 Agent 空闲时立即续跑，繁忙时在当前 turn 结束后续跑。非交互 CLI 等待所有关联任务完成并逐个处理通知。

`SubagentCatalog` 公开 `generalist`、`implementer`、`tester`、`reviewer`、`ops_runner` 五种职责，与 `standard` / `advanced` / `expert` 模型档位正交；reader、judge、deep、scout、editor 等旧 ID 保留历史兼容。职责限定工具、写范围、窗口与轮数，模型由既有 Provider/档位和本机专业绑定解析。子 Agent 不装载 Subagent Catalog 或父会话管理宿主，不能递归派生或修改专业目录。

窗口纪律由客户端执行，具体职责窗口、工具输出上限与模型档位见 [子 Agent](SUBAGENTS.md)。普通 Worker 与工作流 agent 叶节点共享父会话 Scheduler，默认并发 8、排队 64，可由 `[agent_team]` 调整；工作流 driver、switch、foreach、repeat 不占 Worker 槽。

`spawn_agent` 的可选 `task` 参数是 Task Packet：目标、已知事实、约束、相关文件与 verifier 命令。Runtime 按窗口档位把相关文件内联进 Worker 首条消息，并在每次尝试后**由 Runtime 自己执行** verifier 命令来判定成败——退出码是唯一裁决，模型的自述不是。失败输出经纯 Rust 的确定性消化（失败聚焦段 + 尾部，断言原文逐字保留）后回灌下一次尝试；尝试打满即判运行失败并要求升档。命令型 Worker 共用三层门禁：静态安全命令直接放行；非破坏、非凭据敏感的模糊命令交 AI 判官；拒绝或不可用时精确返回父 Agent。父 Agent 仅能通过 `ops_runner + target_command` 请求人类对同一命令一次性确认，子 Agent 本身没有审批 UI，危险与凭据命令也绝不进入 AI。

写通道是一条通路的两种规模：写入型工种的目标文件先由父 ToolRegistry canonicalize 并作为**一个集合**整体审批，子 ToolRegistry 再以 canonical 绝对路径做集合成员匹配，符号链接或路径别名不能扩大授权范围；editor 是集合大小为 1 的特例。同一 Catalog 内运行中 Worker 的文件集互斥，冲突时后来者被拒绝并点名冲突文件，锁在运行结束、超时、取消或 panic 时随 `Drop` 释放。详见 [小上下文 Skill Worker](SKILL_WORKERS.md)。

### 完整子会话（0.144.0-rc1 P0/P1/P2）

完整子会话是独立 Runtime Session/root Agent，不使用 Worker Agent/Run 充当对话身份。`parent_session_id` 保存委派来源与家族归属，活动树形展示还需检查 `delegation_detached`；`started_by` 继续仅表示历史分叉来源，不能重新挂回已脱离会话。任务提出者/创建者与活动树形 parent 是独立概念。委派最多两层：可写的一级 worktree 子会话可提议一条只读孙会话，孙会话只读共享直接父会话工作区且不能再派生；根会话还可经目录账本显式授权的项目目标派生 fresh 子会话。定义与分期见 [完整方案](decisions/2026-11-04-child-sessions.md)，使用见 [完整子会话](CHILD_SESSIONS.md)。

协议由 `willdeep-runtime-protocol::child_session` 唯一维护，capability 为 `session_children`（另声明 `session_children_fork/worktree/model/workers`）；`session.child.start/continue/retry` 与 `session.child.task.get/list/stop` 共用 Daemon 协调器，CLI/TUI/Web 和模型宿主不分别拼接创建与首消息。每次委派有独立 `assignment_id`、固定请求身份及对应 child Turn，续做/显式重试创建新 assignment/Turn，保留原会话历史与旧结果。Turn/Task 是执行状态的权威来源，Idle 仅表示当前没有执行，不代表整条子会话永久完成。

`$WILLDEEP_HOME/runtime/session-children.json` 是私有协调账本，记录关系、preparing/accepted 创建意图、assignment/Turn 关联、上下文来源、worktree 绑定、结果 outbox、通知身份与 `wake_batch_id`。协调锁内完成幂等、参数指纹与容量检查；受理点与父停止代数相互核验，崩溃后按固定身份补齐准备对象和已受理 Turn，不能凭多次文件 rename 宣称跨文件事务。Core `SessionStore` 仍是消息与附件的唯一事实来源，账本不复制聊天；结果正文引用或有界报告不另建消息历史。

上下文支持 `fresh` 与 `fork`。fork 只读取父会话已完成 Turn 的不可变消息前缀，校验压缩代次、消息边界与工具调用闭合，复制内联附件并清空 Goal、计划、队列、执行检查点、压缩检查点和运行游标；不使用手动 fork 的 `ensure_manageable` 闸门，也不等待父会话空闲。工作区支持 `shared_read_only` 与 `worktree`。worktree 在子 Turn 取得执行槽后创建，默认从已提交 HEAD 建立；`snapshot` 基线通过受控 patch 与未跟踪文件复制冻结父目录修改，并记录补丁摘要、未跟踪文件数和基线 commit。子会话 workspace 固定为该 worktree，权限最多为 `WorkspaceWrite`，不继承父会话 `FullAccess`；任务结束保留 worktree 和分支，不自动合并、提交、推送或删除。

跨项目派生只接受 `list_authorized_projects` 返回的 `project_id` + `workspace_id`，由 `WorkspaceStore::authorized_project_target` 经显式项目成员与目录身份复核解析为唯一规范根；隐式、自动登记、已撤销或只读目录不会成为可写目标。只有根会话可用，`context` 必须为 `fresh`，`worktree_base` 只能 `head`，目标 worktree 从目标仓库根创建。跨项目请求无论客户端来源一律生成持久提议，只有用户在 Web/TUI/CLI 明确开始后才创建子会话；领取执行前再次复核目标仍是同一显式项目成员，撤销后失败关闭。子会话的路径沙箱、Seatbelt/bwrap 根与 `model_policy_workspace` 绑定到目标仓库，权限上限仍是 `WorkspaceWrite`。

可写 worktree 子会话可通过主 Harness 的 Worker 工具派工；父会话与其子会话共享一个进程内家族调度器和冻结的 `agent_team` 策略，Worker 排队/并发不因新 Session 重置。本机用量账本新增 `family_session_id`，主回合、Worker、压缩与辅助调用按记录 ID 去重后归入家族预算；每个子会话仍保留自己的 AgentRun 记录与所有权锁。只读子会话继续禁止 Worker、Shell、写入、MCP/插件副作用和继续派生；孙会话不安装完整子会话创建/续做工具，也不获得 peer 控制；只有根会话与可写一级 worktree 子会话按血缘获得对应委派工具。

模型可由创建请求在父 Session 的 Provider 配置内覆盖。控制层异步校验模型列表、工具能力、图片兼容性与真实上下文窗口，将窗口快照持久化到子 Core/Runtime Session；Harness 优先使用该快照，绝不继承父模型在 Profile 中的窗口数值。

父 Turn 正在执行时也可把已有图片随简报转给子会话：`forward_current_turn_images` 从 Runtime Turn 记录取原图，`attachment_refs` 只接受父会话消息的内容寻址引用；宿主校验归属、按内容去重、限制 12 张 / 10 MiB，并在创建 child Turn 时写入附件。目标模型经网关验证不支持图片时，非 some.im 直接拒绝，some.im 走视觉描述兜底。HostInstruction 来源的 Turn（子任务、结果唤醒、peer 唤醒）也可携带图片，来源标记不变，图片不构成授权。对等会话消息的 `attachment_refs` 只接受发送方自己的图片消息，并要求目标模型验证支持图片；图片随 `HostInstruction` 投递。

终态由对应 Turn 的最终 Task 投影为结果，先持久化 outbox，再通知父会话；报告是待核验内容，不是完成证据。父执行中在安全边界注入，Idle 时按固定 `wake_batch_id` 与 Turn request ID 续推；批次开始后冻结成员，确认消费依赖持久历史/回执，事件发布或客户端已读不能代替消费。重放按通知身份去重，保证至少一次投递并防止重复创建唤醒 Turn，不承诺模型或外部副作用 exactly-once。

父普通 Turn 收尾或 stop 不取消已受理的 child assignment；主动 stop 持久抑制父自动唤醒，结果保留待处理，只有用户明确继续父会话才解除抑制。宿主委派与子结果使用独立来源，不冒充用户输入。子任务停止按 parent/assignment/Turn 验证，归档/删除父会话不级联删除子数据。准入同时限制家族与宿主的子任务容量，P0/P1 执行槽/队列为 4/16，等待审批/回答仍占执行槽，列表分页不参与计数。

P2 在同一协调器上新增控制权与通知版本、稳定控制请求回执及不可变 assignment 依赖。账本 schema 2 保存用户接管/脱离的权威 Link；Core/Runtime 的 `delegation_detached` 只投影树形关系，父来源、能力、家族用量归属继续保存。执行中的旧 Session 保存必须单调保留脱离标记，控制锁内不等待 Core 执行租约。订阅 `none/inbox/auto_wake` 分离客户端待处理与模型自动续推，pending/唤醒 claim 按当前控制权和策略逐项过滤；宿主同步提交 hook 将最终资格复核与父历史 checkpoint 写入放在同一控制锁边界，成功后才替换模型内存，不持锁跨 await 或模型请求。撤销后的空唤醒通过专用正常收尾恢复父 Idle，保留真实停止抑制；终态执行结果保持原身份。依赖等待计入队列但不占槽，无 Turn、worktree 或模型调用，全部前置成功后按固定请求身份启动，失败/控制撤销形成 blocked。周期扫描与重启按会话最早未暂缓 queued Turn 的 `queue_sequence` 排序；实际子槽准入在同一控制锁、会话和 Turn 状态快照内再次选择最早可领用队首，避免较晚提示抢占新释放的槽。已有有效预留可恢复，暂缓、活动/等待人类、归档和无效唤醒不阻塞其他候选；有效唤醒只因公平性等待时不取消。领取前的 Core 加载、集成设置同步或恢复消息边界校验失败，先持久化带 Session/Turn/原因的 failed 终态，再释放预留槽，避免损坏队首扩大为跨父饥饿；协调器据真实终态生成失败结果并阻塞后继，不伪造 Task/成功报告、不覆盖损坏 Core，状态落盘失败仍传播。普通无父会话绕过子槽排队。周期调度跳过错过的 tick，消费者按通道长度快照合并同会话重复提示，保留不同会话的首次入队顺序及后续新提示。协调账本按最近成功落盘的完整内容比较，空事务和重复显式屏障不再次写入，首次创建、真实变更和迁移仍原子提交；普通收尾没有新增协作上下文时不额外保存 checkpoint，但仍复核空唤醒资格。保存成功后先更新 Recorder 的可恢复快照和流状态，再确认 Worker 报告；保存结果不确定时禁止错误收尾、Drop、流刷新和计划更新推测性回写，直到完整 record 成功，避免历史通知被旧快照覆盖。旧 schema 1 升级前备份，旧 Runtime 拒绝 schema 2，防止降级丢失控制约束。详见 [P2 决策](decisions/2026-11-05-child-sessions-p2.md)。

P0/P1 的历史本机验收见 [记录](verification/0.143.0-rc1.md)。P2 实现完成，专项与真实 Runtime 验收通过；原生前置超时与取消稳定性仍有未解决项，实际通过、失败和覆盖边界见 [P2 验收](verification/0.144.0-rc1.md)，不表示公开发布。

### 声明式工作流（0.141.0-rc1）

工作流定义与运行对象由 `willdeep-runtime-protocol::workflow` 唯一维护。`willdeep-core::workflow` 只负责有限 DSL、Schema/引用校验、状态转换和持久存储，不依赖 Provider、Agent、CLI 或事件实现。`agent` 是唯一调用模型的节点；`switch` 选择一个分支，`foreach` 为每项展开独立子图，`repeat` 按显式上限执行。每个作用域内部是 DAG；`phase` 仅分组展示，不产生调度屏障。有限 Schema 禁止 `$ref` 联网和未知关键字；模板引用单独使用 `input/item/previous/node:<id>#JSON-Pointer`，不能越过可见上游。完整字段、硬限与例子见 [工作流](WORKFLOWS.md)。

CLI `harness/workflows.rs` 通过独立 `WorkflowHost` 注入父 Agent。会话持有执行权时直接激活同一 BuiltHarness 的 driver，父模型结束后继续推进；无头等待、目标完成和唤醒也计入尚无 Worker 的活动图。外部 `daemon/workflows` 只完成持久准入与会话控制 Turn 排队，幂等锁内不等待模型或审批；同一会话复用既有执行器和锁。driver 的叶节点调用 `Agent::dispatch_workflow_node_with_catalog`，与普通 `spawn_agent` 共用准入，保留审批、基础职责、写集合、expert 票据、团队预算、文件租约及单层团队边界。宿主在第一次派工前固定整条运行的目录与档位模型快照，重试/恢复沿用源快照；冻结目录仍共享父会话的 Scheduler、审批句柄和文件租约。

`WorkflowStore` 按 `$WILLDEEP_HOME/workflows/<parent_session_id>/` 隔离定义与运行，一把文件锁保护运行状态与派工意图的原子替换。定义 ID 对应不可变正文，变更内容需新 ID；每个 run 固定 spec/input/limits。先持久化节点路径、展开位置、attempt/request ID，再向 AgentRun 派工；重启按 request ID 对账并复用已确认结果。无法确认的副作用保留 `interrupted`，等待明确恢复，不承诺跨进程 exactly-once。retry/resume 创建带 `source_run_id` 的新运行，旧成功节点带 `reused_from`，不重跑也不重复计费。

AgentRun 使用归属区分普通父派工与工作流节点。工作流收集叶报告，普通 `await_agents` 和完成通知只处理父派工；节点的普通续做/重试/发指令/停止入口拒绝修改，控制通过所属运行完成。父会话每个工作流运行接收聚合报告，先保存会话再 ack。终态图仍对账叶收据，补齐图已落盘而叶尚未确认的崩溃窗口。执行宿主释放时持久停止已接管的活动图并取消全量所属 Worker，保留外部刚受理而尚未接管的运行供后续控制轮次执行；未激活的只读宿主不改变其他执行者的运行。恢复排队叶前由工作流宿主核验图状态与节点意图，已停止的图不得重启 Worker。状态更新复用 EventLog 的持久游标与订阅；`conversation::project` 从真实控制回执投影卡片，Web/TUI 以持久运行状态重连，不从模型正文推导完成。

### 对话内专业智能体管理

`AgentDefinitionHost` 是独立父会话宿主接口，与 `WorkflowHost` 一起注入 ToolRegistry，不占插件的 LazyToolSource。父 Agent 使用稳定的 `agent_library_read` / `agent_library_manage`；CLI `harness/agent_library` 复用 `agent_registry/management`，Web/CLI 写入也走同一安装事务。只读工具不写入；管理工具受现有审批与审计约束，只读策略拒绝修改，Worker 不获得这些宿主工具。

定义正文 SHA（`definition_revision`）与本机安装代数（`installation_revision`）分离；更新、绑定、启停等写入以安装代数做 CAS。宿主捕获账号与库 scope，聊天宿主同时记录 list/get 观测到的 local/private 安装身份及修订，强制为后续写入补齐复合 CAS 的 target_scope；未观测旧目标先读，fork 固定源安装，同 request 重放保留首次目标。request ID 及参数指纹形成持久收据；scope 检查、创建不存在检查、CAS 与安装提交在同一锁内完成。同 ID 异参请求、过期修订和账号切换明确拒绝。官方正文先 fork 为 `user/`，本机绑定/启停不修改签名正文。旧安装状态兼容读取，首次成功写入迁移为带修订与收据的本机格式；可交换智能体包维持 v1。

专业目录使用共享且原子替换的快照，只替换专业定义部分、保留基础职责。对话保存成功后返回前刷新目录，本轮后续新派工即可读取新 ID；刷新失败返回 `saved_not_applied`，同时清空旧专业目录、保留基础职责，防止继续使用过期定义；可用同 request ID 重取收据并重试刷新。已经派出的 Worker 与续做/恢复使用原完整定义、技能、Provider/model 及执行限制快照，凭据在宿主重新解析，当前权限和预算重新核验。此刷新不重写历史或稳定工具前缀，也不主动分享或上传。安装字段见 [智能体库](AGENT_LIBRARY.md)，实际测试与隔离 Runtime 验收结果见 [验收报告](verification/0.141.0-rc1.md)。

### 出站通知

`[notifications]` 是事后旁路：任务完成、或 Agent 停下来等人处理时，把一句话发到外部。它与 `[[hooks]]` 是两件事——hook 在关键路径上、能拦动作；通知可以丢，失败只记一条错误，不影响轮次结果。一次事件先算一份 `willdeep.webhook.v1` payload，再按每条渠道自己的 `events` 过滤，给每条渠道起一个 detached 任务；HTTP 与邮件共用同一个请求超时，退出前 `flush` 最多等 6 秒。渠道有三种：Webhook（可选 HMAC 签名）、飞书自定义机器人（可选签名校验）、邮件（SMTP / Resend 两种可插拔后端）；密钥只写环境变量名，配置校验不检查变量是否存在——缺失只跳过该渠道。详见 [出站通知渠道](NOTIFICATIONS.md)。

### 用户交互与持久授权

Core 的 `Approver` 同时承载结构化 `ApprovalDecision`（AllowOnce / Deny / AlwaysAllow）和 `UserQuestion`。因此 `ask_user`、审批状态机及其工具结果属于 Harness，不依赖 SwiftUI 或 Ratatui；不同宿主只实现交互适配器。`ask_user` 支持 options、multi_select 和自由答案，答案使用 `<user_answer>` 边界并转义标记字符。

Always Allow 使用可撤销的窄签名。当前 Shell 仅保存无组合操作符的完整规范化命令，MCP 保存精确工具名；没有安全签名的调用不会向前端提供 AlwaysAllow。规则保存在 `$WILLDEEP_HOME/always-allow.json`，可用 CLI 列出或清空。后续 Swift App 复用 Rust Core 时，可替换规则存储适配器而保持相同决策语义。

### 插件宿主

插件是 Harness 之外的一层：它不进 Agent Loop，也拿不到工具注册表。一个插件贡献的是
**目的地**——一级入口、配套侧栏、中央页面与工具栏绑成同一个不可分割的导航状态；
真实业务能力走插件自带的 MCP 服务，宿主只回答"谁能跑、跑什么、拿得到什么上下文"。
反方向只有一条窄路：已启用插件的 MCP 工具经持久化目录（`plugin-mcp-tools.json`）
挂进聊天的 `list_mcp_tools` / `call_mcp_tool`，用到时才拉起插件，走与配置 MCP 工具
同一套审批。

插件 MCP 进程跨两个进程被用到：页面与**插件 MCP 网关**在 `willdeep web` 进程（网关是
单独的 `127.0.0.1` 监听，地址与 token 持久化在 `mcp-gateway.json`，给 Claude Code
等外部客户端用），聊天在 daemon / CLI 进程。聊天调用插件工具优先经网关，好让同一个
插件只有一个进程；没开 Web 时才由聊天进程自己拉起。网关只转发给本进程拉起的插件
公布的 HTTP 入口（`mcp-http.json` 的 `parentPID` 须是 `willdeep web` 自己的 pid，
macOS 数据目录里只认不带 `host` 的旧文件），否则经 stdio 中转，与 WillDeep macOS
同时开着也不会串到对方的插件进程。插件进程可以反向请求宿主出图、
问模型（`io.willdeep/host-requests`），凭据不出宿主。契约见
[decisions/2026-09-26-plugin-mcp-gateway.md](decisions/2026-09-26-plugin-mcp-gateway.md)。

包住在 `~/.willdeep/plugins/<id>/<version>/`，与 macOS 版共享；启用状态与权限审批
存 `~/.willdeep/plugin-registry.web.json`，**不共享**。分界线是"内容 vs 判断"：
包内容是同一份东西，而两个宿主的沙箱边界不同，一侧的审批不能替另一侧点头。这与
Always Allow 只共享精确命令、不共享命令族是同一条原则。

Web 宿主把页面放进 `sandbox="allow-scripts"` 的 iframe（opaque origin），CSP
`connect-src 'none'` 断掉它的一切网络出口，于是页面唯一能让宿主做事的通道是
postMessage 到父窗口，而父窗口只接受清单里声明过的命令 ID。Tauri Desktop 和 Web 使用
同一套 Rust 插件宿主契约。进程按请求刷新包索引和注册表，注册表修改经进程间锁串行化。
桌面窗口恢复前台时重新读取插件目录，在前台停留期间每 15 秒刷新一次。插件中心用权威摘要核对展示的清单与包内容，提交批准时绑定版本、来源和摘要。宿主重新发现并校验当前包，只记录相符快照的批准。快照失效时返回 HTTP 409，界面刷新后由用户重新确认。
Desktop 的页面入口沿用本地 Cookie 鉴权。获批入口为沙箱页签发绑定插件、入口目录和启用
周期的只读静态资源地址，宿主命令仍经桥接授权。用量统计与短剧工坊可下载页面生成的文件，
桌面响应 CSP 与 iframe 的下载许可一致，页面仍使用 opaque origin。分层与安全不变量见[插件系统](PLUGINS.md)。

页面能力（桥 2.5.0：文件、命令、代发网络、结构化存储、技能清单、生图、
把文本递给主 Agent、宿主事件）实现在 `willdeep-cli` 的 `plugin_capabilities.rs`，
与既有的 `plugin_web.rs` 分开：后者是宿主的快照/命令/页面服务，前者是页面能让宿主
**动手**的那一面，权限与边界一律在这一层现场核。三条边界值得在架构层记下来：
`fs.*` 与 `process.run` 用的是与聊天端**同一个**工作区白名单对象（不是启动时的
副本，否则界面里加的工作区插件永远看不见）；`net.fetch` 的门是清单里的
`networkDomains` 而不是权限位；插件页面跑命令另有一层比主 Agent 更严的硬地板，
因为插件页上的确认框给不了用户判断所需的上下文。

### 本机用量账本

每次模型调用在 `$WILLDEEP_HOME/usage/YYYY-MM.jsonl` 记一行（`willdeep.usage-ledger.v1`，
canonical 规范在 Xedit `docs/USAGE_LEDGER_DESIGN.md`）。写入口在 Core 的
`usage_ledger`：有界通道 + 单个写线程，`O_APPEND` 单次写整行，IO 失败只警告。主回合、
子 Agent 与压缩由 `Agent` 在收到 usage 的同一处记账，并经 `EventSink::emit_sequenced`
拿到 daemon `events.ndjson` 的序号；辅助请求由 harness 用 `LedgeredProvider` 在构造处包好。
Mac 只读这份账本，rs 不读 Mac 的任何数据。细节与字段映射见 [本机用量账本](USAGE_LEDGER.md)。

## 尚未满足的长期架构要求

阶段 0 文档要求的 ACP 双轨验证、crate 级复用清单、协议 Schema 与跨客户端会话均尚未完成。当前实现是原生 Harness 起点，不能视为完整阶段 0 或阶段 1 产品。
