# WillDeep

**一个能把长任务跑到底的自主编码 Runtime。**

[English](README.md) · [简体中文](README.zh-CN.md) · [日本語](README.ja.md) · [Español](README.es.md)

[![CI](https://github.com/niuwoai/willdeep-rs/actions/workflows/ci.yml/badge.svg)](https://github.com/niuwoai/willdeep-rs/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/niuwoai/willdeep-rs)](https://github.com/niuwoai/willdeep-rs/releases/latest)
[![License](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](LICENSE)

WillDeep 在本机 Runtime 上执行长时间编码任务。TUI、Web 和手机中继共用会话、审批与任务状态。关掉终端或断开浏览器，Runtime 仍可以继续工作。

## 重点能力

### 把任务外派给 Codex、Claude Code 或 AGY

在 TUI 或 Web 输入框里键入 `@`，就能点名执行器。也可以让 WillDeep 拆分任务，自动选择合适的执行器。Runtime 会启动对应的 CLI，把执行报告带回当前会话。外派失败时，WillDeep 会报告失败，不会改用内置工具代做。

先在运行 WillDeep 的机器上安装并登录想用的 CLI。从 `@` 菜单选择执行器后，输入框会插入 `@external:claude` 这样的引用。也可以在首行直接输入简称，并在同一条消息中引用文件。任选下面一条试试。

- `@codex 审查最近一次提交，找出可能引入的回归问题。`
- `@claude 检查 @file:"README.md" 并修复失效的相对链接。`
- `@agy 总结最近三次 Git 提交，附上每次提交的短哈希。`

每个执行器默认使用 `ask`，需要在本次请求中明确授权。设为 `auto` 后，主模型可以自主派工。设为 `off` 则禁用该执行器。即使开启了自动派工，也可以在单次请求中明确禁止外派。

**只在可信工作区使用 AGY（Antigravity）。** 普通工作区任务一经授权，AGY 会自动批准工具请求。WillDeep 不额外套用宿主沙箱，命令可能访问工作区以外的文件。

<details>
<summary>开启自动派工并核对执行器</summary>

确保 Runtime 主机能从 `PATH` 找到安装在工作区之外的 CLI。在「设置 → 外部子代理」中逐个配置，或使用下面的全局配置，保存后新建会话。

```toml
[external_agents]
claude = "auto"
codex = "auto"
agy = "auto"
```

查看 `spawn_agent` 调用记录里的 `executor` 字段，就能确认任务派给了谁。再结合执行报告、文件改动和测试结果，判断任务是否完成。详见[外部子代理](docs/EXTERNAL_AGENTS.md)和[子 Agent](docs/SUBAGENTS.md)。

</details>

### Runtime 与客户端分离

```text
TUI ───────┐
Web ───────┼──> Runtime Daemon ──> Agent 工具 ──> 验证与审计
手机中继 ──┘             │
                         └── 客户端断开后继续运行
```

任务可以在终端启动，在手机上审批，再回到浏览器审查。Runtime 负责执行、取消、恢复和证据收集。

### 代码任务评测

<details>
<summary>其他内部评测记录（24 题和 30 题）</summary>

| 快照 | 正确率 | 口径 |
|---|---:|---|
| WillDeep | 23 / 30，76.7% | 30 题内部快照 |
| Claude Code | 24 / 30，80.0% | 30 题内部快照 |
| Claude Code | 18 / 24，75.0% | 24 题内部快照 |
| Codex | 已纳入对比材料 | 具体行名与耗时按每轮报告记录 |

</details>

在下图这轮使用 `deepseek/deepseek-flash` 的 **SWE-bench** 历史评测中，WillDeep `v0.195.0-rc2` 在 `verified-60-v1` 题集上通过 **46/60 题（76.7%）**，用时 **2 小时 53 分**，补丁产出率为 100%。Claude Code `2.1.351` 在同一题集上通过 43/60 题（71.7%），用时 2 小时 42 分。

[![DeepSeek Flash 的 SWE-bench 评测对照，WillDeep 和 Claude Code 各跑 60 题，Codex 和 builtin 各跑 30 题](docs/media/swe-bench-deepseek-flash.webp)](docs/media/swe-bench-deepseek-flash.webp)

图中的 Codex 和 `builtin` 使用 `verified-30-v1` 题集，均通过 23/30 题。不同题集的总耗时不宜直接比较，各执行器对轮次和 Token 的统计口径也可能不同。任务定义、复现步骤与报告见[模型评测](docs/MODEL_EVAL.md)。

### TUI 支持鼠标与图片附件

Ratatui TUI 完整支持鼠标滚动和点击。配合[MuseTerm](https://github.com/niuwoai/MuseTerm)，终端会话可以在对话旁查看图片附件。需要浏览器时，可以使用同一 Runtime 提供的 React Web 客户端。

### 受控浏览器自动化

内置 Browser Use 是面向 macOS/Linux 配置环境的受限 headless CDP 集成，支持固定页面动作、图片候选搜索和受控图片下载。下载单独审批，并检查公网 DNS、同源重定向、MIME、图片格式、大小、像素和 artifact 路径。

它不会连接日常浏览器 profile，也不提供桌面级 Computer Use。Xedit 的原生 macOS Computer Use helper 是独立组件。详见[浏览器自动化](docs/BROWSER_AUTOMATION.md)。

## 30 秒上手

```bash
npm install -g @niuwoai/willdeep@rc
willdeep --version
export SOMEIM_API_KEY=...
willdeep --workspace .
```

同一个二进制也可以启动 Web 或 JSON 自动化。

```bash
willdeep --web --workspace .
willdeep web
willdeep run --output json "检查仓库并总结当前风险"
```

源码构建需要 Rust 1.94、Node.js 22 和 Yarn。

```bash
cd web && yarn install --frozen-lockfile && yarn build && cd ..
cargo build --release
```

## 文档

- [CLI 参考](docs/CLI_REFERENCE.md)
- [TUI 使用指南](docs/TUI_GUIDE.md)
- [Web 使用指南](docs/WEB_GUIDE.md)
- [Runtime Daemon](docs/RUNTIME_DAEMON.md)
- [配置指南](docs/CONFIGURATION.md)
- [外部子代理](docs/EXTERNAL_AGENTS.md)
- [浏览器自动化](docs/BROWSER_AUTOMATION.md)
- [模型评测](docs/MODEL_EVAL.md)
- [架构](docs/ARCHITECTURE.md)

## 安全边界

Web 模式是单用户模式，没有应用层多用户认证。跨机器使用时，请通过 VPN、SSH Tunnel 或反向代理保护 Runtime 控制面。外部 CLI 使用各自账号和额度，派工简报与选定文件可能发送给对应服务。启用外部执行器前请先阅读策略文档。

## 许可证

Apache License 2.0。WillDeep 名称和商标不随源代码许可证授权。
