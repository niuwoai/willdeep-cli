use super::*;
use crate::WorkerTier;
use crate::subagent::TaskPacket;
use willdeep_runtime_protocol::AgentStatus;
use willdeep_runtime_protocol::agent_team::{WorkerRouteReason, WorkerVerification};

fn packet(paths: &[&str], verifier: Option<&str>) -> SpawnAgentArgs {
    SpawnAgentArgs {
        worker_tier: Some("auto".into()),
        task: Some(TaskPacket {
            goal: "inspect".into(),
            read_files: paths.iter().map(|s| s.to_string()).collect(),
            verifier: verifier.map(|command| TaskVerifier {
                command: command.into(),
                expected_exit_code: None,
            }),
            max_attempts: Some(2),
            ..Default::default()
        }),
        ..args("scout")
    }
}

fn bind(catalog: SubagentCatalog, provider: &RecordingProvider) -> SubagentCatalog {
    catalog.with_tier_binding(
        WorkerTier::Advanced,
        TierBinding {
            provider: provider.with_model("configured-advanced").unwrap(),
            model: Some("configured-advanced".into()),
            window: 262144,
            hosted_job_prompt: false,
        },
    )
}

#[test]
fn automatic_tiers_require_opt_in_and_preserve_pinned_roles() {
    let (catalog, _, provider, root) = fixture(false, 1);
    let role = catalog.profile(Some("scout")).unwrap();
    let wide = packet(&["a", "b", "c", "d"], None);
    let disabled = bind(catalog.clone(), &provider);
    assert_eq!(
        disabled.select_worker_tier(&wide, &role, None),
        (None, Some(WorkerRouteReason::RoutingDisabled))
    );
    let catalog = catalog.with_auto_worker_routing(true);
    assert_eq!(
        catalog.select_worker_tier(&wide, &role, None),
        (None, Some(WorkerRouteReason::AdvancedUnavailable))
    );
    let catalog = bind(catalog, &provider);
    let pinned = specialist(&catalog, "user/pinned", "hold", "configured-pinned");
    assert_eq!(
        catalog.select_worker_tier(&wide, &pinned, None),
        (None, Some(WorkerRouteReason::PinnedDefinition))
    );
    let narrow = packet(&["a", "./a", "a", "b"], None);
    assert_eq!(
        catalog.select_worker_tier(&narrow, &role, None),
        (None, Some(WorkerRouteReason::RoleDefault))
    );
    let approved = BTreeSet::from([PathBuf::from("a"), PathBuf::from("b")]);
    assert_eq!(
        catalog.select_worker_tier(&narrow, &role, Some(&approved)),
        (
            Some(WorkerTier::Advanced),
            Some(WorkerRouteReason::MultipleWriteTargets)
        )
    );
    assert_eq!(
        catalog.select_worker_tier(&args("scout"), &role, Some(&approved)),
        (None, None)
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn background_routing_is_frozen_and_completion_without_a_check_remains_unverified() {
    let (catalog, background, provider, root) = fixture(true, 1);
    let catalog = bind(catalog, &provider).with_auto_worker_routing(true);
    let id = uuid::Uuid::new_v4();
    let agent = uuid::Uuid::new_v4();
    let dispatch = packet(&["a", "b", "c", "d"], None);
    let accepted = catalog
        .enqueue_owned(id, agent, dispatch.clone(), None, None)
        .await
        .unwrap();
    assert!(accepted.is_pending());
    assert_eq!(accepted.model.as_deref(), Some("configured-advanced"));
    let route = accepted.worker.as_ref().unwrap();
    assert_eq!(route.profile, "scout");
    assert_eq!(route.requested_tier.as_deref(), Some("auto"));
    assert_eq!(route.bound_tier.as_deref(), Some("advanced"));
    assert_eq!(route.auto_reason, Some(WorkerRouteReason::BroadInspection));
    let replay = catalog
        .with_auto_worker_routing(false)
        .enqueue_owned(id, agent, dispatch, None, None)
        .await
        .unwrap();
    assert_eq!(replay.worker, accepted.worker);
    provider.gate.as_ref().unwrap().add_permits(1);
    let done = settled(&background, id).await;
    assert_eq!(done.status, AgentStatus::Completed);
    assert_eq!(
        done.worker.unwrap().verification,
        WorkerVerification::Unverified
    );
    assert!(done.report.unwrap().contains(r#""status":"unverified""#));
    let histories = provider.histories.lock().unwrap();
    assert_eq!(histories.len(), 1);
    assert_eq!(histories[0].0, "configured-advanced");
    drop(histories);
    std::fs::remove_dir_all(root).unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn a_worker_check_uses_the_actual_exit_and_retry_budget_and_survives_reload() {
    let (catalog, background, _, root) = fixture(false, 2);
    let catalog = catalog.with_auto_worker_routing(true);
    std::fs::write(root.join("workspace/exists"), "ok").unwrap();
    for (command, status) in [
        ("test -f exists", AgentStatus::Completed),
        ("test -f missing", AgentStatus::Failed),
    ] {
        let id = uuid::Uuid::new_v4();
        let accepted = catalog
            .enqueue_owned(
                id,
                uuid::Uuid::new_v4(),
                packet(&[], Some(command)),
                None,
                None,
            )
            .await
            .unwrap();
        assert_eq!(accepted.model.as_deref(), Some("original-model"));
        let done = settled(&background, id).await;
        assert_eq!(done.status, status, "{:?}", done.report);
        let store =
            crate::subagent::AgentRunStore::new(root.join("workers"), done.parent_session_id);
        let saved = store.get(id).unwrap().unwrap();
        assert_eq!(saved.worker, done.worker);
        let verification = saved.worker.unwrap().verification;
        let check = match (status, verification) {
            (AgentStatus::Completed, WorkerVerification::Passed(check)) => {
                assert_eq!((check.attempts, check.exit_code), (1, 0));
                check
            }
            (AgentStatus::Failed, WorkerVerification::Failed(check)) => {
                assert_eq!((check.attempts, check.exit_code), (2, 1));
                check
            }
            other => panic!("unexpected worker result {other:?}"),
        };
        assert_eq!(
            check.command_sha256,
            crate::agent_definition::digest(command.as_bytes())
        );
        assert!(crate::agent_definition::valid_hash(&check.output_sha256));
        let report = saved.report.unwrap();
        let (_, receipt) = report.rsplit_once("[worker-result] ").unwrap();
        assert!(!receipt.contains(command));
        assert!(receipt.contains(&check.command_sha256));
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn failed_inspection_promotes_only_one_identical_fresh_auto_dispatch() {
    let (catalog, _, provider, root) = fixture(false, 1);
    let catalog = bind(catalog, &provider).with_auto_worker_routing(true);
    let role = catalog.profile(Some("scout")).unwrap();
    let original = packet(&["file"], None);
    let key = automatic::retry_key(&original, &role, None);
    assert!(key.is_some());
    let failure = Err(AgentError::ContextCapacity {
        estimated: 42000,
        capacity: 32000,
    });
    record_profile_result(&catalog.failures, &role.id, &failure, key);
    assert_eq!(
        catalog
            .select_worker_tier(&packet(&["other"], None), &role, None)
            .0,
        None
    );
    assert_eq!(
        catalog.select_worker_tier(&original, &role, None),
        (
            Some(WorkerTier::Advanced),
            Some(WorkerRouteReason::RetryAfterFailure)
        )
    );
    assert_eq!(catalog.select_worker_tier(&original, &role, None).0, None);
    record_profile_result(&catalog.failures, &role.id, &failure, key);
    assert_eq!(catalog.select_worker_tier(&original, &role, None).0, None);
    record_profile_result(&catalog.failures, &role.id, &Ok("complete".into()), None);
    record_profile_result(
        &catalog.failures,
        &role.id,
        &Err(AgentError::TeamBudgetBlocked("blocked".into())),
        key,
    );
    assert_eq!(catalog.select_worker_tier(&original, &role, None).0, None);
    assert!(automatic::retry_key(&packet(&["file"], Some("cargo test")), &role, None).is_none());
    assert!(
        automatic::retry_key(
            &original,
            &catalog.profile(Some("implementer")).unwrap(),
            None
        )
        .is_none()
    );
    std::fs::remove_dir_all(root).unwrap();
}
