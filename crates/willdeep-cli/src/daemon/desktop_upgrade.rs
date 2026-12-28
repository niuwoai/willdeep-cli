//! A desktop adapter is killed on window exit. The short-lived helper must be
//! able to finish a drain it already requested even if the adapter goes away.
use std::fs::{File, OpenOptions};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

use anyhow::{Context, Result};
use fs2::FileExt;
use willdeep_runtime_protocol::TaskStatus;

use super::{
    DEFAULT_HANDOFF_TIMEOUT_SECONDS, DaemonPaths, DaemonState, HandoffMode, append_log,
    desktop_presence, detached_spawn, load_state, private_options, probe, runtime_client,
};
use willdeep_core::VERSION;

const BUSY_RECHECK: Duration = Duration::from_secs(5);
const FAILURE_RECHECK: Duration = Duration::from_secs(20);

/// Only compare supported release formats. An unknown build must not replace
/// another Runtime, even when the strings differ.
pub(crate) fn version_is_older(a: &str, b: &str) -> bool {
    fn number(raw: &str) -> Option<u64> {
        raw.bytes()
            .all(|b| b.is_ascii_digit())
            .then(|| raw.parse().ok())
            .flatten()
    }
    fn parse(value: &str) -> Option<(u64, u64, u64, (bool, u64))> {
        let (core, rank) = match value.trim().split_once('-') {
            Some((core, pre)) => (core, (false, number(pre.strip_prefix("rc")?)?)),
            None => (value.trim(), (true, 0)),
        };
        let mut parts = core.split('.').map(number);
        let parsed = (parts.next()??, parts.next()??, parts.next()??, rank);
        parts.next().is_none().then_some(parsed)
    }
    matches!((parse(a), parse(b)), (Some(current), Some(target)) if current < target)
}

pub(crate) fn schedule(home: &Path, current: &str) {
    if !version_is_older(current, VERSION) {
        return;
    }
    if let Err(error) = spawn_helper(home) {
        eprintln!("Could not schedule desktop Runtime upgrade: {error}");
    }
}

fn spawn_helper(home: &Path) -> Result<()> {
    super::allow_daemon_start()?;
    let log = append_log(&DaemonPaths::new(home).log)?;
    let mut command = Command::new(std::env::current_exe()?);
    command
        .arg("desktop-runtime-upgrade")
        .env("WILLDEEP_HOME", home)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(log);
    detached_spawn::configure_detached(&mut command)?;
    let mut child = tokio::process::Command::from(command).spawn()?;
    tokio::spawn(async move {
        if let Err(error) = child.wait().await {
            eprintln!("Could not reap desktop upgrade helper: {error}");
        }
    });
    Ok(())
}

fn try_lease(paths: &DaemonPaths) -> Result<Option<File>> {
    let mut options = OpenOptions::new();
    options.create(true).truncate(false).read(true).write(true);
    private_options(&mut options);
    let file = options.open(paths.directory.join("desktop-upgrade.lock"))?;
    match FileExt::try_lock_exclusive(&file) {
        Ok(()) => Ok(Some(file)),
        Err(error) if error.raw_os_error() == fs2::lock_contended_error().raw_os_error() => {
            Ok(None)
        }
        Err(error) => Err(error.into()),
    }
}

fn unfinished(status: TaskStatus) -> bool {
    !matches!(
        status,
        TaskStatus::Completed
            | TaskStatus::Partial
            | TaskStatus::Failed
            | TaskStatus::Cancelled
            | TaskStatus::Interrupted
    )
}

pub(super) async fn unfinished_tasks(state: &DaemonState) -> Result<usize> {
    let tasks = runtime_client(state)?
        .tasks()
        .await
        .context("list Runtime tasks")?
        .into_result()
        .map_err(|error| anyhow::anyhow!("list Runtime tasks: {error:?}"))?;
    Ok(tasks.iter().filter(|task| unfinished(task.status)).count())
}

#[derive(Debug, PartialEq)]
enum Outcome {
    Done,
    Busy,
    Upgraded,
}

async fn attempt(home: &Path, paths: &DaemonPaths) -> Result<Outcome> {
    let Some(_lease) = try_lease(paths)? else {
        return Ok(Outcome::Busy);
    };
    let state = load_state(&paths.state)?;
    let health = probe(&state).await?;
    if !version_is_older(&health.version, VERSION) {
        return Ok(Outcome::Done);
    }
    if health.status != "ok" || unfinished_tasks(&state).await? != 0 {
        return Ok(Outcome::Busy);
    }

    // Keep the same authenticated connection target. The server's drain gate
    // handles concurrent submissions, automation jobs and newly opened approvals.
    super::upgrade_from(
        home,
        state,
        DEFAULT_HANDOFF_TIMEOUT_SECONDS,
        HandoffMode::Upgrade { force: false },
        crate::i18n::Language::En,
        &|_| {},
    )
    .await?;
    let replacement = probe(&load_state(&paths.state)?).await?;
    if replacement.status == "ok" && replacement.version == VERSION {
        return Ok(Outcome::Upgraded);
    }
    Ok(Outcome::Busy)
}

pub(crate) async fn run(home: &Path) -> Result<()> {
    let paths = DaemonPaths::new(home);
    let mut warned = false;
    while desktop_presence::active(home)? {
        let delay = match attempt(home, &paths).await {
            Ok(Outcome::Done) => return Ok(()),
            Ok(Outcome::Upgraded) => {
                eprintln!("Desktop Runtime handoff verified at {VERSION}");
                return Ok(());
            }
            Ok(Outcome::Busy) => BUSY_RECHECK,
            Err(_) => {
                // No forced stop or downgrade, including on an unknown task list
                // or a 409 from an active automation. Never log task contents.
                if !warned {
                    eprintln!("Desktop Runtime handoff to {VERSION} deferred; will retry");
                    warned = true;
                }
                FAILURE_RECHECK
            }
        };
        tokio::time::sleep(delay).await;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compare_release_versions_without_downgrading() {
        for (running, target, expected) in [
            ("0.201.0", "0.202.0-rc1", true),
            ("0.201.0-rc9", "0.201.0-rc10", true),
            ("0.201.0-rc3", "0.201.0", true),
            ("0.201.0", "0.201.0-rc4", false),
            ("0.201.0", "0.201.0", false),
            ("0.202.0", "0.201.0", false),
            ("local", "0.201.0", false),
            ("0.201.0", "0.202.0-beta1", false),
        ] {
            assert_eq!(version_is_older(running, target), expected);
        }
    }

    #[test]
    fn queued_running_and_human_gated_tasks_defer_handoff() {
        use TaskStatus::*;
        assert!(
            [Queued, Running, WaitingApproval, WaitingAnswer, Cancelling]
                .into_iter()
                .all(unfinished)
        );
        assert!(
            [Completed, Partial, Failed, Cancelled, Interrupted]
                .into_iter()
                .all(|status| !unfinished(status))
        );
    }

    #[test]
    fn only_one_helper_can_handoff_at_a_time() {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let paths = DaemonPaths::new(&dir);
        std::fs::create_dir_all(&paths.directory).unwrap();
        let lease = try_lease(&paths).unwrap().unwrap();
        assert!(try_lease(&paths).unwrap().is_none());
        drop(lease);
        assert!(try_lease(&paths).unwrap().is_some());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
