//! A durable, sequential project queue. The scheduler re-resolves write
//! access, then takes the same signal and ledger locks as a manual action.
use super::*;

fn enabled(p: &store::Project) -> bool {
    p.config.enabled && p.config.auto_deliver && p.config.continuous && !p.scanning()
}
fn resumable(p: &store::Project, r: &Run) -> bool {
    r.automatic
        && r.revision == p.config.revision
        && r.approval.autonomous
        && (r.status == "awaiting_ci"
            || (r.status == "interrupted"
                && r.events.iter().filter(|e| e.stage == "interrupted").count()
                    <= p.config.max_repairs as usize))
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
        p.run_mut(run_id)?.expires = now() + timeout;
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
            admission::Action::Start(job) => Ok(Some(job)),
            _ => Ok(None),
        };
    }
    if p.runs.iter().any(Run::live) {
        return Ok(None);
    }
    let targets = std::mem::take(&mut p.pending);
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
