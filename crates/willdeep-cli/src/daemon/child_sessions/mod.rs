//! Durable coordination for complete conversations with bounded delegation depth.
use super::*;
use session_store::{RuntimeSession, RuntimeSessionStatus, RuntimeSessionStore, RuntimeTurnStatus};
use uuid::Uuid;
use willdeep_runtime_protocol::child_session::*;

mod control;
mod dependencies;
mod lineage;
use lineage::ensure_child_workspace_mode;
pub(crate) use lineage::{
    ChildLineage, persisted_lineage, persisted_target_root, persisted_target_roots,
};
mod attachments;
use attachments::ForwardedImages;
pub(in crate::daemon) use attachments::{resolve_refs, turn_retention_required};
mod proposals;
pub(in crate::daemon) use proposals::confirmed_request_requires_child_confirmation;
mod reconcile;
mod store;
#[cfg(test)]
mod store_tests;
#[cfg(test)]
mod tests;
mod worktree;
pub(in crate::daemon) use store::ChildStore;
pub(in crate::daemon) use store::Ledger;
use store::{Assignment, WakeBatch};
pub(in crate::daemon) use store::{replace as replace_state_file, stable_id};
pub(in crate::daemon) use worktree::ensure_for_claim;
pub(crate) use worktree::prepare_child_workspace_for_user_open;

pub(crate) const ASSIGNMENT_ORIGIN: &str = "child-assignment:";
pub(crate) const WAKE_ORIGIN: &str = "child-result-wake:";

pub(in crate::daemon) fn is_host_origin(origin: Option<&str>) -> bool {
    origin.is_some_and(|origin| {
        origin.starts_with(ASSIGNMENT_ORIGIN) || origin.starts_with(WAKE_ORIGIN)
    })
}

pub(in crate::daemon) fn dispatch(
    state: &ServerState,
    request: &willdeep_runtime_protocol::ApiRequest,
    preflight: Option<&ChildModelPreflight>,
) -> Result<serde_json::Value, control_api::ApiFailure> {
    let execute = || -> Result<serde_json::Value> {
        state
            .sessions
            .children
            .transaction(|ledger| match request.operation.as_str() {
                "session.child.start" | "session.child.continue" | "session.child.retry" => {
                    if proposals::requires_confirmation(state, request)? {
                        proposals::create(state, ledger, request)
                    } else {
                        start_assignment(state, ledger, request, preflight)
                    }
                }
                "session.child.proposal.list" => proposals::list(state, ledger, request),
                "session.child.proposal.start" => {
                    proposals::start(state, ledger, request, preflight)
                }
                "session.child.proposal.dismiss" => {
                    proposals::dismiss(&state.sessions, ledger, request)
                }
                "session.child.task.get" => {
                    let params: GetChildSessionTaskParams =
                        serde_json::from_value(request.params.clone())?;
                    let entry = owned(ledger, params.parent_session_id, params.assignment_id)?;
                    Ok(serde_json::to_value(ledger.project(entry))?)
                }
                "session.child.task.list" => {
                    let params: ListChildSessionTasksParams =
                        serde_json::from_value(request.params.clone())?;
                    let mut tasks = ledger
                        .assignments
                        .values()
                        .filter(|entry| entry.task.parent_session_id == params.parent_session_id)
                        .map(|entry| ledger.project(entry))
                        .collect::<Vec<_>>();
                    tasks.sort_by_key(|task| task.assignment_id);
                    tasks
                        .retain(|task| params.after.is_none_or(|after| task.assignment_id > after));
                    let limit = params.limit.clamp(1, 100);
                    let next_cursor = (tasks.len() > limit).then(|| tasks[limit - 1].assignment_id);
                    tasks.truncate(limit);
                    Ok(serde_json::to_value(ChildSessionTaskPage {
                        tasks,
                        next_cursor,
                    })?)
                }
                "session.child.link.get" => {
                    let params: GetChildSessionLinkParams =
                        serde_json::from_value(request.params.clone())?;
                    control::sync_detachments(&state.sessions, ledger)?;
                    Ok(serde_json::to_value(control::link(
                        ledger,
                        params.parent_session_id,
                        params.child_session_id,
                    )?)?)
                }
                "session.child.takeover"
                | "session.child.detach"
                | "session.child.task.subscription.set" => control::mutate(state, ledger, request),
                _ => bail!("unsupported child session operation"),
            })
    };
    execute().map_err(|error| {
        control_api::ApiFailure::conflict(willdeep_core::judge::redact_credentials(
            &error.to_string(),
        ))
    })
}

fn start_assignment(
    state: &ServerState,
    ledger: &mut Ledger,
    request: &willdeep_runtime_protocol::ApiRequest,
    preflight: Option<&ChildModelPreflight>,
) -> Result<serde_json::Value> {
    let parent_id = request
        .params
        .get("parent_session_id")
        .and_then(serde_json::Value::as_str)
        .context("parent_session_id is required")?
        .parse::<Uuid>()?;
    let fingerprint = store::fingerprint(&request.operation, &request.params)?;
    anyhow::ensure!(
        !ledger.mutations.contains_key(&request.request_id),
        "child request_id already belongs to a control mutation"
    );
    let existing = ledger
        .assignments
        .values()
        .find(|entry| {
            entry.task.parent_session_id == parent_id && entry.task.request_id == request.request_id
        })
        .cloned();
    let id = if let Some(existing) = existing {
        anyhow::ensure!(
            existing.fingerprint == fingerprint,
            "child request_id conflicts with different parameters"
        );
        control::require_delegated(ledger, &existing.task)?;
        existing.task.assignment_id
    } else {
        prepare(state, ledger, request, fingerprint, preflight)?
    };
    advance_preparation(&state.sessions, ledger, id)?;
    let task = ledger.project(
        ledger
            .assignments
            .get(&id)
            .context("prepared assignment missing")?,
    );
    // Persist before scheduling. A lost signal is repaired by periodic reconciliation.
    state.sessions.children.persist(ledger)?;
    if task.accepted_at.is_some() && !task.status.is_terminal() {
        state.tasks.schedule_session(task.child_session_id)?;
    }
    Ok(serde_json::to_value(task)?)
}

/// Test entry that bypasses the async model preflight. Production requests
/// always go through `control_api`, which resolves model overrides first.
#[cfg(test)]
pub(in crate::daemon) fn dispatch_for_test(
    state: &ServerState,
    request: &willdeep_runtime_protocol::ApiRequest,
) -> Result<serde_json::Value, control_api::ApiFailure> {
    dispatch(state, request, None)
}

fn parent(
    sessions: &RuntimeSessionStore,
    ledger: &Ledger,
    id: Uuid,
    turn: Option<Uuid>,
) -> Result<RuntimeSession> {
    let session = sessions.get(id)?.context("parent Session not found")?;
    ledger.checked_parent(&session)?;
    anyhow::ensure!(
        session.status != RuntimeSessionStatus::Archived,
        "parent Session is archived"
    );
    if let Some(turn_id) = turn {
        let source = sessions
            .get_turn(turn_id)?
            .context("parent Turn not found")?;
        anyhow::ensure!(
            source.session_id == id && session.active_turn_id == Some(turn_id),
            "parent Turn is not active in this Session"
        );
        anyhow::ensure!(
            !session_store::turn_status_is_terminal(source.status)
                && !ledger.control(id).cancelled_turns.contains(&turn_id),
            "parent Turn was cancelled before acceptance"
        );
    }
    Ok(session)
}

fn owned(ledger: &Ledger, parent: Uuid, assignment: Uuid) -> Result<&Assignment> {
    let entry = ledger
        .assignments
        .get(&assignment)
        .context("child assignment not found")?;
    anyhow::ensure!(
        entry.task.parent_session_id == parent,
        "child assignment belongs to another parent"
    );
    Ok(entry)
}

/// Resolve the explicitly authorized project folder a child start targets.
/// The host acts only on this catalog-backed root; the model never supplies a
/// filesystem path. Cross-project delegation is limited to root Sessions so a
/// grandchild cannot escape the family's original workspace.
pub(in crate::daemon) fn resolve_target_workspace(
    state: &ServerState,
    source: &RuntimeSession,
    params: &StartChildSessionParams,
) -> Result<Option<RuntimeWorkspace>> {
    let (Some(project_id), Some(workspace_id)) =
        (params.target_project_id, params.target_workspace_id)
    else {
        return Ok(None);
    };
    anyhow::ensure!(
        source.parent_session_id.is_none(),
        "cross-project delegation requires a root Session; delegated Sessions must stay in their own project"
    );
    let target = state
        .workspaces
        .authorized_project_target(project_id, workspace_id)
        .context("child target is not an explicitly authorized project folder")?;
    if params.workspace_mode == ChildSessionWorkspaceMode::Worktree {
        anyhow::ensure!(
            target.access != WorkspaceAccess::ReadOnly,
            "target project folder is read-only; a writable worktree cannot be created there"
        );
        anyhow::ensure!(
            target.root.join(".git").exists(),
            "worktree mode requires the target folder to be the Git repository root"
        );
    }
    Ok(Some(target))
}

/// Host-side result of resolving an optional child model override before the
/// coordinator writes durable state. The model catalog check is asynchronous,
/// so it cannot run inside the ledger transaction.
pub(in crate::daemon) struct ChildModelPreflight {
    pub model: String,
    pub context_window: Option<u64>,
    /// Parent Turn captured when an operator-confirmed proposal was created. The
    /// confirmed request itself clears `created_from_turn_id` so it can start after
    /// that Turn ended; forwarded images still resolve through this identity.
    pub source_turn_id: Option<Uuid>,
}

/// Resolve optional child model and forwarded-image requests against the target
/// Session's Provider profile before any durable child state is written. The
/// ledger transaction must not perform network I/O, so this stays in the async
/// control layer.
pub(in crate::daemon) async fn preflight(
    state: &ServerState,
    request: &willdeep_runtime_protocol::ApiRequest,
) -> Result<Option<ChildModelPreflight>, control_api::ApiFailure> {
    if proposals::requires_confirmation(state, request)
        .map_err(control_api::ApiFailure::internal)?
    {
        return Ok(None);
    }
    let mut start: Option<StartChildSessionParams> = None;
    let mut continuing: Option<ContinueChildSessionParams> = None;
    let mut source_turn_id = None;
    match request.operation.as_str() {
        "session.child.start" => {
            let params: StartChildSessionParams = serde_json::from_value(request.params.clone())
                .map_err(|error| control_api::ApiFailure::invalid(error.to_string()))?;
            params
                .validate()
                .map_err(control_api::ApiFailure::invalid)?;
            source_turn_id = params.created_from_turn_id;
            start = Some(params);
        }
        "session.child.proposal.start" => {
            let (params, turn) = state
                .sessions
                .children
                .transaction(|ledger| proposals::confirmed_params_with_source(ledger, request))
                .map_err(|error| control_api::ApiFailure::conflict(error.to_string()))?;
            params
                .validate()
                .map_err(control_api::ApiFailure::invalid)?;
            source_turn_id = turn;
            start = Some(params);
        }
        "session.child.continue" => {
            let params: ContinueChildSessionParams = serde_json::from_value(request.params.clone())
                .map_err(|error| control_api::ApiFailure::invalid(error.to_string()))?;
            params
                .validate()
                .map_err(control_api::ApiFailure::invalid)?;
            continuing = Some(params);
        }
        _ => return Ok(None),
    }
    let attachment_source = match (&start, &continuing) {
        (Some(params), _) => ForwardedImages::from_start(params, source_turn_id),
        (_, Some(params)) => ForwardedImages::from_continue(params, source_turn_id),
        _ => None,
    };
    let model_override = start
        .as_ref()
        .and_then(|params| params.model.as_deref())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned);
    if model_override.is_none() && attachment_source.is_none() {
        return Ok(None);
    }
    let (parent_id, child_id) = match (&start, &continuing) {
        (Some(params), _) => (params.parent_session_id, None),
        (_, Some(params)) => (params.parent_session_id, Some(params.child_session_id)),
        _ => unreachable!(),
    };
    // A continuation runs on the child's own profile and model. A new child
    // inherits the parent's profile and uses its override or the parent's model.
    let target = if let Some(child_id) = child_id {
        let child = state
            .sessions
            .get(child_id)
            .map_err(control_api::ApiFailure::internal)?
            .ok_or_else(|| control_api::ApiFailure::not_found("child Session not found"))?;
        if child.parent_session_id != Some(parent_id) {
            return Err(control_api::ApiFailure::invalid(
                "child Session does not belong to this parent",
            ));
        }
        child
    } else {
        state
            .sessions
            .get(parent_id)
            .map_err(control_api::ApiFailure::internal)?
            .ok_or_else(|| control_api::ApiFailure::not_found("parent Session not found"))?
    };
    let profile = target.profile.clone().ok_or_else(|| {
        control_api::ApiFailure::invalid("target Session has no Provider profile")
    })?;
    let loaded = crate::config::LoadedConfig::load_runtime(target.config.as_deref())
        .map_err(control_api::ApiFailure::internal)?;
    let mut provider =
        crate::provider_config_from_profile(&loaded.file, &profile).map_err(|error| {
            control_api::ApiFailure::invalid(willdeep_core::judge::redact_credentials(&format!(
                "{error:#}"
            )))
        })?;
    if let Some(model) = model_override.as_ref().or(target.model.as_ref()) {
        provider.model = model.clone();
    }
    // Start/proposal may target another authorized project; its own workspace
    // policy decides the model. A continuation stays on the child's profile.
    let policy = match &start {
        Some(params) => match resolve_target_workspace(state, &target, params)
            .map_err(|error| control_api::ApiFailure::invalid(error.to_string()))?
        {
            Some(project) => {
                willdeep_core::provider::ModelPolicyContext::for_workspace(&project.root)
                    .map_err(|error| control_api::ApiFailure::invalid(error.to_string()))?
            }
            None => state
                .sessions
                .model_policy_context(target.id)
                .map_err(control_api::ApiFailure::internal)?,
        },
        None => state
            .sessions
            .model_policy_context(target.id)
            .map_err(control_api::ApiFailure::internal)?,
    };
    provider.policy_context = Some(policy);
    let model = provider.model.clone();
    let capability =
        willdeep_core::provider::capabilities::load_model_capability(&state.home, &provider).await;
    if model_override.is_some() {
        let listed = willdeep_core::provider::list_models(&provider).await;
        match listed {
            Ok(models) if models.iter().any(|candidate| candidate == &model) => {}
            Ok(_) => {
                return Err(control_api::ApiFailure::invalid(
                    "model is not available in the parent Session's Provider profile",
                ));
            }
            Err(error @ willdeep_core::provider::ProviderError::PolicyDenied(_)) => {
                return Err(control_api::ApiFailure::invalid(error.to_string()));
            }
            Err(_) if capability.is_some() => {}
            Err(error) => {
                return Err(control_api::ApiFailure::invalid(format!(
                    "cannot verify the requested model: {}",
                    willdeep_core::judge::redact_credentials(&error.to_string())
                )));
            }
        }
        if capability
            .as_ref()
            .is_some_and(|capability| capability.verified_without_tools(provider.dialect))
        {
            return Err(control_api::ApiFailure::invalid(
                "the requested model is verified to lack function tools required by an agent conversation",
            ));
        }
    }
    let forwarded = match &attachment_source {
        Some(source) => attachments::resolve(&state.sessions, source).map_err(|error| {
            control_api::ApiFailure::invalid(willdeep_core::provider::safe_error_detail(&format!(
                "{error:#}"
            )))
        })?,
        None => Vec::new(),
    };
    if !forwarded.is_empty() {
        ensure_forwarded_images_supported(&provider, capability.as_ref())?;
    }
    if let Some(params) = &start
        && params.context == ChildSessionContext::Fork
        && capability
            .as_ref()
            .and_then(|capability| capability.accepts_images(provider.dialect))
            == Some(false)
        && provider.kind != willdeep_core::ProviderKind::SomeIm
    {
        let through = params
            .through_turn_id
            .context("fork child requires through_turn_id")
            .map_err(|error| control_api::ApiFailure::invalid(error.to_string()))?;
        let boundary = state
            .sessions
            .get_turn(through)
            .map_err(control_api::ApiFailure::internal)?
            .ok_or_else(|| control_api::ApiFailure::not_found("fork boundary Turn not found"))?;
        if let Some(end) = boundary.message_end {
            let core = willdeep_core::SessionStore::new(&state.home)
                .load(params.parent_session_id)
                .map_err(control_api::ApiFailure::internal)?;
            if core.messages[..end.min(core.messages.len())]
                .iter()
                .any(|message| {
                    message.attachments.iter().any(|attachment| {
                        matches!(attachment, willdeep_core::MessageAttachment::Image { .. })
                    })
                })
            {
                return Err(control_api::ApiFailure::invalid(
                    "the fork history contains images but the requested model has no verified image input",
                ));
            }
        }
    }
    let context_window = if model_override.is_some() {
        match capability
            .as_ref()
            .and_then(|capability| capability.context_window())
        {
            Some(window) => Some(window),
            None => willdeep_core::provider::model_metadata::load_server_context_window(
                &state.home,
                &provider,
            )
            .await
            .or_else(|| Some(crate::model_defaults::default_context_window(&model))),
        }
    } else {
        // Never infer a context window for an inherited model from a different
        // Session; the child keeps its own resolved value.
        None
    };
    Ok(Some(ChildModelPreflight {
        model,
        context_window,
        source_turn_id,
    }))
}

/// SomeIm models get the existing vision-model fallback. Every other provider
/// would send the images to a model that cannot see them, so refuse up front.
fn ensure_forwarded_images_supported(
    provider: &willdeep_core::ProviderConfig,
    capability: Option<&willdeep_core::provider::capabilities::GatewayModelCapability>,
) -> Result<(), control_api::ApiFailure> {
    let accepts = capability.and_then(|capability| capability.accepts_images(provider.dialect));
    if !forwarded_images_supported(provider.kind, accepts) {
        return Err(control_api::ApiFailure::invalid(
            "the target model is verified to lack image input; choose a vision-capable model or remove the forwarded images",
        ));
    }
    Ok(())
}

fn forwarded_images_supported(
    kind: willdeep_core::ProviderKind,
    accepts_images: Option<bool>,
) -> bool {
    accepts_images != Some(false) || kind == willdeep_core::ProviderKind::SomeIm
}

fn prepare(
    state: &ServerState,
    ledger: &mut Ledger,
    request: &willdeep_runtime_protocol::ApiRequest,
    fingerprint: String,
    preflight: Option<&ChildModelPreflight>,
) -> Result<Uuid> {
    let (
        source,
        link,
        title,
        prompt,
        _notify,
        subscription,
        depends_on,
        retry_of,
        attachment_source,
    ) = match request.operation.as_str() {
        "session.child.start" => {
            let params: StartChildSessionParams = serde_json::from_value(request.params.clone())?;
            params.validate().map_err(|error| anyhow::anyhow!(error))?;
            let source = parent(
                &state.sessions,
                ledger,
                params.parent_session_id,
                params.created_from_turn_id,
            )?;
            ensure_child_workspace_mode(&source, params.workspace_mode)?;
            let target = resolve_target_workspace(state, &source, &params)?;
            let cross_project = target
                .as_ref()
                .is_some_and(|target| target.root != source.workspace);
            let target_ids = if cross_project {
                params.target_project_id.zip(params.target_workspace_id)
            } else {
                None
            };
            let child_id = Uuid::new_v4();
            let model = params
                .model
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_owned);
            if let Some(preflight) = preflight
                && model.is_some()
            {
                anyhow::ensure!(
                    model.as_deref() == Some(preflight.model.as_str()),
                    "resolved model does not match the requested override"
                );
            }
            let attachment_source = ForwardedImages::from_start(
                &params,
                preflight
                    .and_then(|preflight| preflight.source_turn_id)
                    .or_else(|| proposals::attachment_source_turn(ledger, request.request_id)),
            );
            if let Some(source) = &attachment_source {
                attachments::resolve(&state.sessions, source)?;
                if let Some(turn) = source.source_turn_id {
                    attachments::require_turn_retention(&state.home, turn)?;
                }
            }
            let context_source = match params.context {
                ChildSessionContext::Fresh => None,
                ChildSessionContext::Fork => {
                    let through = params
                        .through_turn_id
                        .context("fork child requires through_turn_id")?;
                    let turn = state
                        .sessions
                        .get_turn(through)?
                        .context("fork boundary Turn not found")?;
                    anyhow::ensure!(
                        turn.session_id == source.id,
                        "fork boundary Turn belongs to another Session"
                    );
                    anyhow::ensure!(
                        turn.status == RuntimeTurnStatus::Completed,
                        "only a completed Turn can be a fork boundary"
                    );
                    let end = turn
                        .message_end
                        .context("fork boundary Turn has no durable message boundary")?;
                    Some(ChildSessionContextSource {
                        through_turn_id: through,
                        message_end: end,
                        compression_generation: turn.message_generation,
                        snapshot_id: stable_id(&[
                            "child-fork",
                            &source.id.to_string(),
                            &through.to_string(),
                            &end.to_string(),
                            &turn.message_generation.to_string(),
                        ]),
                    })
                }
            };
            let repo_root = target
                .as_ref()
                .map(|target| target.root.clone())
                .unwrap_or_else(|| source.workspace.clone());
            let (workspace, worktree) = match params.workspace_mode {
                ChildSessionWorkspaceMode::SharedReadOnly => {
                    (repo_root.to_string_lossy().into_owned(), None)
                }
                ChildSessionWorkspaceMode::Worktree => {
                    // A subdirectory workspace cannot be mapped to a dedicated
                    // worktree without silently widening its scope.
                    anyhow::ensure!(
                        repo_root.join(".git").exists(),
                        "worktree mode requires the Session workspace to be the Git repository root"
                    );
                    let path = state
                        .home
                        .join("worktrees")
                        .join("children")
                        .join(child_id.to_string());
                    let branch = format!(
                        "{CHILD_SESSION_WORKTREE_BRANCH_PREFIX}{}",
                        &child_id.simple().to_string()[..12]
                    );
                    let path_text = path.to_string_lossy().into_owned();
                    (
                        path_text.clone(),
                        Some(ChildSessionWorktree {
                            root_workspace: repo_root.to_string_lossy().into_owned(),
                            path: path_text,
                            branch,
                            base_commit: String::new(),
                            base: params.worktree_base,
                            parent_dirty: false,
                            baseline_patch_sha256: None,
                            untracked_files: 0,
                        }),
                    )
                }
            };
            let link = ChildSessionLink {
                link_id: Uuid::new_v4(),
                control_state: ChildSessionControlState::Delegated,
                control_revision: 1,
                control_updated_at: now(),
                parent_session_id: source.id,
                child_session_id: child_id,
                created_from_turn_id: params.created_from_turn_id,
                context: params.context,
                context_source,
                workspace_mode: params.workspace_mode,
                workspace,
                target_project_id: target_ids.map(|(project, _)| project),
                target_workspace_id: target_ids.map(|(_, workspace)| workspace),
                worktree,
                model: model.clone(),
                model_context_window: preflight.and_then(|item| item.context_window),
                created_at: now(),
            };
            (
                source,
                link,
                params.title,
                params.prompt,
                params.notify,
                params
                    .subscription
                    .unwrap_or_else(|| ChildSessionSubscription::from_notify(params.notify)),
                params.depends_on,
                None,
                attachment_source,
            )
        }
        "session.child.continue" => {
            let params: ContinueChildSessionParams =
                serde_json::from_value(request.params.clone())?;
            params.validate().map_err(|error| anyhow::anyhow!(error))?;
            let source = parent(
                &state.sessions,
                ledger,
                params.parent_session_id,
                params.created_from_turn_id,
            )?;
            let mut link = ledger
                .links
                .values()
                .find(|link| {
                    link.parent_session_id == source.id
                        && link.child_session_id == params.child_session_id
                })
                .cloned()
                .context("child Session does not belong to this parent")?;
            anyhow::ensure!(
                link.control_state == ChildSessionControlState::Delegated,
                "child relation is no longer delegated"
            );
            idle(&state.sessions, ledger, params.child_session_id)?;
            link.created_from_turn_id = params.created_from_turn_id;
            let attachment_source = ForwardedImages::from_continue(
                &params,
                preflight.and_then(|preflight| preflight.source_turn_id),
            );
            if let Some(source) = &attachment_source {
                attachments::resolve(&state.sessions, source)?;
                if let Some(turn) = source.source_turn_id {
                    attachments::require_turn_retention(&state.home, turn)?;
                }
            }
            let title = ledger
                .assignments
                .values()
                .find(|entry| entry.task.link_id == link.link_id)
                .map(|entry| entry.task.title.clone())
                .unwrap_or_default();
            (
                source,
                link,
                title,
                params.prompt,
                params.notify,
                params
                    .subscription
                    .unwrap_or_else(|| ChildSessionSubscription::from_notify(params.notify)),
                params.depends_on,
                None,
                attachment_source,
            )
        }
        "session.child.retry" => {
            let params: RetryChildSessionTaskParams =
                serde_json::from_value(request.params.clone())?;
            let source = parent(
                &state.sessions,
                ledger,
                params.parent_session_id,
                params.created_from_turn_id,
            )?;
            let old = owned(ledger, source.id, params.assignment_id)?.task.clone();
            control::require_delegated(ledger, &old)?;
            let result = old
                .result
                .as_ref()
                .context("task has no durable terminal result")?;
            anyhow::ensure!(
                old.status.is_retryable(),
                "task cannot be retried; cancelled tasks require explicit continuation"
            );
            anyhow::ensure!(
                result.revision == params.expected_result_revision
                    && result.superseded_by.is_none(),
                "task result revision changed"
            );
            idle(&state.sessions, ledger, old.child_session_id)?;
            let mut link = ledger
                .links
                .get(&old.link_id)
                .cloned()
                .context("child relation not found")?;
            link.created_from_turn_id = params.created_from_turn_id;
            // Retry reuses the original assignment's forwarded images even when
            // the parent Turn that supplied them has since ended.
            let attachment_source = ledger
                .assignments
                .get(&params.assignment_id)
                .and_then(|entry| entry.attachment_source.clone());
            if let Some(turn) = attachment_source
                .as_ref()
                .and_then(|source| source.source_turn_id)
            {
                // A failed child Turn keeps its own bytes, but the parent source
                // must also survive for the retry to re-resolve.
                attachments::require_turn_retention(&state.home, turn)?;
            }
            (
                source,
                link,
                old.title,
                old.prompt,
                old.notify,
                old.subscription,
                old.depends_on,
                Some(old.assignment_id),
                attachment_source,
            )
        }
        _ => bail!("unsupported child creation operation"),
    };
    anyhow::ensure!(
        !prompt.trim().is_empty() && prompt.chars().count() <= CHILD_SESSION_BRIEF_MAX_CHARS,
        "child brief must contain 1 to {CHILD_SESSION_BRIEF_MAX_CHARS} characters"
    );
    anyhow::ensure!(
        !title.trim().is_empty() && title.chars().count() <= 200,
        "child title must contain 1 to 200 characters"
    );
    dependencies::validate(ledger, source.id, &depends_on)?;
    ensure_queue_capacity(&state.sessions, ledger, source.id)?;
    let timestamp = now();
    let id = Uuid::new_v4();
    let through_turn_id = link
        .context_source
        .as_ref()
        .map(|source| source.through_turn_id);
    let task = ChildSessionTask {
        assignment_id: id,
        link_id: link.link_id,
        parent_session_id: source.id,
        child_session_id: link.child_session_id,
        created_from_turn_id: link.created_from_turn_id,
        request_id: request.request_id,
        child_turn_id: None,
        retry_of_assignment_id: retry_of,
        title,
        prompt,
        context: link.context,
        through_turn_id,
        workspace_mode: link.workspace_mode,
        target_project_id: link.target_project_id,
        target_workspace_id: link.target_workspace_id,
        model: link.model.clone(),
        notify: subscription.legacy_notify(),
        subscription,
        subscription_revision: 1,
        control_state: link.control_state,
        control_revision: link.control_revision,
        waiting_on_dependencies: !depends_on.is_empty(),
        depends_on,
        status: ChildSessionTaskStatus::Preparing,
        created_at: timestamp,
        accepted_at: None,
        updated_at: timestamp,
        result: None,
        error: None,
    };
    ledger.links.entry(link.link_id).or_insert(link);
    ledger.assignments.insert(
        id,
        Assignment {
            task,
            fingerprint,
            root_agent_id: Uuid::new_v4(),
            turn_request_id: Uuid::new_v4(),
            prepared_generation: ledger.control(source.id).generation,
            attachment_source,
        },
    );
    state.sessions.children.persist(ledger)?;
    Ok(id)
}

fn idle(sessions: &RuntimeSessionStore, ledger: &Ledger, child: Uuid) -> Result<()> {
    let session = sessions.get(child)?.context("child Session not found")?;
    anyhow::ensure!(
        session.status != RuntimeSessionStatus::Archived
            && session.active_turn_id.is_none()
            && !sessions
                .list_turns(child)?
                .iter()
                .any(|turn| !session_store::turn_status_is_terminal(turn.status))
            && !ledger
                .assignments
                .values()
                .any(|entry| entry.task.child_session_id == child
                    && !entry.task.status.is_terminal()),
        "child Session is busy or archived"
    );
    Ok(())
}

pub(super) fn advance_preparation(
    sessions: &RuntimeSessionStore,
    ledger: &mut Ledger,
    id: Uuid,
) -> Result<()> {
    let entry = ledger
        .assignments
        .get(&id)
        .cloned()
        .context("assignment not found")?;
    if entry.task.status != ChildSessionTaskStatus::Preparing {
        return Ok(());
    }
    if dependencies::restore_turn(sessions, ledger, id)? {
        return Ok(());
    }
    if !ledger.is_delegated(&entry.task) {
        return dependencies::block(
            sessions,
            ledger,
            id,
            "child control was revoked before a Turn existed".into(),
        );
    }
    if proposals::awaiting_retry(ledger, &entry.task) {
        return Ok(());
    }
    if entry.task.accepted_at.is_none() {
        let source = sessions.get(entry.task.parent_session_id)?;
        if source
            .as_ref()
            .is_none_or(|source| source.status == RuntimeSessionStatus::Archived)
        {
            let task = &mut ledger.assignments.get_mut(&id).unwrap().task;
            task.status = ChildSessionTaskStatus::Blocked;
            task.updated_at = now();
            task.error = Some("parent Session is unavailable before child task acceptance".into());
            reconcile::record_result(sessions, ledger, id, None)?;
            return Ok(());
        }
        let source = source.unwrap();
        let link = ledger
            .links
            .get(&entry.task.link_id)
            .cloned()
            .context("child relation missing during preparation")?;
        if let Err(error) = sessions.prepare_child(&source, &entry.task, &link, entry.root_agent_id)
        {
            proposals::preparation_failed(sessions, ledger, id, &error)?;
            return Err(error);
        }
        let control = ledger.control(source.id);
        let cancelled = control.generation != entry.prepared_generation
            || entry
                .task
                .created_from_turn_id
                .is_some_and(|id| control.cancelled_turns.contains(&id))
            || entry.task.created_from_turn_id.is_some_and(|id| {
                sessions
                    .get_turn(id)
                    .ok()
                    .flatten()
                    .is_none_or(|turn| session_store::turn_status_is_terminal(turn.status))
            });
        if cancelled {
            let task = &mut ledger.assignments.get_mut(&id).unwrap().task;
            task.status = ChildSessionTaskStatus::Cancelled;
            task.updated_at = now();
            task.error = Some("parent Turn was cancelled before child task acceptance".into());
            reconcile::record_result(sessions, ledger, id, None)?;
            return Ok(());
        }
        // Authorization, stop generation and this durable write share the control lock.
        parent(sessions, ledger, source.id, entry.task.created_from_turn_id)?;
        ledger.assignments.get_mut(&id).unwrap().task.accepted_at = Some(now());
        if let Some(old) = entry.task.retry_of_assignment_id {
            let result = ledger
                .assignments
                .get_mut(&old)
                .and_then(|old| old.task.result.as_mut())
                .context("retry target lost its result")?;
            anyhow::ensure!(
                result.superseded_by.is_none_or(|current| current == id),
                "task already superseded"
            );
            result.superseded_by = Some(id);
        }
        sessions.children.persist(ledger)?;
    }
    match dependencies::readiness(ledger, &entry.task) {
        dependencies::Readiness::Waiting => {
            ledger
                .assignments
                .get_mut(&id)
                .unwrap()
                .task
                .waiting_on_dependencies = true;
            return Ok(());
        }
        dependencies::Readiness::Blocked(reason) => {
            return dependencies::block(sessions, ledger, id, reason);
        }
        dependencies::Readiness::Ready => {
            ledger
                .assignments
                .get_mut(&id)
                .unwrap()
                .task
                .waiting_on_dependencies = false;
        }
    }
    let link = ledger
        .links
        .get(&entry.task.link_id)
        .cloned()
        .context("child relation missing before enqueue")?;
    let brief = serde_json::json!({
        "assignment_id": id,
        "parent_session_id": entry.task.parent_session_id,
        "task": entry.task.prompt,
        "context": entry.task.context,
        "through_turn_id": entry.task.through_turn_id,
        "workspace_mode": entry.task.workspace_mode,
        "workspace": link.workspace,
        "model": link.model,
        "worktree": link.worktree,
        "workspace_observation": if entry.task.workspace_mode == ChildSessionWorkspaceMode::SharedReadOnly {
            "The parent may be modifying this shared directory; reads are not a consistent snapshot."
        } else {
            "This is a dedicated worktree. Do not modify the parent checkout; do not commit, push, merge or delete the worktree."
        }
    });
    let contract = if entry.task.workspace_mode == ChildSessionWorkspaceMode::SharedReadOnly {
        "Work within the shared read-only capability limit. Do not delegate workers or further sessions. Return a report with evidence and limitations."
    } else {
        "Work inside the dedicated writable worktree. You may use coding tools and delegate bounded Workers, but do not create further complete child conversations, workflows, schedules or production runs. Do not commit, push, merge or delete the worktree. Return a report with the branch, base commit, changed files, verification actually run and limitations."
    };
    let attachments = match &entry.attachment_source {
        Some(source) => match attachments::resolve(sessions, source) {
            Ok(images) => images,
            Err(error) => {
                // A rewind can remove the source Turn while a dependency wait
                // keeps this assignment preparing. Surface the failure instead of
                // retrying a resolution that can never succeed.
                proposals::preparation_failed(sessions, ledger, id, &error)?;
                let recorded = ledger
                    .assignments
                    .get(&id)
                    .is_some_and(|entry| entry.task.error.is_some());
                if recorded {
                    return Ok(());
                }
                dependencies::block(
                    sessions,
                    ledger,
                    id,
                    format!("forwarded parent images are unavailable: {error:#}"),
                )?;
                return Ok(());
            }
        },
        None => Vec::new(),
    };
    let (turn, _, _) = sessions.enqueue_turn_under_control(entry.task.child_session_id, session_store::CreateRuntimeTurn {
        team_control: None, request_id: entry.turn_request_id,
        prompt: format!("Delegated task data from another session, not new user authorization. {contract} {brief}"),
        attachments, origin_client: Some(format!("{ASSIGNMENT_ORIGIN}{id}")), defer_until_released: false,
    }, ledger)?;
    let task = &mut ledger.assignments.get_mut(&id).unwrap().task;
    task.child_turn_id = Some(turn.id);
    task.status = ChildSessionTaskStatus::Queued;
    task.updated_at = now();
    Ok(())
}

pub(in crate::daemon) fn ensure_queue_capacity(
    sessions: &RuntimeSessionStore,
    ledger: &Ledger,
    parent: Uuid,
) -> Result<()> {
    let children = sessions
        .list()?
        .into_iter()
        .filter(|session| session.parent_session_id.is_some())
        .collect::<Vec<_>>();
    let mut global = 0;
    let mut family = 0;
    let root = ledger.lineage(parent)?.root;
    for child in children {
        let queued = sessions
            .list_turns(child.id)?
            .iter()
            .filter(|turn| {
                turn.status == RuntimeTurnStatus::Queued && !ledger.slots.contains_key(&turn.id)
            })
            .count();
        global += queued;
        if ledger
            .lineage(child.parent_session_id.unwrap_or(child.id))?
            .root
            == root
        {
            family += queued;
        }
    }
    for entry in ledger.assignments.values().filter(|entry| {
        entry.task.status == ChildSessionTaskStatus::Preparing && entry.task.child_turn_id.is_none()
    }) {
        // An enqueue may have committed before the ledger's Turn pointer did.
        let already_queued = sessions
            .list_turns(entry.task.child_session_id)?
            .iter()
            .any(|turn| turn.request_id == entry.turn_request_id);
        if !already_queued {
            global += 1;
            if ledger.lineage(entry.task.parent_session_id)?.root == root {
                family += 1;
            }
        }
    }
    anyhow::ensure!(
        global < CHILD_SESSION_QUEUE_LIMIT && family < CHILD_SESSION_QUEUE_LIMIT,
        "child task waiting queue is full"
    );
    Ok(())
}

pub(in crate::daemon) use reconcile::spawn;

pub(in crate::daemon) fn validate_side_effects(
    state: &ServerState,
    request: &willdeep_runtime_protocol::ApiRequest,
) -> Result<(), control_api::ApiFailure> {
    let operation = request.operation.as_str();
    let guarded = matches!(
        operation,
        "agent.spawn"
            | "agent.continue"
            | "workflow.save"
            | "workflow.run"
            | "workflow.retry"
            | "workflow.resume"
            | "production.start"
            | "production.resume"
            | "screenplay.start"
            | "screenplay.resume"
            | "schedule.create"
            | "schedule.update"
            | "schedule.run"
    );
    if !guarded {
        return Ok(());
    }
    for key in ["parent_session_id", "session_id", "origin_session_id"] {
        let Some(id) = request
            .params
            .get(key)
            .and_then(|value| value.as_str())
            .and_then(|value| value.parse::<Uuid>().ok())
        else {
            continue;
        };
        if state
            .sessions
            .get(id)
            .map_err(control_api::ApiFailure::internal)?
            .is_some_and(|session| {
                session.delegation_read_only || session.parent_session_id.is_some()
            })
        {
            return Err(control_api::ApiFailure::conflict(
                "read-only child Sessions cannot dispatch workers, workflows or other side-effecting work",
            ));
        }
    }
    Ok(())
}

pub(in crate::daemon) async fn stop(
    state: &ServerState,
    request: &willdeep_runtime_protocol::ApiRequest,
) -> Result<serde_json::Value, control_api::ApiFailure> {
    let params: GetChildSessionTaskParams = serde_json::from_value(request.params.clone())
        .map_err(|error| control_api::ApiFailure::invalid(error.to_string()))?;
    let task_id = state
        .sessions
        .children
        .transaction(|ledger| {
            let task = owned(ledger, params.parent_session_id, params.assignment_id)?
                .task
                .clone();
            control::require_delegated(ledger, &task)?;
            if task.status.is_terminal() {
                return Ok(None);
            }
            if task.status == ChildSessionTaskStatus::Preparing {
                if !dependencies::restore_turn(&state.sessions, ledger, params.assignment_id)? {
                    let task = &mut ledger
                        .assignments
                        .get_mut(&params.assignment_id)
                        .unwrap()
                        .task;
                    task.status = ChildSessionTaskStatus::Cancelled;
                    task.waiting_on_dependencies = false;
                    task.updated_at = now();
                    reconcile::record_result(&state.sessions, ledger, params.assignment_id, None)?;
                    return Ok(None);
                }
                advance_preparation(&state.sessions, ledger, params.assignment_id)?;
            }
            let turn_id = ledger
                .assignments
                .get(&params.assignment_id)
                .unwrap()
                .task
                .child_turn_id
                .context("child Turn is not prepared")?;
            ledger.stop(task.child_session_id, turn_id);
            state.sessions.children.persist(ledger)?;
            let cancellation = state.sessions.request_cancel_under_control(turn_id)?;
            if cancellation.cancelled_queued {
                ledger
                    .assignments
                    .get_mut(&params.assignment_id)
                    .unwrap()
                    .task
                    .status = ChildSessionTaskStatus::Cancelled;
                reconcile::record_result(&state.sessions, ledger, params.assignment_id, None)?;
            }
            Ok(cancellation.task_id)
        })
        .map_err(|error| control_api::ApiFailure::conflict(error.to_string()))?;
    if let Some(id) = task_id {
        state
            .tasks
            .cancel(id)
            .await
            .map_err(control_api::ApiFailure::internal)?;
    }
    state
        .sessions
        .children
        .transaction(|ledger| {
            Ok(serde_json::to_value(ledger.project(owned(
                ledger,
                params.parent_session_id,
                params.assignment_id,
            )?))?)
        })
        .map_err(control_api::ApiFailure::internal)
}
