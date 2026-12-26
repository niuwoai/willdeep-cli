# CLI 参考

WillDeep 的命令树由 Clap 定义，补全脚本和 man page 从同一棵树生成。本文覆盖日常使用的命令；Runtime 内部操作见 [Runtime Daemon](RUNTIME_DAEMON.md)。

只读任务自动派工：没有共享 `runtime-parameters.json` 时 CLI 默认开启，`[agent] auto_dispatch_read_only = false` 可显式关闭；`config runtime --init` 按共享 v1 默认写入 `false`，避免创建共享文件时改变 Xedit 的首字延迟保护；显式写入 `true` 才会在两端开启。需同时启用 `small_model_routing` 才会自动创建子 Agent。仅高置信度只读请求自动下发，写入任务仍按任务包与原权限执行。完全访问模式下 `kill_job` 取消当前会话自己的 Job 无需审批，跨会话和无主 Job 保留审批。root 的侧栏与详情显示本轮任务时长，缺少开始时间时明确提示未知，不回退到 Agent 创建时间。

```text
willdeep [OPTIONS] [PROMPT]... [COMMAND]
```

## 顶层子命令

| 命令 | 用途 |
|---|---|
| `run` | 执行一次非交互 Coding Agent 轮次 |
| `map` | 在本地从报错、符号或源码位置追踪相关定义、调用和测试 |
| `external` | 查询或显式调用已验证的外部 CLI 执行器 |
| `web` | 未运行时启动 Runtime Web App，并打开浏览器 |
| `qr` | 开启手机中继并直接显示配对二维码 |
| `identity` | 查看或修改这台实例的名字；UUID 与文件位置见 [FEDERATION.md](FEDERATION.md) |
| `fed` | 与其他 willdeep 实例配对、列出联系人、发消息；见 [FEDERATION.md](FEDERATION.md) |
| `session` | 查询或停止持久 Runtime Session |
| `config` | 创建、校验或脱敏查看 TOML 配置 |
| `daemon` | 管理持久本地 Runtime Daemon |
| `api` | 用 JSON 请求信封调用一个稳定 Runtime 操作 |
| `attach` | 附着到持久 Runtime 事件流 |
| `detach` | 确认当前客户端可以断开而不停止 Runtime |
| `event` | 查看运行时事件内核：来了什么、哪些还等着人 |
| `job` | 查看脱离父进程的后台作业：跑完没有、退出码、输出 |
| `audit` | 导出一个会话（或一个工作区一段时间）的审计报告：审批放行、人工裁决、hook 拦截、验证证据、改动归属与回滚 |
| `usage` | 维护本机用量账本：`usage backfill [--dry-run]` 从 daemon 事件日志回填账本上线前的用量，见 [USAGE_LEDGER.md](USAGE_LEDGER.md) |
| `mcp` | 查看配置里的 MCP 服务、给远程服务做 OAuth 登录 / 登出、连上去列工具 |
| `provider` | 增删查本地 Provider 档案：`add` / `list` / `remove` |
| `handoff` | 接住 WillDeep for macOS 用 `/handoff` 推来的会话：列出、接手续跑、轮询等待 |
| `integrations` | 查看和管理可选外部集成 |
| `plugin` | 安装、批准、启停与卸载插件（包与 macOS 版共享） |
| `doctor` | 不联系 Provider 的本地就绪诊断 |
| `completions` | 生成 Shell 补全脚本 |
| `man` | 输出 roff man page |

`willdeep web` 复用已运行的 Runtime Web App；如果服务未运行，则在当前工作区启动。监听地址按 `--listen`、已启用的 Runtime Web（`webapp-service.json`）、`[web] listen`、`127.0.0.1:9847` 依次取，且只接受回环。每次执行都会尝试打开浏览器并打印地址。服务已在跑时改 `[web] listen` 不会换端口，要先停掉再启动。`willdeep qr` 会启用手机中继并打印配对码；二维码包含配对凭据，只应由自己的 WillDeep Mobile 扫描。

`willdeep identity` 打印实例名与 UUID；`willdeep identity rename <名字>` 改名（UUID 不变），`willdeep identity names` 列出首次运行会用的名字池。身份存于 `$WILLDEEP_HOME/identity.json`（0600），TUI 的 `/name [新名字]` 与 Web 侧栏的实例徽标是同一件事。

`willdeep fed invite|join|list|say|remove` 管理跨实例联邦：邀请是一次性链接（10 分钟），配对后 `fed say` 直接发消息；入站消息进入 `[federation] workspace` 指定的工作区，并要求 `[intake] enabled` 且配了 `public_url`。协议、限流与自动回复策略见 [FEDERATION.md](FEDERATION.md)。

TUI 中的 `/thinking [show|hide]` 控制思考内容是否显示；显示时每段思考先以可点击的 Thought 耗时摘要呈现。`[ui].show_thinking` 是初始默认值，TUI 中切换后会保存到本机偏好文件。显示设置只影响界面，不会改变模型收到的推理配置；模型推理档位仍由 Provider/API 能力决定。

## 代码定位

```sh
willdeep map '正在准备会话'
willdeep map McpRegistry::deferred_in --limit 6 --json
willdeep map -w /path/to/project src/lib.rs:42:9
```

在交互界面直接输入 `/map 正在准备会话`，不用加引号。查询在本地后台执行，结果只显示在发起查询的会话中。它不会提交模型请求或等待 MCP。独立命令 `willdeep map` 在没有配置 Provider 的目录中也可以运行。

查询区分大小写。报错或文案按原文查找，`文件:行号[:列号]` 使用工作区相对路径和从 1 开始的行号，列号只用于兼容诊断格式。对 `Type::method` 和 `object.method()` 按最后的名称匹配。结果用缩进和常见语法推断代码关系，同名函数和动态调用可能产生误报或漏报。箭头指向用于继续查找的符号。测试位置只代表关联线索，测试是否覆盖目标行为还需要阅读和执行确认。

模型可用只读工具 `search_files`，例如 `{"mode":"map","query":"McpRegistry::deferred_in","max_results":6}`。省略 `mode` 仍按原来的方式搜索。`--json` 和工具返回相同的 `hits` 数组，每项有 `kind`、`path`、`line`、`snippet`，以及能识别到的 `enclosing` 和 `via`。默认显示 12 条，最多 24 条，`more_results` 表示还有未展示的命中。

每次查询重新读取常见语言的 UTF-8 源码，遵守忽略规则，跳过隐藏文件、符号链接、二进制文件和常见构建目录。单文件上限 1 MiB，总计上限 48 MiB、12,000 个文件，扫描时间预算 5 秒。`partial` 为真表示有源码无法读取或达到了扫描上限。此时可以用 `-w` 缩小范围。普通文本、文档或配置请用默认的 `search_files` 或 `grep_files`。

## 全局选项

这些选项对大多数子命令都可用：

| 选项 | 说明 |
|---|---|
| `-c`, `--config <PATH>` | TOML 配置路径，默认 `$WILLDEEP_HOME/config.toml` 或 `~/.willdeep/config.toml` |
| `-p`, `--profile <NAME>` | 使用 TOML 中的某个 Provider Profile |
| `--api-base <URL>` | Provider API Base |
| `--api-key <KEY>` | Provider API Key，建议改用环境变量以免进入命令历史 |
| `-m`, `--model <ID>` | 模型标识 |
| `--provider <P>` | `auto` / `openai-compatible` / `some-im` / `anthropic` |
| `--api <A>` | `auto` / `chat-completions` / `responses` / `anthropic-messages` |
| `-w`, `--workspace <PATH>` | 工具可访问的工作区根目录。**缺省为当前目录** |
| `--full-auto` | 工作区内创建/编辑免审批；Shell 与 MCP 仍逐次确认 |
| `--max-turns <N>` | 模型/工具轮次上限 |
| `--max-output-tokens <N>` | Anthropic Messages 的输出 Token 上限 |
| `--language <L>` | 界面语言 `zh-CN` / `en` / `ja` |

`--config` 必须放在子命令**之前**：

```bash
willdeep --config ./config.toml config check
```

## 交互式入口

不带 Prompt 在终端启动进入 TUI：

```bash
willdeep --profile some-im --workspace .
```

相关顶层开关：

| 选项 | 说明 |
|---|---|
| `--no-tui` | 无 Prompt 时也不进入 TUI |
| `--web` | 启动内嵌浏览器 UI 与 JSON API，见 [Web 端指南](WEB_GUIDE.md) |
| `--listen <ADDR>` | Web 监听地址（`IP:PORT`，不能写 `localhost`）。省略时：`willdeep --web` 取 `[web] listen`，再取 `127.0.0.1:9847`；`willdeep web` 与 `/webapp` 还会先看已启用的 Runtime Web 地址 |
| `--web-workspace <PATH>` | Web 模式额外允许的工作区，可重复 |
| `--onboarding` | 重新运行首次设置：默认打开 WebApp / willdeep-config，也可选择 some.im 登录或终端手动配置；见 [首次配置指南](FIRST_USE_SETUP.md) |
| `--json` | 在 stdout 输出 NDJSON 事件 |
| `-r` / `-s`, `--resume` / `--session [ID\|latest]` | 恢复已保存的会话；省略值时直接加载最近更新的会话 |
| `--new-session` | 本次直接新建会话，跳过启动询问；不能与 `--resume` 同用 |
| `--session-startup <ask\|latest\|new>` | 本次覆盖交互式启动偏好；`latest` 仅选择当前工作区的历史 |

短选项一览：`-c` 配置、`-p` Profile、`-m` 模型、`-w` 工作区、`-r` 恢复会话。前四个是全局选项，子命令前后都能写。

### TUI 链接与图片

助手回复里的 Markdown 图片会显示为 `▧` 卡片。按 `Ctrl+L` 打开当前会话的链接与图片面板，使用 `↑/↓` 或滚轮选择：

- 链接按 `Enter` 或点击后交给系统默认浏览器，调用不经过 Shell；
- 图片按 `Enter` 或点击后才会加载，不会在消息出现时自动向远端发请求；
- 预览优先使用终端探测到的 Kitty、iTerm2 或 Sixel，失败或不支持时自动使用 Unicode 半块字符；预览内按 `U` 可主动切换字符模式，按 `O` 打开远程原图；
- 远程图片只允许公网 HTTP(S)，并有重定向、超时、下载大小、像素尺寸和解码内存限制；本地路径必须留在当前工作区。

## 会话与项目

不带提问直接启动时，默认询问是否继续当前工作区最近的非空 Rust 会话，显示标题和最后使用时间；默认选中继续，5 秒无操作后进入。方向键或 Tab 选择、Enter 确认，Y 继续、N 新建，也可直接点击选项。按键或鼠标操作立即停止倒计时，Esc 退出启动。无历史时直接新建，空会话和只读的 Xedit 桥接记录不参与自动选择；工作区路径按真实路径匹配，不跨工作区恢复。

使用 `willdeep config startup ask`、`willdeep config startup latest` 或 `willdeep config startup new` 保存默认方式（配置项为 `[agent] session_startup`）；不带方式执行 `willdeep config startup` 可查看当前设置。`--new-session` 和 `--session-startup` 只影响本次启动。显式恢复、命令行提问、管道输入、Web 与其他非交互调用不弹启动窗口。

继续会话会重新读取最新记录并连接原 Runtime 状态，不把历史消息当作新输入，也不因选择继续而重跑工具。显式 `-r` / `--resume latest` 仍保留原有的全局最近会话语义，与启动偏好的当前工作区范围不同。

```bash
willdeep --list-sessions
willdeep -r                                      # 直接进入最近一次会话
willdeep -s                                      # -r 的兼容别名
willdeep --resume                                # 与 willdeep -r 等价
willdeep -s 550e8400-e29b-41d4-a716-446655440000 # 按 ID 恢复指定会话
willdeep --session 550e8400-e29b-41d4-a716-446655440000 "继续"
```

macOS 上还会发现 Swift WillDeep 的 Project 与历史会话：

```bash
willdeep --list-projects
willdeep --project "项目名"
```

从 Swift 会话续聊时，结果保存为 `~/.willdeep/sessions` 下的 Rust 副本，不覆盖 Swift 原文件。
这些桥接会话也出现在 TUI 的历史面板里（标 `[Xedit]`），标题读的是 Xedit 写下的那一个。

每次成功回复会原子保存到 `$WILLDEEP_HOME/sessions/<uuid>.json`。会话标题由两级自动生成
（提交时确定性派生 + 第一轮回复后一次模型摘要），关掉写 `[agent] auto_title = false`，
详见 [会话标题](TUI_GUIDE.md#会话标题怎么来的)。

## `willdeep run` — 自动化入口

自动化脚本应使用正式的 `run` 子命令，而不是顶层 Prompt：

```bash
willdeep run "检查当前项目并总结风险"
printf '检查测试失败原因' | willdeep run --output json
willdeep run --input prompt.txt --attachment error.log --attachment screenshot.png
willdeep run --session latest --output ndjson "解释一下刚才的改动"
willdeep run --session latest --continue-task --output ndjson "继续完成原任务"
willdeep run --quiet "只用退出码报告成败"
willdeep run --local "显式使用进程内兼容 Harness"
```

| 选项 | 说明 |
|---|---|
| `--input <PATH\|->` | 从 UTF-8 文件或 stdin 读取任务 |
| `--attachment <PATH>` | 附加文本或 PNG/JPEG/WebP/GIF，可重复 |
| `--session <ID\|latest>` | 加载已有 Session，默认处理新的输入 |
| `--continue-task` | 继续原未竟任务及其验证要求；必须同时提供 `--session` 或根级 `--resume` |
| `--output <FMT>` | `text`（默认）/ `json` / `ndjson` |
| `--quiet` | 成功时不输出；错误仍走 stderr 与非零退出码 |
| `--local` | 使用旧的进程内 Harness |

`run` 默认把任务提交到持久 Runtime：Session/Turn、事件和终态可恢复，CLI 断开不会终止任务，`Ctrl+C` 只停止本次提交的精确 Turn。

加载历史与继续旧任务分开：普通 `--session` 使用新的输入范围，历史未竟状态及证据保留；`--continue-task` 恢复原验证基线、必需检查、完成契约与未知副作用门禁，已有成功写入不盲目重放。新问题完成不等于旧任务完成。该开关在默认 Runtime 和 `--local` 中一致，缺少会话选择时返回输入错误码 `2`，不根据提示词里的“继续”等文字推断。

`--api-key`、`--api-base`、Provider/API 方言和本轮限制等进程级覆盖不会写入 Runtime；使用这些覆盖时自动保留本地路径。需要持久 Runtime 时请把配置写入受保护的 TOML Profile。

### 输出与限制

`--output json` 只输出一个最终 JSON 对象；`ndjson` 输出逐行脱敏的生命周期事件，并以 `completed` 结束。

附件最多 12 个、原始内容合计 10 MiB；文本限制 20 万字符，图片支持 PNG/JPEG/WebP/GIF 并验证尺寸。

### 退出码

| 码 | 含义 |
|---|---|
| `0` | 成功 |
| `1` | 配置或内部错误 |
| `2` | 调用/输入错误（Clap 参数语法错误沿用同一码） |
| `3` | Provider 错误 |
| `4` | 等待/拒绝审批，或 Workspace 策略拒绝 |
| `5` | Harness / Tool 执行失败 |

放进 CI 流水线的做法（安装、凭据、`--local`、退出码策略、产物与审计报告）见 [CI 集成](CI_INTEGRATION.md)，样例在 `examples/ci/`。

## `willdeep external` — 显式调用外部 CLI

`willdeep external <executor>` 只返回 JSON 支持状态，不运行模型。支持查询 `hermes`、`cline`、`codex`、`claude`、`opencode`、`pi`、`agy`（别名 `antigravity`）。`codex`、`claude`、`pi`、`agy` 提供非交互 stdin 调用；`opencode` 仅支持下述 macOS 沙箱模式，其他平台返回 `unsupported`。`hermes`、`cline` 不支持 `--run`。命令不走内部 `agent.spawn`，也不继承当前会话的审批。

```bash
printf '%s' '检查当前项目的目录结构' | willdeep external codex --run --workspace .
printf '%s' '检查当前项目的目录结构' | willdeep external agy --run --agy-mode plan --workspace .
```

## `willdeep agy` — Antigravity (`agy`) 子命令与子代理配置

通过 `willdeep agy` 检查本机 `agy` 状态、列出可用模型/智能体，或把 `agy` 直接绑定为任意 WillDeep 子代理（写入 `[subagents.<role>]` 的 `external_executor = "agy"`；只读子代理角色在运行时始终强制使用 `--mode plan`）：

```bash
willdeep agy status
willdeep agy models
willdeep agy agents
willdeep agy subagent set implementer --model gemini-4-pro --mode accept-edits --effort high
willdeep agy subagent list
willdeep agy subagent unset implementer
```

任务必须由 UTF-8 标准输入提供，上限 64 KiB；`--run` 必须显式传入。默认超时 120 秒，`--timeout` 允许 1–600 秒。输出为限量 JSON 回执，含状态、退出码和脱敏后的输出；若输出含无法识别的私密内容，仍可能出现在本机回执中，请不要将回执公开。Codex 使用只读沙箱，但外部 MCP 工具未必受它约束；Claude 禁用内建工具及 MCP；Pi 用 `--offline --no-tools --no-mcp --no-extensions --no-context-files --no-approve --no-session --print` 从 stdin 接收任务，其中 `--offline` 仅阻止启动阶段自动联网，不阻止按任务请求已配置的模型。Hermes 的一次性模式会自动跳过审批，提示词只能放进进程参数；`--safe-mode` 在此路径仍可能加载用户配置与额外工具。Cline 的 stdin 契约已核实，但本机缺少平台二进制；即使关闭自动审批，继承的 Desktop 审批 IPC、插件或启动钩子仍可能绕过无 TTY 拒绝。实际调用仍依赖用户本机安装的外部 CLI。

OpenCode 支持 Apple 芯片 Mac、OpenCode **1.19.6** 和系统 `sandbox-exec`。以下命令要求在指定端口先启动自己信任的、无需真实凭据的 OpenAI 兼容服务（`http://127.0.0.1:<端口>/v1`），并把模型名替换为该服务提供的名称。无 `--run` 时只检查二进制是否在 PATH，不执行版本预检。

```bash
printf '%s' '用一句话解释什么是哈希表' |
  willdeep external opencode --run --opencode-port 11434 --opencode-model local-model
```

此模式只处理文本，不访问 `--workspace` 或用户的 OpenCode 配置，不加载项目工具、插件或 MCP。正常结束、超时或取消后会清理临时配置、会话、缓存和工作目录；若进程被系统强制终止，私有临时文件可能残留。沙箱不可用或版本不匹配时拒绝执行，不降级。系统沙箱拒绝子进程执行，网络只放行指定的回环端口；回环服务不在沙箱内，仍可读取提示词或自行转发。不要将提示词交给不可信的本机服务。

## `willdeep session` — 会话查询与停止

常用 Session 操作不必记住 `daemon` 下的内部命令：

```bash
willdeep session list
willdeep session get <SESSION_ID>
willdeep session turns <SESSION_ID>
willdeep session stop <SESSION_ID>
```

`session stop` 读取目标 Session 当前明确绑定的 active/queued Turn，再以新的幂等 Request ID 请求停止。空闲 Session 会直接报错，不会猜测或停止其他 Session 的任务。

## `willdeep config` — 配置管理

```bash
willdeep config init
willdeep config check
willdeep config show
```

- `init` 使用私有权限创建示例文件，且不会覆盖已有配置；
- `check` 解析并严格校验生效配置；
- `show` 打印校验后的配置，内联 `api_key` 替换为 `[REDACTED]`。

详见 [配置指南](CONFIGURATION.md)。

## `willdeep api` — 稳定 Runtime 操作

```bash
willdeep api session.list --ndjson
willdeep api event.stream --params-file events.json --ndjson
```

| 选项 | 说明 |
|---|---|
| `--params-file <PATH\|->` | JSON 对象文件或 stdin，省略则为空对象 |
| `--request-id <ID>` | 客户端生成的稳定 Request ID，省略则生成 UUID |
| `--ndjson` | 输出适合 NDJSON 管道的紧凑 JSON |

完整契约见 [Runtime 控制 API](RUNTIME_CONTROL_API.md)。

## `willdeep attach` / `detach`

```bash
willdeep attach --after 0
willdeep detach
```

`attach --after <序号>` 按事件游标补读并持续跟随。按 `Ctrl+C` 只断开当前客户端，Daemon 继续运行。

## `willdeep doctor`

```bash
willdeep doctor
willdeep doctor --json
willdeep doctor --bundle ./willdeep-diagnostic.zip
```

`--bundle` 导出不含日志和本地路径的私有脱敏 ZIP，便于提交问题报告。详见 [故障排查](TROUBLESHOOTING.md)。

## `willdeep mcp` — MCP 服务

```bash
willdeep mcp list [--json]              # 传输（stdio / http）、启用状态、鉴权与登录状态
willdeep mcp add <name> [--transport stdio|http] [-e KEY=VALUE]... \
    [-H 'Name: value']... [--token TOKEN | --bearer-env ENV | --oauth] \
    [--oauth-client-id ID] [--oauth-client-secret-env ENV] [--oauth-scope SCOPE]... \
    [--startup-timeout-seconds 30] [--disabled] -- <command> [args...]
willdeep mcp add [--transport http] [--oauth] <name> <url>   # 只给一个 URL 时按 http 记；--oauth 开启 OAuth（可走动态注册）
willdeep mcp remove <name>
willdeep mcp login <name> [--timeout 300] [--no-browser]
willdeep mcp logout <name>
willdeep mcp tools <name> [--json]      # 连上去列工具；--json 带完整输入 schema
willdeep mcp serve [--read-only]        # 启动本机 stdio MCP Server 对外开放 GitHub 自动化能力
```

`serve` 以标准 stdio JSON-RPC（MCP `2025-06-18`）暴露 13 项 GitHub 自动化 Tools 与只读 Resources，底层经本机 LocalTransport 复用正在运行的 Runtime Daemon（未启动时返回明确 `unavailable` 错误，不会向 stdout 输出日志）。传入 `--read-only` 后仅保留只读查询工具与只读 Resources，拒绝一切写入或运行控制调用。外部客户端接入示例见 [Skills 与 MCP](SKILLS_AND_MCP.md#对外开放-github-自动化-mcp-serverwilldeep-mcp-serve)。

服务定义在 `$WILLDEEP_HOME/.mcp/<name>.toml`，一个服务一个文件，不在 `config.toml` 里。
`add` 写这个文件：stdio 用 `command` 与 `args`，`--env` 原样进 `env`；http 只收一个 URL，
`--header` 进 `headers`，`--bearer-env` 只记环境变量名，token 本身不进文件也不进命令行。
看着像凭据的头（名字含 key、token、secret 等）必须写成 `${env:NAME}`，明文直接拒绝。
`--transport sse` 不存在，远程服务一律是 Streamable HTTP。同名文件已在时拒绝覆盖。
新文件要等 runtime 下次启动才连上；凭据走环境变量的，变量得在启动 runtime 的环境里，
启动之后再 export 进不了已经在跑的进程。`remove` 只删这个文件，登录状态用 `logout` 清。
`login` 只对配了 `url` 与 `[oauth]` 的服务有效：授权码 + PKCE，本机 `127.0.0.1`
随机端口收一次回调，token 存 `$WILLDEEP_HOME/mcp-oauth/<name>.json`；`--no-browser` 只打印授权
URL。登完立刻连一次并报告工具数。详见 [Skills 与 MCP](SKILLS_AND_MCP.md) 与 [认证与凭据](AUTHENTICATION.md)。

## `willdeep provider` — Provider 档案

```bash
willdeep provider add <URL> [--name <id>] [--api-key-env <ENV>] [--model <id>]
willdeep provider list [--json]
willdeep provider models [<profile>] [--json]
willdeep provider remove <name>
```

`models` 对指定 profile 调用 Provider 的模型列表接口（OpenAI 兼容的 `GET /v1/models`，
Anthropic 为 `GET /v1/models` 于 Messages 根路径），打印模型 ID；省略 profile 时用
`default_provider`。需要对应 profile 的 API Key（`api_key_env` 或配置内引用）。
虚拟模型链、目录内显式声明的模型可能不在远端列表中，见 [SHARED_MODEL_CATALOG.md](SHARED_MODEL_CATALOG.md)。


`add` 从 API Base URL 写入 `[providers.<id>]`：按 host 推断 `some-im` / `anthropic` / `openai-compatible`；
对 openai-compatible 与 some-im 仅在路径为空或根路径 `/` 时补齐 `/v1`，显式填写的自定义版本路径前缀
（如 `/v3/`、`/api/v3`、`/api/paas/v4`）原样保留且不强行追加 `/v1`，anthropic 保持根路径。只持久化 `api_base` 与
`provider`/`api`；不写明文 `api_key`。省略 `--api-key-env` 时打印厂商环境变量提示。`--name`
已存在则直接报错（须先 `remove`）。省略 `--name` 时从 host 派生安全 id。首个档案且尚无
`default_provider` 时自动写入默认。

`remove` 在 `agent.compressor_profile`、`subagents.*.provider_profile` 或
`worker_tiers.*.provider_profile` 仍引用该档案时拒绝删除并点名引用处；若它是当前默认且恰好
还剩一个档案，则把默认改指剩余者，否则清空 `default_provider`。详见 [CONFIGURATION.md](CONFIGURATION.md)。

## `willdeep job` — 脱离父进程的后台作业

```bash
willdeep job list [--json]
willdeep job show <作业 ID> [--tail-bytes 16384]
willdeep job forget <作业 ID>
```

显式 `run_in_background` 的命令跑在这里:进程自成进程组、输出与退出码落盘,Runtime 升级或重启都不影响,回来取结果就行。状态词分三种:`running` 是还在跑,`done` / `failed(N)` 是有退出码,`unknown` 是进程没了却没留下退出码——被 `kill -9`、断电,或者 PID 被复用。**`unknown` 不等于失败**:失败是有退出码的。

以明确的至少 30 秒 `sleep` 开头的命令也自动整体转入后台，例如 `sleep 240; cd project && check`，无需模型传入后台开关。识别普通整数秒和 `s/m/h/d` 单位，支持 `sleep`、`/bin/sleep` 与 `/usr/bin/sleep`；短等待、动态参数、管道内的 sleep 与验收命令保持原执行方式。审批先于转换执行，原命令、工作目录和顺序不变。未指定超时时，普通命令先等 10 秒，验收命令等 120 秒。前台等待上限 600 秒。显式后台作业默认 600 秒，上限 7200 秒。以长 `sleep` 开头的自动后台命令在默认值上加等待时长，仍受上限约束。显式超时和任务总预算优先，前台显式超时超过 600 秒会被拒绝并提示改用后台。

前台普通命令到达超时后不再杀掉：进程组和两个输出流整体交给进程内后台任务继续运行，工具结果立即返回后台任务 ID 与截止前已收到的输出，完成通知沿用后台任务机制；`get_job_output` 可继续读取，`kill_job` 会杀掉整个进程组。接管后至多再等 120 秒，并受原任务剩余预算限制。预算耗尽会终止进程组，保留已收到的标准输出和错误输出。中断当前轮次不会停止已接管的任务。验收命令是例外：超时仍会终止，因为只有终态退出码才能作为证据。接管任务只活在当前 Runtime 进程内，Runtime 重启不会保活；需要跨重启的长任务请显式使用 `run_in_background`。

TUI 显示转入后台的原因与等待秒数；模型回复后进入后台等待时，输入区提示可以继续输入，普通文本回车后自动投递，不影响原任务。队列/附件管理面板打开时暂停自动发送，命令和附件仍按原顺序等待下一轮。完成通知通过已有事件机制接回原会话，不重新执行原命令。

临时本地网页预览用 `run_command` 的 `run_in_background: true` 和 `preview: true` 启动。默认最多运行 600 秒，可以显式设置更短的 `timeout_seconds`，任务剩余预算也可能缩短时限。确认网页可访问后即可交回地址并结束当前轮次，服务继续供用户访问，到时由后台监督进程停止。可通过 `willdeep job show` 查看状态，也可让模型用 `kill_job` 提前停止。普通后台构建、测试和验收继续等待运行结果。

`forget` 只删已经有结论的记录。还在跑的不给删:删了那个进程就没人认领了,连它的输出都找不回来。

## `willdeep event` — 运行时事件

```bash
willdeep event list [--session <UUID>] [--pending] [--json] [--limit 30]
willdeep event show <事件 ID>
willdeep event ignore <事件 ID>
```

后台任务、Worker 结果与本机入站通知统一进入事件内核，由主 Agent 在轮次边界收走。这条命令读的是事件日志（`~/.willdeep/agent-events/`），因此在 Agent 没跑的时候也能查。

列表里的投递状态有两段，中间用 `/` 分开：前一段是**模型侧**（`queued` / `sending` / `seen`），后一段 `you` 表示**这条还等着人**。两者互不代劳，模型读过一封外部通知不等于替你回了。

`ignore` 只结算你这一侧，事件本身留着：忽略是「我看过了」，不是「这件事没发生过」。**它不批准任何操作**——审批仍然要在它被提出的地方回答，终端、文件、浏览器与 MCP 各自的授权路径不受影响。

## `willdeep handoff` — 接住 Mac 交接过来的会话

```bash
willdeep handoff list [--remote origin] [--json]
willdeep handoff accept [分支] [--remote origin] [--no-run]
willdeep handoff watch [--remote origin] [--interval 60] [--accept]
```

在同一仓库的克隆目录里执行（或用 `-w` 指定）。WillDeep for macOS 的 `/handoff` 会把代码（含未提交改动）连同会话推到 `willdeep/handoff/<时间>-<标题>` 分支，分支头带两份传输文件：`.willdeep/handoff/<会话 id>/session.json` 与 `brief.md`。信道就是 git 远端本身，两边机器各自需要该远端的 git 凭据，本命令不保存也不转发凭据。

`list` 拉取 `willdeep/handoff/*` 并给每条标状态：`pending`（带传输文件、本机未导入）、`imported`（本机已导入过）、`taken`（分支头已经没有传输文件，说明有人接走了）。

`accept` 不带分支名时接最新一条 `pending`；分支可以写完整名，也可以只写能唯一定位的一段（比如标题部分 `fix-login`），匹配到多条会列出来让你挑。它要求工作区没有未提交的已跟踪改动，然后切到该分支（本地已有同名分支时只做 fast-forward），把会话导入本机会话库，最后等价于 `willdeep run --session <id> --input <brief>` 续跑，daemon / 本地、审批、退出码都和 `run` 一致。`--no-run` 只导入和切分支，打印 `willdeep -r <id>` 供之后交互续跑。导入时只取对话、计划、目标与标题，文件里的路径、profile、模型、配置一律不认；孤立的工具结果按常规清洗掉。简报要求接手的 Agent 在第一个提交里删掉 `.willdeep/handoff/`。

`watch` 每隔 `--interval` 秒（最少 10 秒）轮询一次，发现新的 `pending` 就打印；加 `--accept` 时按先到先接逐条执行 `handoff accept`，一条跑完再接下一条，`--profile`、`--model`、`--config`、`--full-auto`、`--max-turns` 会原样传给每次接手。适合放在 tmux 或 systemd 里常驻。Shell 命令在无人值守时仍按审批策略处理。

## `willdeep plugin`

```bash
willdeep plugin list [--json]
willdeep plugin info <id>
willdeep plugin install <目录> [--enable]
willdeep plugin import [目录] [--enable]     # 批量导入 macOS 版自带的第一方插件
willdeep plugin approve <id>                 # 打印权限、来源、digest 与要起的进程，再记录审批
willdeep plugin enable <id>
willdeep plugin disable <id>
willdeep plugin remove <id> --yes
```

安装器**不执行**包里的任何东西：没有 postinstall、没有 npm/yarn install、没有构建步骤。
同一个版本内容不同时拒绝覆盖——覆盖会让一份已批准的 digest 在用户不知情时被换掉。

批准与启用分两步：批准是对**内容**的判断，启用是对**此刻要不要跑**的判断。
包与 macOS 版共享 `~/.willdeep/plugins/`，审批与启用状态各存各的，理由见[插件系统](PLUGINS.md)。

## `willdeep integrations`

```bash
willdeep integrations herdr status --json
```

可选的 Herdr 终端复用器集成诊断，取舍与边界见 [Herdr 研究与集成方案](HERDR_RESEARCH_AND_INTEGRATION.md)。

## 审批规则管理

```bash
willdeep --list-approvals
willdeep --clear-approvals
```

详见 [审批与自动化](APPROVALS.md)。
