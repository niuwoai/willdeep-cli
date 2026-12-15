//! A view of the running parent's catalog. Never expose instructions, provider
//! endpoints or credentials, and grant no authority from this projection.
use super::*;
use crate::subagent::{ExternalSubagentExecutor, SubagentShell};
use std::borrow::Cow;
use willdeep_runtime_protocol::agent_team::ReadOnlyAgentProfile;

impl SubagentCatalog {
    /// Syntax check shared by Web, TUI and the daemon. Installation and actual
    /// capabilities are checked inside the owning Harness on every dispatch.
    pub fn is_external_profile_id(id: &str) -> bool {
        matches!(
            id,
            "generalist"
                | "reviewer"
                | "reader"
                | "judge"
                | "log_inspector"
                | "git_detective"
                | "scout"
        ) || ["user/", "official/"].iter().any(|prefix| {
            id.strip_prefix(prefix)
                .is_some_and(|name| !name.is_empty() && crate::agent_definition::valid_id(id))
        })
    }

    pub fn read_only_profiles(&self) -> Vec<ReadOnlyAgentProfile> {
        let profiles = self.profile_snapshot();
        let available = std::cell::OnceCell::new();
        profiles
            .values()
            .filter(|p| Self::is_external_profile_id(&p.id))
            .filter_map(|p| {
                let profile = project(Cow::Borrowed(p)).ok()?;
                let agy = profile.external_executor.is_some();
                if agy
                    && !*available.get_or_init(|| crate::subagent::resolve_agy_binary().is_some())
                {
                    return None;
                }
                let model = match &profile.external_executor {
                    Some(ExternalSubagentExecutor::Agy(config)) => config.model.clone(),
                    None if !profile.models.is_empty() && !profile.definition_model_bound => None,
                    None => profile
                        .model
                        .clone()
                        .or_else(|| crate::provider::provider_model(profile.provider.as_ref())),
                };
                Some(ReadOnlyAgentProfile {
                    id: profile.id.clone(),
                    model,
                    agy,
                })
            })
            .collect()
    }
}

pub(super) fn restrict(profile: SubagentProfile) -> Result<SubagentProfile, AgentError> {
    let profile = project(Cow::Owned(profile))?.into_owned();
    if profile.external_executor.is_some() && crate::subagent::resolve_agy_binary().is_none() {
        return Err(AgentError::SubagentBlocked(
            "agy is unavailable on this host".into(),
        ));
    }
    Ok(profile)
}

fn project(mut profile: Cow<'_, SubagentProfile>) -> Result<Cow<'_, SubagentProfile>, AgentError> {
    // Only these two built-ins support a reduced, shell-free mode. Never turn
    // a writing/command specialist into an externally launchable worker.
    if profile.definition.is_none() && matches!(profile.id.as_str(), "generalist" | "git_detective")
    {
        let profile = profile.to_mut();
        profile.write_scope = SubagentWriteScope::None;
        profile
            .tool_names
            .retain(|name| enqueue::READ_ONLY_TOOLS.contains(&name.as_str()));
    }
    enqueue::validate_external_profile(&profile)?;
    if profile.worktree != SubagentWorktreePolicy::Shared
        || profile.tool_names.is_empty()
        || (profile.definition.is_none() && !SubagentCatalog::is_external_profile_id(&profile.id))
    {
        return Err(AgentError::SubagentBlocked(
            "role cannot run as a read-only child".into(),
        ));
    }
    if profile.shell != SubagentShell::None {
        profile.to_mut().shell = SubagentShell::None;
    }
    Ok(profile)
}
