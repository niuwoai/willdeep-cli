//! A view of the running parent's catalog. Never expose instructions, provider
//! endpoints or credentials, and grant no authority from this projection.
use super::*;
use crate::subagent::{DelegationMode, SubagentShell};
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
        let mut available = BTreeMap::new();
        profiles
            .values()
            .filter(|p| Self::is_external_profile_id(&p.id))
            .filter_map(|p| {
                let profile = project(Cow::Borrowed(p)).ok()?;
                let executor = profile.external_executor.as_ref();
                if let Some(cli) = executor
                    && (self.external_agents.mode(cli.name()) == DelegationMode::Off
                        || !*available
                            .entry(cli.name())
                            .or_insert_with(|| cli.resolve_binary().is_some()))
                {
                    return None;
                }
                let model = match executor {
                    Some(cli) => cli.model().map(str::to_owned),
                    None if !profile.models.is_empty() && !profile.definition_model_bound => None,
                    None => profile
                        .model
                        .clone()
                        .or_else(|| crate::provider::provider_model(profile.provider.as_ref())),
                };
                Some(ReadOnlyAgentProfile {
                    id: profile.id.clone(),
                    model,
                    agy: executor.is_some_and(|cli| cli.name() == "agy"),
                    executor: executor.map(|cli| cli.name().to_owned()),
                })
            })
            .collect()
    }
}

pub(super) fn restrict(profile: SubagentProfile) -> Result<SubagentProfile, AgentError> {
    let profile = project(Cow::Owned(profile))?.into_owned();
    if let Some(cli) = &profile.external_executor
        && cli.resolve_binary().is_none()
    {
        return Err(AgentError::SubagentBlocked(format!(
            "{} is unavailable on this host",
            cli.name()
        )));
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
