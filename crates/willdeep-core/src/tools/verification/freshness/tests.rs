use super::*;

const ALPHA: &str = "cargo test -p alpha";
const BETA: &str = "cargo test -p beta";

fn registry(current: &'static str) -> ToolRegistry {
    ToolRegistry::new(std::env::temp_dir(), ApprovalMode::ReadOnly)
        .unwrap()
        .with_verification_snapshot(move || Some(current.into()))
}

fn record(tools: &ToolRegistry, revision: &str, command: &str, status: VerificationStatus) {
    report_verification(
        tools.verification_reporter.as_ref(),
        command,
        Some(if status.is_failure() { 1 } else { 0 }),
        status,
        "",
        Some(revision.into()),
    );
}

fn details(tools: &ToolRegistry) -> serde_json::Value {
    let text = tools.completion_verification_feedback(Some("old")).unwrap();
    serde_json::from_str(&text[text.find('{').unwrap()..]).unwrap()
}

fn scope(snapshot: &str, head: &str, changes: &[(&str, u64)]) -> VerificationWorkspaceView {
    VerificationWorkspaceView {
        snapshot_id: Some(snapshot.into()),
        head: Some(Some(head.into())),
        package_dirs: Some(BTreeMap::from([
            (
                "alpha".into(),
                vec!["alpha/".into(), "shared/".into(), "Cargo.lock".into()],
            ),
            ("beta".into(), vec!["beta/".into(), "Cargo.lock".into()]),
        ])),
        dirty_fingerprints: Some(
            changes
                .iter()
                .map(|(name, hash)| (name.to_string(), *hash))
                .collect(),
        ),
    }
}

fn passed_alpha(tools: &ToolRegistry) {
    let old = || scope("old", "head", &[("alpha/src/lib.rs", 7)]);
    let coverage = verification_coverage(Some(old()), Some(old()));
    report_accepted_verification(
        tools.verification_reporter.as_ref(),
        ALPHA,
        Some(0),
        VerificationStatus::Passed,
        "",
        (Some("old".into()), None),
        Some(&coverage),
    );
}

#[test]
fn package_scope_roundtrips_and_only_affected_checks_are_requested() {
    let original = registry("old");
    passed_alpha(&original);
    let encoded = serde_json::to_string(&original.verification_evidence()).unwrap();
    assert!(encoded.contains("scope_digest"));
    assert!(!encoded.contains("alpha/src/lib.rs"));
    for (view, stale) in [
        (
            scope(
                "new",
                "head",
                &[("alpha/src/lib.rs", 7), ("beta/test.rs", 9)],
            ),
            false,
        ),
        (
            scope(
                "new",
                "head",
                &[("alpha/src/lib.rs", 7), ("alpha2/test.rs", 9)],
            ),
            false,
        ),
        (scope("new", "head", &[("alpha/src/lib.rs", 8)]), true),
        (scope("new", "head", &[]), true),
        (
            scope(
                "new",
                "head",
                &[("alpha/src/lib.rs", 7), ("shared/src/lib.rs", 9)],
            ),
            true,
        ),
        (
            scope("new", "head", &[("alpha/src/lib.rs", 7), ("Cargo.lock", 2)]),
            true,
        ),
        (
            scope("new", "different-head", &[("alpha/src/lib.rs", 7)]),
            true,
        ),
        (scope("raced", "head", &[("alpha/src/lib.rs", 7)]), true),
    ] {
        let tools =
            registry("new").with_verification_dirty_paths(move || VerificationWorkspaceView {
                snapshot_id: view.snapshot_id.clone(),
                head: view.head.clone(),
                dirty_fingerprints: view.dirty_fingerprints.clone(),
                package_dirs: view.package_dirs.clone(),
            });
        tools.restore_verification_evidence(serde_json::from_str(&encoded).unwrap());
        record(&tools, "new", BETA, VerificationStatus::Passed);
        assert_eq!(tools.completion_has_current_evidence(Some("old")), !stale);
        if stale {
            let checks = details(&tools);
            let item = &checks["unresolved_checks"][0];
            assert_eq!(item["command"], ALPHA);
            assert_eq!(item["status"], "stale");
            assert_eq!(item["requires_current_snapshot_run"], true);
            assert_eq!(item["failed_on_current_snapshot"], false);
            assert_eq!(
                tools.run_verification(Some("old"), 0),
                (RunVerification::Stale, 1)
            );
            record(&tools, "new", ALPHA, VerificationStatus::Passed);
            assert_eq!(
                tools.run_verification(Some("old"), 0),
                (RunVerification::Passed, 2)
            );
        }
    }
}

#[test]
fn legacy_proof_and_explicit_check_never_gain_implicit_passes() {
    let tools = registry("new")
        .with_verification_dirty_paths(|| scope("new", "head", &[("alpha/src/lib.rs", 7)]));
    let legacy = serde_json::json!([{"command":ALPHA,"snapshot_id":"old","status":"passed"}]);
    tools.restore_verification_evidence(serde_json::from_value(legacy).unwrap());
    record(&tools, "new", BETA, VerificationStatus::Passed);
    assert_eq!(details(&tools)["unresolved_checks"][0]["command"], ALPHA);
    tools.begin_verification_input();
    assert!(tools.completion_has_current_evidence(Some("new")));
    assert!(!tools.has_verification_obligations());
    passed_alpha(&tools);
    record(&tools, "new", BETA, VerificationStatus::Passed);
    assert!(tools.completion_has_current_evidence(Some("old")));
    tools.require_verifications(&[ALPHA.into()]).unwrap();
    assert_eq!(details(&tools)["unresolved_checks"][0]["status"], "stale");
}

#[test]
fn returning_to_baseline_never_credits_an_intermediate_check() {
    let tools = registry("baseline");
    record(
        &tools,
        "intermediate",
        "pytest -q",
        VerificationStatus::Passed,
    );
    assert_eq!(
        tools.run_verification(Some("baseline"), 0),
        (RunVerification::Stale, 1)
    );
    assert_eq!(
        details(&tools)["unresolved_checks"][0]["command"],
        "pytest -q"
    );
    record(&tools, "baseline", "pytest -q", VerificationStatus::Passed);
    assert_eq!(
        tools.run_verification(Some("baseline"), 0),
        (RunVerification::Passed, 2)
    );
}

#[test]
fn failure_revokes_prior_pass_and_survives_inconclusive_reruns() {
    for failure in [
        VerificationStatus::Failed,
        VerificationStatus::TimedOut,
        VerificationStatus::LaunchFailed,
    ] {
        let tools = registry("old");
        passed_alpha(&tools);
        let earlier = tools.verification_evidence();
        record(&tools, "new", ALPHA, failure);
        tools.restore_verification_evidence(earlier);
        record(&tools, "new", ALPHA, VerificationStatus::Invalidated);
        report_accepted_verification(
            tools.verification_reporter.as_ref(),
            ALPHA,
            Some(0),
            VerificationStatus::Invalidated,
            "",
            (Some("in-flight".into()), Some("new".into())),
            None,
        );
        record(&tools, "old", BETA, VerificationStatus::Passed);
        assert_eq!(
            tools.run_verification(Some("old"), 0).0,
            RunVerification::Failed
        );
        let restored = registry("old");
        restored.restore_verification_evidence(tools.verification_evidence());
        assert_eq!(
            details(&restored)["unresolved_checks"][0]["status"],
            serde_json::json!(failure)
        );
        record(&restored, "old", ALPHA, VerificationStatus::Passed);
        assert!(restored.completion_has_current_evidence(Some("old")));
    }
}

#[test]
fn stale_feedback_is_bounded_deduplicated_and_does_not_hide_failures() {
    let tools = registry("new");
    for i in 0..12 {
        let command = format!("pytest case_{i:02} {}", "中".repeat(400));
        for rev in ["a", "b"] {
            record(&tools, rev, &command, VerificationStatus::Passed);
        }
    }
    let data = details(&tools);
    assert_eq!(data["omitted_checks"], 4);
    assert_eq!(data["unresolved_checks"].as_array().unwrap().len(), 8);
    assert_eq!(data["unresolved_checks"][0]["command_truncated"], true);
    record(&tools, "new", "npm test", VerificationStatus::Failed);
    let data = details(&tools);
    assert_eq!(data["omitted_checks"], 0);
    assert_eq!(data["unresolved_checks"][0]["status"], "failed");
}

#[test]
fn a_failure_arriving_while_checking_inputs_still_blocks_completion() {
    let tools = registry("new");
    let records = tools.verification_records.clone();
    let tools = tools.with_verification_dirty_paths(move || {
        records
            .try_lock()
            .expect("capture must not hold evidence lock")
            .record(CommandVerification {
                snapshot_id: Some("new".into()),
                observed_snapshot_id: None,
                command: BETA.into(),
                status: VerificationStatus::Failed,
                exit_code: Some(7),
                summary: String::new(),
            });
        scope("new", "head", &[("alpha/src/lib.rs", 7)])
    });
    passed_alpha(&tools);
    record(&tools, "new", BETA, VerificationStatus::Passed);
    let data = details(&tools);
    assert_eq!(data["unresolved_checks"][0]["status"], "failed");
    assert_eq!(data["unresolved_checks"][0]["command"], BETA);
}
