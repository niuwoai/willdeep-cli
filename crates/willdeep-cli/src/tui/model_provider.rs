use super::*;

const MODEL_LOOKUP_DEBOUNCE: Duration = Duration::from_millis(120);

pub(super) fn receive_models(
    app: &mut App,
    request_id: uuid::Uuid,
    result: std::result::Result<Vec<String>, String>,
) {
    if app
        .model_picker
        .as_ref()
        .is_some_and(|picker| picker.request_id == request_id)
    {
        app.set_model_picker_result(result);
    }
}

pub(super) fn discover_local(runtime: &TuiRuntime) {
    let config = runtime.runtime_submit.config.clone();
    let policy_context = runtime.provider_config.policy_context.clone();
    let tx = runtime.tx.clone();
    tokio::spawn(async move {
        let result = async {
            let context =
                policy_context.context("local Provider discovery requires project ownership")?;
            crate::local_provider_discovery::discover(config.as_deref(), &context).await
        }
        .await
        .map_err(|error: anyhow::Error| error.to_string());
        let _ = tx.send(UiMessage::LocalProvidersDiscovered(result));
    });
}

pub(super) fn receive_local(
    app: &mut App,
    runtime: &TuiRuntime,
    result: std::result::Result<usize, String>,
) {
    match result {
        Ok(0) => {}
        Ok(_) => {
            if let Some(picker) = app.model_picker.as_mut()
                && let Ok(loaded) =
                    crate::config::LoadedConfig::load(runtime.runtime_submit.config.as_deref())
            {
                picker.profiles =
                    crate::magpie_integration::EffectiveProviders::snapshot(&loaded.file)
                        .providers
                        .keys()
                        .cloned()
                        .collect();
                app.refresh_provider_matches();
            }
        }
        Err(error) => app.notice = Some(format!("Local Provider discovery: {error}")),
    }
}

pub(super) async fn handle(
    action: ModelPickerAction,
    app: &mut App,
    session: &mut Session,
    store: &SessionStore,
    runtime: &mut TuiRuntime,
    agent: &Arc<Agent>,
    term: &mut Terminal<CrosstermBackend<io::Stdout>>,
) -> Result<()> {
    let result = match action {
        ModelPickerAction::None => return Ok(()),
        ModelPickerAction::Close => {
            app.model_picker = None;
            return Ok(());
        }
        ModelPickerAction::Provider(profile) => {
            if profile.is_some()
                && let Some(picker) = app.model_picker.as_mut()
            {
                picker.choosing_provider = false;
            }
            if let Err(error) = browse(app, runtime, profile) {
                app.set_model_picker_result(Err(crate::model_lookup_log::detail(error.as_ref())));
            }
            return Ok(());
        }
        ModelPickerAction::Preview(profile) => {
            if let Err(error) = browse(app, runtime, Some(profile)) {
                app.set_model_picker_result(Err(crate::model_lookup_log::detail(error.as_ref())));
            }
            return Ok(());
        }
        ModelPickerAction::Refresh => {
            discover_local(runtime);
            if let Err(error) = refresh_models(app, runtime) {
                app.set_model_picker_result(Err(crate::model_lookup_log::detail(error.as_ref())));
            }
            return Ok(());
        }
        ModelPickerAction::Select(model) => {
            // select 需要 picker 的 profile；先捕获再关窗，否则跨 Provider 会误用当前连接。
            let profile = prepare_selection(app, &model);
            redraw::redraw(term, app, &runtime.skills, session)?;
            select(
                &model,
                profile.as_deref(),
                app,
                session,
                store,
                runtime,
                agent,
            )
            .await
        }
    };
    finish_selection(app, result);
    Ok(())
}

fn prepare_selection(app: &mut App, model: &str) -> Option<String> {
    let profile = app.model_picker.take().and_then(|picker| picker.profile);
    let target = profile.as_ref().map_or_else(
        || model.to_owned(),
        |profile| format!("{profile} / {model}"),
    );
    let message = format!(
        "{}: {target}",
        if app.running {
            app.language.text(
                "正在安排模型切换，本轮结束后生效",
                "Preparing model switch after this turn",
                "ターン終了後のモデル切替を準備しています",
            )
        } else {
            app.language.text(
                "正在切换模型",
                "Switching model",
                "モデルを切り替えています",
            )
        }
    );
    app.notice = Some(message.clone());
    // 过程行只活到结果出来：当场切的当场换成「已切换」，排队的到本轮结束再换。
    app.note_switch_in_progress(
        narration::PendingNotice::ModelSwitch,
        format!("System: {message}"),
    );
    app.scroll_to_bottom();
    profile
}

fn finish_selection(app: &mut App, result: Result<String>) {
    match result {
        Ok(message) => {
            app.notice = Some(message.clone());
            // 排队的切换这里回来的是「本轮结束后切换到 X」，还是过程；真正的
            // 「已切换」由事件循环在轮次结束时落，到时再把这行换掉。
            let row = format!("System: {message}");
            if app.pending_model.is_some() {
                app.note_switch_in_progress(narration::PendingNotice::ModelSwitch, row);
            } else {
                app.note_switch_settled(narration::PendingNotice::ModelSwitch, row);
            }
        }
        Err(error) => {
            // TOML diagnostics quote source lines, including inline credentials.
            // Keep configuration failures actionable without copying that source into chat.
            let detail = if error.chain().any(|cause| cause.is::<toml::de::Error>()) {
                app.language
                    .text(
                        "无法解析模型配置，请检查配置文件",
                        "Cannot parse model configuration; check the configuration file",
                        "モデル設定を解析できません。設定ファイルを確認してください",
                    )
                    .to_owned()
            } else {
                let diagnostic = format!("{error:#}")
                    .split_whitespace()
                    .map(|word| {
                        if word.contains("://") {
                            "[REDACTED_URL]"
                        } else {
                            word
                        }
                    })
                    .collect::<Vec<_>>()
                    .join(" ");
                willdeep_core::judge::redact_credentials(&diagnostic)
            };
            let message = format!(
                "{}: {detail}",
                app.language.text("切换失败", "Switch failed", "切替失敗")
            );
            app.notice = Some(message.clone());
            // 失败也是结果：「正在切换」让位给错误行，错误行本身不会过期。
            app.note_switch_settled(
                narration::PendingNotice::ModelSwitch,
                format!("Error: {message}"),
            );
        }
    }
}

pub(super) fn current_profile(runtime: &TuiRuntime) -> Result<Option<String>> {
    let loaded = crate::config::LoadedConfig::load(runtime.runtime_submit.config.as_deref())?;
    Ok(runtime
        .runtime_submit
        .profile
        .clone()
        .or(loaded.file.default_provider)
        .or_else(|| {
            (loaded.file.providers.len() == 1)
                .then(|| loaded.file.providers.keys().next().cloned())
                .flatten()
        }))
}

pub(super) fn initialize(app: &mut App, runtime: &TuiRuntime) -> Result<()> {
    let loaded = crate::config::LoadedConfig::load(runtime.runtime_submit.config.as_deref())?;
    let profile = current_profile(runtime)?;
    let picker = app
        .model_picker
        .as_mut()
        .context("model picker is closed")?;
    picker.active_profile = profile.clone();
    picker.provider_label =
        willdeep_core::provider::ProviderIdentity::from_config(&runtime.provider_config).provider;
    picker.profile = profile;
    picker.profiles = crate::magpie_integration::EffectiveProviders::snapshot(&loaded.file)
        .providers
        .keys()
        .cloned()
        .collect();
    picker.profiles.sort();
    app.refresh_provider_matches();
    load_models(app, runtime.provider_config.clone(), runtime);
    Ok(())
}

// Browsing is synchronous; resolve a missing key only after the keyboard
// debounce, inside the cancellable lookup, never on the rendering thread.
fn named_route(
    file: &crate::config::ConfigFile,
    name: &str,
) -> Result<willdeep_core::provider::ProviderConfig> {
    if name == crate::magpie_integration::PROFILE_ID {
        return crate::provider_config_from_profile(file, name);
    }
    let profile = file
        .providers
        .get(name)
        .context("Provider is not configured")?;
    crate::provider_settings::ProviderEnvironment::read().for_host_adapter(profile)
}

pub(super) async fn named_provider(
    home: &std::path::Path,
    file: &crate::config::ConfigFile,
    name: &str,
) -> Result<willdeep_core::provider::ProviderConfig> {
    let mut config = named_route(file, name)?;
    if config.api_key.is_empty() {
        let profile = file
            .providers
            .get(name)
            .context("Provider is not configured")?;
        config.api_key = crate::credential_api::profile_key(home, name, profile, &config.base_url)
            .await?
            .expose()
            .to_owned();
    }
    Ok(config)
}

fn load_models(
    app: &mut App,
    mut config: willdeep_core::provider::ProviderConfig,
    runtime: &TuiRuntime,
) {
    let config_path = runtime.runtime_submit.config.clone();
    let home = runtime.home.clone();
    let tx = &runtime.tx;
    let picker = app.model_picker.as_mut().unwrap();
    drop(picker.load_task.take());
    picker.request_id = uuid::Uuid::new_v4();
    let request_id = picker.request_id;
    picker.loading = true;
    picker.error = None;
    picker.models = picker
        .cache
        .get(&picker.profile)
        .cloned()
        .unwrap_or_default();
    picker.filtered.clear();
    picker.selected = 0;
    let profile = picker.profile.clone();
    config.request_timeout_secs = 20;
    let tx = tx.clone();
    picker.load_task = Some(model_commands::ModelLookupTask(tokio::spawn(async move {
        // Rapid keyboard navigation only requests the last highlighted Provider.
        tokio::time::sleep(MODEL_LOOKUP_DEBOUNCE).await;
        if config.api_key.is_empty() && !config.allow_unauthenticated {
            let result = async {
                let loaded = crate::config::LoadedConfig::load(config_path.as_deref())?;
                let service = profile.as_deref().context("Provider is not selected")?;
                let selected = loaded
                    .file
                    .providers
                    .get(service)
                    .context("Provider is not configured")?;
                crate::credential_api::profile_key(&home, service, selected, &config.base_url).await
            }
            .await;
            let Ok(key) = result else {
                let _ = tx.send(UiMessage::ModelsLoaded {
                    request_id,
                    result: Err("API key unavailable · /credentials".into()),
                });
                return;
            };
            config.api_key = key.expose().to_owned();
        }
        let result = match willdeep_core::provider::list_models(&config).await {
            Ok(models) => Ok(models),
            Err(error) => {
                let detail = crate::model_lookup_log::detail(&error);
                crate::model_lookup_log::record_failure(
                    config_path.as_deref(),
                    profile.as_deref(),
                    &config.base_url,
                    &config.model,
                    &detail,
                );
                Err(detail)
            }
        };
        let _ = tx.send(UiMessage::ModelsLoaded { request_id, result });
    })));
    app.refresh_model_picker_matches();
}

fn refresh_models(app: &mut App, runtime: &TuiRuntime) -> Result<()> {
    let profile = app
        .model_picker
        .as_ref()
        .and_then(|picker| picker.profile.clone());
    let mut config = if profile == current_profile(runtime)? {
        runtime.provider_config.clone()
    } else {
        let loaded = crate::config::LoadedConfig::load(runtime.runtime_submit.config.as_deref())?;
        named_route(
            &loaded.file,
            profile.as_deref().context("Provider is not selected")?,
        )?
    };
    config.policy_context = runtime.provider_config.policy_context.clone();
    load_models(app, config, runtime);
    Ok(())
}

pub(super) fn browse(app: &mut App, runtime: &TuiRuntime, profile: Option<String>) -> Result<()> {
    if let Some(profile) = profile {
        if app
            .model_picker
            .as_ref()
            .is_some_and(|picker| picker.profile.as_deref() == Some(&profile))
        {
            return Ok(());
        }
        let picker = app
            .model_picker
            .as_mut()
            .context("model picker is closed")?;
        drop(picker.load_task.take());
        picker.request_id = uuid::Uuid::new_v4();
        picker.profile = Some(profile.clone());
        picker.models.clear();
        picker.filtered.clear();
        let loaded = crate::config::LoadedConfig::load(runtime.runtime_submit.config.as_deref())?;
        let mut config = if current_profile(runtime)?.as_deref() == Some(profile.as_str()) {
            runtime.provider_config.clone()
        } else {
            named_route(&loaded.file, &profile)?
        };
        config.policy_context = runtime.provider_config.policy_context.clone();
        let picker = app
            .model_picker
            .as_mut()
            .context("model picker is closed")?;
        picker.profile = Some(profile);
        app.refresh_provider_matches();
        load_models(app, config, runtime);
    } else {
        let picker = app
            .model_picker
            .as_mut()
            .context("model picker is closed")?;
        picker.choosing_provider = true;
        app.refresh_provider_matches();
    }
    Ok(())
}

pub(super) async fn select(
    model: &str,
    profile: Option<&str>,
    app: &mut App,
    session: &mut Session,
    store: &SessionStore,
    runtime: &mut TuiRuntime,
    agent: &Arc<Agent>,
) -> Result<String> {
    // A direct /model command stays on the current Provider and needs no config reload.
    if let Some(profile) = profile
        && current_profile(runtime)?.as_deref() != Some(profile)
    {
        return switch(profile, model, app, session, store, runtime, agent).await;
    }
    switch_or_defer_model(model, app, session, store, runtime, agent).await
}

pub(super) async fn switch(
    profile: &str,
    model: &str,
    app: &mut App,
    session: &mut Session,
    store: &SessionStore,
    runtime: &mut TuiRuntime,
    agent: &Arc<Agent>,
) -> Result<String> {
    let loaded = crate::config::LoadedConfig::load(runtime.runtime_submit.config.as_deref())?;
    let mut config = named_provider(&runtime.home, &loaded.file, profile).await?;
    config.policy_context = runtime.provider_config.policy_context.clone();
    let model = if config.magpie_integration {
        model
    } else {
        model.trim()
    };
    anyhow::ensure!(
        if config.magpie_integration {
            willdeep_core::provider::magpie::validate_model(model)
        } else {
            !model.is_empty() && model.len() <= 256 && !model.chars().any(char::is_control)
        },
        "Invalid model"
    );
    config.model = model.to_owned();
    let selected_level = runtime
        .reasoning_level
        .as_ref()
        .filter(|level| {
            willdeep_core::provider::accepts_reasoning_level(config.reasoning.as_ref(), level)
        })
        .cloned();
    let clear_reasoning_level = runtime.reasoning_level.is_some() && selected_level.is_none();
    config.reasoning_level = selected_level.clone();
    let base = reqwest::Url::parse(&config.base_url)?;
    willdeep_core::provider::policy::check_route(&config, &config.model, &base)?;
    let provider = willdeep_core::provider::build_provider(config.clone())?;
    if app.running {
        let message = model_commands::defer_model_switch(app, model)?;
        app.pending_provider = Some(profile.to_owned());
        return Ok(format!("Provider: {profile} · {message}"));
    }
    runtime_ui::persist_missing_core_session(session, store)?;
    agent.main_model().current()?;
    crate::daemon::ensure_runtime_session(
        &runtime.home,
        session.id,
        &session.workspace,
        session.profile.clone(),
        session.model.clone(),
    )
    .await?;
    crate::daemon::tui_bridge::update_remote_session_provider(
        &runtime.home,
        session.id,
        profile,
        model,
    )
    .await?;
    if clear_reasoning_level {
        crate::daemon::update_remote_session_reasoning_level(&runtime.home, session.id, None)
            .await?;
    }
    *session = store
        .load(session.id)
        .context("reload configured Session")?;
    agent.main_model().set_provider(provider)?;
    session.provider_selection_explicit = true;
    session.magpie_integration = config.magpie_integration;
    store.save(session)?;
    runtime.runtime_submit.profile = Some(profile.to_owned());
    runtime.runtime_submit.model = Some(model.to_owned());
    // 跨 Provider 切换以前只改了 Runtime，聊天区还拿着旧模型名。会话文件里的
    // 模型由上面的重载带回来，这里同步显示用的那一份。
    app.display_model = session.model.clone().filter(|model| !model.is_empty());
    runtime.reasoning_level = selected_level;
    runtime.provider_config = config;
    app.clear_input_suggestion();
    Ok(format!(
        "{}: {profile} / {model}",
        app.language.text(
            "Provider 与模型已切换",
            "Provider and model switched",
            "Provider とモデルを切替"
        )
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn running_turn_defers_connection_and_rejects_invalid_profiles_without_mutation() {
        let root = std::env::temp_dir().join(format!("provider-defer-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let config = root.join("config.toml");
        std::fs::write(&config, "version = 1\ndefault_provider = 'alpha'\n[providers.alpha]\napi_base = 'http://127.0.0.1:1/alpha/v1'\napi_key = 'test-only-alpha'\nmodel = 'old'\n[providers.beta]\napi_base = 'http://127.0.0.1:1/beta/v1'\napi_key = 'test-only-beta'\nmodel = 'new'\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&config, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        let loaded = crate::config::LoadedConfig::load(Some(&config)).unwrap();
        let initial = crate::provider_config_from_profile(&loaded.file, "alpha").unwrap();
        let agent = Arc::new(Agent::new(
            willdeep_core::provider::build_provider(initial.clone()).unwrap(),
            willdeep_core::ToolRegistry::new(&root, willdeep_core::ApprovalMode::Strict).unwrap(),
            willdeep_core::AgentConfig {
                max_turns: 2,
                system_prompt: String::new(),
                context_window: 128_000,
                token_budget: None,
            },
        ));
        let (tx, rx) = mpsc::unbounded_channel();
        let mut runtime = TuiRuntime {
            home: root.clone(),
            notifier: crate::notify::Notifier::disabled(),
            skills: Arc::new(SkillCatalog::default()),
            kernel: willdeep_core::EventKernel::new(),
            kernel_store: willdeep_core::kernel_store::KernelStore::new(&root),
            detached_jobs: willdeep_core::DetachedJobStore::new(&root),
            context_window: 128_000,
            background_tasks: Arc::new(BackgroundTaskRegistry::default()),
            runtime_submit: crate::daemon::RuntimeSubmitOptions {
                workspace: root.clone(),
                profile: Some("alpha".into()),
                model: Some("old".into()),
                config: Some(config),
            },
            provider_config: initial,
            reasoning_level: None,
            local_workspace: root.clone(),
            tx,
            rx,
        };
        let store = SessionStore::new(&root);
        let mut session = Session::new(root.clone(), Some("alpha".into()), "existing");
        let mut app = App::new(Vec::new(), Language::En);
        app.begin_turn(true, "in flight".into());
        app.open_model_picker("old".into());
        app.model_picker.as_mut().unwrap().profile = Some("beta".into());
        let profile = prepare_selection(&mut app, "new");
        assert!(app.model_picker.is_none());
        assert!(app.transcript.last().unwrap().contains("after this turn"));
        select(
            "new",
            profile.as_deref(),
            &mut app,
            &mut session,
            &store,
            &mut runtime,
            &agent,
        )
        .await
        .unwrap();
        assert_eq!(app.pending_provider.as_deref(), Some("beta"));
        assert_eq!(app.pending_model.as_deref(), Some("new"));
        assert_eq!(runtime.runtime_submit.profile.as_deref(), Some("alpha"));
        assert_eq!(session.profile.as_deref(), Some("alpha"));
        assert_eq!(agent.main_model().model().as_deref(), Some("old"));
        assert!(!root.join("runtime/daemon.json").exists());
        assert!(
            switch(
                "missing",
                "new",
                &mut app,
                &mut session,
                &store,
                &mut runtime,
                &agent
            )
            .await
            .is_err()
        );
        assert_eq!(app.pending_provider.as_deref(), Some("beta"));
        // Choosing another model on the active profile cancels the queued provider switch.
        app.open_model_picker("old".into());
        app.model_picker.as_mut().unwrap().profile = Some("alpha".into());
        let profile = prepare_selection(&mut app, "different-model");
        select(
            "different-model",
            profile.as_deref(),
            &mut app,
            &mut session,
            &store,
            &mut runtime,
            &agent,
        )
        .await
        .unwrap();
        assert!(app.pending_provider.is_none());
        assert_eq!(app.pending_model.as_deref(), Some("different-model"));
        // Direct commands must still defer while the on-disk config is unavailable.
        runtime.runtime_submit.config = Some(root.join("missing-config.toml"));
        assert!(current_profile(&runtime).is_err());
        select(
            "direct-deferred-model",
            None,
            &mut app,
            &mut session,
            &store,
            &mut runtime,
            &agent,
        )
        .await
        .unwrap();
        assert!(app.pending_provider.is_none());
        assert_eq!(app.pending_model.as_deref(), Some("direct-deferred-model"));
        assert_eq!(agent.main_model().model().as_deref(), Some("old"));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn project_policy_covers_browse_refresh_and_connection_switch_without_network() {
        let root = std::env::temp_dir().join(format!("provider-policy-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(root.join(".willdeep")).unwrap();
        std::fs::write(
            root.join(".willdeep/model-policy.json"),
            br#"{"version":1,"allow":[]}"#,
        )
        .unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}/v1", listener.local_addr().unwrap());
        let config = root.join("config.toml");
        std::fs::write(&config, format!(
            "version=1\ndefault_provider='alpha'\n[providers.alpha]\nprovider='openai-compatible'\napi_base='{base}'\napi_key='fixture'\nmodel='old'\n[providers.beta]\nprovider='openai-compatible'\napi_base='{base}'\napi_key='fixture'\nmodel='new'\n",
        )).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&config, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        let loaded = crate::config::LoadedConfig::load(Some(&config)).unwrap();
        let mut initial = crate::provider_config_from_profile(&loaded.file, "alpha").unwrap();
        initial.bind_workspace(&root).unwrap();
        let owner = initial
            .policy_context
            .as_ref()
            .unwrap()
            .workspace()
            .unwrap()
            .to_path_buf();
        let agent = Arc::new(Agent::new(
            willdeep_core::provider::build_provider(initial.clone()).unwrap(),
            willdeep_core::ToolRegistry::new(&root, willdeep_core::ApprovalMode::FullAccess)
                .unwrap(),
            willdeep_core::AgentConfig {
                max_turns: 2,
                system_prompt: String::new(),
                context_window: 128_000,
                token_budget: None,
            },
        ));
        let (tx, rx) = mpsc::unbounded_channel();
        let mut runtime = TuiRuntime {
            home: root.clone(),
            notifier: crate::notify::Notifier::disabled(),
            skills: Arc::new(SkillCatalog::default()),
            kernel: willdeep_core::EventKernel::new(),
            kernel_store: willdeep_core::kernel_store::KernelStore::new(&root),
            detached_jobs: willdeep_core::DetachedJobStore::new(&root),
            context_window: 128_000,
            background_tasks: Arc::new(BackgroundTaskRegistry::default()),
            runtime_submit: crate::daemon::RuntimeSubmitOptions {
                workspace: root.clone(),
                profile: Some("alpha".into()),
                model: Some("old".into()),
                config: Some(config),
            },
            provider_config: initial,
            reasoning_level: None,
            local_workspace: root.clone(),
            tx,
            rx,
        };
        runtime.refresh_provider_config().await.unwrap();
        assert_eq!(
            runtime
                .provider_config
                .policy_context
                .as_ref()
                .unwrap()
                .workspace(),
            Some(owner.as_path())
        );
        let policy_context = runtime.provider_config.policy_context.take();
        discover_local(&runtime);
        let discovery = tokio::time::timeout(Duration::from_secs(2), runtime.rx.recv())
            .await
            .unwrap()
            .unwrap();
        let UiMessage::LocalProvidersDiscovered(Err(error)) = discovery else {
            panic!("missing project ownership must reject local discovery");
        };
        assert!(error.contains("requires project ownership"));
        runtime.provider_config.policy_context = policy_context;
        let store = SessionStore::new(&root);
        let mut session = Session::new(root.clone(), Some("alpha".into()), "existing");
        let mut app = App::new(Vec::new(), Language::En);
        app.open_model_picker("old".into());
        browse(&mut app, &runtime, Some("beta".into())).unwrap();
        for refresh in [false, true] {
            if refresh {
                refresh_models(&mut app, &runtime).unwrap();
            }
            let result = tokio::time::timeout(Duration::from_secs(2), runtime.rx.recv())
                .await
                .unwrap()
                .unwrap();
            let UiMessage::ModelsLoaded { request_id, result } = result else {
                panic!("expected model lookup result");
            };
            assert!(result.is_err());
            receive_models(&mut app, request_id, result);
            assert!(app.model_picker.as_ref().unwrap().error.is_some());
        }
        for running in [false, true] {
            app.running = running;
            let error = switch(
                "beta",
                "new",
                &mut app,
                &mut session,
                &store,
                &mut runtime,
                &agent,
            )
            .await
            .unwrap_err();
            assert!(matches!(
                error.downcast_ref::<willdeep_core::provider::ProviderError>(),
                Some(willdeep_core::provider::ProviderError::PolicyDenied(_))
            ));
            assert!(app.pending_provider.is_none() && app.pending_model.is_none());
            assert_eq!(runtime.runtime_submit.profile.as_deref(), Some("alpha"));
            assert_eq!(session.profile.as_deref(), Some("alpha"));
            assert_eq!(agent.main_model().model().as_deref(), Some("old"));
        }
        assert!(!root.join("runtime/daemon.json").exists());
        assert!(
            tokio::time::timeout(Duration::from_millis(30), listener.accept())
                .await
                .is_err()
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn keyboard_selection_captures_profile_and_closes_picker_before_switching() {
        let mut app = App::new(Vec::new(), Language::En);
        app.display_model = Some("old-model".into());
        app.open_model_picker("old-model".into());
        app.model_picker.as_mut().unwrap().profile = Some("other-provider".into());
        app.set_model_picker_result(Ok(vec!["searched-model".into(), "another-model".into()]));
        app.model_picker.as_mut().unwrap().editor.insert("searched");
        app.refresh_model_picker_matches();
        let ModelPickerAction::Select(model) =
            app.handle_model_picker_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
        else {
            panic!("Enter should select the search result");
        };
        let profile = prepare_selection(&mut app, &model);
        assert_eq!(profile.as_deref(), Some("other-provider"));
        assert_eq!(model, "searched-model");
        assert!(app.model_picker.is_none());
        assert_eq!(app.display_model.as_deref(), Some("old-model"));
        assert_eq!(
            app.transcript.last().unwrap(),
            "System: Switching model: other-provider / searched-model"
        );
        assert!(!app.transcript.iter().any(|row| row.contains("switched")));
    }

    #[test]
    fn mouse_selection_keeps_the_selected_provider_after_closing_the_picker() {
        let mut app = App::new(Vec::new(), Language::En);
        app.open_model_picker("old-model".into());
        app.model_picker.as_mut().unwrap().profile = Some("other-provider".into());
        app.set_model_picker_result(Ok(vec!["clicked-model".into()]));
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
        terminal
            .draw(|frame| render_model_picker(frame, &mut app))
            .unwrap();
        let hit = app.model_picker_hits[0].0;
        let Some(ModelPickerAction::Select(model)) = app.activate_model_picker_at(hit.x, hit.y)
        else {
            panic!("click should select the model");
        };
        assert_eq!(
            prepare_selection(&mut app, &model).as_deref(),
            Some("other-provider")
        );
        assert!(app.model_picker.is_none());
        assert!(
            app.transcript
                .last()
                .unwrap()
                .contains("other-provider / clicked-model")
        );
    }

    #[test]
    fn direct_model_selection_records_pending_then_the_actual_result() {
        let mut app = App::new(Vec::new(), Language::En);
        assert!(prepare_selection(&mut app, "manual-model").is_none());
        assert_eq!(
            app.transcript.last().unwrap(),
            "System: Switching model: manual-model"
        );
        finish_selection(&mut app, Ok("Model switched: manual-model".into()));
        // 「正在切换」让位给「已切换」：同一件事只占一行。
        assert_eq!(app.transcript, vec!["System: Model switched: manual-model"]);
        assert_eq!(app.notice.as_deref(), Some("Model switched: manual-model"));
        assert!(app.pending_notice_rows.is_empty());
    }

    /// 本轮在跑时选模型：「正在安排」→「本轮结束后切换到」→「已切换」，三步始终只留一行。
    #[test]
    fn deferred_model_selection_keeps_a_single_row_through_the_turn() {
        let mut app = App::new(Vec::new(), Language::En);
        app.begin_turn(true, "in flight".into());
        prepare_selection(&mut app, "later-model");
        assert_eq!(app.transcript.len(), 1);
        assert!(app.transcript[0].contains("after this turn"));
        let message = model_commands::defer_model_switch(&mut app, "later-model").unwrap();
        finish_selection(&mut app, Ok(message));
        assert_eq!(app.transcript.len(), 1, "{:?}", app.transcript);
        assert!(app.transcript[0].contains("Switches to later-model"));
        // 还在等轮次结束，过程行的指针还在。
        assert!(
            app.pending_notice_rows
                .contains_key(&narration::PendingNotice::ModelSwitch)
        );
        app.append_transcript("WillDeep: still working".into());
        app.running = false;
        app.pending_model.take();
        app.note_switch_settled(
            narration::PendingNotice::ModelSwitch,
            "System: Model switched: later-model".into(),
        );
        assert_eq!(
            app.transcript,
            vec![
                "WillDeep: still working",
                "System: Model switched: later-model"
            ]
        );
    }

    #[test]
    fn failed_model_selection_is_recorded_in_transcript_and_notice() {
        let mut app = App::new(Vec::new(), Language::En);
        prepare_selection(&mut app, "unavailable-model");
        finish_selection(
            &mut app,
            Err(anyhow::anyhow!(
                "unavailable-model: Runtime rejected request"
            )),
        );
        assert!(app.model_picker.is_none());
        // 失败也是结果：「正在切换」让位，只剩错误行。
        assert_eq!(
            app.transcript,
            vec!["Error: Switch failed: unavailable-model: Runtime rejected request"]
        );
        assert_eq!(
            app.notice.as_deref(),
            Some("Switch failed: unavailable-model: Runtime rejected request")
        );
        assert!(!app.transcript.iter().any(|row| row.contains("switched")));
    }

    #[test]
    fn model_failure_never_copies_toml_credential_source_into_chat() {
        let source = "api_key = \"fixture-sensitive-line\" extra";
        let error = toml::from_str::<toml::Value>(source).unwrap_err();
        assert!(error.to_string().contains("fixture-sensitive-line"));
        let error = anyhow::Error::new(error).context("parse model configuration");
        let mut app = App::new(Vec::new(), Language::En);
        finish_selection(&mut app, Err(error));
        let visible = format!("{} {:?}", app.transcript.join("\n"), app.notice);
        assert!(visible.contains("Cannot parse model configuration"));
        assert!(!visible.contains("fixture-sensitive-line"));
        assert!(!visible.contains("api_key"));
    }

    #[test]
    fn model_failure_redacts_urls_and_keeps_the_failure_reason() {
        let mut app = App::new(Vec::new(), Language::En);
        finish_selection(
            &mut app,
            Err(anyhow::anyhow!(
                "fixture unavailable at https://fixture.invalid/v1?api_key=fixture-url-canary"
            )),
        );
        let visible = format!("{} {:?}", app.transcript.join("\n"), app.notice);
        assert!(visible.contains("fixture unavailable"));
        assert!(visible.contains("[REDACTED_URL]"));
        assert!(!visible.contains("fixture-url-canary"));
    }

    #[test]
    fn provider_choices_work_with_keyboard_and_mouse_and_do_not_commit_a_switch() {
        let mut app = App::new(Vec::new(), Language::ZhCn);
        app.open_model_picker("old-model".into());
        let picker = app.model_picker.as_mut().unwrap();
        picker.profile = Some("old".into());
        picker.active_profile = Some("old".into());
        picker.profiles = vec!["old".into(), "magpie".into()];
        picker.models = vec!["old-model".into()];
        picker.loading = false;
        picker.choosing_provider = true;
        app.refresh_provider_matches();
        app.handle_model_picker_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        assert!(
            matches!(app.handle_model_picker_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)), ModelPickerAction::Provider(Some(profile)) if profile == "magpie")
        );
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
        terminal.draw(|f| render_model_picker(f, &mut app)).unwrap();
        let row = app
            .model_provider_hits
            .iter()
            .find(|(_, index)| *index == 1)
            .unwrap()
            .0;
        assert!(
            matches!(app.activate_model_picker_at(row.x, row.y), Some(ModelPickerAction::Preview(profile)) if profile == "magpie")
        );
        assert!(matches!(
            app.handle_model_picker_key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL)),
            ModelPickerAction::Provider(None)
        ));
        assert_eq!(
            app.model_picker.as_ref().unwrap().active_profile.as_deref(),
            Some("old")
        );
    }

    #[test]
    fn late_model_lists_never_replace_a_new_provider_and_load_in_either_pane() {
        let mut app = App::new(Vec::new(), Language::En);
        app.open_model_picker("old".into());
        let old = uuid::Uuid::new_v4();
        let current = uuid::Uuid::new_v4();
        app.model_picker.as_mut().unwrap().request_id = current;
        receive_models(&mut app, old, Ok(vec!["wrong".into()]));
        assert!(app.model_picker.as_ref().unwrap().models.is_empty());
        receive_models(&mut app, current, Ok(vec!["right".into()]));
        assert_eq!(app.model_picker.as_ref().unwrap().models, ["right"]);
        app.model_picker.as_mut().unwrap().choosing_provider = true;
        receive_models(&mut app, current, Ok(vec!["refreshed".into()]));
        assert_eq!(app.model_picker.as_ref().unwrap().models, ["refreshed"]);
    }

    #[test]
    fn model_lookup_failure_still_allows_a_manual_model_name() {
        let mut app = App::new(Vec::new(), Language::En);
        app.open_model_picker("old".into());
        app.set_model_picker_result(Err("no models endpoint".into()));
        app.model_picker
            .as_mut()
            .unwrap()
            .editor
            .insert("manual-model");
        assert!(
            matches!(app.handle_model_picker_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)), ModelPickerAction::Select(model) if model == "manual-model")
        );
    }
}
