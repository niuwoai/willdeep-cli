//! Explicit opt-in to routing by the admitted task shape. No prompt interpretation,
//! model discovery, provider creation, or automatic expert admission.
use super::*;
use crate::WorkerTier;
use willdeep_runtime_protocol::agent_team::WorkerRouteReason;

impl SubagentCatalog {
    /// Enable only when the host permits automatic use of its configured advanced binding.
    pub fn with_auto_worker_routing(mut self, enabled: bool) -> Self {
        self.auto_worker_routing = enabled;
        self
    }

    pub(super) fn select_worker_tier(
        &self,
        args: &SpawnAgentArgs,
        profile: &SubagentProfile,
        targets: Option<&BTreeSet<PathBuf>>,
    ) -> (Option<WorkerTier>, Option<WorkerRouteReason>) {
        use WorkerRouteReason::*;
        let Some(request) = args.worker_tier.as_deref() else {
            return (None, None);
        };
        if !request.trim().eq_ignore_ascii_case("auto") {
            return (WorkerTier::parse(request), None);
        }
        if profile.definition_model_bound || profile.external_executor.is_some() {
            return (None, Some(PinnedDefinition));
        }
        if !self.auto_worker_routing {
            return (None, Some(RoutingDisabled));
        }
        // Count approved writes, never a claimed file list or an arbitrary keyword.
        // An inspection has to span distinct inputs to justify a larger model.
        let reason = if targets.is_some_and(|set| set.len() >= 2) {
            MultipleWriteTargets
        } else if args.task.as_ref().is_some_and(|task| {
            let mut files = BTreeSet::new();
            task.read_files
                .iter()
                .chain(&task.relevant_files)
                .map(|path| path.trim())
                .filter(|path| !path.is_empty())
                .any(|path| files.insert(Path::new(path)) && files.len() >= 4)
        }) {
            BroadInspection
        } else if self.tier_bindings.contains_key(&WorkerTier::Advanced)
            && let Some(key) = retry_key(args, profile, targets)
            && let Ok(mut failures) = self.failures.lock()
            && let Some(state) = failures.get_mut(&profile.id)
            && state.retry_key == Some(key)
            && state.last_failure.elapsed() < std::time::Duration::from_secs(300)
        {
            // Consume the hint under the same lock. No task is created here:
            // only a new, explicitly requested, identical inspection may upgrade.
            state.retry_key = None;
            RetryAfterFailure
        } else {
            return (None, Some(RoleDefault));
        };
        if self.tier_bindings.contains_key(&WorkerTier::Advanced) {
            (Some(WorkerTier::Advanced), Some(reason))
        } else {
            (None, Some(AdvancedUnavailable))
        }
    }
}

/// One non-reversible fingerprint per failed role, valid for this parent only.
/// No workflow, write, shell, MCP, external executor, verifier or pinned route.
pub(super) fn retry_key(
    args: &SpawnAgentArgs,
    profile: &SubagentProfile,
    targets: Option<&BTreeSet<PathBuf>>,
) -> Option<[u8; 32]> {
    use sha2::{Digest, Sha256};
    if !args
        .worker_tier
        .as_deref()
        .is_some_and(|t| t.trim().eq_ignore_ascii_case("auto"))
        || args.workflow_owner.is_some()
        || args.target_command.is_some()
        || args.target_file.is_some()
        || args
            .task
            .as_ref()
            .is_some_and(|t| t.verifier.is_some() || !t.write_files.is_empty())
        || args.mcp_servers.is_some()
        || targets.is_some()
        || profile.definition.is_some()
        || profile.definition_model_bound
        || profile.external_executor.is_some()
        || profile.shell != crate::subagent::SubagentShell::None
        || profile.id == "generalist"
        || enqueue::validate_external_profile(profile).is_err()
    {
        return None;
    }
    Some(Sha256::digest(serde_json::to_vec(args).ok()?).into())
}
