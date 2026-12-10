//! Adopt a foreground command that outlived its deadline as a background task.
//!
//! The command keeps its process group and both output streams; only the
//! blocking wait ends. The tool result returns the job handle and the output
//! captured so far, and the registry delivers the completion notice later.

use crate::background::{BackgroundTaskKind, BackgroundTaskStatus, TaskResult};
use crate::execution::CaptureHandoff;

use super::ToolRegistry;

impl ToolRegistry {
    pub(super) fn adopt_timed_out_command(
        &self,
        handoff: CaptureHandoff,
        label: String,
        timeout: u64,
    ) -> String {
        let partial = handoff.partial_output();
        let background_timeout = super::command_wait::timeout_seconds(None, None, true);
        let job_id = self
            .background
            .start_once(BackgroundTaskKind::Shell, label, async move {
                match tokio::time::timeout(
                    std::time::Duration::from_secs(background_timeout),
                    handoff.finish(),
                )
                .await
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
                            "command timed out after {background_timeout} seconds in the background"
                        ),
                    },
                }
            });
        format!(
            "Command did not complete within its {timeout}-second timeout and was moved to the background (job {job_id}).\nIt is still running; do not start a second copy.\nOutput so far:\n{partial}\nYou will be notified when it finishes; use get_job_output to inspect progress and kill_job to stop it."
        )
    }
}
