# WillDeep

**一个能把长任务跑到底的自主编码 Runtime。**

[English](README.md) · [简体中文](README.zh-CN.md) · [日本語](README.ja.md) · [Español](README.es.md)

[![CI](https://github.com/niuwoai/willdeep-rs/actions/workflows/ci.yml/badge.svg)](https://github.com/niuwoai/willdeep-rs/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/niuwoai/willdeep-rs)](https://github.com/niuwoai/willdeep-rs/releases/latest)
[![License](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](LICENSE)

WillDeep 在本机 Runtime 上执行长时间编码任务。TUI、Web 和手机中继共用会话、审批与任务状态。关掉终端或断开浏览器，Runtime 仍可以继续工作。

## 重点能力

### Runtime 与客户端分离

```text
TUI ───────┐
Web ───────┼──> Runtime Daemon ──> Agent 工具 ──> 验证与审计
手机中继 ──┘             │
                         └── 客户端断开后继续运行
```

任务可以在终端启动，在手机上审批，再回到浏览器审查。Runtime 负责执行、取消、恢复和证据收集。

### 代码任务评测处于同一实践区间

我们的内部代码任务快照显示，WillDeep 在正确率和耗时上与 Claude Code、Codex 处于同一实践区间。下表来自不同快照，不是统一公开排行榜，因此保留样本口径。

| 快照 | 正确率 | 口径 |
|---|---:|---|
| WillDeep | 23 / 30，76.7% | 30 题内部快照 |
| Claude Code | 24 / 30，80.0% | 30 题内部快照 |
| Claude Code | 18 / 24，75.0% | 24 题内部快照 |
| Codex | 已纳入对比材料 | 具体行名与耗时按每轮报告记录 |

这些快照中的完成时间具有可比性。这是工程方向的证据，不是普遍排名结论。任务定义、复现规则与报告见[模型评测](docs/MODEL_EVAL.md)。

### 强化子代理派工

WillDeep 将派工作为带任务包、文件白名单和验收命令的 Runtime 操作。主模型选择窄职责，声明读写文件，由宿主验证结果。

```toml
[external_agents]
claude = "auto"
codex = "auto"
agy = "auto"
```

`auto` 会让适合的边界清晰任务优先走 `spawn_agent(executor=...)`。输入框中的 `@agy`、`@codex`、`@claude` 和 `@external:<name>` 会选择本次执行器。直接用 Shell 启动这些 CLI 会被拒绝，避免绕过请求意图、临时目录、文件边界、宿主验收和审计记录。

`ask` 要求每次请求点名执行器，`off` 完全禁用。否定、示例、条件表达和未知名称都不会授予派工权限。

详见[外部子代理](docs/EXTERNAL_AGENTS.md)和[子 Agent](docs/SUBAGENTS.md)。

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
