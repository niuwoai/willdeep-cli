//! Public projection of a frozen dispatch and a host-observed terminal check.
use super::*;
use crate::WorkerTier;
use willdeep_runtime_protocol::agent_team::{WorkerCheck, WorkerExecution, WorkerVerification};

impl RunRequest {
    /// Project only catalog-owned identifiers. Never copy a task, prompt, command,
    /// credentials, provider configuration, or model-reported verdict.
    pub(super) fn worker(&self) -> Option<WorkerExecution> {
        let execution = &self.dispatch["execution"];
        let profile = super::super::execution_stats::execution_profile(execution["id"].as_str()?)?;
        let requested_tier = self.dispatch["args"]["worker_tier"]
            .as_str()
            .and_then(|name| {
                if name.trim().eq_ignore_ascii_case("auto") {
                    Some("auto".into())
                } else {
                    WorkerTier::parse(name).map(|tier| tier.as_str().to_owned())
                }
            });
        let bound_tier = execution["tier"]
            .as_str()
            .and_then(WorkerTier::parse)
            .map(|tier| tier.as_str().to_owned());
        Some(WorkerExecution {
            executor: self.dispatch["args"]["executor"]
                .as_str()
                .filter(|name| matches!(*name, "claude" | "codex" | "agy"))
                .map(str::to_owned),
            profile,
            requested_tier,
            bound_tier,
            auto_reason: serde_json::from_value(execution["auto_reason"].clone()).ok(),
            verification: WorkerVerification::Unverified,
        })
    }

    pub(crate) fn settle_worker(
        &self,
        result: &mut crate::background::TaskResult,
        check: Option<WorkerCheck>,
    ) -> WorkerVerification {
        use crate::background::BackgroundTaskStatus;
        let Some(mut worker) = self.worker() else {
            return WorkerVerification::Unverified;
        };
        // A task that merely returned text has no process exit code. Bind a real
        // observation to the exact declared verifier and terminal lifecycle.
        result.exit_code = None;
        let declared = &self.dispatch["args"]["task"]["verifier"];
        if let Some(check) = check
            && check.attempts > 0
            && let Some(command) = declared["command"].as_str()
            && crate::agent_definition::digest(command.as_bytes()) == check.command_sha256
            && declared["expected_exit_code"].as_i64().unwrap_or(0)
                == i64::from(check.expected_exit_code)
        {
            let matched = check.exit_code == check.expected_exit_code;
            let exit_code = check.exit_code;
            worker.verification = match (&result.status, matched) {
                (BackgroundTaskStatus::Completed, true) => WorkerVerification::Passed(check),
                (BackgroundTaskStatus::Failed, false) => WorkerVerification::Failed(check),
                _ => WorkerVerification::Unverified,
            };
            if !matches!(worker.verification, WorkerVerification::Unverified) {
                result.exit_code = Some(exit_code);
            }
        }
        let receipt = serde_json::json!({"model": self.model, "worker": &worker});
        result.output.push_str("\n[worker-result] ");
        result.output.push_str(&receipt.to_string());
        worker.verification
    }
}
