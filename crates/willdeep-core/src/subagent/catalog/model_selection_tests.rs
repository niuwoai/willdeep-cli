use super::*;
use crate::subagent::{ModelSelection, validate_models};

fn pool(catalog: &SubagentCatalog, role: &str, models: &[&str], mode: ModelSelection) {
    let mut profiles = (*catalog.profile_snapshot()).clone();
    let profile = profiles.get_mut(role).unwrap();
    profile.models = models.iter().map(|m| (*m).into()).collect();
    profile.model_selection = mode;
    *catalog.profiles.write().unwrap() = Arc::new(profiles);
}

#[test]
fn model_lists_accept_opaque_ids_and_reject_malformed_or_duplicate_entries() {
    for models in [vec![], vec!["private/model".into(), "未知模型".into()]] {
        validate_models(&models).unwrap();
    }
    for models in [
        vec!["".into()],
        vec![" spaced".into()],
        vec!["a\nb".into()],
        vec!["a".into(), "a".into()],
        vec!["x".repeat(257)],
    ] {
        assert!(validate_models(&models).is_err(), "{models:?}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_dispatches_rotate_once_each_and_queries_never_advance() {
    let (catalog, background, provider, root) = fixture(false, 32);
    pool(
        &catalog,
        "generalist",
        &["a", "b", "c"],
        ModelSelection::RoundRobin,
    );
    for _ in 0..10 {
        assert!(catalog.dispatch_model("generalist", None).model.is_none());
        catalog.export_workflow_snapshot().unwrap();
    }
    let mut tasks = Vec::new();
    for _ in 0..24 {
        let catalog = catalog.clone();
        tasks.push(tokio::spawn(async move {
            let request = uuid::Uuid::new_v4();
            catalog
                .enqueue_owned(
                    request,
                    uuid::Uuid::new_v4(),
                    args("generalist"),
                    None,
                    None,
                )
                .await
                .unwrap()
        }));
    }
    let mut models = BTreeMap::new();
    for task in tasks {
        let run = task.await.unwrap();
        *models.entry(run.model.unwrap()).or_insert(0) += 1;
        settled(&background, run.id).await;
    }
    assert_eq!(
        models,
        BTreeMap::from([("a".into(), 8), ("b".into(), 8), ("c".into(), 8)])
    );
    assert_eq!(provider.histories.lock().unwrap().len(), 24);
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn roles_are_independent_and_rejected_duplicate_and_override_dispatches_do_not_rotate() {
    let (mut catalog, background, provider, root) = fixture(true, 1);
    pool(
        &catalog,
        "generalist",
        &["a", "b", "c"],
        ModelSelection::RoundRobin,
    );
    pool(
        &catalog,
        "reviewer",
        &["review-a", "review-b"],
        ModelSelection::RoundRobin,
    );
    let first = uuid::Uuid::new_v4();
    let agent = uuid::Uuid::new_v4();
    let run = catalog
        .enqueue_owned(first, agent, args("generalist"), None, None)
        .await
        .unwrap();
    assert_eq!(run.model.as_deref(), Some("a"));
    let duplicate = catalog
        .enqueue_owned(first, agent, args("generalist"), None, None)
        .await
        .unwrap();
    assert_eq!(duplicate.model, run.model);
    let review = uuid::Uuid::new_v4();
    assert_eq!(
        catalog
            .enqueue_owned(review, uuid::Uuid::new_v4(), args("reviewer"), None, None)
            .await
            .unwrap()
            .model
            .as_deref(),
        Some("review-a")
    );
    let rejected = catalog
        .enqueue_owned(
            uuid::Uuid::new_v4(),
            uuid::Uuid::new_v4(),
            args("generalist"),
            None,
            None,
        )
        .await;
    assert!(rejected.unwrap_err().to_string().contains("queue is full"));
    provider.gate.as_ref().unwrap().add_permits(16);
    settled(&background, first).await;
    settled(&background, review).await;
    let mut invalid = args("generalist");
    invalid.execution_limits = Some(crate::subagent::WorkflowExecutionLimits {
        max_turns: Some(0),
        ..Default::default()
    });
    assert!(
        catalog
            .enqueue_owned(
                uuid::Uuid::new_v4(),
                uuid::Uuid::new_v4(),
                invalid,
                None,
                None
            )
            .await
            .is_err()
    );
    catalog = catalog.with_tier_binding(
        crate::WorkerTier::Standard,
        TierBinding {
            provider: provider.with_model("explicit-tier").unwrap(),
            model: Some("explicit-tier".into()),
            window: 131072,
            hosted_job_prompt: false,
        },
    );
    let mut explicit = args("generalist");
    explicit.worker_tier = Some("standard".into());
    let request = uuid::Uuid::new_v4();
    let run = catalog
        .enqueue_owned(request, uuid::Uuid::new_v4(), explicit, None, None)
        .await
        .unwrap();
    assert_eq!(run.model.as_deref(), Some("explicit-tier"));
    settled(&background, request).await;
    let retry_agent = uuid::Uuid::new_v4();
    catalog
        .model_overrides
        .lock()
        .unwrap()
        .insert(retry_agent, "explicit-retry".into());
    let request = uuid::Uuid::new_v4();
    let run = catalog
        .enqueue_owned(request, retry_agent, args("generalist"), None, None)
        .await
        .unwrap();
    assert_eq!(run.model.as_deref(), Some("explicit-retry"));
    settled(&background, request).await;
    let request = uuid::Uuid::new_v4();
    let run = catalog
        .enqueue_owned(
            request,
            uuid::Uuid::new_v4(),
            args("generalist"),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(run.model.as_deref(), Some("b"));
    settled(&background, request).await;
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn failed_final_reservation_rolls_back_prepared_selection_before_retrying_same_identity() {
    let (catalog, background, provider, root) = fixture(true, 1);
    pool(
        &catalog,
        "generalist",
        &["a", "b", "c"],
        ModelSelection::RoundRobin,
    );
    let mut requests = Vec::new();
    for expected in ["a", "b"] {
        let request = uuid::Uuid::new_v4();
        let run = catalog
            .enqueue_owned(
                request,
                uuid::Uuid::new_v4(),
                args("generalist"),
                None,
                None,
            )
            .await
            .unwrap();
        assert_eq!(run.model.as_deref(), Some(expected));
        requests.push(request);
    }
    // Bypass the capacity precheck to reproduce a competing final reservation.
    let request = uuid::Uuid::new_v4();
    let agent = uuid::Uuid::new_v4();
    let mut dispatch = args("generalist");
    dispatch.run_in_background = Some(true);
    assert!(
        catalog
            .run_with_id(
                agent,
                dispatch,
                None,
                None,
                None,
                Some((request, AgentRunReason::Spawn))
            )
            .await
            .is_err()
    );
    assert!(
        super::super::super::dispatch_store::load(catalog.state_home.as_ref().unwrap(), agent)
            .unwrap()
            .is_none()
    );
    provider.gate.as_ref().unwrap().add_permits(8);
    for request in requests {
        settled(&background, request).await;
    }
    let run = catalog
        .enqueue_owned(request, agent, args("generalist"), None, None)
        .await
        .unwrap();
    assert_eq!(run.model.as_deref(), Some("c"));
    settled(&background, request).await;
    let request = uuid::Uuid::new_v4();
    let run = catalog
        .enqueue_owned(
            request,
            uuid::Uuid::new_v4(),
            args("generalist"),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(run.model.as_deref(), Some("a"));
    settled(&background, request).await;
    assert_eq!(provider.histories.lock().unwrap().len(), 4);
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn workflow_preserves_the_pool_and_random_tasks_freeze_the_selected_model() {
    let (catalog, background, provider, root) = fixture(false, 4);
    pool(
        &catalog,
        "generalist",
        &["private-a", "private-b"],
        ModelSelection::Random,
    );
    let snapshot = catalog.export_workflow_snapshot().unwrap();
    pool(
        &catalog,
        "generalist",
        &["new-model"],
        ModelSelection::RoundRobin,
    );
    let frozen = catalog.from_workflow_snapshot(&snapshot).unwrap();
    assert_eq!(
        frozen.profile(Some("generalist")).unwrap().models,
        ["private-a", "private-b"]
    );
    for _ in 0..12 {
        let request = uuid::Uuid::new_v4();
        let agent = uuid::Uuid::new_v4();
        let run = frozen
            .enqueue_owned(request, agent, args("generalist"), None, None)
            .await
            .unwrap();
        let model = run.model.unwrap();
        assert!(["private-a", "private-b"].contains(&model.as_str()));
        settled(&background, request).await;
        let dispatch =
            super::super::super::dispatch_store::load(frozen.state_home.as_ref().unwrap(), agent)
                .unwrap()
                .unwrap();
        assert_eq!(dispatch.model.as_deref(), Some(model.as_str()));
        assert_eq!(
            catalog
                .restored_profile(&dispatch)
                .unwrap()
                .model
                .as_deref(),
            Some(model.as_str())
        );
        let continuation = uuid::Uuid::new_v4();
        frozen
            .continue_background_agent(agent, "inspect again", continuation)
            .await
            .unwrap();
        assert_eq!(
            settled(&background, continuation).await.model.as_deref(),
            Some(model.as_str())
        );
    }
    let histories = provider.histories.lock().unwrap();
    assert_eq!(histories.len(), 24);
    for pair in histories.chunks(2) {
        assert_eq!(pair[0].0, pair[1].0);
    }
    drop(histories);
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn external_alias_replay_uses_original_intent_without_rotating() {
    let (catalog, background, provider, root) = fixture(false, 2);
    let mut profiles = (*catalog.profile_snapshot()).clone();
    let mut read_only = profiles.get("scout").unwrap().clone();
    read_only.id = "reviewer".into();
    profiles.insert("reviewer".into(), read_only);
    *catalog.profiles.write().unwrap() = Arc::new(profiles);
    pool(
        &catalog,
        "reviewer",
        &["a", "b"],
        ModelSelection::RoundRobin,
    );
    assert_eq!(catalog.profile(Some("judge")).unwrap().id, "reviewer");
    let id = uuid::Uuid::new_v4();
    for _ in 0..2 {
        catalog
            .spawn_external_read_only(id, "inspect".into(), None, Some("judge".into()))
            .await
            .unwrap();
        assert_eq!(settled(&background, id).await.model.as_deref(), Some("a"));
    }
    let next = uuid::Uuid::new_v4();
    catalog
        .spawn_external_read_only(next, "inspect".into(), None, Some("reviewer".into()))
        .await
        .unwrap();
    assert_eq!(settled(&background, next).await.model.as_deref(), Some("b"));
    assert_eq!(provider.histories.lock().unwrap().len(), 2);
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn external_duplicate_reuses_selection_and_rejects_changed_intent() {
    let (catalog, background, provider, root) = fixture(false, 2);
    pool(&catalog, "scout", &["a", "b"], ModelSelection::RoundRobin);
    let id = uuid::Uuid::new_v4();
    for _ in 0..2 {
        catalog
            .spawn_external_read_only(id, "inspect".into(), None, Some("scout".into()))
            .await
            .unwrap();
        assert_eq!(settled(&background, id).await.model.as_deref(), Some("a"));
    }
    for (prompt, label, profile) in [
        ("different", None, "scout"),
        ("inspect", Some("different".into()), "scout"),
        ("inspect", None, "reviewer"),
    ] {
        assert!(
            catalog
                .spawn_external_read_only(id, prompt.into(), label, Some(profile.into()))
                .await
                .is_err()
        );
    }
    let next = uuid::Uuid::new_v4();
    catalog
        .spawn_external_read_only(next, "inspect".into(), None, Some("scout".into()))
        .await
        .unwrap();
    assert_eq!(settled(&background, next).await.model.as_deref(), Some("b"));
    assert_eq!(provider.histories.lock().unwrap().len(), 2);
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn external_replay_rejects_other_parent_workspace_and_frozen_write_policy() {
    let (catalog, background, _, root) = fixture(false, 2);
    let id = uuid::Uuid::new_v4();
    catalog
        .spawn_external_read_only(id, "inspect fixture".into(), None, Some("scout".into()))
        .await
        .unwrap();
    settled(&background, id).await;
    let mut other_parent = catalog.clone();
    other_parent.parent_session = Some(uuid::Uuid::new_v4());
    assert!(
        other_parent
            .spawn_external_read_only(id, "inspect fixture".into(), None, Some("scout".into()))
            .await
            .is_err()
    );
    let mut other_workspace = catalog.clone();
    other_workspace.workspace = root.join("other-workspace");
    std::fs::create_dir_all(&other_workspace.workspace).unwrap();
    assert!(
        other_workspace
            .spawn_external_read_only(id, "inspect fixture".into(), None, Some("scout".into()))
            .await
            .is_err()
    );

    let original = catalog.profile_snapshot();
    for unsafe_tool in [false, true] {
        let mut profiles = (*original).clone();
        let scout = profiles.get_mut("scout").unwrap();
        if unsafe_tool {
            scout.tool_names.push("run_command".into());
        } else {
            scout.write_scope = SubagentWriteScope::OptionalFileSet;
        }
        *catalog.profiles.write().unwrap() = Arc::new(profiles);
        let id = uuid::Uuid::new_v4();
        catalog
            .enqueue_owned(id, id, args("scout"), None, None)
            .await
            .unwrap();
        settled(&background, id).await;
        *catalog.profiles.write().unwrap() = original.clone();
        assert!(
            catalog
                .spawn_external_read_only(id, "inspect fixture".into(), None, Some("scout".into()))
                .await
                .is_err()
        );
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn alternating_live_and_workflow_pools_rotate_independently() {
    let (catalog, background, _, root) = fixture(false, 2);
    pool(&catalog, "scout", &["x", "y"], ModelSelection::RoundRobin);
    let snapshot = catalog.export_workflow_snapshot().unwrap();
    let frozen = catalog.from_workflow_snapshot(&snapshot).unwrap();
    pool(
        &catalog,
        "scout",
        &["a", "b", "c"],
        ModelSelection::RoundRobin,
    );
    for (live, old) in [
        ("a", "x"),
        ("b", "y"),
        ("c", "x"),
        ("a", "y"),
        ("b", "x"),
        ("c", "y"),
    ] {
        for (source, expected) in [(&catalog, live), (&frozen, old)] {
            let request = uuid::Uuid::new_v4();
            let run = source
                .enqueue_owned(request, uuid::Uuid::new_v4(), args("scout"), None, None)
                .await
                .unwrap();
            assert_eq!(run.model.as_deref(), Some(expected));
            settled(&background, request).await;
        }
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn restart_keeps_a_queued_continuations_model_and_starts_new_rotation_at_first() {
    let (catalog, background, provider, root) = fixture(false, 2);
    pool(
        &catalog,
        "generalist",
        &["a", "b"],
        ModelSelection::RoundRobin,
    );
    let mut last = None;
    for expected in ["a", "b"] {
        let request = uuid::Uuid::new_v4();
        let agent = uuid::Uuid::new_v4();
        let run = catalog
            .enqueue_owned(request, agent, args("generalist"), None, None)
            .await
            .unwrap();
        assert_eq!(run.model.as_deref(), Some(expected));
        settled(&background, request).await;
        last = Some((agent, run.parent_session_id));
    }
    let (agent, parent) = last.unwrap();
    let store = background.agent_run_store().unwrap().clone();
    let continuation = uuid::Uuid::new_v4();
    store
        .prepare_continuation(agent, "resume", continuation)
        .unwrap();
    let workspace = catalog.workspace.clone();
    let home = catalog.state_home.clone().unwrap();
    drop(catalog);
    drop(background);
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            if let Ok(owner) = store.claim() {
                drop(owner);
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let background = Arc::new(BackgroundTaskRegistry::default().with_agent_run_store(store));
    let restarted = SubagentCatalog::new(
        workspace,
        super::super::super::builtin_profiles(Arc::new(provider.clone())),
        background.clone(),
    )
    .with_state_home(home)
    .with_parent_session(parent);
    pool(
        &restarted,
        "generalist",
        &["new-a", "new-b"],
        ModelSelection::RoundRobin,
    );
    assert_eq!(
        restarted
            .restore_queued_runs_checked(|_| Ok(Some(true)))
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        settled(&background, continuation).await.model.as_deref(),
        Some("b")
    );
    let request = uuid::Uuid::new_v4();
    let run = restarted
        .enqueue_owned(
            request,
            uuid::Uuid::new_v4(),
            args("generalist"),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(run.model.as_deref(), Some("new-a"));
    settled(&background, request).await;
    std::fs::remove_dir_all(root).unwrap();
}
