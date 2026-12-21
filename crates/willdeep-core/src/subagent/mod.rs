//! Delegated workers: the trades the parent Agent may dispatch, the contract
//! it dispatches them with, and the runtime that holds them to it.
//!
//! Split by responsibility rather than by type, because these four halves
//! change for different reasons:
//!
//! - [`types`] — the dispatch contract (shells, write scopes, task packets).
//!   Pure data, depended on by everything else, depending on nothing.
//! - [`profiles`] — the static trade table: window tiers, payload caps and
//!   the relay's hosted job-prompt models. Edited when a trade is added or
//!   retuned.
//! - [`catalog`] — dispatch: circuit breaker, write-set approval, verifier
//!   safety gate, worktree policy, background lifecycle.
//! - [`runner`] — execution: the attempt loop, the isolated child agent and
//!   the verifier that decides done, with [`brief`] composing the opening
//!   message and [`audit`] spot-checking what a report-only run cited.
//!
//! The public path stays `willdeep_core::subagent::*`; everything callers
//! used before the split is re-exported here.

mod audit;
mod brief;
mod catalog;
mod checkpoint;
pub(crate) mod runs;
pub use runs::AgentRunStore;
mod delegation;
mod dispatch_store;
mod external_policy;
mod external_stage;
pub(crate) use delegation::split_composer_files;
pub use delegation::{DelegationIntent, DelegationMode};
pub use external_policy::{ExternalAgents, ExternalKind};
pub(crate) use external_policy::{
    check_external_command, current_external_intent, steer_external_workers, with_external_intent,
};
pub mod evaluation;
mod execution_failure;
pub mod execution_stats;
pub mod external_agy;
mod file_leases;
pub mod free_review;
mod profiles;
mod runner;
pub(crate) mod scheduler;
pub(crate) use runner::{worker_base_section, worker_prompt_parts_with};
pub use scheduler::AgentTeamSettings;
mod text;
mod types;

#[cfg(test)]
mod test_support;

pub use audit::{CitationAudit, audit_citations};
pub use catalog::{DispatchModel, SubagentCatalog, TierBinding};
pub use external_agy::{
    AgySubagentConfig, ClaudeSubagentConfig, CodexSubagentConfig, ExternalSubagentExecutor,
    VALID_AGY_EFFORTS, VALID_AGY_MODES, resolve_agy_binary, resolve_claude_binary,
    resolve_codex_binary, validate_agy_effort, validate_agy_mode,
};
pub use profiles::{
    HOSTED_WORKER_MODEL_PREFIX, STANDARD_WINDOW, WORKER_WINDOW_BALANCED, WORKER_WINDOW_STANDARD,
    WORKER_WINDOW_WIDE, builtin_profiles, hosted_worker_model,
};
pub use types::{
    ModelSelection, PUBLIC_SUBAGENT_IDS, SubagentProfile, SubagentShell, SubagentWriteScope,
    TaskPacket, TaskVerifier, public_profile_id, public_trade_contract, validate_models,
};

pub use types::{SpawnAgentArgs, WorkflowDispatchIdentity, WorkflowExecutionLimits};
