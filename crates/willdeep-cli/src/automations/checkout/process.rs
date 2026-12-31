//! Single host-wide admission point for managed verification.
use super::{snapshot::Snapshot, verify};
use anyhow::{Context, Result, ensure};
use std::{
    fs::{File, OpenOptions},
    io::{self, Read},
    path::Path,
    process::{Child, Command, ExitStatus, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

#[path = "docker.rs"]
mod docker;
#[path = "runner.rs"]
mod runner;
pub(crate) use runner::Runner;
#[path = "sandbox.rs"]
mod sandbox;
#[path = "swiftui.rs"]
mod swiftui;
#[path = "xcode.rs"]
mod xcode;
pub(super) use sandbox::swift_available;
pub(in crate::automations) use xcode::check_xcode;

pub(super) fn verification_programs() -> Vec<&'static str> {
    [
        "cargo",
        "docker-cargo",
        "go",
        "node",
        "python3",
        "pytest",
        "ruby",
        "npm",
        "yarn",
        "pnpm",
    ]
    .into_iter()
    .filter(|program| sandbox::supported(program).is_ok())
    .collect()
}

const TICK: Duration = Duration::from_millis(40);
const LOG_LIMIT: usize = 256 * 1024;
const GIT_LIMIT: usize = 2 * 1024 * 1024;
const GIT_TIMEOUT: Duration = Duration::from_secs(120);
const PIPE_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Debug)]
pub(crate) struct Check {
    pub(crate) passed: bool,
    pub(crate) output: String,
}

fn active(deadline: Instant, cancel: &AtomicBool) -> Result<()> {
    ensure!(
        !cancel.load(Ordering::Acquire),
        "automation check cancelled"
    );
    ensure!(Instant::now() < deadline, "automation command timed out");
    Ok(())
}

fn acquire(path: &Path, deadline: Instant, cancel: &AtomicBool) -> Result<File> {
    active(deadline, cancel)?;
    let mut options = OpenOptions::new();
    options.create(true).read(true).write(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options
        .open(path)
        .context("opening host-wide automation test lock")?;
    let metadata = file.metadata()?;
    ensure!(metadata.is_file(), "invalid host test lock");
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // SAFETY: geteuid has no arguments and cannot fail.
        ensure!(
            metadata.uid() == unsafe { libc::geteuid() } && metadata.nlink() == 1,
            "untrusted host test lock"
        );
    }
    loop {
        active(deadline, cancel)?;
        match fs2::FileExt::try_lock_exclusive(&file) {
            Ok(()) => {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::MetadataExt;
                    let current = std::fs::symlink_metadata(path)?;
                    ensure!(
                        (current.dev(), current.ino()) == (metadata.dev(), metadata.ino()),
                        "host test lock replaced while queued"
                    );
                }
                return Ok(file);
            }
            Err(err) if err.raw_os_error() == fs2::lock_contended_error().raw_os_error() => {
                thread::sleep(TICK)
            }
            Err(err) => return Err(err.into()),
        }
    }
}

#[derive(Default)]
struct Capture {
    bytes: Vec<u8>,
    truncated: bool,
}

impl Capture {
    fn drain(mut stream: impl Read, limit: usize) -> io::Result<Self> {
        let mut result = Self::default();
        let mut buf = [0; 8192];
        loop {
            let count = match stream.read(&mut buf) {
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                other => other?,
            };
            if count == 0 {
                return Ok(result);
            }
            let keep = count.min(limit - result.bytes.len());
            result.truncated |= keep < count;
            result.bytes.extend_from_slice(&buf[..keep]);
        }
    }

    fn log(&self) -> String {
        if self.truncated {
            return "[output exceeded verification limit]".into();
        }
        willdeep_core::judge::redact_credentials_preserving_layout(&String::from_utf8_lossy(
            &self.bytes,
        ))
    }
}

fn reader(
    stream: impl Read + Send + 'static,
    limit: usize,
) -> io::Result<mpsc::Receiver<io::Result<Capture>>> {
    let (tx, rx) = mpsc::channel();
    thread::Builder::new().spawn(move || {
        let _ = tx.send(Capture::drain(stream, limit));
    })?;
    Ok(rx)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn wait(child: &mut Child, deadline: Instant, cancel: &AtomicBool) -> Result<ExitStatus> {
    let pid = child.id();
    let result = (|| -> Result<()> {
        loop {
            active(deadline, cancel)?;
            // SAFETY: zeroed output is valid for waitid. Only observe this
            // child; WNOWAIT prevents group ID reuse until cleanup below.
            let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
            let rc = unsafe {
                libc::waitid(
                    libc::P_PID,
                    pid,
                    &mut info,
                    libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
                )
            };
            if rc == 0 && info.si_signo != 0 {
                return Ok(());
            }
            if rc != 0 {
                let err = io::Error::last_os_error();
                if err.kind() != io::ErrorKind::Interrupted {
                    return Err(err.into());
                }
            }
            thread::sleep(TICK);
        }
    })();
    // SAFETY: process_group(0) made this unreaped child its group leader.
    if unsafe { libc::kill(-(pid as i32), libc::SIGKILL) } != 0 {
        let err = io::Error::last_os_error();
        // Darwin returns EPERM for a group containing only an exited,
        // unreaped leader. Only accept that after waitid confirmed its exit.
        let exited_group =
            cfg!(target_os = "macos") && result.is_ok() && err.raw_os_error() == Some(libc::EPERM);
        if !exited_group && err.raw_os_error() != Some(libc::ESRCH) {
            let _ = child.kill();
            child.wait()?;
            result?;
            return Err(err.into());
        }
    }
    let status = child.wait()?;
    result?;
    Ok(status)
}

// Only host Git runs here. Tests require a supported process-tree sandbox.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn wait(child: &mut Child, deadline: Instant, cancel: &AtomicBool) -> Result<ExitStatus> {
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ok(status),
            Ok(None) => {
                if let Err(err) = active(deadline, cancel) {
                    let _ = child.kill();
                    child.wait()?;
                    return Err(err);
                }
            }
            Err(err) => {
                let _ = child.kill();
                child.wait()?;
                return Err(err.into());
            }
        }
        thread::sleep(TICK);
    }
}

fn run(
    mut cmd: Command,
    deadline: Instant,
    cancel: &AtomicBool,
    limit: usize,
) -> Result<(ExitStatus, Capture, Capture)> {
    active(deadline, cancel)?;
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let stdout = reader(child.stdout.take().expect("stdout piped"), limit);
    let stderr = reader(child.stderr.take().expect("stderr piped"), LOG_LIMIT);
    // Even a thread creation failure must go through termination and reaping.
    let stop = AtomicBool::new(true);
    let signal = if stdout.is_err() || stderr.is_err() {
        &stop
    } else {
        cancel
    };
    let status = wait(&mut child, deadline, signal);
    let out = stdout?.recv_timeout(PIPE_TIMEOUT);
    let err = stderr?.recv_timeout(PIPE_TIMEOUT);
    Ok((status?, out??, err??))
}

fn run_git(cmd: Command) -> Result<(ExitStatus, Capture, Capture)> {
    run(
        cmd,
        Instant::now() + GIT_TIMEOUT,
        &AtomicBool::new(false),
        GIT_LIMIT,
    )
}

pub(super) fn is_ancestor(cmd: Command) -> Result<bool> {
    let (status, _, err) = run_git(cmd)?;
    ensure!(
        matches!(status.code(), Some(0 | 1)),
        "git merge-base failed ({status}): {}",
        err.log().trim()
    );
    Ok(status.success())
}

pub(super) fn git_output(cmd: Command, name: &str) -> Result<String> {
    let (status, out, err) = run_git(cmd)?;
    ensure!(
        status.success(),
        "git {name} failed ({status}): {}",
        err.log().trim()
    );
    ensure!(
        !out.truncated,
        "git {name} output too large for safe validation"
    );
    String::from_utf8(out.bytes).context("Git output contained non UTF-8 data")
}

pub(super) fn run_check(
    dir: &Path,
    head: &str,
    regression: Option<(&str, &[String])>,
    batch_base: Option<&str>,
    argv: &[String],
    timeout: Duration,
    cancel: &AtomicBool,
) -> Result<Check> {
    let deadline = Instant::now()
        .checked_add(timeout)
        .context("invalid verification timeout")?;
    active(deadline, cancel)?;
    let swift = argv == [super::SWIFT_UI] && batch_base.is_some() && regression.is_none();
    let runner = if swift {
        None
    } else {
        let runner = super::Runner::parse(argv)?;
        sandbox::supported(&argv[0])?;
        Some(runner)
    };
    // Never unlink this inode. Queued processes may have opened it already.
    let _lock = acquire(
        Path::new("/tmp/willdeep-automation-heavy-v1.lock"),
        deadline,
        cancel,
    )?;
    verify(dir, head)?;
    active(deadline, cancel)?;
    let Some(runner) = runner else {
        let check = swiftui::check(
            dir,
            batch_base.context("missing SwiftUI baseline")?,
            head,
            deadline,
            cancel,
        )?;
        verify(dir, head)?;
        active(deadline, cancel)?;
        return Ok(check);
    };
    let snapshot = Snapshot::create(dir, head, regression)?;
    if argv[0] == "docker-cargo" {
        let (code, mut output) = docker::check(&snapshot, argv, deadline, cancel)?;
        runner.assess(code, &output)?;
        let mut passed = code == 0;
        if passed && let Some(base) = batch_base {
            let delta = super::changed(dir, base, head)?;
            if let Some(web) = docker::web_check(&snapshot, &delta, deadline, cancel)? {
                passed = web.passed;
                output = format!("{}\n{output}", web.output);
            }
        }
        active(deadline, cancel)?;
        verify(dir, head)?;
        return Ok(Check { passed, output });
    }
    let cmd = sandbox::command(&snapshot, argv)?;
    let (status, out, err) = run(cmd, deadline, cancel, LOG_LIMIT)?;
    active(deadline, cancel)?;
    verify(dir, head)?;
    active(deadline, cancel)?;
    ensure!(
        !out.truncated && !err.truncated,
        "verification output truncated; evidence incomplete"
    );
    let output = format!("{}\n{}", out.log(), err.log());
    let code = status.code().context("verification terminated by signal")?;
    runner.assess(code, &output)?;
    Ok(Check {
        passed: status.success(),
        output: format!("{status}\n{output}"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncation_never_becomes_partial_evidence() -> Result<()> {
        let data = Capture::drain(&b"a long result"[..], 3)?;
        assert!(data.truncated);
        assert_eq!(data.bytes.len(), 3);
        assert!(!data.log().contains("a l"));
        Ok(())
    }

    #[test]
    fn test_lock_serializes_and_queued_checks_can_stop() -> Result<()> {
        let path = std::env::temp_dir().join(format!("test-lock-{}", uuid::Uuid::new_v4()));
        let signal = AtomicBool::new(false);
        let deadline = Instant::now() + Duration::from_secs(5);
        let first = acquire(&path, deadline, &signal)?;
        assert!(acquire(&path, Instant::now() + TICK, &signal).is_err());
        let cancelled = AtomicBool::new(true);
        assert!(acquire(&path, deadline, &cancelled).is_err());
        drop(first);
        drop(acquire(&path, deadline, &signal)?);
        std::fs::remove_file(path)?;
        Ok(())
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn timeout_reaps_the_leader_before_returning() -> Result<()> {
        use std::os::unix::process::CommandExt;
        let mut child = Command::new("/bin/sleep")
            .arg("10")
            .process_group(0)
            .spawn()?;
        assert!(wait(&mut child, Instant::now(), &AtomicBool::new(false)).is_err());
        assert!(child.try_wait()?.is_some_and(|status| !status.success()));
        Ok(())
    }
}
