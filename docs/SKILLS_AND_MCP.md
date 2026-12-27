# Skills 与 MCP

两套扩展机制：Skills 是"给模型看的说明书"，MCP 是"给模型用的外部工具"。

## Skills

### 发现规则

WillDeep 自动扫描工作区和用户主目录下的三个位置：

```text
<workspace>/.willdeep/skills/
<workspace>/.agents/skills/
<workspace>/.codex/skills/
~/.willdeep/skills/
~/.agents/skills/
~/.codex/skills/
```

每个 Skill 是一个包含 `SKILL.md` 的子目录：

```text
.willdeep/skills/
  reviewer/
    SKILL.md
    checklist.md
  release/
    SKILL.md
```

兼容 Codex 与 WillDeep 两种布局。可在配置中追加额外的搜索根：

```toml
[skills]
roots = ["/path/to/shared/skills"]
```

### 使用方式

模型通过 `list_skills` 和 `read_skill` 按需加载，**资源路径被严格限制在该 Skill 目录内**，无法借此读取工作区其他文件。

用户侧：

- TUI 与 Web 输入 `$` 弹出技能候选，Web 的候选层还带独立搜索框；
- Prompt 中的 `$skill-name` 会显式读取并附加对应的 `SKILL.md`；
- TUI 输入 `/skills` 查看当前目录发现的全部技能。

Workspace 注册表里非空的 Skill 允许列表会作为白名单生效，见 [Runtime Daemon 与工作区](RUNTIME_DAEMON.md)。Skills 在每轮执行前按当前 Workspace 策略重新绑定，**撤权立即生效**。

Web 端返回技能描述时，含 `password`、`api_key`、`secret`、`token=` 的描述会被替换为 `[sensitive description hidden]`。

## MCP

### 传输与配置

一个服务要么是 stdio（`command`，宿主拉起子进程），要么是 Streamable HTTP（`url`，远程服务），
不能两者都写。每个服务一个文件，放在 `$WILLDEEP_HOME/.mcp/<name>.toml`（目录 `0700`，文件 `0600`），
不再写进 `config.toml`。一个文件写坏只跳过这一个服务，模型配置照常读取。

```toml
# $WILLDEEP_HOME/.mcp/filesystem.toml — stdio：本地子进程
command = "npx"
args = ["-y", "@modelcontextprotocol/server-filesystem", "/safe/root"]
startup_timeout_seconds = 30
enabled = true

[env]
NODE_NO_WARNINGS = "1"

# $WILLDEEP_HOME/.mcp/panel.toml — Streamable HTTP：新文件默认把静态 token 明文写在这里
url = "https://panel.example.com/mcp"
token = "paste-the-bearer-token-here"     # 与 bearer_token_env、[oauth] 三选一

# 不想把值放进文件时，改写环境变量名（不要和 token 同时留）：
# bearer_token_env = "PANEL_MCP_TOKEN"

[headers]
X-Trace = "willdeep"                 # 静态头；值可写 ${env:NAME}

# $WILLDEEP_HOME/.mcp/docs.toml — Streamable HTTP：OAuth 登录（`willdeep mcp login docs`）
url = "https://docs.example.com/mcp"

[oauth]
# client_id = "preregistered"        # 不写就动态注册（RFC 7591）
# client_secret_env = "DOCS_MCP_CLIENT_SECRET"
scopes = []                          # 空则用资源元数据里 scopes_supported 的全部
```

服务名是文件名（不含 `.toml`）：1 到 64 个 ASCII 字母、数字、`_` 或 `-`。
`url` 必须是 `https`，只有回环地址允许 `http`。名字看着像凭据的头（`X-Api-Key`、`*-Token` …）
必须写成 `${env:NAME}`，`Authorization` 头一律不收——凭据只走 `token`、`bearer_token_env` 或 `oauth`，三者只能留一个。

旧的 `config.toml` 里如果还留着 `[mcp_servers.*]`，启动时会迁进 `.mcp/<name>.toml`，
迁完从主配置里删掉。读不懂的段留在原处并告警，不参与解析，也不挡住其余配置。
同名独立文件已存在时以它为准，不拿主配置里的旧副本覆盖。

Streamable HTTP 按规范走：每条 JSON-RPC 一个 POST，响应是 JSON 或 SSE 流都认；`initialize`
回的 `Mcp-Session-Id` 之后每个请求都带，服务端 404 表示会话没了就重新握手一次再重发；
服务端选的协议版本按 `MCP-Protocol-Version` 头带回去；退出时 DELETE 会话。远程服务连不上、
没登录、对方 5xx **只警告并跳过这一个服务**，宿主照常启动（stdio 配置错了仍然直接失败）。

启动时完成 `initialize` 和 `tools/list`，远端工具保留命名空间名称：

```text
mcp__filesystem__read_file
mcp__filesystem__write_file
```

完整 MCP Schema 不再塞进每一轮 Provider 请求。模型先调用 `list_mcp_tools`
按关键字读取匹配工具的名称、说明和参数 Schema，再通过 `call_mcp_tool` 传入精确
命名空间名称与参数。这样连接大量 MCP server 时，固定上下文仍适合 32K/48K Worker。

这一版不处理服务端主动发起的请求（`sampling/*`、`roots/*`）和 GET 事件流：SSE 流里
不是本请求响应的消息一律丢弃。宿主没有替远端代发模型请求的授权，这是有意的。

### 凭据与 OAuth

stdio 服务的敏感值由子进程继承环境变量，或在 `[env]` 里引用已有变量。HTTP 服务新写的
文件默认用 `token` 把静态 Bearer 明文放进这个 `0600` 的服务文件。不想把值落盘时改用
`bearer_token_env`（只写环境变量名）。两者与 `[oauth]` 三选一。明文会进磁盘、进备份、进 `git` 历史
（如果有人把 `.mcp` 纳入版本库）。`willdeep mcp list` 与 doctor 只报告「已配置明文」，不回显值。
名字像凭据的请求头仍必须写成 `${env:NAME}`。Runtime 控制 Token 不会传给任何 MCP 服务。

需要用户授权的远程服务在自己的文件里配 `[oauth]`（或用 `willdeep mcp add --transport http --oauth <name> <url>` 写入），然后：

```bash
willdeep mcp add --transport http --oauth docs https://docs.example.com/mcp
willdeep mcp login docs        # 授权码 + PKCE；本机 127.0.0.1 随机端口收一次回调
willdeep mcp list              # 每个服务的传输、鉴权与登录状态
willdeep mcp tools docs        # 连上去列工具，验证配置与凭据
willdeep mcp logout docs       # 删掉 token
```

登录的发现链：向 MCP 端点发一次未鉴权的 `initialize`，401 的 `WWW-Authenticate` 给出受保护
资源元数据（RFC 9728，没给就按 `/.well-known/oauth-protected-resource` 猜）→ 授权服务器
元数据（RFC 8414，退回 OIDC discovery，再退回 `/authorize` `/token` `/register` 固定端点）→
没有预注册 `client_id` 就动态注册。token 请求带 `resource`（RFC 8707）绑定到这个服务。
token 存 `$WILLDEEP_HOME/mcp-oauth/<name>.json`（0600），Harness 连服务时自动带上、
到期自动刷新；刷新不了会提示重新登录。回调 `state` 对不上一律拒绝。

### 审批

**除 `full-access` 外，MCP 调用在所有审批模式下均逐次确认。** `smart`、`workspace-write` 和兼容参数 `--full-auto` 只免审当前工作区内的创建、编辑操作，不涉及 MCP。

Always Allow 对 MCP 的粒度仍是精确的 `server/tool` 组合，不是通用
`call_mcp_tool`，更不是整个 server。

`read-only` 策略的 Workspace 会在审批前直接拒绝 MCP 调用。

详见 [审批与自动化](APPROVALS.md)。

### 对外开放 GitHub 自动化 MCP Server（`willdeep mcp serve`）

除作为 MCP 客户端连接外部工具外，WillDeep 也可作为标准 **stdio MCP Server（`2025-06-18`）** 对外开放 GitHub 自动化能力，供 Codex、Claude Code、Antigravity、Cursor 等外部 AI 客户端编排：

```bash
willdeep daemon start               # 需先启动本机 Runtime Daemon
willdeep mcp serve                  # 完整读写与控制模式（仅本机 LocalTransport）
willdeep mcp serve --read-only      # 只读巡检模式：仅暴露只读 Tools 与 Resources
```

- **单一状态账本与传输边界**：所有请求统一经本机 Unix socket / Windows named pipe 转发到 Runtime Daemon 的 `automation.*` 控制协议，不另起调度器，也不直接读写 `ledger.json`；标准输出严格只输出换行分隔的 JSON-RPC 帧。Web 端既有 `POST /mcp` 继续保持原有只读限制，不暴露写操作。
- **开放的 Tools（13 项）**：
  - 项目与总览：`automation_overview`（含未跟踪的本地 Git 候选 `available_workspaces`）、`automation_add_project`、`automation_remove_project`
  - 全局与仓库配置：`automation_save_global`、`automation_save`
  - 巡检与待办：`automation_list`、`automation_scan`、`automation_cancel_scan`、`automation_reject`
    - 定向巡检可传 `{"workspace":"/path/to/repo","revision":2,"issue_numbers":[126,127]}`。请使用 `automation_list` 返回的实际配置修订号，省略 `restart` 或设为 `false`。一次只接受 1 至 3 个不重复的正整数。已有排队批次时请待其执行完毕。
    - 指定编号只影响本次巡检，项目的评论、认领、推送与合并设置仍生效。自动合并时所选条目须能放进同一批次。切换基线后全量巡检从第一页重新开始。
  - 交付审批与运行控制：`automation_approve`、`automation_cancel`、`automation_resume`、`automation_check_ci`
- **只读 Resources**：
  - `willdeep://automations/overview` — 全部已跟踪项目、可用工作区与全局 Skill 状态
  - `willdeep://automations/skills` — 全部可用 Skill（含内置 `magpie-style-dev-paradigm`）及当前全局选中列表
  - `willdeep://automations/projects/{workspace_id}` — 单个已跟踪仓库的完整自动化状态视图
- **幂等、并发与安全约束**：
  - 所有写操作均支持可选 `request_id`（非零 UUID）幂等重放；同 `request_id` 异参或过期的 `revision` / `fingerprint` / `base_sha` / `generation` 返回结构化 `conflict` 错误。
  - `--read-only` 模式仅列出 `automation_overview`、`automation_list` 与只读 Resources，并拒绝一切写类 Tool 调用（返回 `read_only` 错误）。
  - 仍强制校验工作区登记状态、只读工作区权限和本地测试沙箱边界；`automation_save`（`allow_external` / `auto_deliver`）与 `automation_approve`（`allow_push` / `allow_pr`）在 Tool 描述与 annotations 中标注高风险提示。
  - 所有错误正文均经脱敏处理，不透出原始 stderr、Runtime token 或凭据；Runtime 未运行时返回明确 `unavailable` 错误。

#### 外部 AI 客户端接入配置示例

**Codex（`~/.codex/config.toml`）**：

```toml
[mcp_servers.willdeep-automations]
command = "willdeep"
args = ["mcp", "serve"]
# 仅允许查询时改为：args = ["mcp", "serve", "--read-only"]
```

**Claude Code（CLI 或 `.mcp.json`）**：

```bash
claude mcp add willdeep-automations -- willdeep mcp serve
# 只读模式：claude mcp add willdeep-automations -- willdeep mcp serve --read-only
```

**Antigravity / Cursor / 标准 MCP JSON 配置**：

```json
{
  "mcpServers": {
    "willdeep-automations": {
      "command": "willdeep",
      "args": ["mcp", "serve"]
    }
  }
}
```

## 项目上下文文件

除 Skills 外，WillDeep 每轮还会加载规则文件；产品概览最多 20,000 个 Unicode 字符时直接注入，超限后只带摘要/索引提示：

- `~/.willdeep/CLAUDE.md`
- 工作区根的 `PRODUCT_OVERVIEW.md`：超限文档不全文注入，需要产品背景时按需查阅相关章节
- 工作区根的 `AGENTS.md`
- 工作区根的 `CLAUDE.md`

这些是长期项目约定的落点，比在每次对话里重复交代更可靠。

## 相关文档

- [配置指南](CONFIGURATION.md)
- [审批与自动化](APPROVALS.md)
- [Runtime Daemon 与工作区](RUNTIME_DAEMON.md)
