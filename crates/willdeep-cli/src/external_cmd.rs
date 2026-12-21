//! Explicit, bounded user-initiated external CLI execution. This is not agent.spawn.
use std::io::{self, IsTerminal};
use std::num::NonZeroU16;
#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::OnceLock;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use clap::{Args, ValueEnum};
use serde::Serialize;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[path = "external_opencode.rs"]
mod opencode;

const OPENCODE_SUPPORTED_PLATFORM: bool = cfg!(all(target_os = "macos", target_arch = "aarch64"));
const DEFAULT_TIMEOUT_SECONDS: u64 = 120;
const MAX_TIMEOUT_SECONDS: u64 = 600;
const MAX_PROMPT_BYTES: usize = 64 * 1024;
const MAX_LOG_BYTES: usize = 64 * 1024;

#[derive(Clone, Copy, Debug, ValueEnum, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Executor {
    Hermes,
    Cline,
    Codex,
    Claude,
    Opencode,
    Pi,
    #[value(alias = "antigravity")]
    Agy,
}

impl Executor {
    fn name(self) -> &'static str {
        match self {
            Self::Hermes => "hermes",
            Self::Cline => "cline",
            Self::Codex => "codex",
            Self::Claude => "claude",
            Self::Opencode => "opencode",
            Self::Pi => "pi",
            Self::Agy => "agy",
        }
    }

    fn invocation(self) -> Option<&'static [&'static str]> {
        match self {
            Self::Codex => Some(&["exec", "--sandbox", "read-only", "-"]),
            Self::Claude => Some(&[
                "--print",
                "--restricted",
                "--strict-mcp-config",
                "--tools",
                "",
                "--permission-prompts",
                "none",
            ]),
            Self::Pi => Some(&[
                "--offline",
                "--no-tools",
                "--no-mcp",
                "--no-extensions",
                "--no-context-files",
                "--no-approve",
                "--no-session",
                "--print",
            ]),
            Self::Agy => Some(&[
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
                "--sandbox",
                "--disable-slash-commands",
            ]),
            // OpenCode has a separate, platform-specific invocation with mandatory isolation.
            Self::Hermes | Self::Cline | Self::Opencode => None,
        }
    }

    fn supports_run(self) -> bool {
        self.invocation().is_some() || (self == Self::Opencode && OPENCODE_SUPPORTED_PLATFORM)
    }

    fn limitation(self) -> &'static str {
        match self {
            Self::Hermes => "oneshot bypasses dangerous-command approval; execution is disabled",
            Self::Cline => "noninteractive invocation and platform binary are unverified",
            Self::Opencode if OPENCODE_SUPPORTED_PLATFORM => {
                "requires OpenCode 1.19.6, macOS sandbox-exec, and an explicit loopback model endpoint; uses isolated configuration with tools, plugins and MCP disabled"
            }
            Self::Opencode => "isolated execution is only verified on Apple silicon macOS",
            Self::Pi => {
                "offline startup, no tools/extensions/MCP/context files, no session; installed CLI and configured provider are required"
            }
            Self::Codex => "read-only sandbox; installed CLI and configured provider are required",
            Self::Claude => {
                "restricted mode, MCP disabled and built-in tools disabled; installed CLI and configured provider are required"
            }
            Self::Agy => {
                "sandboxed print mode with slash commands disabled (defaults to --mode plan); installed agy CLI and signed-in account are required"
            }
        }
    }
}

#[derive(Clone, Debug, Args)]
pub struct ExternalArgs {
    /// Executor to inspect or run (never routes through the internal agent.spawn).
    #[arg(value_enum)]
    executor: Executor,
    /// Execute this executor with a prompt read from stdin. Omit to inspect support.
    #[arg(long)]
    run: bool,
    /// Port of the local OpenAI-compatible endpoint for OpenCode (127.0.0.1, /v1).
    #[arg(long, requires = "run")]
    opencode_port: Option<NonZeroU16>,
    /// Model name on the local endpoint for OpenCode.
    #[arg(long, requires = "run")]
    opencode_model: Option<String>,
    /// Model override for Antigravity (`agy --model`).
    #[arg(long, requires = "run")]
    agy_model: Option<String>,
    /// Execution mode for Antigravity (`agy --mode`: plan, accept-edits, auto). Defaults to plan.
    #[arg(long, requires = "run")]
    agy_mode: Option<String>,
    /// Reasoning effort for Antigravity (`agy --effort`: none, low, medium, high, xhigh, max).
    #[arg(long, requires = "run")]
    agy_effort: Option<String>,
    /// Named agent for Antigravity (`agy --agent`).
    #[arg(long, requires = "run")]
    agy_agent: Option<String>,
    /// Deadline in seconds, including process startup.
    #[arg(long, default_value_t = DEFAULT_TIMEOUT_SECONDS, value_parser = clap::value_parser!(u64).range(1..=MAX_TIMEOUT_SECONDS))]
    timeout: u64,
}

#[derive(Serialize)]
struct Receipt {
    executor: Executor,
    status: &'static str,
    exit_code: Option<i32>,
    stdout: String,
    stderr: String,
    truncated: bool,
    detail: &'static str,
}

fn executable(name: &str) -> Option<PathBuf> {
    // Ignore relative PATH entries so a workspace cannot supply an executable via `.`.
    std::env::split_paths(&std::env::var_os("PATH")?)
        .filter(|dir| dir.is_absolute())
        .filter_map(|dir| (dir.join(name)).canonicalize().ok())
        .find(|path| path.is_file() && executable_permissions(path))
}

#[cfg(unix)]
fn executable_permissions(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.metadata()
        .is_ok_and(|metadata| metadata.permissions().mode() & 0o111 != 0)
}
#[cfg(not(unix))]
fn executable_permissions(_path: &Path) -> bool {
    true
}

fn redact_output(text: &str) -> String {
    static SECRET_FIELDS: OnceLock<regex::Regex> = OnceLock::new();
    let fields = SECRET_FIELDS.get_or_init(|| {
        regex::Regex::new(r#"(?i)(\b(?:api[_-]?key|pass(?:word|wd|code)|token|secret|credential|authorization)["']?\s*:\s*)(?:"(?:\\.|[^"\\])*"|'[^']*'|[^\s,}]+)"#)
            .expect("constant credential field pattern")
    });
    let scrubbed = fields.replace_all(text, "${1}[REDACTED]");
    willdeep_core::judge::redact_credentials_preserving_layout(&scrubbed)
}

async fn collect(mut stream: impl AsyncRead + Unpin) -> io::Result<(String, bool)> {
    let mut result = Vec::new();
    let mut chunk = [0u8; 4096];
    let mut truncated = false;
    loop {
        let read = stream.read(&mut chunk).await?;
        if read == 0 {
            break;
        }
        let kept = (MAX_LOG_BYTES - result.len()).min(read);
        result.extend_from_slice(&chunk[..kept]);
        truncated |= kept != read;
    }
    if truncated {
        // A clipped credential token may no longer match the redactor. Discard
        // the final partial token before redacting the retained output.
        result.truncate(
            result
                .iter()
                .rposition(u8::is_ascii_whitespace)
                .unwrap_or(0),
        );
    }
    Ok((redact_output(&String::from_utf8_lossy(&result)), truncated))
}

#[cfg(unix)]
fn terminate_tree(child: &mut tokio::process::Child) {
    if let Some(pid) = child.id() {
        // process_group(0) gives this child its own group; only signal its group.
        unsafe {
            libc::kill(-(pid as i32), libc::SIGKILL);
        }
    }
    let _ = child.start_kill();
}
#[cfg(not(unix))]
fn terminate_tree(child: &mut tokio::process::Child) {
    let _ = child.start_kill();
}

pub async fn run(args: ExternalArgs, workspace: Option<&Path>) -> Result<()> {
    let executor = args.executor;
    let supported = executor.supports_run();
    let binary = executable(executor.name());
    if !args.run {
        println!(
            "{}",
            serde_json::json!({
                "executor": executor,
                "status": if !supported { "unsupported" } else if binary.is_none() { "unavailable" } else { "ready" },
                "executable_present": binary.is_some(),
                "execution_supported": supported,
                "detail": executor.limitation()
            })
        );
        return Ok(());
    }
    if !supported {
        bail!("{}: {}", executor.name(), executor.limitation());
    }
    if executor != Executor::Opencode
        && (args.opencode_port.is_some() || args.opencode_model.is_some())
    {
        bail!("--opencode-port and --opencode-model are only valid for OpenCode");
    }
    if executor != Executor::Agy
        && (args.agy_model.is_some()
            || args.agy_mode.is_some()
            || args.agy_effort.is_some()
            || args.agy_agent.is_some())
    {
        bail!("--agy-model, --agy-mode, --agy-effort and --agy-agent are only valid for agy");
    }
    if let Some(mode) = args.agy_mode.as_deref() {
        willdeep_core::subagent::validate_agy_mode(mode.trim()).map_err(anyhow::Error::msg)?;
    }
    if let Some(effort) = args.agy_effort.as_deref() {
        willdeep_core::subagent::validate_agy_effort(effort.trim()).map_err(anyhow::Error::msg)?;
    }
    let Some(binary) = binary else {
        bail!(
            "{}: executable unavailable on absolute PATH",
            executor.name()
        );
    };
    if std::io::stdin().is_terminal() {
        bail!("external CLI requires a UTF-8 prompt piped through stdin");
    }
    let deadline = tokio::time::Instant::now() + Duration::from_secs(args.timeout);
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    let mut isolation = None;
    let mut command = if let Some(flags) = executor.invocation() {
        let cwd = workspace
            .map(Path::to_path_buf)
            .unwrap_or(std::env::current_dir()?);
        let cwd = cwd
            .canonicalize()
            .with_context(|| format!("invalid external CLI workspace: {}", cwd.display()))?;
        if !cwd.is_dir() {
            bail!(
                "external CLI workspace is not a directory: {}",
                cwd.display()
            );
        }
        let mut command = Command::new(binary);
        command.args(flags).current_dir(cwd);
        if executor == Executor::Agy {
            let mode = args
                .agy_mode
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .unwrap_or("plan");
            command.args(["--mode", mode]);
            if let Some(model) = args
                .agy_model
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
            {
                command.args(["--model", model]);
            }
            if let Some(effort) = args
                .agy_effort
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
            {
                command.args(["--effort", effort]);
            }
            if let Some(agent) = args
                .agy_agent
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
            {
                command.args(["--agent", agent]);
            }
            command.args(["--print-timeout", &format!("{}s", args.timeout)]);
        }
        command
    } else {
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        {
            let isolated = opencode::Isolation::new(
                &binary,
                args.opencode_port
                    .context("OpenCode --run requires --opencode-port")?,
                args.opencode_model
                    .as_deref()
                    .context("OpenCode --run requires --opencode-model")?,
            )?;
            let command = isolated.run_command();
            isolation = Some(isolated);
            command
        }
        #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
        bail!("{}: {}", executor.name(), executor.limitation());
    };
    let mut prompt = Vec::new();
    tokio::time::timeout_at(
        deadline,
        tokio::io::stdin()
            .take(MAX_PROMPT_BYTES as u64 + 1)
            .read_to_end(&mut prompt),
    )
    .await
    .context("timed out reading external CLI prompt from stdin")?
    .context("reading external CLI prompt from stdin")?;
    if prompt.is_empty() || prompt.len() > MAX_PROMPT_BYTES || std::str::from_utf8(&prompt).is_err()
    {
        bail!("external CLI prompt must be nonempty UTF-8, at most {MAX_PROMPT_BYTES} bytes");
    }
    let stdin_payload = if executor == Executor::Agy {
        let text = std::str::from_utf8(&prompt).expect("validated UTF-8 prompt");
        let mut line = serde_json::json!({
            "event": "user",
            "message": {
                "role": "user",
                "content": [{"type": "text", "text": text}],
            },
        })
        .to_string();
        line.push('\n');
        line.into_bytes()
    } else {
        prompt
    };
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    if let Some(isolated) = &isolation {
        tokio::select! {
            result = isolated.verify_version(deadline) => result?,
            _ = tokio::signal::ctrl_c() => bail!("OpenCode version check cancelled"),
        }
    }
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    command.as_std_mut().process_group(0);
    let mut child = command
        .spawn()
        .with_context(|| format!("starting external CLI {}", executor.name()))?;
    let group_pid = child.id();
    let mut stdout = tokio::spawn(collect(child.stdout.take().context("missing stdout pipe")?));
    let mut stderr = tokio::spawn(collect(child.stderr.take().context("missing stderr pipe")?));
    let mut stdin = child.stdin.take().context("missing stdin pipe")?;
    let outcome = tokio::select! {
        result = async {
            stdin.write_all(&stdin_payload).await?;
            drop(stdin);
            child.wait().await
        } => ("completed", Some(result)),
        _ = tokio::time::sleep_until(deadline) => ("timeout", None),
        _ = tokio::signal::ctrl_c() => ("cancelled", None),
    };
    if outcome.1.as_ref().is_none_or(Result::is_err) {
        terminate_tree(&mut child);
        child
            .wait()
            .await
            .context("reaping external CLI after cancellation")?;
    }
    let exit = outcome
        .1
        .transpose()
        .with_context(|| format!("running {}", executor.name()))?;
    // A child can exit while a descendant still holds its stdout/stderr pipes open.
    // Bound pipe drainage by the same deadline as process execution.
    let outputs =
        tokio::time::timeout_at(deadline, async { tokio::join!(&mut stdout, &mut stderr) }).await;
    let ((out, out_truncated), (err, err_truncated), readers_timed_out) = match outputs {
        Ok((out, err)) => (
            out.context("joining stdout reader")??,
            err.context("joining stderr reader")??,
            false,
        ),
        Err(_) => {
            #[cfg(unix)]
            if let Some(pid) = group_pid {
                unsafe {
                    libc::kill(-(pid as i32), libc::SIGKILL);
                }
            }
            #[cfg(not(unix))]
            let _ = group_pid;
            stdout.abort();
            stderr.abort();
            ((String::new(), true), (String::new(), true), true)
        }
    };
    let status = if outcome.0 == "completed" && readers_timed_out {
        "timeout"
    } else if outcome.0 == "completed" && !exit.is_some_and(|code| code.success()) {
        "failed"
    } else {
        outcome.0
    };
    println!(
        "{}",
        serde_json::to_string(&Receipt {
            executor,
            status,
            exit_code: exit.and_then(|code| code.code()),
            stdout: out,
            stderr: err,
            truncated: out_truncated || err_truncated,
            detail: executor.limitation(),
        })?
    );
    if status != "completed" {
        bail!("external CLI {}: {status}", executor.name());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_verified_invocations_are_enabled() {
        assert_eq!(
            Executor::Codex.invocation(),
            Some(&["exec", "--sandbox", "read-only", "-"][..])
        );
        assert_eq!(
            Executor::Claude.invocation(),
            Some(
                &[
                    "--print",
                    "--restricted",
                    "--strict-mcp-config",
                    "--tools",
                    "",
                    "--permission-prompts",
                    "none"
                ][..]
            )
        );
        assert_eq!(
            Executor::Pi.invocation(),
            Some(
                &[
                    "--offline",
                    "--no-tools",
                    "--no-mcp",
                    "--no-extensions",
                    "--no-context-files",
                    "--no-approve",
                    "--no-session",
                    "--print"
                ][..]
            )
        );
        assert_eq!(
            Executor::Agy.invocation(),
            Some(
                &[
                    "--input-format",
                    "stream-json",
                    "--output-format",
                    "stream-json",
                    "--sandbox",
                    "--disable-slash-commands",
                ][..]
            )
        );
        assert!(Executor::Agy.supports_run());
        for executor in [Executor::Hermes, Executor::Cline] {
            assert!(!executor.supports_run());
        }
        assert!(Executor::Opencode.invocation().is_none());
        assert_eq!(
            Executor::Opencode.supports_run(),
            OPENCODE_SUPPORTED_PLATFORM
        );
    }
    #[test]
    fn redacts_json_and_colon_separated_credential_values() {
        let output = redact_output("{\"api_key\":\"fixture-value\"}\npasscode: fixture-value\n");
        assert!(!output.contains("fixture-value"));
        assert!(output.contains("[REDACTED]"));
    }

    #[tokio::test]
    async fn output_is_bounded_and_redacted() {
        let input = b"TOKEN=secret-value\n".repeat(MAX_LOG_BYTES / 10);
        let (out, truncated) = collect(&input[..]).await.unwrap();
        assert!(truncated);
        assert!(!out.contains("secret-value"));
        assert!(out.contains("[REDACTED]"));
    }
}
