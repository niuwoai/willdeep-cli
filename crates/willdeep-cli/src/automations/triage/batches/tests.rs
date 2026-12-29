use super::*;
use crate::automations::{Job as Work, tests::continuous_queue};

const RELATED: &str =
    r#"{"batches":[{"issues":[7,9],"reason":"scope"},{"issues":[8],"reason":"solo"}]}"#;

fn candidates(p: &store::Project) -> Candidates<'_> {
    p.items.iter().map(|i| (i.issue.number, i)).collect()
}

fn apply(p: &mut store::Project) {
    let plan = Plan::parse(RELATED, &candidates(p), 2).unwrap();
    let notes = plan.assign(&mut p.pending, "ai");
    assert_eq!(notes, ["Batch ai scope #7, #9", "Batch ai solo #8"]);
}

#[test]
fn packet_redacts_sensitive_evidence_and_omits_raw_content() -> Result<()> {
    let (id, mut db) = continuous_queue(2);
    let p = db.projects.get_mut(&id).unwrap();
    let item = &mut p.items[0];
    item.assessment.brief.scope = "import parser\npassword = fixture-value".into();
    item.assessment.brief.references = "same bug as #8".into();
    item.assessment.comment_draft = "private draft".into();
    let input = packet(&candidates(p), 2);
    assert!(!input.contains("fixture-value"));
    assert!(!input.contains("private draft"));
    let value: Value = serde_json::from_str(&input)?;
    assert_eq!(value["issues"][0]["references"], "same bug as #8");
    assert_eq!(value["issues"][0]["files"][0], "src/lib.rs");
    assert_eq!(value["max_issues"], 2);
    Ok(())
}

#[test]
fn immediate_delivery_can_claim_any_member_as_anchor() -> Result<()> {
    let (id, mut db) = continuous_queue(3);
    let p = db.projects.get_mut(&id).unwrap();
    p.config.continuous = false;
    apply(p);
    let mut targets = std::mem::take(&mut p.pending);
    targets.reverse();
    let mut groups = Vec::new();
    for t in &targets {
        if let Some(run) = admission::admit_auto_delivery(
            &mut db,
            id,
            Path::new("project"),
            t.number,
            &t.fingerprint,
            &t.base_sha,
            true,
        )? {
            groups.push(admission::group(&mut db, id, run, &targets)?);
        }
    }
    assert_eq!(groups, ["#9, #7", "#8"]);
    Ok(())
}

#[test]
fn malformed_partitions_cannot_add_omit_repeat_or_overfill() {
    let (id, db) = continuous_queue(3);
    let items = candidates(&db.projects[&id]);
    for invalid in [
        RELATED.replace('9', "17"),
        RELATED.replace('9', "8"),
        RELATED.replace("7,9", "7,7"),
        RELATED.replace("7,9", "7,9,8"),
        RELATED.replace("scope", "solo"),
        RELATED.replace("solo", "tests"),
        RELATED.replace("solo", "push"),
        RELATED.replace("7,9", "7"),
        r#"{"batches":[{"issues":[7,9],"reason":"tests"}]}"#.to_string(),
        r#"{"batches":[{"issues":[7,8,9],"reason":"scope"}]}"#.to_string(),
        r#"{"batches":[{"issues":[],"reason":"solo"}]}"#.to_string(),
    ] {
        assert!(Plan::parse(&invalid, &items, 2).is_err(), "{invalid}");
    }
    assert!(Plan::parse(RELATED, &items, 1).is_err());
}

#[test]
fn related_changes_may_span_files_but_must_fit_one_scope() {
    let (id, mut db) = continuous_queue(3);
    let p = db.projects.get_mut(&id).unwrap();
    p.items[0].assessment.files = vec!["src/api.rs".into()];
    p.items[2].assessment.files = vec!["tests/api.rs".into()];
    assert!(Plan::parse(RELATED, &candidates(p), 2).is_ok());
    assert!(Plan::parse(&RELATED.replace("scope", "files"), &candidates(p), 2).is_err());
    p.items[2].assessment.files = (0..MAX_BATCH_FILES)
        .map(|n| format!("tests/{n}.rs"))
        .collect();
    assert!(Plan::parse(RELATED, &candidates(p), 2).is_err());
}

#[test]
fn local_plan_ignores_manifest_only_overlap_and_transitive_links() {
    let (id, mut db) = continuous_queue(4);
    let p = db.projects.get_mut(&id).unwrap();
    for (item, paths) in p.items.iter_mut().zip(["a", "ab", "b", ""]) {
        item.assessment.files = paths.chars().map(|c| format!("src/{c}.rs")).collect();
        item.assessment.files.push("Cargo.toml".into());
    }
    let plan = Plan::local(&candidates(p), 3);
    assert_eq!(
        plan.assign(&mut p.pending, "local"),
        [
            "Batch local files #7, #8",
            "Batch local solo #9",
            "Batch local solo #10"
        ]
    );
}

#[test]
fn restart_preserves_nonadjacent_groups_and_separate_worktrees() -> Result<()> {
    let (id, mut db) = continuous_queue(3);
    apply(db.projects.get_mut(&id).unwrap());
    let mut db: store::Ledger = serde_json::from_slice(&serde_json::to_vec(&db)?)?;
    let next = |db: &mut store::Ledger| {
        let Some(Work::Delivery(run)) =
            continuous::next(db, id, Path::new("project"), true).unwrap()
        else {
            panic!("expected a delivery")
        };
        let r = db.projects.get_mut(&id).unwrap().run_mut(run).unwrap();
        r.status = "completed".into();
        r.clone()
    };
    let first = next(&mut db);
    let second = next(&mut db);
    assert_eq!(first.numbers(), [7, 9]);
    assert_eq!(second.numbers(), [8]);
    assert_ne!(first.local_branch(), second.local_branch());
    assert!(db.projects[&id].pending.is_empty());
    Ok(())
}

#[test]
fn stale_companion_is_not_replaced_with_an_unrelated_issue() -> Result<()> {
    let (id, mut db) = continuous_queue(3);
    let p = db.projects.get_mut(&id).unwrap();
    apply(p);
    p.items[2].fingerprint = "changed".into();
    let Some(Work::Delivery(run)) = continuous::next(&mut db, id, Path::new("project"), true)?
    else {
        panic!()
    };
    assert_eq!(
        db.projects.get_mut(&id).unwrap().run_mut(run)?.numbers(),
        [7]
    );
    Ok(())
}

#[test]
fn targeted_merge_refreshes_only_remaining_group_on_confirmed_base() -> Result<()> {
    let (id, mut db) = continuous_queue(3);
    let root = Path::new("project");
    let p = db.projects.get_mut(&id).unwrap();
    p.config.auto_merge = true;
    p.config.delivery_target = policy::DeliveryTarget::Pr;
    let pending = std::mem::take(&mut p.pending);
    let mut binding = p.binding.clone();
    admission::Request::new(
        id,
        root,
        "automation.scan",
        Uuid::new_v4(),
        json!({"revision":p.config.revision,"issue_numbers":[7,8,9]}),
    )?
    .admit(&mut db, Some(binding.clone()), true)?;
    let p = db.projects.get_mut(&id).unwrap();
    p.pending = pending;
    p.scan.as_mut().unwrap().status = "completed".into();
    p.last_tick = 42;
    apply(p);
    let Some(Work::Delivery(run)) = continuous::next(&mut db, id, root, true)? else {
        panic!()
    };
    let p = db.projects.get_mut(&id).unwrap();
    let r = p.run_mut(run)?;
    assert_eq!(r.numbers(), [7, 9]);
    r.status = "completed".into();
    r.merged = true;
    binding.base_sha = "c".repeat(40);
    r.merged_into = Some(binding.clone());
    p.after_merge(true);
    assert!(matches!(
        continuous::next(&mut db, id, root, true)?,
        Some(Work::Scan(_))
    ));
    let p = &db.projects[&id];
    assert_eq!(p.binding.base_sha, binding.base_sha);
    assert_eq!(p.scan.as_ref().unwrap().issue_numbers, [8]);
    assert_eq!(p.last_tick, 42);
    assert!(p.pending.is_empty());
    Ok(())
}
