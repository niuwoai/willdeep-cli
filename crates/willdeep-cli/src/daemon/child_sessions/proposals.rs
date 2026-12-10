//! Durable Web suggestions. Only a separate operator action admits child work.
use super::*;
use willdeep_runtime_protocol::ApiRequest;

const PENDING_LIMIT: usize = 32;
const TITLE_LIMIT: usize = 200;

#[derive(Clone, Serialize, Deserialize)]
pub(in crate::daemon) struct Proposal {
    pub id: Uuid,
    pub params: StartChildSessionParams,
    pub created_at: u64,
    #[serde(default)]
    pub dismissed: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProposalRef {
    parent_session_id: Uuid,
    proposal_id: Uuid,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ParentRef {
    parent_session_id: Uuid,
}

pub(super) fn requires_confirmation(state: &ServerState, request: &ApiRequest) -> Result<bool> {
    if request.operation != "session.child.start" {
        return Ok(false);
    }
    let params: StartChildSessionParams = serde_json::from_value(request.params.clone())?;
    // An explicit project target always crosses a trust boundary, even in
    // direct-execution clients. Only a person may admit that work.
    if params.target_workspace_id.is_some() {
        return Ok(true);
    }
    let Some(turn_id) = params.created_from_turn_id else {
        return Ok(false);
    };
    state
        .sessions
        .child_start_requires_confirmation(params.parent_session_id, turn_id)
}

fn assignment<'a>(ledger: &'a Ledger, proposal: &Proposal) -> Option<&'a Assignment> {
    let id = start_request_id(proposal.id);
    ledger.assignments.values().find(|entry| {
        entry.task.request_id == id
            && entry.task.parent_session_id == proposal.params.parent_session_id
    })
}

fn started(ledger: &Ledger, proposal: &Proposal) -> bool {
    assignment(ledger, proposal)
        .is_some_and(|entry| entry.task.accepted_at.is_some() || entry.task.child_turn_id.is_some())
}

/// Called with the existing ledger lock; the originating Turn may already be gone.
pub(in crate::daemon) fn confirmed_request_requires_child_confirmation(
    ledger: &Ledger,
    parent: Uuid,
    request: Uuid,
) -> bool {
    ledger.proposals.values().any(|proposal| {
        proposal.params.parent_session_id == parent && start_request_id(proposal.id) == request
    })
}

fn is_proposal_task(ledger: &Ledger, task: &ChildSessionTask) -> bool {
    confirmed_request_requires_child_confirmation(ledger, task.parent_session_id, task.request_id)
}

/// Failed preparation stays visible until the operator retries or dismisses it.
/// Ordinary child starts retain their automatic recovery behavior.
pub(super) fn awaiting_retry(ledger: &Ledger, task: &ChildSessionTask) -> bool {
    task.accepted_at.is_none()
        && task.child_turn_id.is_none()
        && task.error.is_some()
        && is_proposal_task(ledger, task)
}

pub(super) fn preparation_failed(
    sessions: &RuntimeSessionStore,
    ledger: &mut Ledger,
    id: Uuid,
    error: &anyhow::Error,
) -> Result<()> {
    let entry = ledger
        .assignments
        .get(&id)
        .context("child assignment missing")?;
    if !is_proposal_task(ledger, &entry.task) {
        return Ok(());
    }
    let task = &mut ledger.assignments.get_mut(&id).unwrap().task;
    task.error = Some(willdeep_core::provider::safe_error_detail(&format!(
        "Child preparation failed: {error:#}"
    )));
    task.updated_at = now();
    // The API returns an error, so the transaction's final commit will not run.
    sessions.children.persist(ledger)
}

fn start_request_id(proposal: Uuid) -> Uuid {
    Uuid::new_v5(&proposal, b"operator-confirmed-child")
}

/// A forwarded assignment or pending proposal keeps its source Turn's
/// attachments so dependency waits, confirmation and retry can resolve them
/// after the parent Turn ended or image fallback rewrote Core.
fn retain_source_turn(state: &ServerState, proposal: &Proposal) -> Result<()> {
    if proposal.dismissed {
        return Ok(());
    }
    let forwards =
        proposal.params.forward_current_turn_images || !proposal.params.attachment_refs.is_empty();
    if forwards && let Some(turn) = proposal.params.created_from_turn_id {
        attachments::require_turn_retention(&state.home, turn)?;
    }
    Ok(())
}

fn turn_still_needed(ledger: &Ledger, turn: Uuid, except: Uuid) -> bool {
    let proposal_needs = ledger.proposals.values().any(|proposal| {
        proposal.id != except
            && !proposal.dismissed
            && proposal.params.created_from_turn_id == Some(turn)
            && (proposal.params.forward_current_turn_images
                || !proposal.params.attachment_refs.is_empty())
    });
    let assignment_needs = ledger.assignments.values().any(|entry| {
        entry
            .attachment_source
            .as_ref()
            .is_some_and(|source| source.source_turn_id == Some(turn))
    });
    proposal_needs || assignment_needs
}

/// Confirmation clears `created_from_turn_id`, but forwarded images still resolve
/// against the Turn that produced the proposal.
pub(super) fn attachment_source_turn(ledger: &Ledger, request_id: Uuid) -> Option<Uuid> {
    ledger
        .proposals
        .values()
        .find(|proposal| start_request_id(proposal.id) == request_id)
        .and_then(|proposal| proposal.params.created_from_turn_id)
}

pub(super) fn create(
    state: &ServerState,
    ledger: &mut Ledger,
    request: &ApiRequest,
) -> Result<serde_json::Value> {
    let params: StartChildSessionParams = serde_json::from_value(request.params.clone())?;
    params.validate().map_err(anyhow::Error::msg)?;
    anyhow::ensure!(
        !params.title.trim().is_empty() && params.title.chars().count() <= TITLE_LIMIT,
        "child title must contain 1 to {TITLE_LIMIT} characters"
    );
    anyhow::ensure!(
        !params.prompt.trim().is_empty()
            && params.prompt.chars().count() <= CHILD_SESSION_BRIEF_MAX_CHARS,
        "child brief must contain 1 to {CHILD_SESSION_BRIEF_MAX_CHARS} characters"
    );
    // Repeated tool events recover the original proposal, including after the Turn ended.
    if let Some(existing) = ledger.proposals.get(&request.request_id) {
        anyhow::ensure!(
            existing.params == params,
            "proposal request_id conflicts with different parameters"
        );
        let mut reply = reply(state, ledger, existing);
        reply["attachments"] = attachment_summary(state, existing);
        retain_source_turn(state, existing)?;
        return Ok(reply);
    }
    let source = parent(
        &state.sessions,
        ledger,
        params.parent_session_id,
        params.created_from_turn_id,
    )?;
    ensure_child_workspace_mode(&source, params.workspace_mode)?;
    super::resolve_target_workspace(state, &source, &params)?;
    anyhow::ensure!(
        ledger
            .proposals
            .values()
            .filter(
                |proposal| proposal.params.parent_session_id == params.parent_session_id
                    && !proposal.dismissed
                    && !started(ledger, proposal)
            )
            .count()
            < PENDING_LIMIT,
        "too many pending child proposals; start or dismiss existing proposals first"
    );
    let proposal = Proposal {
        id: request.request_id,
        params,
        created_at: now(),
        dismissed: false,
    };
    // A proposal must not promise images that cannot resolve now. Confirmation
    // re-resolves them and re-checks the target model.
    let summary = attachment_summary(state, &proposal);
    if let Some(error) = summary.get("error").and_then(serde_json::Value::as_str) {
        anyhow::bail!("{error}");
    }
    retain_source_turn(state, &proposal)?;
    let mut result = reply(state, ledger, &proposal);
    result["attachments"] = summary;
    ledger.proposals.insert(proposal.id, proposal);
    Ok(result)
}

/// Proposal cards show exactly which images the confirmed child Turn would carry.
fn attachment_summary(state: &ServerState, proposal: &Proposal) -> serde_json::Value {
    attachments::summary(
        &state.sessions,
        ForwardedImages::from_start(&proposal.params, proposal.params.created_from_turn_id)
            .as_ref(),
    )
    .unwrap_or(serde_json::Value::Null)
}

/// Detail shown on the confirmation card so a person sees the exact authorized
/// project directory before any child Session exists.
fn target_label(
    state: &ServerState,
    params: &StartChildSessionParams,
) -> Option<serde_json::Value> {
    let project_id = params.target_project_id?;
    let workspace_id = params.target_workspace_id?;
    let target = state
        .workspaces
        .authorized_project_target(project_id, workspace_id)
        .ok()?;
    let project_name = state
        .workspaces
        .projects()
        .ok()?
        .into_iter()
        .find(|project| project.id == project_id)
        .map(|project| project.name)?;
    Some(serde_json::json!({
        "project_id": project_id,
        "project_name": project_name,
        "workspace_id": workspace_id,
        "display_name": target.name,
        "path_summary": crate::daemon::workspace_store::path_summary(&state.home, &target.root),
        "git_repo": target.root.join(".git").exists(),
    }))
}

fn reply(state: &ServerState, ledger: &Ledger, proposal: &Proposal) -> serde_json::Value {
    serde_json::json!({"proposal_id": proposal.id,
        "status": if proposal.dismissed { "dismissed" } else if started(ledger, proposal) { "started" } else { "awaiting_user_start" },
        "title": proposal.params.title,
        "target": target_label(state, &proposal.params),
        "error": assignment(ledger, proposal).and_then(|entry| entry.task.error.as_deref()),
        "instruction": "A filled proposal is available in the conversation. The user must select Start before any child Session or Turn is created. Do not call another tool to start it, poll it, or say it is already running."})
}

pub(super) fn list(
    state: &ServerState,
    ledger: &Ledger,
    request: &ApiRequest,
) -> Result<serde_json::Value> {
    let params: ParentRef = serde_json::from_value(request.params.clone())?;
    let can_delegate = parent(&state.sessions, ledger, params.parent_session_id, None).is_ok();
    let mut proposals = ledger
        .proposals
        .values()
        .filter(|proposal| {
            proposal.params.parent_session_id == params.parent_session_id
                && !proposal.dismissed
                && !started(ledger, proposal)
        })
        .collect::<Vec<_>>();
    proposals.sort_by_key(|proposal| (proposal.created_at, proposal.id));
    let proposals = proposals
        .into_iter()
        .map(|proposal| {
            let mut value = serde_json::to_value(proposal)?;
            value["error"] = serde_json::to_value(
                assignment(ledger, proposal).and_then(|entry| entry.task.error.as_deref()),
            )?;
            value["attachments"] = attachments::summary(
                &state.sessions,
                ForwardedImages::from_start(&proposal.params, proposal.params.created_from_turn_id)
                    .as_ref(),
            )
            .unwrap_or(serde_json::Value::Null);
            value["target"] = target_label(state, &proposal.params).unwrap_or_default();
            Ok(value)
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(serde_json::json!({"proposals": proposals, "can_delegate": can_delegate}))
}

fn owned<'a>(ledger: &'a Ledger, request: &ApiRequest) -> Result<&'a Proposal> {
    let params: ProposalRef = serde_json::from_value(request.params.clone())?;
    let proposal = ledger
        .proposals
        .get(&params.proposal_id)
        .context("child proposal not found")?;
    anyhow::ensure!(
        proposal.params.parent_session_id == params.parent_session_id,
        "child proposal belongs to another parent"
    );
    Ok(proposal)
}

pub(super) fn confirmed_params(
    ledger: &Ledger,
    request: &ApiRequest,
) -> Result<StartChildSessionParams> {
    Ok(confirmed_params_with_source(ledger, request)?.0)
}

/// The originating Turn is cleared for admission so the proposal can start after
/// that Turn ended, but forwarded images still need its identity.
pub(super) fn confirmed_params_with_source(
    ledger: &Ledger,
    request: &ApiRequest,
) -> Result<(StartChildSessionParams, Option<Uuid>)> {
    let proposal = owned(ledger, request)?;
    anyhow::ensure!(!proposal.dismissed, "child proposal was dismissed");
    let mut params = proposal.params.clone();
    // The user may confirm after the originating Turn has ended. Current parent
    // permissions and all dependency/worktree/model checks still run at admission.
    let source_turn_id = params.created_from_turn_id.take();
    Ok((params, source_turn_id))
}

pub(super) fn start(
    state: &ServerState,
    ledger: &mut Ledger,
    request: &ApiRequest,
    preflight: Option<&ChildModelPreflight>,
) -> Result<serde_json::Value> {
    let proposal = owned(ledger, request)?;
    let existing = assignment(ledger, proposal).map(|entry| entry.task.assignment_id);
    let mut start = ApiRequest::new(
        "session.child.start",
        serde_json::to_value(confirmed_params(ledger, request)?)?,
    );
    start.request_id = start_request_id(proposal.id);
    if let Some(id) = existing {
        dependencies::restore_turn(&state.sessions, ledger, id)?;
        let task = &mut ledger.assignments.get_mut(&id).unwrap().task;
        if task.status == ChildSessionTaskStatus::Preparing
            && task.accepted_at.is_none()
            && task.child_turn_id.is_none()
        {
            task.error = None;
        }
    }
    // Preserve assignment and Turn request identities across explicit retries.
    start_assignment(state, ledger, &start, preflight)
}

pub(super) fn dismiss(
    sessions: &RuntimeSessionStore,
    ledger: &mut Ledger,
    request: &ApiRequest,
) -> Result<serde_json::Value> {
    let proposal = owned(ledger, request)?;
    let id = proposal.id;
    let source_turn = proposal.params.created_from_turn_id;
    let forwards =
        proposal.params.forward_current_turn_images || !proposal.params.attachment_refs.is_empty();
    let existing = assignment(ledger, proposal).map(|entry| entry.task.assignment_id);
    if let Some(assignment_id) = existing {
        // Enqueue may have committed before its ledger pointer. Never dismiss
        // work that already has a durable Turn, even after a lost acceptance write.
        dependencies::restore_turn(sessions, ledger, assignment_id)?;
    }
    anyhow::ensure!(
        !started(ledger, ledger.proposals.get(&id).unwrap()),
        "child proposal has already started"
    );
    if let Some(assignment_id) = existing {
        let task = &mut ledger.assignments.get_mut(&assignment_id).unwrap().task;
        if !task.status.is_terminal() {
            task.status = ChildSessionTaskStatus::Cancelled;
            task.waiting_on_dependencies = false;
            task.updated_at = now();
        }
        // Dismissing work before acceptance must not wake the parent to handle it.
        if task.subscription != ChildSessionSubscription::None {
            task.subscription = ChildSessionSubscription::None;
            task.notify = ChildSessionNotify::None;
            task.subscription_revision += 1;
        }
        reconcile::record_result(sessions, ledger, assignment_id, None)?;
    }
    ledger
        .proposals
        .get_mut(&id)
        .context("child proposal not found")?
        .dismissed = true;
    if let Some(turn) = source_turn
        && forwards
        && !turn_still_needed(ledger, turn, id)
    {
        attachments::release_turn_retention(&sessions.children.home, turn);
    }
    Ok(serde_json::json!({"proposal_id":id, "status":"dismissed"}))
}
