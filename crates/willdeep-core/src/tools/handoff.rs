//! Adopt a foreground command that outlived its deadline as a background task.
//!
//! The command keeps its process group and both output streams; only the
//! blocking wait ends. The tool result returns the job handle and the output
//! captured so far, and the registry delivers the completion notice later.

use crate::background::{BackgroundTaskKind, BackgroundTaskStatus, TaskResult};
use crate::execution::CaptureHandoff;

use super::ToolRegistry;

pub(super) fn adopted_job_id(line: &str) -> Option<&str> {
    let (timeout, job) = line
        .strip_prefix("Command did not complete within its ")?
        .split_once("-second timeout and was moved to the background (job ")?;
    timeout.parse::<u64>().ok()?;
    job.strip_suffix(").")
}

impl ToolRegistry {
    pub(super) fn adopt_timed_out_command(
        &self,
        mut handoff: CaptureHandoff,
        label: String,
        timeout: u64,
    ) -> String {
        let partial = handoff.partial_output();
        // This is a continuation of the same invocation, never a fresh detached
        // job. Scheduling delays count against the original run budget.
        let grace = std::time::Duration::from_secs(super::DEFAULT_COMMAND_TIMEOUT_SECS);
        let available = self
            .remaining_execution_time()
            .map_or(grace, |budget| grace.min(budget));
        let deadline = tokio::time::Instant::now() + available;
        let seconds = available.as_secs_f64().ceil() as u64;
        let job_id = self
            .background
            .start_once(BackgroundTaskKind::Shell, label, async move {
                match tokio::time::timeout_at(deadline, handoff.finish()).await
                {
                    Ok(Ok(output)) => {
                        let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
                        text.push_str(&String::from_utf8_lossy(&output.stderr));
                        TaskResult {
                            status: if output.status.success() {
                                BackgroundTaskStatus::Completed
                            } else {
                                BackgroundTaskStatus::Failed
                            },
                            exit_code: output.status.code(),
                            output: text,
                        }
                    }
                    Ok(Err(error)) => TaskResult {
                        status: BackgroundTaskStatus::LaunchFailed,
                        exit_code: Some(-1),
                        output: error.to_string(),
                    },
                    Err(_) => TaskResult {
                        status: BackgroundTaskStatus::TimedOut,
                        exit_code: None,
                        output: format!(
                            "Background time budget expired (up to {seconds}s). {}\nCheck prior effects before retrying. Narrow the command or use an explicit background deadline for longer work.",
                            handoff.abort().await
                        ),
                    },
                }
            });
        format!(
            "Command did not complete within its {timeout}-second timeout and was moved to the background (job {job_id}).\nIt is still running for at most {seconds} more seconds within the run budget; do not start a second copy.\nOutput so far:\n{partial}\nYou will be notified when it finishes; use get_job_output to inspect progress and kill_job to stop it."
        )
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::tools::{ApprovalMode, CommandArgs};
    use std::time::Duration;

    #[tokio::test]
    async fn handoff_honors_parent_deadline_keeps_output_and_does_not_restart() {
        let root = std::env::temp_dir().join(format!("handoff-budget-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let registry = ToolRegistry::new(&root, ApprovalMode::FullAccess).unwrap();
        let mut events = registry.background.subscribe();
        registry.set_execution_deadline(Some(
            tokio::time::Instant::now() + Duration::from_millis(2300),
        ));
        let notice = registry
            .run_command(CommandArgs {
                cwd: None,
                command:
                    "printf x >> count; echo before; sleep 1.2; echo after >&2; sleep 2; touch late"
                        .into(),
                timeout_seconds: Some(1),
                label: None,
                run_in_background: None,
                preview: false,
                network: None,
            })
            .await
            .unwrap();
        assert!(notice.contains("moved to the background"), "{notice}");
        let event = tokio::time::timeout(Duration::from_secs(4), events.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(event.snapshot.status, BackgroundTaskStatus::TimedOut);
        assert_eq!(
            adopted_job_id(notice.lines().next().unwrap()),
            Some(event.snapshot.id.as_str())
        );
        assert!(!registry.background_command_failed(&notice));
        let output = registry.background.full_output(&event.snapshot.id).unwrap();
        assert!(
            output.contains("before") && output.contains("after"),
            "{output}"
        );
        tokio::time::sleep(Duration::from_millis(1150)).await;
        assert_eq!(std::fs::read_to_string(root.join("count")).unwrap(), "x");
        assert!(!root.join("late").exists());
        std::fs::remove_dir_all(root).unwrap();
    }
}
