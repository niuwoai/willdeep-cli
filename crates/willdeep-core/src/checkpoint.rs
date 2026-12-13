//! Durable run boundaries. A pending call is evidence of uncertainty, never a replay request.

use serde::{Deserialize, Serialize};

use crate::agent::{AgentError, AgentOutcome};
use crate::types::{Message, Role};

mod verification_migration;

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CheckpointStatus {
    #[default]
    Running,
    Completed,
    Partial,
    Failed,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct CheckpointMetadata {
    #[serde(default)]
    pub agent_reports_received: std::collections::BTreeSet<uuid::Uuid>,
    #[serde(default)]
    pub runtime_parameters: Option<crate::runtime_parameters::RuntimeParameters>,
    #[serde(default)]
    pub runtime_parameters_sha256: Option<String>,
    #[serde(default)]
    pub required_verifications: Vec<String>,
    #[serde(default)]
    pub verification_evidence: Vec<VerificationEvidence>,
    #[serde(default)]
    pub verification_baseline: Option<String>,
    /// An unattributed workspace change stopped the previous run. A host
    /// continuation keeps that pause; it is not a reason to request tests.
    #[serde(default)]
    pub completion_scope_uncertain: bool,
    #[serde(default)]
    pub completion_patch: Option<CompletionPatchEvidence>,
    pub status: CheckpointStatus,
    pub turns: usize,
    pub input_tokens: u64,
    pub output_tokens: u64,
    /// These calls may have started. Their side effects must be reconciled before any retry.
    pub pending_call_ids: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct VerificationEvidence {
    /// Only a digest of the checked inputs. Older checkpoints require a fresh check.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope_digest: Option<[u8; 32]>,
    pub snapshot_id: Option<String>,
    pub command: String,
    pub status: crate::tools::VerificationStatus,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct CompletionPatchEvidence {
    pub workspace: std::path::PathBuf,
    pub contract: crate::tools::CompletionContract,
    pub baseline: std::collections::BTreeMap<String, [u8; 32]>,
}

#[derive(Clone, Debug)]
pub struct RunCheckpoint {
    pub plan: Option<crate::conversation::Plan>,
    pub metadata: CheckpointMetadata,
    pub messages: Vec<Message>,
    /// A completed summary of this checkpoint's durable message prefix.
    pub context_summary: Option<crate::context_summary::ContextSummary>,
    /// 当前目标的快照（没有目标时为 `None`）。与消息同一次写入：重启后预算与
    /// 验收清单接着算，不会和对话脱节。
    pub goal: Option<crate::goal::GoalState>,
}

pub trait CheckpointSink: Send + Sync {
    /// Ordinary operator input starts a verification scope; recovery and host
    /// continuations keep the unfinished task's original scope.
    fn is_new_input(&self) -> bool {
        false
    }
    fn current_plan(&self) -> Result<Option<crate::conversation::Plan>, String> {
        Ok(None)
    }
    fn completion_patch(&self) -> Result<Option<CompletionPatchEvidence>, String> {
        Ok(None)
    }
    fn required_verifications(&self) -> Result<Vec<String>, String> {
        Ok(Vec::new())
    }
    fn verification_evidence(&self) -> Result<Vec<VerificationEvidence>, String> {
        Ok(Vec::new())
    }
    /// A guard held for the entire run. Dropping a cancelled run releases it.
    fn acquire_run(&self) -> Result<Option<Box<dyn Send + Sync>>, String> {
        Ok(None)
    }
    /// An unfinished run retains its original verification baseline.
    fn verification_baseline(&self) -> Result<Option<String>, String> {
        Ok(None)
    }
    /// A host continuation inherits an unattributed change from the same run.
    /// Missing metadata is conservative: the pause stays until it can be read.
    fn completion_scope_uncertain(&self) -> Result<bool, String> {
        Ok(false)
    }
    /// Must durably save before returning. Failure prevents the next side effect.
    fn save(&self, checkpoint: &RunCheckpoint) -> Result<(), String>;
}

pub(crate) struct CheckpointRecorder<'a> {
    pub plan: Option<crate::conversation::Plan>,
    pub context_summary: Option<crate::context_summary::ContextSummary>,
    completion_patch: Option<CompletionPatchEvidence>,
    background: Option<&'a crate::BackgroundTaskRegistry>,
    sink: Option<&'a dyn CheckpointSink>,
    latest: Option<RunCheckpoint>,
    retain_memory: bool,
    verification_baseline: Option<String>,
    verification_resumed: bool,
    completion_scope_uncertain: bool,
    stream_prefix: Option<usize>,
    stream_saved: bool,
    stream_dirty: bool,
    pending_stream_bytes: usize,
    // A failed save may have replaced disk history before reporting an error.
    // Only a successful record establishes a boundary safe for later rewrites.
    save_uncertain: bool,
    evidence_source: Option<&'a crate::tools::ToolRegistry>,
    goal_source: Option<&'a crate::goal::GoalContinuation>,
    runtime_parameters: Option<crate::runtime_parameters::RuntimeParameters>,
}

pub(crate) const STREAM_CHECKPOINT_INTERVAL: std::time::Duration =
    std::time::Duration::from_millis(250);
const STREAM_CHECKPOINT_BYTES: usize = 16 * 1024;

impl<'a> CheckpointRecorder<'a> {
    pub fn new(sink: Option<&'a dyn CheckpointSink>) -> Self {
        Self {
            plan: None,
            context_summary: None,
            completion_patch: None,
            background: None,
            sink,
            latest: None,
            retain_memory: false,
            verification_baseline: None,
            verification_resumed: false,
            completion_scope_uncertain: false,
            stream_prefix: None,
            stream_saved: false,
            stream_dirty: false,
            pending_stream_bytes: 0,
            save_uncertain: false,
            evidence_source: None,
            goal_source: None,
            runtime_parameters: None,
        }
    }

    pub fn retain_for_deadline(&mut self) {
        self.retain_memory = true;
    }

    pub fn restore_plan(&self) -> Result<Option<crate::conversation::Plan>, AgentError> {
        self.sink
            .map(|sink| sink.current_plan())
            .transpose()
            .map(Option::flatten)
            .map_err(AgentError::Checkpoint)
    }

    pub(crate) fn reconcile_plan_jobs(
        &mut self,
        tools: &crate::tools::ToolRegistry,
    ) -> Result<Option<crate::conversation::Plan>, AgentError> {
        if !tools.reconcile_plan_jobs(&mut self.plan) {
            return Ok(None);
        }
        if let Some(checkpoint) = &mut self.latest {
            checkpoint.plan = self.plan.clone();
            if !self.save_uncertain
                && let Some(sink) = self.sink
            {
                self.save_uncertain = true;
                sink.save(checkpoint).map_err(AgentError::Checkpoint)?;
                self.save_uncertain = false;
            }
        }
        Ok(self.plan.clone())
    }

    pub fn deadline_outcome(&self) -> AgentOutcome {
        let latest = self.latest.as_ref();
        AgentOutcome {
            final_text: "Run time budget exhausted. Partial changes and pending calls are retained; completion is unverified.".into(),
            turns: latest.map_or(0, |c| c.metadata.turns),
            messages: latest.map_or_else(Vec::new, |c| c.messages.clone()),
            stop_reason: crate::agent::AgentStopReason::BudgetLimited,
            input_tokens: latest.map_or(0, |c| c.metadata.input_tokens),
            output_tokens: latest.map_or(0, |c| c.metadata.output_tokens),
            first_response_millis: None,
            context_summary: None,
        }
    }

    /// 每次落检查点时顺带写目标快照。
    pub fn watch_goal(&mut self, goal: Option<&'a crate::goal::GoalContinuation>) {
        self.goal_source = goal;
    }

    pub fn watch_background(&mut self, background: Option<&'a crate::BackgroundTaskRegistry>) {
        self.background = background;
    }

    pub fn watch_runtime_parameters(
        &mut self,
        parameters: Option<crate::runtime_parameters::RuntimeParameters>,
    ) {
        self.runtime_parameters = parameters;
    }

    fn goal_snapshot(&self) -> Option<crate::goal::GoalState> {
        self.goal_source.and_then(|goal| goal.snapshot())
    }

    pub fn initialize_evidence(
        &mut self,
        tools: &'a crate::tools::ToolRegistry,
    ) -> Result<(), AgentError> {
        let evidence = self
            .sink
            .map(|sink| sink.verification_evidence())
            .transpose()
            .map_err(AgentError::Checkpoint)?
            .unwrap_or_default();
        if self.sink.is_some_and(|sink| sink.is_new_input()) {
            tools.begin_verification_input();
        }
        tools.restore_verification_evidence(evidence);
        if let Some(sink) = self.sink {
            tools
                .restore_required_verifications(
                    &sink
                        .required_verifications()
                        .map_err(AgentError::Checkpoint)?,
                )
                .map_err(AgentError::Checkpoint)?;
        }
        self.evidence_source = Some(tools);
        Ok(())
    }

    fn refresh_evidence(&mut self) {
        if let (Some(tools), Some(checkpoint)) = (self.evidence_source, self.latest.as_mut()) {
            let evidence = tools.verification_evidence();
            let required = tools.required_verifications();
            if checkpoint.metadata.required_verifications != required {
                checkpoint.metadata.required_verifications = required;
                self.stream_dirty = true;
            }
            if checkpoint.metadata.verification_evidence != evidence {
                checkpoint.metadata.verification_evidence = evidence;
                self.stream_dirty = true;
            }
        }
    }

    pub fn initialize_verification(&mut self, current: Option<String>) -> Result<(), AgentError> {
        let previous = self
            .sink
            .map(|sink| sink.verification_baseline())
            .transpose()
            .map_err(AgentError::Checkpoint)?
            .flatten();
        // A raw sink denotes a same-task/host run, including the first host
        // execution before a baseline has been persisted. Only the explicit
        // new-input wrapper opts into an independent operator scope.
        let host_continuation = self.sink.is_some_and(|sink| !sink.is_new_input());
        self.verification_resumed = previous.is_some() || host_continuation;
        self.completion_scope_uncertain = host_continuation
            && self
                .sink
                .is_some_and(|sink| sink.completion_scope_uncertain().unwrap_or(true));
        self.verification_baseline = previous.or(current);
        Ok(())
    }

    pub fn is_new_input(&self) -> bool {
        self.sink.is_some_and(|sink| sink.is_new_input())
    }

    pub fn verification_resumed(&self) -> bool {
        self.verification_resumed
    }

    pub fn completion_scope_uncertain(&self) -> bool {
        self.completion_scope_uncertain
    }

    pub fn set_completion_scope_uncertain(&mut self, uncertain: bool) {
        self.completion_scope_uncertain = uncertain;
    }

    pub fn verification_baseline(&self) -> Option<&str> {
        self.verification_baseline.as_deref()
    }

    pub fn initialize_patch_contract(
        &mut self,
        tools: &crate::tools::ToolRegistry,
    ) -> Result<(), AgentError> {
        let current = tools.completion_patch_evidence()?;
        let previous = self
            .sink
            .map(|sink| sink.completion_patch())
            .transpose()
            .map_err(AgentError::Checkpoint)?
            .flatten();
        self.completion_patch = match previous {
            Some(previous) => {
                if !current.as_ref().is_some_and(|c| {
                    c.workspace == previous.workspace && c.contract == previous.contract
                }) {
                    return Err(AgentError::Checkpoint("Cannot change or remove an unfinished task's completion contract or workspace; restore its original scope or start a new task.".into()));
                }
                Some(previous)
            }
            None => current,
        };
        Ok(())
    }

    pub fn patch_baseline(&self) -> Option<&std::collections::BTreeMap<String, [u8; 32]>> {
        self.completion_patch.as_ref().map(|p| &p.baseline)
    }

    /// Keep the last successful summary with its source history, including an
    /// older cache retained after preparation fails. A failed durable save has
    /// an uncertain disk boundary and must stay untouched.
    pub fn record_prepared(
        &mut self,
        messages: &[Message],
        summary: Option<crate::context_summary::ContextSummary>,
        turns: usize,
        input_tokens: u64,
        output_tokens: u64,
    ) -> Result<(), AgentError> {
        if self.save_uncertain {
            return Ok(());
        }
        if summary.is_some() {
            self.context_summary = summary;
        }
        self.record(messages, turns, input_tokens, output_tokens)
    }

    pub(crate) fn can_commit_queued_input(&self) -> bool {
        self.sink.is_some() && !self.save_uncertain
    }

    pub fn record(
        &mut self,
        messages: &[Message],
        turns: usize,
        input_tokens: u64,
        output_tokens: u64,
    ) -> Result<(), AgentError> {
        if self.sink.is_none() && !self.retain_memory {
            return Ok(());
        }
        let results: std::collections::HashSet<_> = messages
            .iter()
            .filter(|message| message.role == Role::Tool)
            .filter_map(|message| message.tool_call_id.as_deref())
            .collect();
        let pending_call_ids = messages
            .iter()
            .flat_map(|message| &message.tool_calls)
            .filter(|call| !results.contains(call.id.as_str()))
            .map(|call| call.id.clone())
            .collect();
        let checkpoint = RunCheckpoint {
            plan: self.plan.clone(),
            metadata: CheckpointMetadata {
                agent_reports_received: self
                    .background
                    .map(|registry| registry.received_runs())
                    .unwrap_or_default(),
                runtime_parameters: self.runtime_parameters.clone(),
                runtime_parameters_sha256: self
                    .runtime_parameters
                    .as_ref()
                    .map(|value| value.fingerprint()),
                required_verifications: self
                    .evidence_source
                    .map(|tools| tools.required_verifications())
                    .unwrap_or_default(),
                verification_evidence: self
                    .evidence_source
                    .map(|tools| tools.verification_evidence())
                    .unwrap_or_default(),
                verification_baseline: self.verification_baseline.clone(),
                completion_scope_uncertain: self.completion_scope_uncertain,
                completion_patch: self.completion_patch.clone(),
                status: CheckpointStatus::Running,
                turns,
                input_tokens,
                output_tokens,
                pending_call_ids,
            },
            messages: messages.to_vec(),
            context_summary: self.context_summary.clone(),
            goal: self.goal_snapshot(),
        };
        if let Some(sink) = self.sink {
            self.save_uncertain = true;
            sink.save(&checkpoint).map_err(AgentError::Checkpoint)?;
            self.save_uncertain = false;
        }
        // Saving commits this history even if a later Worker receipt fails.
        // Error cleanup and streaming must never restore the previous checkpoint.
        let checkpoint = self.latest.insert(checkpoint);
        self.stream_prefix = None;
        self.stream_saved = false;
        self.stream_dirty = false;
        self.pending_stream_bytes = 0;
        if let Some(background) = self.background {
            background
                .acknowledge_committed(&checkpoint.metadata.agent_reports_received)
                .map_err(AgentError::Checkpoint)?;
        }
        Ok(())
    }

    pub fn record_stream(
        &mut self,
        delta: Option<&str>,
        model: Option<&str>,
        turns: usize,
        input_tokens: u64,
        output_tokens: u64,
    ) -> Result<(), AgentError> {
        if self.sink.is_none() {
            return Ok(());
        }
        let checkpoint = self.latest.as_mut().ok_or_else(|| {
            AgentError::Checkpoint("stream started without a durable history boundary".into())
        })?;
        let prefix = *self.stream_prefix.get_or_insert(checkpoint.messages.len());
        if let Some(delta) = delta.filter(|text| !text.is_empty()) {
            self.pending_stream_bytes = self.pending_stream_bytes.saturating_add(delta.len());
            if checkpoint.messages.len() == prefix {
                checkpoint.messages.push(
                    Message::assistant(delta, Vec::new())
                        .with_model(model.map(str::to_owned))
                        .with_metadata(crate::types::MessageMetadata::sent_now()),
                );
            } else {
                checkpoint.messages[prefix].content.push_str(delta);
            }
        }
        checkpoint.metadata.turns = turns;
        checkpoint.metadata.input_tokens = input_tokens;
        checkpoint.metadata.output_tokens = output_tokens;
        self.stream_dirty = true;
        if !self.stream_saved
            || delta.is_none()
            || self.pending_stream_bytes >= STREAM_CHECKPOINT_BYTES
        {
            self.flush_stream()?;
        }
        Ok(())
    }

    pub fn flush_stream(&mut self) -> Result<(), AgentError> {
        if self.stream_dirty && !self.save_uncertain {
            if let (Some(sink), Some(checkpoint)) = (self.sink, self.latest.as_ref()) {
                self.save_uncertain = true;
                sink.save(checkpoint).map_err(AgentError::Checkpoint)?;
                self.save_uncertain = false;
            }
            self.stream_dirty = false;
            self.pending_stream_bytes = 0;
            self.stream_saved = true;
        }
        Ok(())
    }

    pub fn finish(&mut self, result: &Result<AgentOutcome, AgentError>) -> Result<(), AgentError> {
        self.refresh_evidence();
        if let Ok(outcome) = result {
            self.record(
                &outcome.messages,
                outcome.turns,
                outcome.input_tokens,
                outcome.output_tokens,
            )?;
        }
        if self.save_uncertain {
            // Disk may contain the old or new history. Do not guess by saving
            // either snapshot after the host notification control lock is gone.
            return Ok(());
        }
        let goal = self.goal_snapshot();
        if let (Some(sink), Some(checkpoint)) = (self.sink, self.latest.as_mut()) {
            // 目标的最终状态（完成 / 预算耗尽）只在这里才定下来。
            if goal.is_some() {
                checkpoint.goal = goal;
            }
            checkpoint.metadata.status = match result {
                Ok(outcome)
                    if matches!(
                        outcome.stop_reason,
                        crate::agent::AgentStopReason::Finished
                            | crate::agent::AgentStopReason::GoalComplete
                    ) =>
                {
                    CheckpointStatus::Completed
                }
                Ok(_) => CheckpointStatus::Partial,
                Err(
                    AgentError::TokenBudgetExceeded { .. } | AgentError::TokenBudgetUsageUnknown,
                ) => CheckpointStatus::Partial,
                Err(_) => CheckpointStatus::Failed,
            };
            self.save_uncertain = true;
            sink.save(checkpoint).map_err(AgentError::Checkpoint)?;
            self.save_uncertain = false;
            self.stream_dirty = false;
        }
        Ok(())
    }
}

impl Drop for CheckpointRecorder<'_> {
    fn drop(&mut self) {
        // Dropping a cancelled Future must preserve its buffered text before
        // the execution guard releases ownership. Hard kills cannot run Drop.
        self.refresh_evidence();
        if self.flush_stream().is_err() {
            eprintln!("failed to flush cancelled execution checkpoint");
        }
    }
}

impl CheckpointMetadata {
    pub fn new_input_notice(&self) -> Option<Message> {
        (self.status != CheckpointStatus::Completed).then(|| {
            Message::host_instruction(format!(
                "[execution-context] Earlier work remains {:?}, not verified complete. \
                 Address the current user input; earlier work is not automatically resumed. \
                 Do not claim that earlier work passed verification. Preserve existing changes. \
                 Calls without a recorded result: {:?}. Their effects remain UNKNOWN; \
                 reconcile actual effects before any retry and retain normal approval rules.",
                self.status, self.pending_call_ids,
            ))
        })
    }

    pub fn recovery_notice(&self) -> Option<Message> {
        if self.status == CheckpointStatus::Completed {
            return None;
        }
        Some(Message::host_instruction(format!(
            "[execution-recovery] The previous run stopped with status {:?} after {} model round(s). \
             Its saved tool results describe work that already happened; do not repeat successful writes. \
             Calls without a recorded result: {:?}. Their effects are UNKNOWN, not failed or safe to replay. \
             Inspect the actual files, git diff, or external operation status before retrying. \
             For interrupted foreground children, use list_agent_recoveries and resume_agent to recover the original child or its completed report; do not spawn a replacement that repeats its writes. \
             Continue the outstanding user objective and preserve existing user changes. \
             Previous recorded usage: {} input / {} output tokens.",
            self.status, self.turns, self.pending_call_ids, self.input_tokens, self.output_tokens,
        )))
    }
}

/// Update only execution fields so a checkpoint cannot revert concurrent title/pin changes.
pub struct SessionCheckpointSink {
    pub store: crate::session::SessionStore,
    pub session_id: uuid::Uuid,
}

impl SessionCheckpointSink {
    /// Claim before preparing or persisting the next user message. Keep the
    /// returned sink alive through final persistence, including follow-up runs.
    pub fn claim(self) -> Result<ClaimedSessionCheckpointSink, crate::session::SessionError> {
        let ownership = self.store.acquire_execution(self.session_id)?;
        Ok(ClaimedSessionCheckpointSink {
            inner: self,
            _ownership: ownership,
            active: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        })
    }
}

pub struct ClaimedSessionCheckpointSink {
    inner: SessionCheckpointSink,
    _ownership: crate::session::ExecutionGuard,
    active: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl ClaimedSessionCheckpointSink {
    /// Use only for a new operator input, never replay or a host/Goal continuation.
    /// The borrowed scope lasts one run; subsequent continuations use this sink.
    pub fn for_new_input(
        &self,
    ) -> Result<NewInputCheckpointSink<'_>, crate::session::SessionError> {
        let previous = self
            .inner
            .store
            .load(self.inner.session_id)?
            .execution_checkpoint
            .filter(|checkpoint| checkpoint.status != CheckpointStatus::Completed);
        Ok(NewInputCheckpointSink {
            inner: self,
            previous,
        })
    }
}

pub struct NewInputCheckpointSink<'a> {
    inner: &'a ClaimedSessionCheckpointSink,
    previous: Option<CheckpointMetadata>,
}

impl CheckpointSink for NewInputCheckpointSink<'_> {
    fn is_new_input(&self) -> bool {
        true
    }
    fn current_plan(&self) -> Result<Option<crate::conversation::Plan>, String> {
        self.inner.current_plan()
    }
    fn completion_patch(&self) -> Result<Option<CompletionPatchEvidence>, String> {
        // Explicit patch contracts cannot be removed by sending another input.
        self.inner.completion_patch()
    }
    fn acquire_run(&self) -> Result<Option<Box<dyn Send + Sync>>, String> {
        self.inner.acquire_run()
    }
    fn save(&self, checkpoint: &RunCheckpoint) -> Result<(), String> {
        let mut checkpoint = checkpoint.clone();
        // A query does not replace or complete an earlier task's plan. New
        // update_plan calls can still install an explicitly current plan.
        if checkpoint.plan.is_none() {
            checkpoint.plan = self.inner.current_plan()?;
        }
        if let Some(previous) = &self.previous {
            let current = &mut checkpoint.metadata;
            // Finishing the new input does not certify the outstanding task.
            if current.status == CheckpointStatus::Completed {
                current.status = previous.status;
            }
            current.verification_baseline = previous
                .verification_baseline
                .clone()
                .or(current.verification_baseline.take());
            current
                .required_verifications
                .extend(previous.required_verifications.clone());
            current.required_verifications.sort();
            current.required_verifications.dedup();
            current.completion_patch = previous
                .completion_patch
                .clone()
                .or(current.completion_patch.take());
            let mut evidence = previous.verification_evidence.clone();
            // A failure observed on this input supersedes older passes even
            // if restoring files makes the previous snapshot current again.
            let failed = current
                .verification_evidence
                .iter()
                .filter(|record| record.status.is_failure())
                .map(|record| record.command.as_str())
                .collect::<std::collections::BTreeSet<_>>();
            evidence.retain(|old| {
                old.status != crate::tools::VerificationStatus::Passed
                    || !failed.contains(old.command.as_str())
            });
            for record in std::mem::take(&mut current.verification_evidence) {
                if let Some(old) = evidence.iter_mut().find(|old| {
                    old.snapshot_id == record.snapshot_id && old.command == record.command
                }) {
                    if record.status.replaces(old.status) {
                        *old = record;
                    }
                } else {
                    evidence.push(record);
                }
            }
            current.verification_evidence = evidence;
            current
                .pending_call_ids
                .extend(previous.pending_call_ids.clone());
            current.pending_call_ids.sort();
            current.pending_call_ids.dedup();
        }
        self.inner.save(&checkpoint)
    }
}

struct ActiveRun(std::sync::Arc<std::sync::atomic::AtomicBool>);

impl Drop for ActiveRun {
    fn drop(&mut self) {
        self.0.store(false, std::sync::atomic::Ordering::Release);
    }
}

impl CheckpointSink for ClaimedSessionCheckpointSink {
    fn current_plan(&self) -> Result<Option<crate::conversation::Plan>, String> {
        self.inner.current_plan()
    }
    fn completion_patch(&self) -> Result<Option<CompletionPatchEvidence>, String> {
        self.inner.completion_patch()
    }
    fn required_verifications(&self) -> Result<Vec<String>, String> {
        self.inner.required_verifications()
    }
    fn verification_evidence(&self) -> Result<Vec<VerificationEvidence>, String> {
        self.inner.verification_evidence()
    }
    fn acquire_run(&self) -> Result<Option<Box<dyn Send + Sync>>, String> {
        self.active
            .compare_exchange(
                false,
                true,
                std::sync::atomic::Ordering::AcqRel,
                std::sync::atomic::Ordering::Acquire,
            )
            .map_err(|_| "checkpoint sink already has an active run".to_owned())?;
        Ok(Some(Box::new(ActiveRun(self.active.clone()))))
    }

    fn verification_baseline(&self) -> Result<Option<String>, String> {
        self.inner.verification_baseline()
    }

    fn completion_scope_uncertain(&self) -> Result<bool, String> {
        self.inner.completion_scope_uncertain()
    }

    fn save(&self, checkpoint: &RunCheckpoint) -> Result<(), String> {
        self.inner.save(checkpoint)
    }
}

impl CheckpointSink for SessionCheckpointSink {
    fn current_plan(&self) -> Result<Option<crate::conversation::Plan>, String> {
        self.store
            .load(self.session_id)
            .map(|session| session.current_plan)
            .map_err(|error| error.to_string())
    }
    fn completion_patch(&self) -> Result<Option<CompletionPatchEvidence>, String> {
        self.store
            .load(self.session_id)
            .map(|session| {
                session
                    .execution_checkpoint
                    .filter(|c| c.status != CheckpointStatus::Completed)
                    .and_then(|c| c.completion_patch)
            })
            .map_err(|e| e.to_string())
    }
    fn required_verifications(&self) -> Result<Vec<String>, String> {
        self.store
            .load(self.session_id)
            .map(|session| {
                session
                    .execution_checkpoint
                    .filter(|checkpoint| checkpoint.status != CheckpointStatus::Completed)
                    .map(|checkpoint| checkpoint.required_verifications)
                    .unwrap_or_default()
            })
            .map_err(|error| error.to_string())
    }
    fn verification_evidence(&self) -> Result<Vec<VerificationEvidence>, String> {
        self.store
            .load(self.session_id)
            .map(|session| {
                session
                    .execution_checkpoint
                    .as_ref()
                    .filter(|checkpoint| checkpoint.status != CheckpointStatus::Completed)
                    .map(|checkpoint| {
                        verification_migration::migrate(
                            checkpoint.verification_evidence.clone(),
                            &session,
                        )
                    })
                    .unwrap_or_default()
            })
            .map_err(|error| error.to_string())
    }
    fn acquire_run(&self) -> Result<Option<Box<dyn Send + Sync>>, String> {
        self.store
            .acquire_execution(self.session_id)
            .map(|guard| Some(Box::new(guard) as Box<dyn Send + Sync>))
            .map_err(|error| error.to_string())
    }
    fn verification_baseline(&self) -> Result<Option<String>, String> {
        let session = self
            .store
            .load(self.session_id)
            .map_err(|error| error.to_string())?;
        Ok(session
            .execution_checkpoint
            .filter(|checkpoint| checkpoint.status != CheckpointStatus::Completed)
            .and_then(|checkpoint| checkpoint.verification_baseline))
    }

    fn completion_scope_uncertain(&self) -> Result<bool, String> {
        let session = self
            .store
            .load(self.session_id)
            .map_err(|error| error.to_string())?;
        Ok(session
            .execution_checkpoint
            .filter(|checkpoint| checkpoint.status != CheckpointStatus::Completed)
            .is_some_and(|checkpoint| checkpoint.completion_scope_uncertain))
    }

    fn save(&self, checkpoint: &RunCheckpoint) -> Result<(), String> {
        self.store
            .update(self.session_id, |session| {
                apply_execution_history(
                    session,
                    &checkpoint.messages,
                    checkpoint.context_summary.as_ref(),
                );
                if let Some(plan) = &checkpoint.plan {
                    session.current_plan = Some(plan.clone());
                }
                session
                    .agent_reports_received
                    .extend(&checkpoint.metadata.agent_reports_received);
                session.execution_checkpoint = Some(checkpoint.metadata.clone());
                if let Some(goal) = &checkpoint.goal {
                    // TUI stores the human's /goal in session.goal; Web deliberately
                    // leaves it empty and requires the next message's <goal> envelope.
                    if session.goal.is_some() && goal.status == crate::GoalStatus::Active {
                        session.goal = Some(goal.statement.clone());
                    }
                    session.goal_state =
                        Some(goal.clone().merged_over(session.goal_state.as_ref()));
                }
            })
            .map(|_| ())
            .map_err(|error| error.to_string())
    }
}

/// Apply messages and their matching summary as one execution snapshot. Display
/// notices may have arrived since loading; keep them without shifting the covered
/// prefix. Both checkpoints and successful outcome saves must use this boundary.
pub fn apply_execution_history(
    session: &mut crate::Session,
    messages: &[Message],
    summary: Option<&crate::context_summary::ContextSummary>,
) {
    let mut merged = messages.to_vec();
    preserve_federation_notices(&mut merged, &session.messages);
    session.context_summary = summary
        .and_then(|summary| remap_summary(summary, messages, &merged))
        .or_else(|| {
            session
                .context_summary
                .as_ref()
                .and_then(|summary| remap_summary(summary, &session.messages, &merged))
        });
    session.messages = merged;
}

/// Preserve the number of covered non-system rows across display-row merges.
/// The original hash is deliberately unchanged: SummaryCache must still reject
/// edited prefixes, malformed summaries, and changes to stable project rules.
fn remap_summary(
    summary: &crate::context_summary::ContextSummary,
    source: &[Message],
    target: &[Message],
) -> Option<crate::context_summary::ContextSummary> {
    let covered = source
        .get(..summary.through)?
        .iter()
        .filter(|message| message.role != Role::System)
        .count();
    let mut rows = target
        .iter()
        .enumerate()
        .filter(|(_, message)| message.role != Role::System);
    for _ in 0..covered {
        rows.next()?;
    }
    let mut summary = summary.clone();
    summary.through = rows.next().map_or(target.len(), |(index, _)| index);
    Some(summary)
}

/// 只给人看的联邦群系统行；模型请求、工具批次扫描都不应看到它。
pub fn is_federation_notice(message: &Message) -> bool {
    message.role == Role::System
        && message.source == Some(crate::types::MessageSource::FederationNotice)
}

/// 外部群系统行可能在 Runtime 已装载执行快照后写入；保存检查点时保留它们。
/// 同内容的多条消息按出现次数合并，避免重试时丢失重复发言。
/// 两边可能相差一条 system pin，所以按“前面有多少条普通消息”定位，
/// 而不是直接使用 persisted 的下标。
pub fn preserve_federation_notices(messages: &mut Vec<Message>, persisted: &[Message]) {
    let mut seen = std::collections::HashMap::<&str, usize>::new();
    for (position, note) in persisted.iter().enumerate() {
        if !is_federation_notice(note) {
            continue;
        }
        let count = seen.entry(note.content.as_str()).or_default();
        *count += 1;
        let existing = messages
            .iter()
            .filter(|message| is_federation_notice(message) && message.content == note.content)
            .count();
        if existing >= *count {
            continue;
        }
        // 优先锚定说明后面的第一条普通消息：压缩可能删掉前面大片历史，
        // 用下标或前缀条数都会错位。找不到后一条时退回前一条，再不行才追加。
        let same = |left: &Message, right: &Message| {
            left.role == right.role && left.content == right.content
        };
        let mut insert_at = persisted[position + 1..]
            .iter()
            .find(|message| !is_federation_notice(message))
            .and_then(|next| {
                messages
                    .iter()
                    .position(|message| !is_federation_notice(message) && same(message, next))
            });
        if insert_at.is_none() {
            insert_at = persisted[..position]
                .iter()
                .rev()
                .find(|message| !is_federation_notice(message))
                .and_then(|previous| {
                    messages
                        .iter()
                        .rposition(|message| {
                            !is_federation_notice(message) && same(message, previous)
                        })
                        .map(|index| index + 1)
                });
        }
        messages.insert(insert_at.unwrap_or(messages.len()), note.clone());
    }
}

#[cfg(test)]
mod input_scope_tests;
#[cfg(test)]
mod stream_tests;
#[cfg(test)]
mod summary_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod unknown_effect_tests;
