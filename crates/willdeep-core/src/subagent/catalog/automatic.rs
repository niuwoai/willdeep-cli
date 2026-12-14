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
        if profile.definition_model_bound {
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
