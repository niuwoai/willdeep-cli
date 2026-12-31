use super::*;
use admission::{Action, Request};
use store::Ledger;

#[test]
fn develop_pipeline_never_broadens_project_permissions() {
    let mut cfg: Config = serde_json::from_value(config()).unwrap();
    assert_eq!(cfg.develop_pipeline, policy::DevelopPipeline::Off);
    cfg.develop_pipeline = policy::DevelopPipeline::Standard;
    cfg.enabled = true;
    cfg.auto_deliver = true;
    cfg.continuous = true;
    cfg.delivery_target = policy::DeliveryTarget::Pr;
    cfg.auto_merge = true;
    assert!(cfg.validate(true).is_err());
    cfg.issue_scope = policy::IssueScope::Label;
    assert!(cfg.validate(true).is_ok());
    assert!(cfg.validate(false).is_err());
    cfg.branch = "main".into();
    assert!(cfg.validate(true).is_err());
    cfg.branch = "develop".into();
    cfg.verification_mode = Some(policy::VerificationMode::CiOnly);
    assert!(cfg.validate(true).is_err());
    cfg.develop_pipeline = policy::DevelopPipeline::Xcode;
    cfg.verification_mode = Some(policy::VerificationMode::Smart);
    assert_eq!(cfg.validate(true).is_ok(), cfg!(target_os = "macos"));
}

#[test]
fn legacy_settings_never_grant_remote_or_automatic_actions() {
    let mut settings: Config = serde_json::from_value(config()).unwrap();
    assert!(!settings.auto_comment && !settings.auto_deliver);
    assert_eq!(settings.delivery_target, policy::DeliveryTarget::Local);
    settings.auto_comment = true;
    assert!(settings.validate(false).is_err());
    settings.auto_deliver = true;
    assert_eq!(settings.verification(), policy::VerificationMode::Smart);
    assert!(settings.validate(true).is_ok());
}

#[test]
fn verification_policy_preserves_commands_and_limits_publication() {
    use policy::{DeliveryTarget, VerificationMode};
    let mut cfg: Config = serde_json::from_value(config()).unwrap();
    cfg.test_command = vec!["ruby".into(), "test.rb".into()];
    assert_eq!(cfg.verification(), VerificationMode::Custom);
    cfg.verification_mode = Some(VerificationMode::Smart);
    assert!(cfg.validate(true).is_err());
    cfg.test_command.clear();
    cfg.verification_mode = Some(VerificationMode::Custom);
    assert!(cfg.validate(true).is_err());
    cfg.verification_mode = Some(VerificationMode::CiOnly);
    assert!(cfg.validate(true).is_err());
    cfg.delivery_target = DeliveryTarget::Pr;
    assert!(
        cfg.validate_delivery(&Approval::autonomous_for(DeliveryTarget::Push))
            .is_err()
    );
    cfg.enabled = true;
    cfg.continuous = true;
    cfg.auto_deliver = true;
    cfg.auto_merge = true;
    assert!(cfg.validate(true).is_ok());
    cfg.verification_mode = Some(VerificationMode::Skip);
    assert!(cfg.validate(true).is_err());
    cfg.auto_merge = false;
    assert!(cfg.validate(true).is_ok());
}

#[test]
fn auto_delivery_uses_saved_target_and_timeout_and_respects_cancellation() {
    let id = Uuid::new_v4();
    let (mut db, mut args) = approved_project(id, Uuid::new_v4());
    let p = db.projects.get_mut(&id).unwrap();
    p.runs.clear();
    p.config.allow_external = true;
    p.config.token_budget = 0;
    p.config.roles.implementation.executor = "agy".into();
    p.config.auto_deliver = true;
    args["approval"] = json!(Approval::autonomous_for(policy::DeliveryTarget::Pr));
    assert!(
        request(id, "automation.approve", Uuid::new_v4(), args)
            .admit(&mut db, None, true)
            .is_err()
    );
    let start = |db: &mut Ledger, writable| {
        admission::admit_auto_delivery(
            db,
            id,
            Path::new("project"),
            7,
            "brief",
            &binding().base_sha,
            writable,
        )
        .unwrap()
    };
    assert!(start(&mut db, false).is_none());
    let run_id = start(&mut db, true).unwrap();
    let run = db.projects.get_mut(&id).unwrap().run_mut(run_id).unwrap();
    assert!(run.approval.autonomous && !run.approval.allow_push && !run.approval.allow_pr);
    assert!(run.expires <= now() + 300);
    run.status = "cancelled".into();
    assert!(start(&mut db, true).is_none());
}
pub(super) fn continuous_queue(count: u64) -> (Uuid, Ledger) {
    let id = Uuid::new_v4();
    let (mut db, _) = approved_project(id, Uuid::new_v4());
    let p = db.projects.get_mut(&id).unwrap();
    p.runs.clear();
    p.config.continuous = true;
    p.config.enabled = true;
    p.config.auto_deliver = true;
    p.config.batch_size = 3;
    p.config.allow_external = true;
    p.config.roles.implementation.executor = "agy".into();
    p.config.token_budget = 0;
    let mut sample = p.items.pop().unwrap();
    for n in 7..7 + count {
        sample.issue.number = n;
        sample.fingerprint = format!("issue{n}");
        p.items.push(sample.clone());
        p.pending.push(triage::AutoDeliverTarget {
            batch: None,
            number: n,
            fingerprint: sample.fingerprint.clone(),
            base_sha: sample.base_sha.clone(),
        });
    }
    (id, db)
}

#[test]
fn targeted_merge_keeps_the_normal_schedule_and_limits_deduplication_to_its_target() {
    let (id, mut db) = continuous_queue(2);
    let Some(Job::Delivery(run_id)) =
        continuous::next(&mut db, id, Path::new("project"), true).unwrap()
    else {
        panic!("missing batch");
    };
    let p = db.projects.get_mut(&id).unwrap();
    p.last_tick = 42;
    p.after_merge(true);
    assert_eq!(p.last_tick, 42);
    let r = p.run_mut(run_id).unwrap();
    r.merged = true;
    r.merged_into = Some(binding());
    let mut target = binding();
    target.base_sha = "c".repeat(40);
    assert!(r.merged_into(&target));
    target.branch.push_str("-other");
    assert!(!r.merged_into(&target));
    p.after_merge(false);
    assert_ne!(p.last_tick, 42);
}

#[test]
fn ten_issues_survive_restart_as_three_three_three_one_without_duplicate_claims() {
    let (id, mut db) = continuous_queue(10);
    for expected in [vec![7, 8, 9], vec![10, 11, 12], vec![13, 14, 15], vec![16]] {
        db = serde_json::from_slice(&serde_json::to_vec(&db).unwrap()).unwrap();
        let Some(Job::Delivery(run_id)) =
            continuous::next(&mut db, id, Path::new("project"), true).unwrap()
        else {
            panic!("expected batch")
        };
        let r = db.projects.get_mut(&id).unwrap().run_mut(run_id).unwrap();
        assert_eq!(r.numbers(), expected);
        for n in expected {
            assert!(store::claim(&db, &binding(), n).is_err());
        }
        assert!(
            continuous::next(&mut db, id, Path::new("project"), true)
                .unwrap()
                .is_none()
        );
        db.projects
            .get_mut(&id)
            .unwrap()
            .run_mut(run_id)
            .unwrap()
            .status = "completed".into();
    }
    assert!(
        store::view_in_ledger(&db, id, Path::new("project")).unwrap()["items"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert!(
        continuous::next(&mut db, id, Path::new("project"), true)
            .unwrap()
            .is_none()
    );
}

#[test]
fn scheduling_never_extends_manual_or_revoked_grants() {
    let (id, mut db) = continuous_queue(2);
    let root = Path::new("project");
    assert!(
        continuous::next(&mut db, id, root, false)
            .unwrap()
            .is_none()
    );
    let Some(Job::Delivery(run_id)) = continuous::next(&mut db, id, root, true).unwrap() else {
        panic!()
    };
    let r = db.projects.get_mut(&id).unwrap().run_mut(run_id).unwrap();
    r.status = "awaiting_ci".into();
    r.pr = Some(3);
    r.updated_at = 0;
    r.expires = 0;
    r.automatic = false;
    assert!(continuous::next(&mut db, id, root, true).unwrap().is_none());
    let p = db.projects.get_mut(&id).unwrap();
    p.run_mut(run_id).unwrap().automatic = true;
    p.config.revision += 1;
    assert!(continuous::next(&mut db, id, root, true).unwrap().is_none());
    assert_eq!(db.projects[&id].runs[0].expires, 0);
}

#[test]
fn blocked_restart_revalidates_grant_and_retains_accounting() {
    let (id, mut db) = continuous_queue(2);
    let Some(Job::Delivery(run_id)) =
        continuous::next(&mut db, id, Path::new("project"), true).unwrap()
    else {
        panic!()
    };
    let p = db.projects.get_mut(&id).unwrap();
    p.config.builtin_fallback = true;
    let run = p.run_mut(run_id).unwrap();
    run.status = "blocked".into();
    run.repairs = 2;
    run.tokens = Some(123);
    run.head_sha = "c".repeat(40);
    run.verified.clone_from(&run.head_sha);
    run.smart_command.push("ruby".into());
    run.builtin_paths.push("lib.rb".into());
    let params = json!({"revision":run.revision,"generation":run.generation,"run_id":run_id,"restart_builtin":true});
    let restart = || request(id, "automation.resume", Uuid::new_v4(), params.clone());
    assert!(restart().admit(&mut db, None, false).is_err());
    db.projects.get_mut(&id).unwrap().runs[0].intent = Some("push".into());
    assert!(restart().admit(&mut db, None, true).is_err());
    db.projects.get_mut(&id).unwrap().runs[0].intent = None;
    db.projects.get_mut(&id).unwrap().runs[0].pushed = "a".repeat(40);
    assert!(restart().admit(&mut db, None, true).is_err());
    db.projects.get_mut(&id).unwrap().runs[0].pushed.clear();
    restart().admit(&mut db, None, true).unwrap();
    assert!(restart().admit(&mut db, None, true).is_err());
    let r = &db.projects[&id].runs[0];
    assert!(r.builtin && r.head_sha.is_empty() && r.verified.is_empty());
    assert!(r.smart_command.is_empty() && r.builtin_paths.is_empty());
    assert_eq!(
        (r.checkout_generation, r.repairs, r.tokens),
        (1, 2, Some(123))
    );
    assert_eq!(r.numbers().len(), 2);
}

#[test]
fn changing_fallback_only_releases_unpublished_automatic_provider_failures() {
    let root = Path::new("project");
    for (automatic, published, expected) in [
        (true, false, "blocked"),
        (false, false, "interrupted"),
        (true, true, "interrupted"),
    ] {
        let (id, mut db) = continuous_queue(2);
        let Some(Job::Delivery(run_id)) = continuous::next(&mut db, id, root, true).unwrap() else {
            panic!()
        };
        let project = db.projects.get_mut(&id).unwrap();
        let run = project.run_mut(run_id).unwrap();
        run.status = "interrupted".into();
        run.note("interrupted", "automation provider request failed");
        run.automatic = automatic;
        run.builtin = true;
        if published {
            run.pushed = "b".repeat(40);
        }
        let mut cfg = project.config.clone();
        cfg.builtin_fallback = true;
        cfg.fallback_route.model = "group/never-stuck".into();
        // This transition does not run a command. It must work even on
        // CI hosts without a system Ruby or an OS process sandbox.
        admission::supersede_provider_failures(project, &cfg, &binding());
        assert_eq!(db.projects[&id].runs[0].status, expected);
    }
}

#[test]
fn fallback_save_checks_host_capability_before_mutating_the_project() {
    let root = Path::new("project");
    let (id, mut db) = continuous_queue(2);
    let mut cfg = db.projects[&id].config.clone();
    let revision = cfg.revision;
    cfg.builtin_fallback = true;
    cfg.test_command = vec!["ruby".into(), "test.rb".into()];
    let supported = checkout::verification_programs().contains(&"ruby");
    let save = Request::new(
        id,
        root,
        "automation.save",
        Uuid::new_v4(),
        json!({"config":cfg}),
    )
    .unwrap();
    let result = save.admit(&mut db, Some(binding()), true);
    assert_eq!(result.is_ok(), supported);
    assert_eq!(
        db.projects[&id].config.revision,
        revision + u64::from(supported)
    );
}

#[test]
fn backup_requires_a_writable_project_and_unmetered_builtin_route() {
    let mut cfg: Config = serde_json::from_value(config()).unwrap();
    assert!(cfg.recovery_route.is_none());
    cfg.recovery_route = Some(dispatch::Route::default());
    assert!(cfg.validate(true).is_err());
    cfg.token_budget = 0;
    assert!(cfg.validate(false).is_err());
    assert!(cfg.validate(true).is_ok());
    cfg.recovery_route.as_mut().unwrap().executor = "agy".into();
    assert!(cfg.validate(true).is_err());
}

#[test]
fn merge_and_fallback_require_explicit_valid_policy() {
    let mut cfg: Config = serde_json::from_value(config()).unwrap();
    assert!(!cfg.continuous && !cfg.builtin_fallback && !cfg.auto_merge);
    assert_eq!(cfg.batch_size, 1);
    assert_eq!(cfg.fallback_route, dispatch::Route::default());
    cfg.fallback_route.executor = "agy".into();
    assert!(cfg.validate(true).is_err());
    cfg.fallback_route.executor = "builtin".into();
    cfg.fallback_route.model = "group/never-stuck".into();
    assert!(cfg.validate(true).is_ok());
    cfg.auto_merge = true;
    assert!(cfg.validate(true).is_err());
    cfg.auto_merge = false;
    cfg.builtin_fallback = true;
    assert!(cfg.validate(true).is_ok());
    cfg.test_command = vec!["sh".into(), "unsafe".into()];
    assert!(cfg.validate(true).is_err());
    assert_eq!(cfg.external_timeout(120), 60);
    cfg.builtin_fallback = false;
    cfg.test_command.clear();
    cfg.batch_size = 4;
    assert!(cfg.validate(true).is_err());
}

fn config() -> Value {
    json!({"revision":0,"enabled":false,"interval_minutes":120,"remote":"upstream","branch":"develop",
        "approval":"smart","max_repairs":3,"timeout_secs":300,"token_budget":4000,
        "allow_external":false,"roles":{"triage":{},"implementation":{},"review":{},"diagnosis":{}},"page_size":10})
}

fn binding() -> Binding {
    Binding {
        host: "github.com".into(),
        repo: "test/example".into(),
        repo_id: 42,
        login: "maintainer".into(),
        remote: "upstream".into(),
        branch: "develop".into(),
        default_branch: "develop".into(),
        base_sha: "a".repeat(40),
    }
}

fn approval() -> Value {
    json!({"files":["src/lib.rs","tests/case.rs"],"test_files":["tests/case.rs"],"command":["cargo","test"],
        "expected_failure":"case failed","allow_push":false,"allow_pr":false,"exclusive_writer":false})
}

fn request(id: Uuid, action: &str, req: Uuid, args: Value) -> Request<'static> {
    Request::new(id, Path::new("project"), action, req, args).unwrap()
}

fn seeded(id: Uuid) -> Ledger {
    let mut db = Ledger::default();
    request(
        id,
        "automation.save",
        Uuid::new_v4(),
        json!({"config":config()}),
    )
    .admit(&mut db, Some(binding()), true)
    .unwrap();
    db
}

#[test]
fn targeted_scan_is_one_shot_and_does_not_inherit_or_widen_selection() {
    let id = Uuid::new_v4();
    let mut db = seeded(id);
    let req = Uuid::new_v4();
    let targeted = |ids: Value| {
        request(
            id,
            "automation.scan",
            req,
            json!({"revision":1,"issue_numbers":ids}),
        )
    };
    targeted(json!([127, 126]))
        .admit(&mut db, Some(binding()), true)
        .unwrap();
    assert!(targeted(json!([130])).replayed(&db).is_err());
    let scan = db.projects.get_mut(&id).unwrap().scan.as_mut().unwrap();
    assert_eq!(scan.issue_numbers, [127, 126]);
    assert!(scan.next_page.is_none());
    scan.status = "completed".into();
    request(id, "automation.scan", Uuid::new_v4(), json!({"revision":1}))
        .admit(&mut db, Some(binding()), true)
        .unwrap();
    let scan = db.projects[&id].scan.as_ref().unwrap();
    assert!(scan.issue_numbers.is_empty());
    assert_eq!(scan.next_page, Some(1));
}

#[test]
fn changed_args_cannot_replay_an_accepted_request_or_select_a_different_workspace() {
    let id = Uuid::new_v4();
    let mut db = seeded(id);
    let req = Uuid::new_v4();
    let scan = || request(id, "automation.scan", req, json!({"revision":1}));
    assert!(matches!(
        scan().admit(&mut db, Some(binding()), false).unwrap(),
        Action::Start(Job::Scan(_))
    ));
    assert!(matches!(
        scan().admit(&mut db, None, false).unwrap(),
        Action::None
    ));
    for (id, params) in [
        (id, json!({"revision":1,"restart":true})),
        (Uuid::new_v4(), json!({"revision":1})),
    ] {
        assert!(
            request(id, "automation.scan", req, params)
                .replayed(&db)
                .is_err()
        );
    }
    assert!(
        Request::new(
            id,
            Path::new("project"),
            "automation.scan",
            req,
            json!({"action":"approve","revision":1})
        )
        .is_err()
    );
    assert!(
        request(id, "automation.scan", Uuid::new_v4(), json!({"revision":1}))
            .admit(&mut db, Some(binding()), true)
            .is_err()
    );
    assert!(
        request(
            id,
            "automation.cancel_scan",
            Uuid::new_v4(),
            json!({"scan_id":Uuid::new_v4()})
        )
        .admit(&mut db, None, true)
        .is_err()
    );
}

#[test]
fn timer_cannot_start_disabled_scans_or_override_identity() {
    let id = Uuid::new_v4();
    let mut db = seeded(id);
    let mut another = binding();
    another.login = "other".into();
    for (params, b) in [
        (json!({"revision":1,"scheduled":true}), binding()),
        (json!({"revision":0}), binding()),
        (json!({"revision":1}), another),
    ] {
        assert!(
            request(id, "automation.scan", Uuid::new_v4(), params)
                .admit(&mut db, Some(b), true)
                .is_err()
        );
    }
    assert!(db.projects[&id].scan.is_none());
}

#[test]
fn approval_has_an_exact_scope_and_never_inherits_remote_permissions() {
    let allowed = |value: Value| {
        serde_json::from_value::<Approval>(value)
            .unwrap()
            .validate()
            .is_ok()
    };
    assert!(allowed(approval()));
    for (k, v) in [
        ("files", json!(["../src/lib.rs", "tests/case.rs"])),
        ("files", json!([".git/config", "tests/case.rs"])),
        ("allow_pr", json!(true)),
        ("allow_push", json!(true)),
        ("test_files", json!(["outside.rs"])),
        ("command", json!(["sh", "-c", "false"])),
        ("command", json!(["cargo", "--password", "example"])),
    ] {
        let mut bad = approval();
        bad[k] = v;
        assert!(!allowed(bad), "{k}");
    }
    let mut external = config();
    external["allow_external"] = json!(true);
    external["token_budget"] = json!(0);
    external["roles"]["triage"]["executor"] = json!("codex");
    assert!(
        serde_json::from_value::<Config>(external.clone())
            .unwrap()
            .validate(true)
            .is_ok()
    );
    assert!(
        serde_json::from_value::<Config>(external.clone())
            .unwrap()
            .validate(false)
            .is_ok()
    );
    external["allow_external"] = json!(false);
    assert!(
        serde_json::from_value::<Config>(external)
            .unwrap()
            .validate(true)
            .is_err()
    );
}

#[test]
fn drift_never_accepts_a_rewritten_base_and_regression_is_not_a_build_error() {
    use policy::{Drift::*, Mode::*, drift, reproduces};
    for mode in [Strict, Smart, Autonomous] {
        assert_eq!(drift(mode, true, false, false), Reapprove);
    }
    assert_eq!(drift(Strict, true, true, false), Reapprove);
    assert_eq!(drift(Smart, true, true, false), Recheck);
    assert_eq!(drift(Smart, false, true, false), Reapprove);
    assert_eq!(drift(Autonomous, false, true, false), Restart);
    assert_eq!(drift(Autonomous, false, true, true), Reapprove);
    assert!(reproduces("case failed: wrong value", "case failed"));
    for reason in ["could not compile", "no tests found", "command not found"] {
        assert!(!reproduces(
            &format!("case failed: {reason}"),
            "case failed"
        ));
    }
}

fn approved_project(id: Uuid, run_id: Uuid) -> (Ledger, Value) {
    let mut db = seeded(id);
    let base = binding().base_sha;
    let item = json!({"issue":{"number":7,"title":"Regression","url":"https://github.com/test/example/issues/7","blocked":false},
        "issue_hash":"content", "fingerprint":"brief", "base_sha":base, "files":["src/lib.rs"], "classification":"ready",
        "brief":{"trigger":"input", "current":"broken", "expected":"works", "impact":"output", "references":"lib.rs",
            "scope":"small", "verification":"case", "done":"verified", "escalate":"unknown"}});
    db.projects
        .get_mut(&id)
        .unwrap()
        .items
        .push(serde_json::from_value(item).unwrap());
    let params = json!({"number":7,"revision":1,"base_sha":base,"fingerprint":"brief","approval":approval()});
    let approve = || request(id, "automation.approve", run_id, params.clone());
    assert!(approve().admit(&mut db, None, false).is_err());
    assert!(
        matches!(approve().admit(&mut db, None, true).unwrap(), Action::Start(Job::Delivery(r)) if r == run_id)
    );
    assert!(matches!(
        approve().admit(&mut db, None, true).unwrap(),
        Action::None
    ));
    (db, params)
}

#[test]
fn guided_retry_preserves_scope_and_accounting_and_discards_old_proof() {
    let (id, run_id) = (Uuid::new_v4(), Uuid::new_v4());
    let (mut db, _) = approved_project(id, run_id);
    let r = db.projects.get_mut(&id).unwrap().run_mut(run_id).unwrap();
    r.status = "interrupted".into();
    r.tokens = Some(1234);
    r.repairs = 1;
    r.head_sha = "b".repeat(40);
    r.verified = r.head_sha.clone();
    let req = |text: &str| {
        request(
            id,
            "automation.resume",
            Uuid::new_v4(),
            json!({"revision":1,"generation":0,"run_id":run_id,"guidance":text}),
        )
    };
    assert!(req("center").admit(&mut db, None, false).is_err());
    let action = req("图标垂直居中").admit(&mut db, None, true).unwrap();
    assert!(matches!(action, Action::Start(Job::Delivery(job)) if job == run_id));
    let r = &db.projects[&id].runs[0];
    assert_eq!(
        (r.repairs, r.tokens, r.checkout_generation),
        (1, Some(1234), 1)
    );
    assert_eq!(r.guidance, "图标垂直居中");
    assert!(r.head_sha.is_empty() && r.verified.is_empty());
    assert!(!r.approval.allow_push && !r.approval.allow_pr);
    assert!(
        !store::view_in_ledger(&db, id, Path::new("project"))
            .unwrap()
            .to_string()
            .contains(&r.guidance)
    );
    assert!(req("again").admit(&mut db, None, true).is_err());
}

#[test]
fn guidance_refuses_unconfirmed_writes_or_published_work() {
    for (intent, pushed) in [(Some("push"), ""), (None, "confirmed")] {
        let (id, run_id) = (Uuid::new_v4(), Uuid::new_v4());
        let (mut db, _) = approved_project(id, run_id);
        let r = db.projects.get_mut(&id).unwrap().run_mut(run_id).unwrap();
        r.status = "interrupted".into();
        r.intent = intent.map(Into::into);
        r.pushed = pushed.into();
        for op in ["automation.resume", "automation.takeover"] {
            let mut args = json!({"revision":1,"generation":0,"run_id":run_id});
            if op == "automation.resume" {
                args["guidance"] = json!("center");
            }
            let result = request(id, op, Uuid::new_v4(), args).admit(&mut db, None, true);
            assert_eq!(
                result.is_ok(),
                op == "automation.takeover" && intent.is_none()
            );
        }
    }
}

#[test]
fn manual_hold_survives_restart_and_excludes_entire_batch_from_scheduling() -> Result<()> {
    let (id, mut db) = continuous_queue(3);
    let root = Path::new("project");
    let Some(Job::Delivery(run_id)) = continuous::next(&mut db, id, root, true)? else {
        panic!("missing batch")
    };
    let args = |generation| json!({"run_id":run_id,"generation":generation,"revision":1});
    let take = || request(id, "automation.takeover", Uuid::new_v4(), args(0));
    assert!(take().admit(&mut db, None, false).is_err());
    assert!(matches!(
        take().admit(&mut db, None, true)?,
        Action::Cancel(Job::Delivery(_))
    ));
    assert_eq!(db.projects[&id].runs[0].status, "handing_over");
    let home = std::env::temp_dir().join(format!("wd-takeover-{}", Uuid::new_v4()));
    store::transaction(&home, true, |ledger| {
        *ledger = db;
        Ok(())
    })?;
    recover(&home)?;
    store::transaction(&home, false, |db| {
        assert_eq!(db.projects[&id].runs[0].status, "manual_hold");
        assert_eq!(store::view_in_ledger(db, id, root)?["items"], json!([]));
        for n in 7..=9 {
            assert!(store::claim(db, &binding(), n).is_err());
            assert!(!admission::available(db, &binding(), n, "new-brief", 42));
        }
        assert!(continuous::next(db, id, root, true)?.is_none());
        assert!(take().admit(db, None, true).is_err());
        request(id, "automation.release", Uuid::new_v4(), args(1)).admit(db, None, true)?;
        assert_eq!(db.projects[&id].runs[0].status, "cancelled");
        store::claim(db, &binding(), 8)?;
        Ok(())
    })?;
    std::fs::remove_dir_all(home)?;
    Ok(())
}

#[test]
fn an_unknown_remote_outcome_survives_cancellation_and_blocks_a_second_claim() {
    let home = std::env::temp_dir().join(format!("wd-unknown-{}", Uuid::new_v4()));
    let (id, run_id) = (Uuid::new_v4(), Uuid::new_v4());
    let (mut db, args) = approved_project(id, run_id);
    let other = Uuid::new_v4();
    db.projects
        .insert(other, seeded(other).projects.remove(&other).unwrap());
    assert!(store::claim(&db, &binding(), 7).is_err());
    let r = db.projects.get_mut(&id).unwrap().run_mut(run_id).unwrap();
    r.intent = Some("push".into());
    r.repairs = 2;
    r.tokens = Some(900);
    store::transaction(&home, true, |ledger| {
        *ledger = db;
        Ok(())
    })
    .unwrap();
    finish(&home, id, Job::Delivery(run_id), true, Ok(())).unwrap();
    recover(&home).unwrap();
    store::transaction(&home, false, |db| {
        assert_eq!(db.projects[&id].runs[0].status, "interrupted");
        assert!(
            request(id, "automation.approve", Uuid::new_v4(), args)
                .admit(db, None, true)
                .is_err()
        );
        let resume = || {
            request(
                id,
                "automation.resume",
                Uuid::new_v4(),
                json!({"run_id":run_id,"revision":1,"generation":0}),
            )
        };
        assert!(resume().admit(db, None, false).is_err());
        resume().admit(db, None, true)?;
        assert!(resume().admit(db, None, true).is_err());
        let r = &db.projects[&id].runs[0];
        assert_eq!((r.generation, r.repairs, r.tokens), (1, 2, Some(900)));
        assert_eq!(r.intent.as_deref(), Some("push"));
        Ok(())
    })
    .unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[test]
fn global_skills_default_to_magpie_and_projects_can_be_added_removed_and_readded() {
    let home = std::env::temp_dir().join(format!("wd-auto-global-{}", Uuid::new_v4()));
    let repo = home.join("repo");
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    let id = Uuid::new_v4();

    // Fresh overview starts with no tracked projects and defaults to the built-in Magpie skill.
    let registered = vec![(id, repo.clone(), "repo".to_owned(), true)];
    let initial = overview(&home, &registered).unwrap();
    assert_eq!(initial["projects"].as_array().unwrap().len(), 0);
    assert_eq!(
        initial["global"]["skills"],
        json!([skills::DEFAULT_MAGPIE_SKILL_ID])
    );
    assert!(initial["available_skills"].as_array().unwrap().iter().any(
        |skill| skill["identifier"] == skills::DEFAULT_MAGPIE_SKILL_ID && skill["builtin"] == true
    ));

    // Adding a project tracks it; removing pauses its schedule & hides it; re-adding brings it back.
    add_project(&home, id, &repo).unwrap();
    let added = overview(&home, &registered).unwrap();
    assert_eq!(added["projects"].as_array().unwrap().len(), 1);

    let mut cfg = config();
    cfg["enabled"] = json!(true);
    store::transaction(&home, true, |db| {
        Request::new(
            id,
            &repo,
            "automation.save",
            Uuid::new_v4(),
            json!({"config": cfg}),
        )
        .unwrap()
        .admit(db, Some(binding()), true)?;
        Ok(())
    })
    .unwrap();
    assert_eq!(schedules(&home).unwrap().len(), 1);

    remove_project(&home, id).unwrap();
    assert_eq!(
        overview(&home, &registered).unwrap()["projects"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
    assert_eq!(schedules(&home).unwrap().len(), 0);

    add_project(&home, id, &repo).unwrap();
    let readded = overview(&home, &registered).unwrap();
    assert_eq!(readded["projects"].as_array().unwrap().len(), 1);
    assert_eq!(
        readded["projects"][0]["view"]["config"]["enabled"],
        json!(false)
    );

    // Saving empty skills persists an explicit empty selection without re-adding default.
    save_global_skills(&home, vec![]).unwrap();
    let after_clear = overview(&home, &registered).unwrap();
    assert_eq!(after_clear["global"]["skills"], json!([]));

    let _ = std::fs::remove_dir_all(home);
}

#[test]
fn a_second_registration_cannot_redeliver_the_same_brief() {
    let (id, other) = (Uuid::new_v4(), Uuid::new_v4());
    let (mut db, args) = approved_project(id, Uuid::new_v4());
    let mut copy = seeded(other).projects.remove(&other).unwrap();
    copy.items = db.projects[&id].items.clone();
    db.projects.insert(other, copy);
    for state in ["running", "awaiting_ci", "completed"] {
        db.projects.get_mut(&id).unwrap().runs[0].status = state.into();
        let duplicate = request(other, "automation.approve", Uuid::new_v4(), args.clone());
        assert!(duplicate.admit(&mut db, None, true).is_err());
        assert!(db.projects[&other].runs.is_empty());
    }
}

#[test]
fn a_new_approval_permanently_supersedes_the_previous_interrupted_grant() {
    let (id, old, new) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let (mut db, args) = approved_project(id, old);
    db.projects.get_mut(&id).unwrap().runs[0].status = "interrupted".into();
    request(id, "automation.approve", new, args)
        .admit(&mut db, None, true)
        .unwrap();
    db.projects.get_mut(&id).unwrap().runs[1].status = "completed".into();
    assert_eq!(db.projects[&id].runs[0].status, "cancelled");
    let stale = request(
        id,
        "automation.resume",
        Uuid::new_v4(),
        json!({"run_id":old,"revision":1,"generation":0}),
    );
    assert!(stale.admit(&mut db, None, true).is_err());
}

#[test]
fn awaiting_checks_survive_restart_without_extending_the_grant() {
    let home = std::env::temp_dir().join(format!("wd-checks-{}", Uuid::new_v4()));
    let (id, run_id) = (Uuid::new_v4(), Uuid::new_v4());
    let (mut db, _) = approved_project(id, run_id);
    let r = db.projects.get_mut(&id).unwrap().run_mut(run_id).unwrap();
    r.status = "awaiting_ci".into();
    r.checkout_generation = 3;
    r.expires = 1;
    r.pr = Some(8);
    store::transaction(&home, true, |ledger| {
        *ledger = db;
        Ok(())
    })
    .unwrap();
    recover(&home).unwrap();
    store::transaction(&home, false, |db| {
        let r = &db.projects[&id].runs[0];
        assert_eq!(r.status, "awaiting_ci");
        assert_eq!(r.expires, 1);
        let args = json!({"run_id":run_id,"revision":1,"generation":0});
        assert!(
            request(id, "automation.check_ci", Uuid::new_v4(), args.clone())
                .admit(db, None, true)
                .is_err()
        );
        request(id, "automation.resume", Uuid::new_v4(), args).admit(db, None, true)?;
        let r = db.projects.get_mut(&id).unwrap().run_mut(run_id)?;
        assert!(r.expires > now());
        assert_eq!((r.generation, r.checkout_generation), (1, 3));
        r.status = "awaiting_ci".into();
        let args = json!({"run_id":run_id,"revision":1,"generation":1});
        request(id, "automation.check_ci", Uuid::new_v4(), args).admit(db, None, true)?;
        let r = &db.projects[&id].runs[0];
        assert_eq!((r.generation, r.checkout_generation), (2, 3));
        assert_eq!(r.local_branch(), format!("{}-g3", r.branch));
        Ok(())
    })
    .unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test]
async fn recovery_preserves_cursor_and_requires_explicit_rescan() {
    let home = std::env::temp_dir().join(format!("wd-automation-{}", Uuid::new_v4()));
    let id = Uuid::new_v4();
    store::transaction(&home, true, |db| {
        *db = seeded(id);
        request(id, "automation.scan", Uuid::new_v4(), json!({"revision":1})).admit(
            db,
            Some(binding()),
            false,
        )?;
        let p = db.projects.get_mut(&id).unwrap();
        p.config.enabled = true;
        p.scan.as_mut().unwrap().next_page = Some(3);
        Ok(())
    })
    .unwrap();
    recover(&home).unwrap();
    assert!(schedules(&home).unwrap().is_empty());
    let result = view(&home, id, Path::new("project"), false).await.unwrap();
    assert_eq!(result["scan"]["status"], "interrupted");
    assert_eq!(result["scan"]["next_page"], 3);
    assert_eq!(result["writable"], false);
    assert!(view(&home, id, Path::new("other"), true).await.is_err());
    std::fs::remove_dir_all(home).unwrap();
}
