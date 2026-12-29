//! A durable, sequential project queue. The scheduler re-resolves write
//! access, then takes the same signal and ledger locks as a manual action.
use super::*;

fn enabled(p: &store::Project) -> bool {
    p.config.enabled && p.config.auto_deliver && p.config.continuous && !p.scanning()
}
const READ_BACKOFF_SECS: [u64; 9] = [30, 60, 120, 180, 240, 300, 420, 600, 900];
// Earlier builds did not distinguish transport errors from other gh failures.
// Only consider these receipts before the first outbound write, after review.
const LEGACY_GH_FAILURE: &str = "gh failed; check credentials, rate limits and remote state";

fn verified_read(r: &Run) -> bool {
    if r.intent.is_some() || r.merged || r.head_sha.is_empty() || r.verified != r.head_sha {
        return false;
    }
    if r.message == github::READ_INTERRUPTED {
        return true;
    }
    r.message == LEGACY_GH_FAILURE
        && r.pushed.is_empty()
        && r.pr.is_none()
        && r.events
            .iter()
            .rev()
            .find(|e| !matches!(e.stage.as_str(), "resume" | "interrupted"))
            .is_some_and(|e| e.stage == "verified")
}

fn interrupted_due(p: &store::Project, r: &Run, clock: u64) -> bool {
    let interruptions = r.events.iter().filter(|e| e.stage == "interrupted");
    if provider_interrupted(r) {
        let attempts = interruptions.count();
        return attempts <= p.config.max_repairs as usize
            && clock < r.expires
            && READ_BACKOFF_SECS
                .get(attempts.saturating_sub(1))
                .is_some_and(|delay| clock.saturating_sub(r.updated_at) >= *delay);
    }
    if !verified_read(r) {
        return interruptions.count() <= p.config.max_repairs as usize;
    }
    let attempts = interruptions
        .filter(|e| {
            matches!(
                e.message.as_str(),
                github::READ_INTERRUPTED | LEGACY_GH_FAILURE
            )
        })
        .count();
    p.config.max_repairs > 0
        && clock < r.expires
        && READ_BACKOFF_SECS
            .get(attempts.saturating_sub(1))
            .is_some_and(|delay| clock.saturating_sub(r.updated_at) >= *delay)
}

pub(super) fn provider_interrupted(r: &Run) -> bool {
    r.intent.is_none()
        && (r.message == "automation provider request failed"
            || r.message == dispatch::ProviderFailure::Temporary.to_string()
            || r.message == dispatch::ProviderFailure::Incomplete.to_string())
}

fn resumable(p: &store::Project, r: &Run) -> bool {
    r.automatic
        && r.revision == p.config.revision
        && r.approval.autonomous
        && (r.status == "awaiting_ci"
            || (r.status == "interrupted" && interrupted_due(p, r, now())))
}

pub(crate) fn waiting(home: &Path) -> Result<Vec<PathBuf>> {
    store::transaction(home, false, |db| {
        Ok(db
            .projects
            .iter()
            .filter(|(id, p)| {
                !db.removed.contains(id)
                    && enabled(p)
                    && (!p.pending.is_empty() || p.runs.iter().any(|r| resumable(p, r)))
            })
            .map(|(_, p)| p.root.clone())
            .collect())
    })
}

pub(crate) fn drive(home: &Path, id: Uuid, root: &Path, access: Access) -> Result<()> {
    let writable = access()?;
    if !writable {
        return Ok(());
    }
    let mut signals = SIGNALS.lock().unwrap_or_else(|e| e.into_inner());
    let job = store::transaction(home, true, |db| {
        let job = next(db, id, root, writable)?;
        ensure!(
            !job.is_some_and(|job| signals.contains_key(&(home.to_owned(), job))),
            "Already running"
        );
        Ok(job)
    })?;
    if let Some(job) = job {
        let flag = Arc::default();
        signals.insert((home.to_owned(), job), Arc::clone(&flag));
        launch(home.to_owned(), id, job, access, flag);
    }
    Ok(())
}

// A targeted scan may split into multiple PRs. Only a confirmed merge of
// this selection can advance the base, and only unclaimed siblings may follow.
fn remaining_selection(db: &store::Ledger, p: &store::Project) -> Option<(Binding, Vec<u64>)> {
    let selection = &p.scan.as_ref()?.issue_numbers;
    if !p.config.auto_merge || selection.is_empty() || p.pending.is_empty() {
        return None;
    }
    let merged = p.runs.iter().rev().find(|run| {
        run.merged
            && run.targeted
            && run.automatic
            && run.revision == p.config.revision
            && run.base_sha == p.binding.base_sha
            && selection.iter().any(|n| run.owns(*n))
    })?;
    let binding = merged.merged_into.as_ref()?;
    if !store::same_repo(&p.binding, binding) {
        return None;
    }
    let numbers = p
        .pending
        .iter()
        .filter(|t| {
            selection.contains(&t.number)
                && t.base_sha == p.binding.base_sha
                && p.rejected.get(&t.number) != Some(&t.fingerprint)
                && admission::available(db, binding, t.number, &t.fingerprint, p.config.revision)
        })
        .map(|t| t.number)
        .collect();
    Some((binding.clone(), numbers))
}

pub(super) fn next(
    db: &mut store::Ledger,
    id: Uuid,
    root: &Path,
    writable: bool,
) -> Result<Option<Job>> {
    let p = db.projects.get_mut(&id).context("Unknown project")?;
    if !writable
        || db.removed.contains(&id)
        || !enabled(p)
        || p.root != root
        || p.runs.iter().any(|r| r.live() && r.status != "awaiting_ci")
    {
        return Ok(None);
    }
    p.config.validate(writable)?;
    if let Some(r) = p.runs.iter().find(|r| resumable(p, r)) {
        let (run_id, generation, revision) = (r.id, r.generation, r.revision);
        let check = r.status == "awaiting_ci";
        let retry_provider = provider_interrupted(r);
        let read_deadline = (!check && (verified_read(r) || retry_provider)).then_some(r.expires);
        if check && now().saturating_sub(r.updated_at) < 50 {
            return Ok(None);
        }
        if check && r.events.iter().filter(|e| e.stage == "check_ci").count() >= 120 {
            let r = p.run_mut(run_id)?;
            r.status = "blocked".into();
            r.note(
                "blocked",
                "CI did not provide decisive evidence within the polling limit",
            );
            return Ok(None);
        }
        // Only the saved recurring policy can renew its own automatic grant.
        // Never renew a manually approved run or alter its operation set.
        let timeout = p.config.timeout_secs;
        if check {
            p.run_mut(run_id)?.expires = now() + timeout;
        }
        let op = if check {
            "automation.check_ci"
        } else {
            "automation.resume"
        };
        let req = admission::Request::new(
            id,
            root,
            op,
            Uuid::new_v4(),
            json!({"revision":revision,"generation":generation,"run_id":run_id}),
        )?;
        return match req.admit(db, None, writable)? {
            admission::Action::Start(job) => {
                if let Some(deadline) = read_deadline {
                    let run = db
                        .projects
                        .get_mut(&id)
                        .context("Missing project")?
                        .run_mut(run_id)?;
                    run.expires = deadline;
                    let message = if !retry_provider {
                        "Retrying GitHub reads for the verified candidate within the original deadline"
                    } else {
                        "Retrying model request within the original deadline"
                    };
                    run.note("resume", message);
                }
                Ok(Some(job))
            }
            _ => Ok(None),
        };
    }
    if p.runs.iter().any(Run::live) {
        return Ok(None);
    }
    let (revision, tick) = (p.config.revision, p.last_tick);
    let remaining = remaining_selection(db, &db.projects[&id]);
    let targets = std::mem::take(&mut db.projects.get_mut(&id).context("Missing project")?.pending);
    if let Some((binding, numbers)) = remaining {
        if numbers.is_empty() {
            return Ok(None);
        }
        let req = admission::Request::new(
            id,
            root,
            "automation.scan",
            Uuid::new_v4(),
            json!({"revision":revision,"issue_numbers":numbers}),
        )?;
        let result = req.admit(db, Some(binding), writable)?;
        db.projects
            .get_mut(&id)
            .context("Missing project")?
            .last_tick = tick;
        return Ok(match result {
            admission::Action::Start(job) => Some(job),
            _ => None,
        });
    }
    for t in &targets {
        if let Some(run_id) = admission::admit_auto_delivery(
            db,
            id,
            root,
            t.number,
            &t.fingerprint,
            &t.base_sha,
            writable,
        )? {
            let refs = admission::group(db, id, run_id, &targets)?;
            let p = db.projects.get_mut(&id).context("Missing project")?;
            let claimed = p.run_mut(run_id)?.numbers();
            p.pending = targets
                .iter()
                .filter(|t| !claimed.contains(&t.number))
                .cloned()
                .collect();
            if let Some(scan) = &mut p.scan {
                scan.note(
                    "deliver",
                    Some(t.number),
                    &format!(
                        "Started batch {refs}. Remaining candidates: {}",
                        p.pending.len()
                    ),
                );
            }
            return Ok(Some(Job::Delivery(run_id)));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod read_tests {
    use super::*;

    #[test]
    fn model_retries_wait_and_keep_the_deadline() {
        let (id, mut db) = super::super::tests::continuous_queue(1);
        let root = Path::new("project");
        let Some(Job::Delivery(run_id)) = next(&mut db, id, root, true).unwrap() else {
            panic!()
        };
        let p = db.projects.get_mut(&id).unwrap();
        let r = p.run_mut(run_id).unwrap();
        r.status = "interrupted".into();
        r.note(
            "interrupted",
            &dispatch::ProviderFailure::Temporary.to_string(),
        );
        let deadline = now() + 99;
        r.expires = deadline;
        let run = r.clone();
        assert!(!interrupted_due(p, &run, run.updated_at + 29));
        assert!(interrupted_due(p, &run, run.updated_at + 30));
        assert!(!interrupted_due(p, &run, deadline));
        p.run_mut(run_id).unwrap().updated_at -= 31;
        assert!(next(&mut db, id, root, true).unwrap().is_some());
        assert_eq!(db.projects[&id].runs[0].expires, deadline);
    }

    #[test]
    fn verified_reads_back_off_without_renewing_or_repairing() {
        let (id, mut db) = super::super::tests::continuous_queue(1);
        let root = Path::new("project");
        let Some(Job::Delivery(run_id)) = next(&mut db, id, root, true).unwrap() else {
            panic!("expected automatic run");
        };
        let p = db.projects.get_mut(&id).unwrap();
        p.config.max_repairs = 1;
        let r = p.run_mut(run_id).unwrap();
        r.head_sha = "c".repeat(40);
        r.verified.clone_from(&r.head_sha);
        r.note("verified", "proof");
        r.status = "interrupted".into();
        r.note("interrupted", LEGACY_GH_FAILURE);
        r.note("resume", "first retry");
        r.note("interrupted", LEGACY_GH_FAILURE);
        let deadline = now() + 200;
        r.expires = deadline;
        let mut run = r.clone();
        assert!(!interrupted_due(p, &run, run.updated_at + 59));
        assert!(interrupted_due(p, &run, run.updated_at + 60));
        assert!(!interrupted_due(p, &run, deadline));
        run.updated_at -= 120;
        for unsafe_case in [
            "intent",
            "manual",
            "changed",
            "revoked",
            "published",
            "cancelled",
        ] {
            let mut other = run.clone();
            match unsafe_case {
                "intent" => other.intent = Some("push".into()),
                "manual" => other.automatic = false,
                "changed" => other.head_sha.clear(),
                "revoked" => other.revision += 1,
                "published" => other.pushed.clone_from(&other.head_sha),
                _ => other.status = "cancelled".into(),
            }
            assert!(!resumable(p, &other), "{unsafe_case}");
        }
        p.run_mut(run_id).unwrap().updated_at = run.updated_at;
        assert!(next(&mut db, id, root, false).unwrap().is_none());
        assert!(
            matches!(next(&mut db, id, root, true).unwrap(), Some(Job::Delivery(job)) if job == run_id)
        );
        let active = &db.projects[&id].runs[0];
        assert_eq!(active.expires, deadline);
        assert_eq!(active.repairs, 0);
        assert_eq!(active.verified, run.head_sha);
    }
}
