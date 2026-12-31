//! The daemon owns the durable connection between a scan, an explicit grant and
//! a delivery. A request receipt only means admission, never successful delivery.
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{
        Arc, LazyLock, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, bail, ensure};
use futures_util::FutureExt;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

mod admission;
mod checkout;
mod continuous;
pub(crate) use continuous::{drive, waiting};
mod delivery;
mod dispatch;
mod github;
mod intervention;
mod policy;
pub(crate) mod skills;
mod store;
mod triage;

use github::Binding;
use policy::{Approval, Config};
use store::{Item, Run, Scan, Source};
pub(crate) use store::{recover, schedules};

/// Recheck the original directory grant, not the currently selected workspace.
pub(crate) type Access = Arc<dyn Fn() -> Result<bool> + Send + Sync>;

pub(crate) const MAX_SCAN_ISSUES: usize = 3;
const MAX_BATCH_FILES: usize = 16;

pub(crate) fn valid_issue_selection(value: &Value) -> bool {
    let Some(ids) = value.as_array() else {
        return false;
    };
    (1..=MAX_SCAN_ISSUES).contains(&ids.len())
        && ids.iter().enumerate().all(|(pos, id)| {
            id.as_u64()
                .is_some_and(|n| (1..=i32::MAX as u64).contains(&n))
                && !ids[..pos].contains(id)
        })
}

/// Distinguish invalid inputs and unavailable bindings from stale revisions.
#[derive(Debug, thiserror::Error)]
#[error("Check the repository, provider settings and approved test command")]
pub(crate) struct InvalidSetup;

/// Return a static, non-secret detail string for known setup/binding errors so
/// the UI can give actionable guidance without exposing raw stderr or URLs.
pub(crate) fn safe_invalid_detail(error: &anyhow::Error) -> &'static str {
    const KNOWN: &[&str] = &[
        "Repository moved; review remote binding",
        "No Git remote configured",
        "Invalid remote name",
        "Remote operation timed out; reconcile before retrying",
        "Select a unique GitHub remote explicitly",
        "Select an explicit target remote for a fork",
        "Expected an SSH or HTTPS GitHub remote without credentials",
        "Ambiguous GitHub remote",
        "Select an enterprise host explicitly via GH_HOST",
        "Select a remote with a single destination",
        "Select the workspace at the Git repository root",
        "Invalid target branch",
        github::GH_MISSING,
        github::GIT_MISSING,
        github::GH_LAUNCH,
        github::GIT_LAUNCH,
        github::READ_INTERRUPTED,
        github::GH_FAILED,
        "git failed; check credentials, rate limits and remote state",
        "External triage routing requires explicit permission and no hard token budget",
        "External routing requires a writable project, explicit permission and no hard token budget",
    ];
    for cause in error.chain() {
        let message = cause.to_string();
        if let Some(&matched) = KNOWN.iter().find(|&&known| message == known) {
            return matched;
        }
    }
    "Check the repository, provider settings and approved test command"
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn clean(s: &str) -> String {
    willdeep_core::judge::redact_credentials_preserving_layout(s)
        .chars()
        .filter(|ch| !ch.is_control() || matches!(ch, '\n' | '\t'))
        .take(2048)
        .collect()
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
enum Job {
    Scan(Uuid),
    Delivery(Uuid),
}

type Signals = HashMap<(PathBuf, Job), Arc<AtomicBool>>;
static SIGNALS: LazyLock<Mutex<Signals>> = LazyLock::new(Mutex::default);

pub(crate) fn running(home: &Path) -> bool {
    SIGNALS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .keys()
        .any(|(owner, _)| owner == home)
}

pub(crate) fn active(home: &Path) -> bool {
    running(home)
        || store::transaction(home, false, |db| {
            Ok(db
                .projects
                .iter()
                .any(|(id, p)| !db.removed.contains(id) && p.config.enabled))
        })
        .unwrap_or(true)
}

pub(crate) fn cancel_all(home: &Path) {
    for ((owner, _), signal) in SIGNALS.lock().unwrap_or_else(|e| e.into_inner()).iter() {
        if owner == home {
            signal.store(true, Ordering::Release);
        }
    }
}

fn finish(home: &Path, id: Uuid, job: Job, cancelled: bool, result: Result<()>) -> Result<()> {
    let error = result.err().map(|err| clean(&err.to_string()));
    store::transaction(home, true, |db| {
        let project = db
            .projects
            .get_mut(&id)
            .context("Automation project removed")?;
        match job {
            Job::Scan(scan_id) => {
                let Some(scan) = project.scan.as_mut().filter(|s| s.id == scan_id) else {
                    return Ok(());
                };
                if cancelled || scan.status == "cancelling" {
                    scan.status = "cancelled".into();
                    scan.message.clear();
                } else if let Some(message) = error {
                    scan.status = "failed".into();
                    scan.message = message;
                } else if scan.status == "running" {
                    scan.status = "interrupted".into();
                }
                scan.updated_at = now();
            }
            Job::Delivery(run_id) => {
                let run = project.run_mut(run_id)?;
                if run.status == "handing_over" {
                    run.hold();
                } else if cancelled || run.status == "cancelling" {
                    if run.intent.is_some() {
                        run.status = "interrupted".into();
                        run.note(
                            "interrupted",
                            "Cancelled during a remote write; reconcile before continuing",
                        );
                    } else {
                        run.status = "cancelled".into();
                        run.note(
                            "cancelled",
                            "Delivery cancelled; retained all existing work",
                        );
                    }
                } else if matches!(run.status.as_str(), "running" | "queued") {
                    run.status = "interrupted".into();
                    run.note(
                        "interrupted",
                        error
                            .as_deref()
                            .unwrap_or("No verified result was recorded"),
                    );
                }
            }
        }
        Ok(())
    })
}

fn launch(home: PathBuf, id: Uuid, job: Job, access: Access, cancel: Arc<AtomicBool>) {
    tokio::spawn(async move {
        let mut auto_deliver = Vec::new();
        let result = std::panic::AssertUnwindSafe(async {
            match job {
                Job::Scan(scan_id) => {
                    let targets = triage::scan(&home, id, scan_id, access.clone(), cancel.clone())
                        .boxed()
                        .await?;
                    auto_deliver = targets;
                    Ok(())
                }
                Job::Delivery(run_id) => {
                    delivery::run(&home, id, run_id, access.clone(), cancel.clone()).await
                }
            }
        })
        .catch_unwind()
        .await
        .unwrap_or_else(|_| Err(anyhow::anyhow!("Automation task interrupted")));
        let mut to_launch = Vec::new();
        {
            let mut signals = SIGNALS.lock().unwrap_or_else(|e| e.into_inner());
            if let Err(err) = finish(&home, id, job, cancel.load(Ordering::Acquire), result) {
                auto_deliver.clear();
                eprintln!(
                    "automation.finish_failed project={id} error={}",
                    clean(&err.to_string())
                );
            }
            signals.remove(&(home.clone(), job));
            if !auto_deliver.is_empty()
                && !cancel.load(Ordering::Acquire)
                && let Ok(writable) = access()
                && writable
            {
                let pending = store::transaction(&home, true, |db| {
                    let mut jobs = Vec::new();
                    let Some(root) = db.projects.get(&id).map(|p| p.root.clone()) else {
                        return Ok(jobs);
                    };
                    if db.projects[&id].config.continuous {
                        return Ok(continuous::next(db, id, &root, writable)?
                            .into_iter()
                            .collect());
                    }
                    for target in &auto_deliver {
                        if let Some(run_id) = admission::admit_auto_delivery(
                            db,
                            id,
                            &root,
                            target.number,
                            &target.fingerprint,
                            &target.base_sha,
                            writable,
                        )? {
                            let refs = admission::group(db, id, run_id, &auto_deliver)?;
                            let delivery_job = Job::Delivery(run_id);
                            if !signals.contains_key(&(home.clone(), delivery_job)) {
                                jobs.push(delivery_job);
                                if let Some(scan) =
                                    db.projects.get_mut(&id).and_then(|p| p.scan.as_mut())
                                {
                                    scan.note(
                                        "deliver",
                                        Some(target.number),
                                        &format!("Auto-started autonomous repair for {refs}"),
                                    );
                                }
                            }
                        }
                    }
                    Ok(jobs)
                });
                match pending {
                    Ok(jobs) => {
                        for job in jobs {
                            let flag = Arc::default();
                            signals.insert((home.clone(), job), Arc::clone(&flag));
                            to_launch.push((job, flag));
                        }
                    }
                    Err(err) => eprintln!(
                        "automation.admission_failed project={id} error={}",
                        clean(&err.to_string())
                    ),
                }
            }
        }
        for (delivery_job, run_cancel) in to_launch {
            launch(home.clone(), id, delivery_job, access.clone(), run_cancel);
        }
    });
}

/// `request_id` is stable on transport retries. Remote probes run outside both
/// locks. Admission rechecks the exact revision/identity under the ledger lock.
pub(crate) async fn execute(
    home: &Path,
    workspace_id: Uuid,
    root: &Path,
    access: Access,
    operation: &str,
    request_id: Uuid,
    params: Value,
) -> Result<Value> {
    let writable = access()?;
    if operation == "automation.diagnose" {
        let report = intervention::diagnose(home, workspace_id, root).await?;
        access()?;
        return Ok(report);
    }
    if operation == "automation.list" {
        return view(home, workspace_id, root, writable).await;
    }
    let request = admission::Request::new(workspace_id, root, operation, request_id, params)
        .context(InvalidSetup)?;
    // Serialize comment retries until the persisted receipt can be replayed.
    static COMMENTS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _comment_guard = if operation == "automation.comment" {
        Some(COMMENTS.lock().await)
    } else {
        None
    };
    if !store::transaction(home, false, |db| request.replayed(db))? {
        let binding = request.probe(home, &access).await?;
        let writable = access()?;
        let mut signals = SIGNALS.lock().unwrap_or_else(|e| e.into_inner());
        let action = store::transaction(home, true, |db| {
            let action = request.admit(db, binding, writable)?;
            if let admission::Action::Start(job) = action {
                ensure!(
                    !signals.contains_key(&(home.to_path_buf(), job)),
                    "Previous operation still running"
                );
            }
            Ok(action)
        })?;
        match action {
            admission::Action::Start(job) => {
                let cancel = Arc::default();
                signals.insert((home.to_path_buf(), job), Arc::clone(&cancel));
                launch(
                    home.to_path_buf(),
                    workspace_id,
                    job,
                    access.clone(),
                    cancel,
                );
            }
            admission::Action::Cancel(job) => {
                if let Some(signal) = signals.get(&(home.to_path_buf(), job)) {
                    signal.store(true, Ordering::Release);
                }
            }
            admission::Action::None => {}
        }
    }
    view(home, workspace_id, root, access()?).await
}

pub(crate) fn overview(home: &Path, registered: &[(Uuid, PathBuf, String, bool)]) -> Result<Value> {
    let programs = checkout::verification_programs();
    let (global, projects, tracked_roots) = store::transaction(home, false, |db| {
        let mut items = Vec::new();
        let mut tracked_roots = Vec::new();
        for (id, root, name, writable) in registered {
            let is_tracked = db.is_tracked(*id, root);
            if !is_tracked {
                continue;
            }
            tracked_roots.push(root.clone());
            let mut project_view = store::view_in_ledger(db, *id, root)?;
            project_view["writable"] = json!(*writable);
            project_view["verification_programs"] = json!(&programs);
            items.push(json!({
                "workspace": root.to_string_lossy(),
                "workspace_id": id.to_string(),
                "name": name,
                "writable": *writable,
                "view": project_view,
            }));
        }
        Ok((db.global.clone(), items, tracked_roots))
    })?;
    let available_skills = skills::list_available(home, &tracked_roots);
    Ok(json!({
        "projects": projects,
        "global": global,
        "available_skills": available_skills,
    }))
}

pub(crate) fn add_project(home: &Path, id: Uuid, root: &Path) -> Result<()> {
    store::transaction(home, true, |db| {
        db.removed.remove(&id);
        db.tracked.insert(id, root.to_path_buf());
        if let Some(project) = db.projects.get_mut(&id) {
            project.root = root.to_path_buf();
        }
        Ok(())
    })
}

pub(crate) fn remove_project(home: &Path, id: Uuid) -> Result<()> {
    store::transaction(home, true, |db| {
        db.tracked.remove(&id);
        db.removed.insert(id);
        if let Some(project) = db.projects.get_mut(&id) {
            project.config.enabled = false;
            project.pending.clear();
            project.config.continuous = false;
            project.config.auto_merge = false;
            project.config.develop_pipeline = policy::DevelopPipeline::Off;
        }
        Ok(())
    })
}

pub(crate) fn save_global_skills(home: &Path, selected: Vec<String>) -> Result<Value> {
    let sanitized = skills::sanitize_selection(selected);
    let global = store::transaction(home, true, |db| {
        db.global.skills = sanitized;
        Ok(db.global.clone())
    })?;
    Ok(json!({ "global": global }))
}

async fn view(home: &Path, id: Uuid, root: &Path, writable: bool) -> Result<Value> {
    let mut view = store::view(home, id, root, writable)?;
    view["writable"] = json!(writable);
    view["verification_programs"] = json!(checkout::verification_programs());
    // A missing checkout must not hide history or turn an accepted write into a failure.
    if let Ok(Ok(remotes)) =
        tokio::time::timeout(Duration::from_secs(2), github::remote_names(root)).await
    {
        view["git_remotes"] = json!(remotes);
    }
    Ok(view)
}

#[cfg(test)]
mod tests;
