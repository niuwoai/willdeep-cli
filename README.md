# WillDeep

**A durable Runtime for autonomous coding work.**

[English](README.md) · [简体中文](README.zh-CN.md) · [日本語](README.ja.md) · [Español](README.es.md)

[![CI](https://github.com/niuwoai/willdeep-rs/actions/workflows/ci.yml/badge.svg)](https://github.com/niuwoai/willdeep-rs/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/niuwoai/willdeep-rs)](https://github.com/niuwoai/willdeep-rs/releases/latest)
[![License](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](LICENSE)
![Rust](https://img.shields.io/badge/rust-1.94%2B-orange.svg)
![Platforms](https://img.shields.io/badge/platform-macOS%20%7C%20Linux-lightgrey.svg)

WillDeep runs long-lived coding tasks on a local Runtime. The TUI, Web client and phone relay share the same sessions, approvals and task state. Close a terminal or disconnect a browser and the Runtime can keep working.

## Why people use it

### The Runtime outlives the client

```text
TUI ───────┐
Web ───────┼──> Runtime Daemon ──> Agent tools ──> Verification and audit
Phone relay┘             │
                         └── continues after the client disconnects
```

A task can start in the terminal, receive an approval on a phone and be reviewed in the browser. The Runtime owns execution, cancellation, recovery and evidence collection.

### Practical results on coding tasks

Our internal coding-task snapshots place WillDeep in the same practical range as Claude Code and Codex on correctness and elapsed time. The figures below are deliberately labeled because they come from different snapshots rather than one standardized public leaderboard.

| Run snapshot | Correctness | Scope |
|---|---:|---|
| WillDeep | 23 / 30, 76.7% | 30-task internal snapshot |
| Claude Code | 24 / 30, 80.0% | 30-task internal snapshot |
| Claude Code | 18 / 24, 75.0% | 24-task internal snapshot |
| Codex | Included in the comparison material | Exact row labels and timing are kept per run |

The recorded completion times are comparable in these snapshots. This is evidence for engineering direction, not a claim of a universal ranking. Reproduction rules, task definitions and archived reports live in [Model evaluation](docs/MODEL_EVAL.md).

### Stronger subagent delegation

WillDeep treats delegation as a Runtime operation with a packet, an allowlist and a verifier. The parent agent chooses a narrow responsibility, declares the files, and receives a host-owned result.

Built-in external executors can be configured globally.

```toml
[external_agents]
claude = "auto"
codex = "auto"
agy = "auto"
```

With `auto`, suitable bounded work prefers `spawn_agent(executor=...)`. In the composer, `@agy`, `@codex`, `@claude` and `@external:<name>` select the executor for the current request. A direct Shell launch of those CLIs is rejected so it cannot bypass request intent, temporary staging, file boundaries, host verification or audit records.

Use `ask` when every request should name the executor. Use `off` to disable it. Negation, examples, conditionals and an unknown name do not grant dispatch permission.

See [External agents](docs/EXTERNAL_AGENTS.md) and [Subagents](docs/SUBAGENTS.md).

### A terminal that handles more than text

The Ratatui TUI supports mouse scrolling and clicking throughout the interactive surface. With [MuseTerm](https://github.com/niuwoai/MuseTerm), terminal sessions can display image attachments alongside the conversation. The same Runtime can serve the React Web client when a browser is more convenient.

### Controlled browser automation

The built-in Browser Use path is a restricted headless CDP integration for configured macOS and Linux installations. It supports fixed page actions, image candidate search and controlled image downloads. Downloads are separately approved and checked for public DNS, same-origin redirects, MIME type, image format, size, pixels and artifact location.

This path does not attach to a user's everyday browser profile or provide desktop Computer Use. Xedit's native macOS Computer Use helper is a separate component. See [Browser automation](docs/BROWSER_AUTOMATION.md).

## One Runtime, several clients

| Client | What it is good at |
|---|---|
| TUI | Fast keyboard work with mouse scrolling and clicking |
| Web | Workspace navigation, approvals, history and artifacts |
| Phone relay | Mobile status checks and approval actions |
| CLI | Scripts, CI and deterministic JSON output |

All clients use the same Runtime session and approval model.

## 30-second start

Install a release package or build from source. The npm installer downloads the matching GitHub Release artifact and verifies its SHA256.

```bash
npm install -g @niuwoai/willdeep@rc
willdeep --version
```

Set a provider credential through the environment, then start the TUI.

```bash
export SOMEIM_API_KEY=...
willdeep --workspace .
```

The same binary can start other clients.

```bash
willdeep --web --workspace .
willdeep web
willdeep run --output json "Inspect the repository and summarize the current risks"
```

For a source build, use Rust 1.94, Node.js 22 and Yarn.

```bash
cd web && yarn install --frozen-lockfile && yarn build && cd ..
cargo build --release
```

## What is inside

- Rust Runtime Daemon with durable sessions, recovery and structured events
- Ratatui TUI, React Web client, phone relay and JSON automation output
- File search, image viewing, precise edits, Git inspection and verified commands
- Skills, MCP, plugins, multiple workspaces and isolated subagent worktrees
- Static command policy, AI review where appropriate, OS sandboxing and lifecycle hooks
- Audit records for approvals, tool calls, file ownership and verification evidence

## Safety boundaries

WillDeep is designed for one trusted operator on a private machine or behind an authenticated tunnel. Web mode does not provide application-level multi-user authentication. Keep Runtime control endpoints on loopback or protect them with a VPN, SSH tunnel or reverse proxy.

External CLIs use their own accounts and quotas. A delegated brief and selected files may be sent to that provider. Review the external-agent policy before enabling an executor.

The built-in browser does not provide headed desktop control, user cookies, arbitrary JavaScript or an attached personal profile. MCP subprocesses and hooks have their own process boundaries and do not automatically inherit every WillDeep OS fence.

## Documentation

- [CLI reference](docs/CLI_REFERENCE.md)
- [TUI guide](docs/TUI_GUIDE.md)
- [Web guide](docs/WEB_GUIDE.md)
- [Runtime Daemon](docs/RUNTIME_DAEMON.md)
- [Configuration](docs/CONFIGURATION.md)
- [External agents](docs/EXTERNAL_AGENTS.md)
- [Browser automation](docs/BROWSER_AUTOMATION.md)
- [Model evaluation](docs/MODEL_EVAL.md)
- [Architecture](docs/ARCHITECTURE.md)
- [Full documentation index](docs/README.md)

## Development checks

```bash
cargo fmt --all -- --check
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
```

The repository includes offline contract tests and model-evaluation fixtures. Real-provider runs need credentials, network access and a deliberate budget. Their reports record the model, code revision, task set and elapsed time.

## License

Apache License 2.0. The WillDeep name and trademarks are not granted by the source license.
