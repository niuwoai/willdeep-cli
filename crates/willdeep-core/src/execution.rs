//! Shared shell construction and bounded capture for runtime commands.
use std::{io, path::Path, process::Stdio, time::Duration};

#[cfg(unix)]
use std::os::unix::process::CommandExt;
use tokio::{io::AsyncReadExt, process::Command};

use crate::sandbox::SandboxSpec;

mod line_stream;
mod stdin_capture;
pub(crate) use stdin_capture::{run_capture_stdin, run_piped_command};
#[cfg(windows)]
pub(crate) mod windows_job;

pub(crate) use line_stream::{LineStreamEnd, run_line_stream};

pub(crate) fn shell(command: &str, sandbox: &SandboxSpec) -> io::Result<Command> {
    match sandbox.command_line(crate::tools::SHELL_PROGRAM, command) {
        Some(argv) => {
            let mut process = Command::new(&argv[0]);
            process.args(&argv[1..]);
            Ok(process)
        }
        None if sandbox.policy.is_enforcing() => Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "requested OS sandbox is unavailable; command was not started",
        )),
        None => Ok(crate::tools::platform_shell(command)),
    }
}

/// 一个后台作业单条日志流最多落多少字节（后台任务合同 v1）。
///
/// 超过之后不再追加，但内存里的尾部照常滚动，结束时另存成 `.tail`——
/// 「末尾永远可读」不能被上限破坏，失败原因几乎总在最后几行。
pub(crate) const MAX_LOG_BYTES: u64 = 256 * 1024 * 1024;

/// Cleanup has its own small bound after a command's execution deadline.
const COMMAND_CLEANUP_TIMEOUT: Duration = Duration::from_secs(1);

struct CaptureState {
    bytes: std::collections::VecDeque<u8>,
    limit: usize,
    omitted: u64,
    path: Option<std::path::PathBuf>,
    /// 追加写的完整日志。第一次 `push` 时创建。
    log: Option<std::fs::File>,
    logged: u64,
    /// 因为 [`MAX_LOG_BYTES`] 没能写进日志的字节数。
    dropped: u64,
    log_cap: u64,
}

impl CaptureState {
    fn new(limit: usize, path: Option<std::path::PathBuf>) -> Self {
        Self {
            bytes: std::collections::VecDeque::with_capacity(limit),
            limit,
            omitted: 0,
            path,
            log: None,
            logged: 0,
            dropped: 0,
            log_cap: MAX_LOG_BYTES,
        }
    }

    fn push(&mut self, input: &[u8]) -> io::Result<()> {
        let chunk = &input[input.len().saturating_sub(self.limit)..];
        let discard = self
            .bytes
            .len()
            .saturating_add(chunk.len())
            .saturating_sub(self.limit);
        self.omitted = self
            .omitted
            .saturating_add((discard + input.len() - chunk.len()) as u64);
        self.bytes.drain(..discard);
        self.bytes.extend(chunk);
        self.append_log(input)
    }

    /// 完整输出追加进日志。此前是每来一块就把尾部整份原子重写一次：日志只剩
    /// 尾巴，而且长输出下每块都是 O(n) 的无用功。
    fn append_log(&mut self, input: &[u8]) -> io::Result<()> {
        use std::io::Write;
        let Some(path) = &self.path else {
            return Ok(());
        };
        if self.log.is_none() {
            let mut options = std::fs::OpenOptions::new();
            options.create(true).append(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            self.log = Some(options.open(path)?);
        }
        let room = self.log_cap.saturating_sub(self.logged);
        let written = (input.len() as u64).min(room) as usize;
        if written > 0 {
            self.log
                .as_mut()
                .expect("log opened above")
                .write_all(&input[..written])?;
            self.logged += written as u64;
        }
        self.dropped += (input.len() - written) as u64;
        Ok(())
    }

    /// 流结束时收尾：日志被上限截断过，就把真实末尾和丢弃字节数另存。
    fn finish(&self) -> io::Result<()> {
        let (Some(path), true) = (&self.path, self.dropped > 0) else {
            return Ok(());
        };
        crate::detached_job::write_private_atomic(&sidecar(path, "tail"), &self.snapshot())?;
        crate::detached_job::write_private_atomic(
            &sidecar(path, "dropped"),
            self.dropped.to_string().as_bytes(),
        )
    }

    fn snapshot(&self) -> Vec<u8> {
        self.bytes.iter().copied().collect()
    }

    fn describe(&self) -> String {
        let prefix = if self.omitted == 0 {
            String::new()
        } else {
            format!("[{} earlier bytes omitted]\n", self.omitted)
        };
        let snapshot = self.snapshot();
        let text = String::from_utf8_lossy(&snapshot);
        format!("{prefix}{}", crate::judge::redact_shell_output(&text))
    }
}

/// `stdout.log` → `stdout.log.tail` 这类旁挂文件。
pub(crate) fn sidecar(path: &Path, suffix: &str) -> std::path::PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".");
    name.push(suffix);
    path.with_file_name(name)
}

/// Drains the entire stream while retaining only a bounded tail.
async fn capture(
    stream: &mut (impl tokio::io::AsyncRead + Unpin),
    state: &mut CaptureState,
) -> io::Result<()> {
    let mut buffer = [0_u8; 8192];
    loop {
        let count = stream.read(&mut buffer).await?;
        if count == 0 {
            return Ok(());
        }
        state.push(&buffer[..count])?;
    }
}

/// Owns a freshly created process group, including descendants on cancellation.
#[cfg(unix)]
struct ProcessGroup(Option<u32>);

#[cfg(unix)]
impl ProcessGroup {
    fn terminate(&mut self) {
        #[cfg(unix)]
        if let Some(pid) = self.0.take() {
            // The leader remains unreaped until this signal is sent, so its PID
            // cannot be recycled into an unrelated process group.
            unsafe { libc::kill(-(pid as i32), libc::SIGKILL) };
        }
    }
}

#[cfg(unix)]
impl Drop for ProcessGroup {
    fn drop(&mut self) {
        self.terminate();
    }
}

#[cfg(unix)]
async fn observe_exit(pid: u32) -> io::Result<()> {
    const OBSERVATION_INTERVAL: Duration = Duration::from_millis(20);
    loop {
        if has_exited(pid)? {
            return Ok(());
        }
        tokio::time::sleep(OBSERVATION_INTERVAL).await;
    }
}

#[cfg(unix)]
fn has_exited(pid: u32) -> io::Result<bool> {
    let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
    let result = unsafe {
        libc::waitid(
            libc::P_PID,
            pid,
            &mut info,
            libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
        )
    };
    if result != 0 {
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
    Ok(info.si_signo != 0)
}

pub(crate) async fn run_capture(
    command: &str,
    workspace: &Path,
    sandbox: &SandboxSpec,
    timeout: Duration,
    output_limit: usize,
) -> io::Result<std::process::Output> {
    match run_capture_core(command, workspace, sandbox, timeout, output_limit, None).await? {
        CaptureOutcome::Completed(output) => Ok(output),
        CaptureOutcome::TimedOut(handoff) => Err(handoff.abort().await),
    }
}

pub(crate) async fn run_capture_logged(
    command: &str,
    workspace: &Path,
    sandbox: &SandboxSpec,
    timeout: Duration,
    output_limit: usize,
    log_directory: Option<&Path>,
) -> io::Result<std::process::Output> {
    match run_capture_core(
        command,
        workspace,
        sandbox,
        timeout,
        output_limit,
        log_directory,
    )
    .await?
    {
        CaptureOutcome::Completed(output) => Ok(output),
        CaptureOutcome::TimedOut(handoff) => Err(handoff.abort().await),
    }
}

/// Foreground capture that leaves a live command in the caller's hands when
/// the deadline expires, so it can be adopted by a background task instead of
/// being killed.
pub(crate) async fn run_capture_handoff(
    command: &str,
    workspace: &Path,
    sandbox: &SandboxSpec,
    timeout: Duration,
    output_limit: usize,
) -> io::Result<CaptureOutcome> {
    run_capture_core(command, workspace, sandbox, timeout, output_limit, None).await
}

pub(crate) enum CaptureOutcome {
    Completed(std::process::Output),
    /// Boxed to keep `Completed` from paying for the handoff's pipe and
    /// process handles on every foreground command (clippy::large_enum_variant).
    TimedOut(Box<CaptureHandoff>),
}

/// A foreground command that outlived its deadline. It still owns the process
/// group, both pipe readers and the output captured so far, so a background
/// task can keep draining the same process instead of restarting it.
pub(crate) struct CaptureHandoff {
    child: tokio::process::Child,
    #[cfg(unix)]
    group: ProcessGroup,
    #[cfg(windows)]
    group: windows_job::Job,
    stdout: tokio::process::ChildStdout,
    stderr: tokio::process::ChildStderr,
    stdout_state: CaptureState,
    stderr_state: CaptureState,
}

impl CaptureHandoff {
    /// Output collected before the deadline, in the same shape as the final
    /// result so the tool can show what already happened.
    pub(crate) fn partial_output(&self) -> String {
        format!(
            "stdout:\n{}\nstderr:\n{}",
            self.stdout_state.describe(),
            self.stderr_state.describe()
        )
    }

    /// Drain the adopted process until it exits on its own.
    pub(crate) async fn finish(&mut self) -> io::Result<std::process::Output> {
        let CaptureHandoff {
            child,
            group,
            stdout,
            stderr,
            stdout_state,
            stderr_state,
        } = self;
        #[cfg(unix)]
        let wait = async {
            // The leader may already have been reaped while its pipes drained.
            if let Some(pid) = child.id() {
                observe_exit(pid).await?;
            }
            group.terminate();
            child.wait().await
        };
        #[cfg(windows)]
        let wait = async {
            let status = child.wait().await?;
            tokio::time::timeout(COMMAND_CLEANUP_TIMEOUT, group.terminate_and_wait())
                .await
                .map_err(|_| {
                    io::Error::new(io::ErrorKind::TimedOut, "command job cleanup timed out")
                })??;
            Ok::<_, io::Error>(status)
        };
        let result = async {
            let (status, (), ()) = tokio::try_join!(
                wait,
                capture(stdout, stdout_state),
                capture(stderr, stderr_state)
            )?;
            Ok::<_, io::Error>(status)
        }
        .await;
        self.stdout_state.finish()?;
        self.stderr_state.finish()?;
        result.map(|status| std::process::Output {
            status,
            stdout: self.stdout_state.describe().into_bytes(),
            stderr: self.stderr_state.describe().into_bytes(),
        })
    }

    /// Kill and reap the adopted process group, producing the same error shape
    /// as the old synchronous timeout path.
    pub(crate) async fn abort(mut self) -> io::Error {
        #[cfg(unix)]
        self.group.terminate();
        #[cfg(windows)]
        let _ =
            tokio::time::timeout(COMMAND_CLEANUP_TIMEOUT, self.group.terminate_and_wait()).await;
        let _ = tokio::time::timeout(COMMAND_CLEANUP_TIMEOUT, self.child.wait()).await;
        let _ = self.stdout_state.finish();
        let _ = self.stderr_state.finish();
        io::Error::new(
            io::ErrorKind::TimedOut,
            format!(
                "command execution deadline exceeded\nstdout:\n{}\nstderr:\n{}",
                self.stdout_state.describe(),
                self.stderr_state.describe()
            ),
        )
    }
}

async fn run_capture_core(
    command: &str,
    workspace: &Path,
    sandbox: &SandboxSpec,
    timeout: Duration,
    output_limit: usize,
    log_directory: Option<&Path>,
) -> io::Result<CaptureOutcome> {
    let mut stdout_state = CaptureState::new(
        output_limit,
        log_directory.map(|dir| dir.join("stdout.log")),
    );
    let mut stderr_state = CaptureState::new(
        output_limit,
        log_directory.map(|dir| dir.join("stderr.log")),
    );
    // Create both logs before executing user code; publication errors cannot
    // silently produce an unobservable command.
    stdout_state.push(&[])?;
    stderr_state.push(&[])?;
    let mut process = shell(command, sandbox)?;
    process
        .current_dir(workspace)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    process.as_std_mut().process_group(0);
    #[cfg(windows)]
    let mut group = windows_job::Job::new(&mut process)?;
    let mut child = process.spawn()?;
    #[cfg(unix)]
    let mut group = ProcessGroup(child.id());
    #[cfg(windows)]
    group.attach_and_resume(&child)?;
    let mut stdout = child.stdout.take().expect("piped stdout");
    let mut stderr = child.stderr.take().expect("piped stderr");
    let operation = async {
        #[cfg(unix)]
        let wait = async {
            observe_exit(child.id().expect("spawned child")).await?;
            group.terminate();
            child.wait().await
        };
        #[cfg(windows)]
        let wait = async {
            let status = child.wait().await?;
            tokio::time::timeout(COMMAND_CLEANUP_TIMEOUT, group.terminate_and_wait())
                .await
                .map_err(|_| {
                    io::Error::new(io::ErrorKind::TimedOut, "command job cleanup timed out")
                })??;
            Ok::<_, io::Error>(status)
        };
        let (status, (), ()) = tokio::try_join!(
            wait,
            capture(&mut stdout, &mut stdout_state),
            capture(&mut stderr, &mut stderr_state)
        )?;
        Ok::<_, io::Error>(std::process::Output {
            status,
            stdout: stdout_state.describe().into_bytes(),
            stderr: stderr_state.describe().into_bytes(),
        })
    };
    let result = tokio::time::timeout(timeout, operation).await;
    match result {
        Ok(Ok(output)) => {
            stdout_state.finish()?;
            stderr_state.finish()?;
            Ok(CaptureOutcome::Completed(output))
        }
        Err(_) => Ok(CaptureOutcome::TimedOut(Box::new(CaptureHandoff {
            child,
            group,
            stdout,
            stderr,
            stdout_state,
            stderr_state,
        }))),
        Ok(Err(error)) => {
            let cleanup = tokio::time::timeout(COMMAND_CLEANUP_TIMEOUT, async {
                #[cfg(unix)]
                group.terminate();
                #[cfg(windows)]
                group.terminate_and_wait().await?;
                child.wait().await?;
                Ok::<_, io::Error>(())
            })
            .await
            .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "command cleanup timed out"))
            .and_then(|result| result);
            stdout_state.finish()?;
            stderr_state.finish()?;
            Err(io::Error::new(
                error.kind(),
                format!(
                    "{error}{}\nstdout:\n{}\nstderr:\n{}",
                    cleanup
                        .err()
                        .map_or_else(String::new, |error| format!("; cleanup failed: {error}")),
                    stdout_state.describe(),
                    stderr_state.describe()
                ),
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use crate::sandbox::SandboxPolicy;

    #[test]
    fn command_results_redact_keys_split_across_capture_chunks() {
        let mut state = CaptureState::new(1024, None);
        state.push(b"ready\nSERVICE_API_").unwrap();
        state.push(b"KEY=example value\nfinished").unwrap();
        assert_eq!(
            state.describe(),
            "ready\nSERVICE_API_KEY=[REDACTED]\nfinished"
        );
    }

    #[tokio::test]
    async fn capture_drains_large_stream_and_retains_tail() {
        let data = vec![b'x'; 100_000];
        let mut state = CaptureState::new(31, None);
        capture(&mut data.as_slice(), &mut state).await.unwrap();
        assert_eq!(state.snapshot(), vec![b'x'; 31]);
        assert_eq!(state.omitted, 99_969);
        let mut empty = CaptureState::new(0, None);
        capture(&mut data.as_slice(), &mut empty).await.unwrap();
        assert!(empty.snapshot().is_empty());
    }

    /// 日志是完整追加的；撞上单文件上限就停写，但真实末尾另存进 `.tail`。
    #[tokio::test]
    async fn capped_log_keeps_its_real_end_in_a_sidecar() {
        let dir = std::env::temp_dir().join(format!("willdeep-capture-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("stdout.log");
        let mut state = CaptureState::new(8, Some(path.clone()));
        state.log_cap = 20;
        let data = b"0123456789abcdefghijklmnopqrstuvwxyzEND".to_vec();
        capture(&mut data.as_slice(), &mut state).await.unwrap();
        state.finish().unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), &data[..20]);
        assert_eq!(std::fs::read(sidecar(&path, "tail")).unwrap(), b"vwxyzEND");
        assert_eq!(
            std::fs::read_to_string(sidecar(&path, "dropped")).unwrap(),
            (data.len() - 20).to_string()
        );

        let uncapped = dir.join("stderr.log");
        let mut state = CaptureState::new(4, Some(uncapped.clone()));
        capture(&mut data.as_slice(), &mut state).await.unwrap();
        state.finish().unwrap();
        assert_eq!(std::fs::read(&uncapped).unwrap(), data);
        assert!(!sidecar(&uncapped, "tail").exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn descendant_holding_output_pipe_is_cleaned_after_leader_exit() {
        const CLEANUP_DEADLINE: Duration = Duration::from_secs(1);

        let started = std::time::Instant::now();
        let result = run_capture(
            "sleep 30 &",
            Path::new("/tmp"),
            &SandboxSpec::new(SandboxPolicy::Off, []),
            CLEANUP_DEADLINE,
            100,
        )
        .await;
        assert!(result.unwrap().status.success());
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn running_command_obeys_deadline() {
        let result = run_capture(
            "sleep 30",
            Path::new("/tmp"),
            &SandboxSpec::new(SandboxPolicy::Off, []),
            Duration::from_millis(100),
            100,
        )
        .await;
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::TimedOut);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn timeout_reaps_leader_before_returning_and_stops_delayed_write() {
        let root = std::env::temp_dir().join(format!("willdeep-timeout-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let pid_file = root.join("leader.pid");
        // 先把 leader PID 落盘：慢机上 100ms 超时时 stdout 可能还来不及嵌进错误正文。
        let command = format!(
            "printf '%s' $$ > '{}' && (sleep 1; touch escaped) & wait",
            pid_file.display()
        );
        const DEADLINE: Duration = Duration::from_millis(400);
        let error = run_capture(
            &command,
            &root,
            &SandboxSpec::new(SandboxPolicy::Off, []),
            DEADLINE,
            4096,
        )
        .await
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        let pid_text = std::fs::read_to_string(&pid_file).unwrap_or_else(|read_error| {
            panic!(
                "leader pid file missing after timeout ({read_error}); error was: {}",
                error
            );
        });
        let pid: i32 = pid_text.trim().parse().unwrap_or_else(|parse_error| {
            panic!(
                "leader pid file {pid_text:?} not an integer ({parse_error}); error was: {}",
                error
            );
        });
        // SAFETY: Signal zero only checks whether the recorded child is still live.
        assert_eq!(unsafe { libc::kill(pid, 0) }, -1);
        assert_eq!(io::Error::last_os_error().raw_os_error(), Some(libc::ESRCH));
        tokio::time::sleep(Duration::from_millis(1200)).await;
        assert!(!root.join("escaped").exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn timeout_preserves_both_output_streams() {
        let result = run_capture(
            "printf before-timeout; printf failure-context >&2; sleep 30",
            Path::new("/tmp"),
            &SandboxSpec::new(SandboxPolicy::Off, []),
            Duration::from_millis(200),
            100,
        )
        .await;
        let error = result.unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert!(error.to_string().contains("before-timeout"));
        assert!(error.to_string().contains("failure-context"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn handoff_adopts_a_live_command_and_drains_its_output() {
        let root = std::env::temp_dir().join(format!("willdeep-handoff-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let outcome = run_capture_handoff(
            "sleep 1; printf after-handoff",
            &root,
            &SandboxSpec::new(SandboxPolicy::Off, []),
            Duration::from_millis(100),
            4096,
        )
        .await
        .unwrap();
        let CaptureOutcome::TimedOut(mut handoff) = outcome else {
            panic!("expected a handoff");
        };
        let output = tokio::time::timeout(Duration::from_secs(10), handoff.finish())
            .await
            .expect("adopted command should finish")
            .expect("drain adopted command");
        assert!(output.status.success());
        let text = String::from_utf8_lossy(&output.stdout);
        assert!(text.contains("after-handoff"), "{text}");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn dropping_a_handoff_kills_the_process_group() {
        let root =
            std::env::temp_dir().join(format!("willdeep-handoff-drop-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let pid_file = root.join("leader.pid");
        let command = format!(
            "printf '%s' $$ > '{}' && (sleep 30; touch escaped) & wait",
            pid_file.display()
        );
        let outcome = run_capture_handoff(
            &command,
            &root,
            &SandboxSpec::new(SandboxPolicy::Off, []),
            Duration::from_millis(200),
            4096,
        )
        .await
        .unwrap();
        let CaptureOutcome::TimedOut(handoff) = outcome else {
            panic!("expected a handoff");
        };
        let pid: i32 = std::fs::read_to_string(&pid_file)
            .expect("leader pid file")
            .trim()
            .parse()
            .expect("leader pid");
        drop(handoff);
        for _ in 0..50 {
            // SAFETY: Signal zero only checks whether the recorded child is still live.
            if unsafe { libc::kill(pid, 0) } == -1
                && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        // SAFETY: Signal zero only checks whether the recorded child is still live.
        assert_eq!(unsafe { libc::kill(pid, 0) }, -1);
        assert_eq!(io::Error::last_os_error().raw_os_error(), Some(libc::ESRCH));
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!root.join("escaped").exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn cancellation_terminates_descendants_before_delayed_write() {
        let marker = std::env::temp_dir().join(format!("willdeep-cancel-{}", uuid::Uuid::new_v4()));
        let command = format!("(sleep 1; touch '{}') & wait", marker.display());
        let task = tokio::spawn(async move {
            run_capture(
                &command,
                Path::new("/tmp"),
                &SandboxSpec::new(SandboxPolicy::Off, []),
                Duration::from_secs(10),
                100,
            )
            .await
        });
        tokio::time::sleep(Duration::from_millis(100)).await;
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        tokio::time::sleep(Duration::from_millis(1200)).await;
        assert!(!marker.exists(), "cancelled command left a live descendant");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn both_command_streams_are_bounded_without_deadlock() {
        let output = run_capture(
            "i=0; while [ $i -lt 10000 ]; do printf abcdefgh; printf ijklmnop >&2; i=$((i+1)); done",
            Path::new("/tmp"), &SandboxSpec::new(SandboxPolicy::Off, []), Duration::from_secs(10), 127
        ).await.unwrap();
        assert!(output.status.success());
        assert!(output.stdout.len() < 200);
        assert!(output.stderr.len() < 200);
        assert!(String::from_utf8_lossy(&output.stdout).contains("earlier bytes omitted"));
        assert!(String::from_utf8_lossy(&output.stderr).contains("earlier bytes omitted"));
    }
}
