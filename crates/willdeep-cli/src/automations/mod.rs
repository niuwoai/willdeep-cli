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
mod delivery;
mod dispatch;
mod github;
mod policy;
mod store;
mod triage;

use github::Binding;
use policy::{Approval, Config};
use store::{Item, Run, Scan, Source};
pub(crate) use store::{recover, schedules};

/// Recheck the original directory grant, not the currently selected workspace.
pub(crate) type Access = Arc<dyn Fn() -> Result<bool> + Send + Sync>;

/// Distinguish invalid inputs and unavailable bindings from stale revisions.
#[derive(Debug, thiserror::Error)]
#[error("Check the repository, provider settings and approved test command")]
pub(crate) struct InvalidSetup;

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
            Ok(db.projects.values().any(|p| p.config.enabled))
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
                if cancelled || run.status == "cancelling" {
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
        let result = std::panic::AssertUnwindSafe(async {
            match job {
                Job::Scan(scan_id) => {
                    triage::scan(&home, id, scan_id, access, cancel.clone())
                        .boxed()
                        .await
                }
                Job::Delivery(run_id) => {
                    delivery::run(&home, id, run_id, access, cancel.clone()).await
                }
            }
        })
        .catch_unwind()
        .await
        .unwrap_or_else(|_| Err(anyhow::anyhow!("Automation task interrupted")));
        let mut signals = SIGNALS.lock().unwrap_or_else(|e| e.into_inner());
        if let Err(err) = finish(&home, id, job, cancel.load(Ordering::Acquire), result) {
            eprintln!(
                "automation.finish_failed project={id} error={}",
                clean(&err.to_string())
            );
        }
        signals.remove(&(home, job));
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
    if operation == "automation.list" {
        return view(home, workspace_id, root, writable);
    }
    let request = admission::Request::new(workspace_id, root, operation, request_id, params)
        .context(InvalidSetup)?;
    if !store::transaction(home, false, |db| request.replayed(db))? {
        let binding = request.probe(home, writable).await?;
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
    view(home, workspace_id, root, access()?)
}

fn view(home: &Path, id: Uuid, root: &Path, writable: bool) -> Result<Value> {
    let mut view = store::view(home, id, root)?;
    view["writable"] = json!(writable);
    view["verification_programs"] = json!(checkout::verification_programs());
    Ok(view)
}

#[cfg(test)]
mod tests;
