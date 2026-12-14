use super::*;

impl RuntimeSessionStore {
    pub fn fork_through(
        &self,
        id: uuid::Uuid,
        title: Option<String>,
        through_turn_id: Option<uuid::Uuid>,
        provider_profile: Option<String>,
        model: Option<String>,
        workspace: Option<PathBuf>,
    ) -> Result<RuntimeSession> {
        self.ensure_manageable(id)?;
        let provider_profile = normalized_optional("Provider profile", provider_profile)?;
        let source = self.get(id)?.context("Runtime Session not found")?;
        anyhow::ensure!(
            !source.delegation_read_only && source.parent_session_id.is_none(),
            "read-only child Sessions cannot fork outside the delegation capability boundary"
        );
        let target_workspace = match workspace {
            Some(requested) => {
                crate::daemon::validate_local_project_root(&self.home, &requested)?;
                let canonical = requested
                    .canonicalize()
                    .with_context(|| format!("invalid workspace: {}", requested.display()))?;
                anyhow::ensure!(
                    canonical.is_dir(),
                    "fork workspace is not a directory: {}",
                    canonical.display()
                );
                canonical
            }
            None => source.workspace.clone(),
        };
        let workspace_changed = target_workspace != source.workspace;
        let target_profile = provider_profile.or_else(|| source.profile.clone());
        let model = normalized_model(model, target_profile.as_deref())?;
        let reasoning_level = if source.profile == target_profile {
            source.reasoning_level.clone()
        } else if let Some(level) = source.reasoning_level.as_deref() {
            let loaded = crate::config::LoadedConfig::load_runtime(source.config.as_deref())?;
            let profile = loaded.select_provider(target_profile.as_deref())?;
            willdeep_core::provider::accepts_reasoning_level(
                profile.and_then(|profile| profile.reasoning.as_ref()),
                level,
            )
            .then(|| level.to_owned())
        } else {
            None
        };
        let mut core = self
            .core
            .load(id)
            .with_context(|| format!("load Core Session {id}"))?;
        if let Some(turn_id) = through_turn_id {
            let turns = self.turns_lock()?;
            let turn = turns.get(&turn_id).context("Runtime Turn not found")?;
            if turn.metadata.session_id != id {
                bail!("Runtime Turn does not belong to the source Session");
            }
            if turn.metadata.status != RuntimeTurnStatus::Completed {
                bail!("only a completed Runtime Turn can be used as a Fork boundary");
            }
            if turn.metadata.message_generation != core.compression_generation {
                bail!(
                    "Runtime Turn boundary predates the current compression checkpoint and cannot be forked exactly"
                );
            }
            let end = turn.metadata.message_end.context(
                "Runtime Turn predates durable message boundaries and cannot be forked exactly",
            )?;
            if end > core.messages.len() {
                bail!("Runtime Turn message boundary exceeds the Core Session snapshot");
            }
            core.messages.truncate(end);
        }
        let timestamp = now();
        core = core.fork_snapshot();
        core.title = match title {
            Some(title) => normalized_title(title)?,
            None => default_fork_title(&core.title),
        };
        // 派生标题带着母会话的名字，属于既成事实，自动流程不该再动它。
        core.title_source = willdeep_core::TitleSource::User;
        core.created_at = timestamp;
        core.updated_at = timestamp;
        core.attention_read.clear();
        core.runtime_event_cursor = 0;
        core.runtime_managed = true;
        core.swift_source = None;
        if target_profile != source.profile {
            core.magpie_integration =
                if target_profile.as_deref() == Some(crate::magpie_integration::PROFILE_ID) {
                    let loaded = crate::config::LoadedConfig::load_runtime(core.config.as_deref())?;
                    crate::magpie_integration::EffectiveProviders::snapshot(&loaded.file)
                        .config(crate::magpie_integration::PROFILE_ID)?
                        .magpie_integration
                } else {
                    false
                };
        }
        core.profile = target_profile.clone();
        core.model = model.clone().or_else(|| source.model.clone());
        if model.is_some() {
            // A model override invalidates the source model's resolved window.
            core.model_context_window = None;
        }
        // 来源由服务端按被分凉的那条绑定。请求里没有这个字段，客户端写不了。
        core.started_by = Some(id);
        if workspace_changed {
            core.workspace = target_workspace.clone();
            core.model_policy_workspace = Some(target_workspace.clone());
            // Workspace-scoped read baselines, discovered project rules and verification
            // evidence belong to the source directory and must be rebuilt in the target.
            core.execution_checkpoint = None;
        }
        self.core.save(&mut core)?;
        let fork = RuntimeSession {
            human_wait_yield_suppressed: false,
            schema: RUNTIME_SESSION_SCHEMA,
            id: core.id,
            root_agent_id: uuid::Uuid::new_v4(),
            started_by: Some(id),
            parent_session_id: core.parent_session_id,
            delegation_read_only: core.delegation_read_only,
            delegation_detached: core.delegation_detached,
            model_context_window: core.model_context_window,
            workspace: target_workspace,
            profile: target_profile,
            magpie_integration: core.magpie_integration,
            model: core.model.clone(),
            reasoning_level,
            // 目标 Provider 支持时沿用来源会话的逻辑等级；否则回到目标默认值。
            // 跨工作区分叉不沿用源工作区的审批覆盖，改由目标工作区策略接管。
            approval_mode: if workspace_changed {
                None
            } else {
                source.approval_mode
            },
            mobile_skills: source.mobile_skills,
            mobile_plugins: source.mobile_plugins,
            config: source.config,
            status: RuntimeSessionStatus::Idle,
            active_turn_id: None,
            created_at: timestamp,
            updated_at: timestamp,
            last_error: None,
        };
        let mut sessions = self.lock()?;
        sessions.insert(fork.id, fork.clone());
        if let Err(error) = persist_sessions(&self.path, &sessions) {
            sessions.remove(&fork.id);
            let _ = self.core.delete(fork.id);
            return Err(error);
        }
        Ok(fork)
    }
}

pub(in crate::daemon) async fn fork_session_handler(
    State(state): State<Arc<ServerState>>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<uuid::Uuid>,
    Json(request): Json<ForkRuntimeSession>,
) -> Result<Response, StatusCode> {
    authorize(&state, &headers)?;
    let session = state
        .sessions
        .fork_through(
            id,
            request.title,
            request.through_turn_id,
            request.provider_profile,
            request.model,
            request.workspace,
        )
        .map_err(|error| {
            eprintln!("fork Runtime Session: {error:#}");
            StatusCode::BAD_REQUEST
        })?;
    state
        .events
        .append(
            "session.forked",
            format!(
                "source_session_id={id} through_turn_id={} session_id={} agent_id={}",
                request
                    .through_turn_id
                    .map_or_else(|| "none".to_owned(), |value| value.to_string()),
                session.id,
                session.root_agent_id
            ),
        )
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok((StatusCode::CREATED, Json(session)).into_response())
}

pub(in crate::daemon) async fn fork_session_cli(
    home: &Path,
    params: willdeep_runtime_protocol::ForkSessionParams,
) -> Result<()> {
    let state = ensure_running(home).await?;
    let session = cli_api_data(
        runtime_client(&state)?
            .fork_session(&params, uuid::Uuid::new_v4())
            .await?,
    )?;
    print_public_session(&session);
    Ok(())
}
