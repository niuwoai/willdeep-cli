//! External Antigravity (`agy`) CLI backend for WillDeep subagents.
//!
//! Invokes `agy --print --sandbox --disable-slash-commands --output-format text`
//! with strict read-only (`--mode plan`) enforcement for non-writing roles,
//! bounded output, credential redaction and process-group termination on timeout.

use std::io;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

#[cfg(unix)]
use std::os::unix::process::CommandExt;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;

use crate::agent::{AgentError, AgentEvent, EventSink};

use super::runner::WorkerFacts;

const MAX_OUTPUT_BYTES: usize = 64 * 1024;
const DEFAULT_TIMEOUT_SECONDS: u64 = 300;

pub const VALID_AGY_MODES: &[&str] = &["plan", "accept-edits", "auto"];
pub const VALID_AGY_EFFORTS: &[&str] = &["none", "low", "medium", "high", "xhigh", "max"];

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AgySubagentConfig {
    pub model: Option<String>,
    pub mode: Option<String>,
    pub effort: Option<String>,
    pub agent: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExternalSubagentExecutor {
    Agy(AgySubagentConfig),
}

pub fn validate_agy_mode(mode: &str) -> Result<(), String> {
    if VALID_AGY_MODES.contains(&mode) {
        Ok(())
    } else {
        Err(format!(
            "unsupported agy mode '{mode}' (expected one of: {})",
            VALID_AGY_MODES.join(", ")
        ))
    }
}

pub fn validate_agy_effort(effort: &str) -> Result<(), String> {
    if VALID_AGY_EFFORTS.contains(&effort) {
        Ok(())
    } else {
        Err(format!(
            "unsupported agy effort '{effort}' (expected one of: {})",
            VALID_AGY_EFFORTS.join(", ")
        ))
    }
}

/// Locate `agy` only in absolute `PATH` directories so a workspace cannot supply `./agy`.
pub fn resolve_agy_binary() -> Option<PathBuf> {
    resolve_agy_binary_in(std::env::var_os("PATH").as_deref())
}

fn resolve_agy_binary_in(path_env: Option<&std::ffi::OsStr>) -> Option<PathBuf> {
    std::env::split_paths(path_env?)
        .filter(|dir| dir.is_absolute())
        .filter_map(|dir| dir.join("agy").canonicalize().ok())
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

pub(crate) fn build_agy_args(
    config: &AgySubagentConfig,
    fallback_model: Option<&str>,
    allow_writes: bool,
    timeout_seconds: Option<u64>,
) -> Vec<String> {
    // Non-writing subagent roles must always stay in `plan` mode so an external
    // executor cannot widen the role's read-only capability boundary.
    let effective_mode = if !allow_writes {
        "plan"
    } else {
        config.mode.as_deref().unwrap_or("accept-edits")
    };
    let mut args = vec![
        "--print".to_owned(),
        "--sandbox".to_owned(),
        "--disable-slash-commands".to_owned(),
        "--output-format".to_owned(),
        "text".to_owned(),
        "--mode".to_owned(),
        effective_mode.to_owned(),
    ];
    if let Some(model) = config.model.as_deref().or(fallback_model)
        && !model.trim().is_empty()
    {
        args.push("--model".to_owned());
        args.push(model.trim().to_owned());
    }
    if let Some(effort) = config.effort.as_deref()
        && !effort.trim().is_empty()
    {
        args.push("--effort".to_owned());
        args.push(effort.trim().to_owned());
    }
    if let Some(agent) = config.agent.as_deref()
        && !agent.trim().is_empty()
    {
        args.push("--agent".to_owned());
        args.push(agent.trim().to_owned());
    }
    if let Some(seconds) = timeout_seconds.filter(|value| *value > 0) {
        args.push("--print-timeout".to_owned());
        args.push(format!("{seconds}s"));
    }
    args
}

async fn collect_bounded(mut stream: impl AsyncRead + Unpin) -> io::Result<(String, bool)> {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 4096];
    let mut truncated = false;
    loop {
        let read = stream.read(&mut chunk).await?;
        if read == 0 {
            break;
        }
        let kept = (MAX_OUTPUT_BYTES - buffer.len()).min(read);
        buffer.extend_from_slice(&chunk[..kept]);
        truncated |= kept != read;
    }
    if truncated {
        buffer.truncate(
            buffer
                .iter()
                .rposition(u8::is_ascii_whitespace)
                .unwrap_or(0),
        );
    }
    let text = String::from_utf8_lossy(&buffer);
    Ok((
        crate::judge::redact_credentials_preserving_layout(&text),
        truncated,
    ))
}

#[cfg(unix)]
fn terminate_tree(child: &mut tokio::process::Child) {
    if let Some(pid) = child.id() {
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

#[allow(clippy::too_many_arguments)]
pub(super) async fn run_agy_subagent(
    workspace: &Path,
    config: &AgySubagentConfig,
    fallback_model: Option<&str>,
    allow_writes: bool,
    system_prompt: &str,
    brief: &str,
    timeout_seconds: Option<u64>,
    execution_deadline: Option<tokio::time::Instant>,
    agent_id: uuid::Uuid,
    lifecycle_sink: Arc<dyn EventSink>,
) -> Result<(String, WorkerFacts), AgentError> {
    let binary = resolve_agy_binary().ok_or_else(|| {
        AgentError::Subagent("agy executable not found on absolute PATH".to_owned())
    })?;
    run_agy_subagent_with_binary(
        &binary,
        workspace,
        config,
        fallback_model,
        allow_writes,
        system_prompt,
        brief,
        timeout_seconds,
        execution_deadline,
        agent_id,
        lifecycle_sink,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn run_agy_subagent_with_binary(
    binary: &Path,
    workspace: &Path,
    config: &AgySubagentConfig,
    fallback_model: Option<&str>,
    allow_writes: bool,
    system_prompt: &str,
    brief: &str,
    timeout_seconds: Option<u64>,
    execution_deadline: Option<tokio::time::Instant>,
    agent_id: uuid::Uuid,
    lifecycle_sink: Arc<dyn EventSink>,
) -> Result<(String, WorkerFacts), AgentError> {
    let now = tokio::time::Instant::now();
    let local_timeout = Duration::from_secs(timeout_seconds.unwrap_or(DEFAULT_TIMEOUT_SECONDS));
    let deadline = match execution_deadline {
        Some(outer) => outer.min(now + local_timeout),
        None => now + local_timeout,
    };
    let remaining_secs = deadline.saturating_duration_since(now).as_secs().max(1);
    let args = build_agy_args(config, fallback_model, allow_writes, Some(remaining_secs));

    let prompt = if system_prompt.trim().is_empty() {
        brief.to_owned()
    } else {
        format!("{system_prompt}\n\n{brief}")
    };

    lifecycle_sink
        .emit(AgentEvent::SubagentTurnStarted {
            id: agent_id,
            turn: 1,
        })
        .await;

    let mut command = Command::new(binary);
    command
        .args(&args)
        .current_dir(workspace)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    command.as_std_mut().process_group(0);

    let mut child = command
        .spawn()
        .map_err(|error| AgentError::Subagent(format!("failed to start agy subagent: {error}")))?;
    let group_pid = child.id();
    let mut stdout_task =
        tokio::spawn(collect_bounded(child.stdout.take().ok_or_else(|| {
            AgentError::Subagent("missing agy stdout pipe".to_owned())
        })?));
    let mut stderr_task =
        tokio::spawn(collect_bounded(child.stderr.take().ok_or_else(|| {
            AgentError::Subagent("missing agy stderr pipe".to_owned())
        })?));
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| AgentError::Subagent("missing agy stdin pipe".to_owned()))?;

    let outcome = tokio::select! {
        result = async {
            stdin.write_all(prompt.as_bytes()).await?;
            drop(stdin);
            child.wait().await
        } => Ok(result),
        _ = tokio::time::sleep_until(deadline) => Err("timed out"),
    };

    let exit = match outcome {
        Ok(Ok(status)) => status,
        Ok(Err(error)) => {
            terminate_tree(&mut child);
            let _ = child.wait().await;
            stdout_task.abort();
            stderr_task.abort();
            return Err(AgentError::Subagent(format!(
                "agy subagent I/O error: {error}"
            )));
        }
        Err(reason) => {
            terminate_tree(&mut child);
            let _ = child.wait().await;
            stdout_task.abort();
            stderr_task.abort();
            return Err(AgentError::Subagent(format!("agy subagent {reason}")));
        }
    };

    let drained = tokio::time::timeout_at(deadline, async {
        tokio::join!(&mut stdout_task, &mut stderr_task)
    })
    .await;
    let ((out, out_truncated), (err, _)) = match drained {
        Ok((Ok(Ok(out)), Ok(Ok(err)))) => (out, err),
        Ok(_) => {
            return Err(AgentError::Subagent(
                "failed reading agy subagent output".to_owned(),
            ));
        }
        Err(_) => {
            #[cfg(unix)]
            if let Some(pid) = group_pid {
                unsafe {
                    libc::kill(-(pid as i32), libc::SIGKILL);
                }
            }
            #[cfg(not(unix))]
            let _ = group_pid;
            stdout_task.abort();
            stderr_task.abort();
            return Err(AgentError::Subagent(
                "agy subagent timed out draining output pipes".to_owned(),
            ));
        }
    };

    if !exit.success() {
        let code = exit
            .code()
            .map_or_else(|| "signal".to_owned(), |c| c.to_string());
        let detail = if !err.trim().is_empty() {
            err.trim().to_owned()
        } else {
            out.trim().to_owned()
        };
        return Err(AgentError::Subagent(format!(
            "agy subagent exited with {code}: {detail}"
        )));
    }

    let mut report = out.trim().to_owned();
    if report.is_empty() {
        return Err(AgentError::Subagent(
            "agy subagent completed without producing output".to_owned(),
        ));
    }
    if out_truncated {
        report.push_str("\n\n[agy output truncated at 64 KiB]");
    }
    Ok((
        report,
        WorkerFacts {
            turns: 1,
            files_touched: Vec::new(),
            tool_failures: 0,
        },
    ))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    struct NoopSink;

    #[async_trait::async_trait]
    impl EventSink for NoopSink {
        async fn emit(&self, _event: AgentEvent) {}
    }

    fn fake_agy(script: &str) -> (PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!("willdeep-agy-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let bin = dir.join("agy");
        std::fs::write(&bin, script).unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700)).unwrap();
        (dir, bin)
    }

    #[test]
    fn read_only_roles_always_force_plan_mode() {
        let cfg = AgySubagentConfig {
            model: Some("gemini-4-pro".into()),
            mode: Some("auto".into()),
            effort: Some("high".into()),
            agent: Some("research".into()),
        };
        let readonly_args = build_agy_args(&cfg, None, false, Some(60));
        assert!(readonly_args.windows(2).any(|w| w == ["--mode", "plan"]));
        assert!(readonly_args.contains(&"--sandbox".to_owned()));
        assert!(readonly_args.contains(&"--disable-slash-commands".to_owned()));
        assert!(
            readonly_args
                .windows(2)
                .any(|w| w == ["--model", "gemini-4-pro"])
        );
        assert!(readonly_args.windows(2).any(|w| w == ["--effort", "high"]));
        assert!(
            readonly_args
                .windows(2)
                .any(|w| w == ["--agent", "research"])
        );
        assert!(
            readonly_args
                .windows(2)
                .any(|w| w == ["--print-timeout", "60s"])
        );

        let write_args = build_agy_args(&cfg, None, true, Some(60));
        assert!(write_args.windows(2).any(|w| w == ["--mode", "auto"]));
    }

    #[tokio::test]
    async fn executes_agy_subagent_and_redacts_credentials() {
        let (dir, bin) = fake_agy(
            "#!/bin/sh\nprintf 'ARGS=%s\\n' \"$*\"\ncat\nprintf '\\nAPI_KEY=super-secret-value\\n'\n",
        );
        let cfg = AgySubagentConfig {
            model: Some("flash".into()),
            mode: Some("accept-edits".into()),
            effort: Some("medium".into()),
            agent: None,
        };
        let (report, facts) = run_agy_subagent_with_binary(
            &bin,
            &dir,
            &cfg,
            None,
            false,
            "BOUNDARY",
            "TASK_BRIEF",
            Some(10),
            None,
            uuid::Uuid::new_v4(),
            Arc::new(NoopSink),
        )
        .await
        .unwrap();
        assert_eq!(facts.turns, 1);
        assert!(report.contains("--print --sandbox --disable-slash-commands --output-format text --mode plan --model flash --effort medium"));
        assert!(report.contains("BOUNDARY"));
        assert!(report.contains("TASK_BRIEF"));
        assert!(report.contains("API_KEY=[REDACTED]"));
        assert!(!report.contains("super-secret-value"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn agy_subagent_enforces_timeout() {
        let (dir, bin) = fake_agy("#!/bin/sh\n/bin/sleep 30\n");
        let err = run_agy_subagent_with_binary(
            &bin,
            &dir,
            &AgySubagentConfig::default(),
            None,
            false,
            "",
            "slow task",
            Some(1),
            None,
            uuid::Uuid::new_v4(),
            Arc::new(NoopSink),
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("timed out"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
