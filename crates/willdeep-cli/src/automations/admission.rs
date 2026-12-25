//! Admission is the only place that creates a grant. A scheduler tick can only
//! request another page of a scan; it never inherits credentials to deliver.
use super::*;
use sha2::{Digest, Sha256};
use store::{Ledger, Project};

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Operation {
    Save {
        config: Box<Config>,
    },
    Scan {
        revision: u64,
        #[serde(default)]
        restart: bool,
        #[serde(default)]
        scheduled: bool,
    },
    CancelScan {
        scan_id: Uuid,
    },
    Reject {
        revision: u64,
        number: u64,
        fingerprint: String,
        base_sha: String,
    },
    Approve {
        revision: u64,
        number: u64,
        fingerprint: String,
        base_sha: String,
        approval: Approval,
    },
    Cancel {
        revision: u64,
        run_id: Uuid,
        generation: u32,
    },
    Resume {
        revision: u64,
        run_id: Uuid,
        generation: u32,
    },
    CheckCi {
        revision: u64,
        run_id: Uuid,
        generation: u32,
    },
}

pub(super) enum Action {
    None,
    Start(Job),
    Cancel(Job),
}

pub(super) struct Request<'a> {
    id: Uuid,
    root: &'a Path,
    request_id: Uuid,
    fingerprint: String,
    operation: Operation,
}

fn current(project: &Project, revision: u64) -> Result<()> {
    ensure!(
        project.config.revision == revision,
        "Automation settings changed; reload before continuing"
    );
    Ok(())
}

fn selected(project: &Project, number: u64, fingerprint: &str, base: &str) -> Result<Item> {
    let item = project
        .items
        .iter()
        .find(|item| item.issue.number == number)
        .context("Issue is no longer in the inbox")?;
    ensure!(
        item.fingerprint == fingerprint && item.base_sha == base,
        "Brief or base changed; review it again"
    );
    Ok(item.clone())
}

impl<'a> Request<'a> {
    pub(super) fn new(
        id: Uuid,
        root: &'a Path,
        operation: &str,
        request_id: Uuid,
        mut params: Value,
    ) -> Result<Self> {
        ensure!(
            !id.is_nil() && !request_id.is_nil(),
            "Missing request identity"
        );
        let name = operation
            .strip_prefix("automation.")
            .context("Invalid automation operation")?;
        let fields = params
            .as_object_mut()
            .context("Expected automation parameters")?;
        ensure!(
            fields.insert("action".into(), json!(name)).is_none(),
            "Duplicate automation action"
        );
        let fingerprint = format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(&(id, root, &params))?)
        );
        let operation = serde_json::from_value(params)
            .map_err(|_| anyhow::anyhow!("Invalid automation parameters"))?;
        Ok(Self {
            id,
            root,
            request_id,
            fingerprint,
            operation,
        })
    }

    pub(super) fn replayed(&self, db: &Ledger) -> Result<bool> {
        let Some(previous) = db.requests.get(&self.request_id) else {
            return Ok(false);
        };
        ensure!(
            previous == &self.fingerprint,
            "Request ID belongs to another operation"
        );
        Ok(true)
    }

    fn project<'b>(&self, db: &'b mut Ledger) -> Result<&'b mut Project> {
        let p = db
            .projects
            .get_mut(&self.id)
            .context("Configure the automation first")?;
        ensure!(p.root == self.root, "Registered workspace changed");
        Ok(p)
    }

    pub(super) async fn probe(&self, home: &Path, writable: bool) -> Result<Option<Binding>> {
        match &self.operation {
            Operation::Save { config } => {
                config.validate(writable).context(InvalidSetup)?;
                // Pausing the timer must also work during a network outage.
                let paused = store::transaction(home, false, |db| {
                    let Some(p) = db.projects.get(&self.id) else {
                        return Ok(None);
                    };
                    current(p, config.revision)?;
                    ensure!(p.root == self.root, "Registered workspace changed");
                    Ok((!config.enabled
                        && config.remote == p.config.remote
                        && config.branch == p.config.branch)
                        .then(|| p.binding.clone()))
                })?;
                if paused.is_some() {
                    return Ok(paused);
                }
                Ok(Some(
                    github::bind(self.root, &config.remote, &config.branch)
                        .await
                        .context(InvalidSetup)?,
                ))
            }
            Operation::Scan {
                revision,
                scheduled,
                ..
            } => {
                let expected = store::transaction(home, false, |db| {
                    let project = self.project(db)?;
                    can_scan(project, *revision, *scheduled)?;
                    Ok(project.binding.clone())
                })?;
                let actual = github::bind(self.root, &expected.remote, &expected.branch).await?;
                ensure!(
                    store::same_repo(&expected, &actual),
                    "Repository or GitHub identity changed; check settings"
                );
                Ok(Some(actual))
            }
            Operation::Approve { approval, .. } => {
                ensure!(writable, "This workspace is read-only");
                delivery::preflight(approval).context(InvalidSetup)?;
                Ok(None)
            }
            _ => Ok(None),
        }
    }

    pub(super) fn admit(
        self,
        db: &mut Ledger,
        binding: Option<Binding>,
        writable: bool,
    ) -> Result<Action> {
        if self.replayed(db)? {
            return Ok(Action::None);
        }
        let action = match &self.operation {
            Operation::Save { config } => {
                config.validate(writable).context(InvalidSetup)?;
                let mut config = *config.clone();
                let binding = binding.context("Missing verified binding")?;
                let expected = db.projects.get(&self.id).map_or(0, |p| p.config.revision);
                ensure!(
                    config.revision == expected,
                    "Configuration changed; reload before saving"
                );
                config.revision = expected.checked_add(1).context("Revision exhausted")?;
                let p = db.projects.entry(self.id).or_insert_with(|| Project {
                    root: self.root.to_owned(),
                    config: config.clone(),
                    binding: binding.clone(),
                    last_tick: 0,
                    scan: None,
                    items: vec![],
                    runs: vec![],
                    rejected: Default::default(),
                });
                ensure!(p.root == self.root, "Registered workspace changed");
                ensure!(
                    !p.scanning() && !p.runs.iter().any(|r| r.live() || r.intent.is_some()),
                    "Finish or cancel active work before editing settings"
                );
                if !store::same_repo(&p.binding, &binding)
                    || p.binding.base_sha != binding.base_sha
                    || p.config.roles.triage != config.roles.triage
                    || p.config.page_size != config.page_size
                {
                    p.items.clear();
                    p.rejected.clear();
                    p.scan = None;
                }
                p.config = config;
                p.binding = binding;
                p.last_tick = now();
                db.removed.remove(&self.id);
                db.tracked.insert(self.id, self.root.to_owned());
                Action::None
            }
            Operation::Scan {
                revision,
                restart,
                scheduled,
            } => {
                let p = self.project(db)?;
                can_scan(p, *revision, *scheduled)?;
                let binding = binding.context("Missing scan snapshot")?;
                ensure!(
                    store::same_repo(&p.binding, &binding),
                    "Repository identity changed"
                );
                let previous = p.scan.take().filter(|s| {
                    !restart && s.next_page.is_some() && p.binding.base_sha == binding.base_sha
                });
                let page = previous.as_ref().and_then(|s| s.next_page).unwrap_or(1);
                p.binding = binding;
                p.last_tick = now();
                p.scan = Some(Scan {
                    id: self.request_id,
                    status: "running".into(),
                    message: String::new(),
                    updated_at: p.last_tick,
                    next_page: Some(page),
                    seen: previous.map(|s| s.seen).unwrap_or_default(),
                });
                Action::Start(Job::Scan(self.request_id))
            }
            Operation::CancelScan { scan_id } => {
                let p = self.project(db)?;
                let scan = p
                    .scan
                    .as_mut()
                    .filter(|s| s.id == *scan_id && s.status == "running")
                    .context("Scan is no longer active")?;
                scan.status = "cancelling".into();
                Action::Cancel(Job::Scan(*scan_id))
            }
            Operation::Reject {
                revision,
                number,
                fingerprint,
                base_sha,
            } => {
                let p = self.project(db)?;
                current(p, *revision)?;
                ensure!(!p.scanning(), "Wait for the current scan");
                selected(p, *number, fingerprint, base_sha)?;
                p.rejected.insert(*number, fingerprint.clone());
                p.items.retain(|i| i.issue.number != *number);
                Action::None
            }
            Operation::Approve {
                revision,
                number,
                fingerprint,
                base_sha,
                approval,
            } => {
                ensure!(writable, "This workspace is read-only");
                approval.validate()?;
                let p = self.project(db)?;
                current(p, *revision)?;
                p.config.validate(writable).context(InvalidSetup)?;
                ensure!(
                    !p.scanning() && p.binding.base_sha == *base_sha,
                    "Scan again before authorizing this snapshot"
                );
                let item = selected(p, *number, fingerprint, base_sha)?;
                ensure!(
                    item.assessment.classification == "ready" && !item.issue.blocked,
                    "This issue needs human review or is already claimed"
                );
                let binding = p.binding.clone();
                ensure!(
                    !db.projects.values().any(|project| {
                        project.binding.host == binding.host
                            && project.binding.repo_id == binding.repo_id
                            && project.runs.iter().any(|r| {
                                r.item.fingerprint == *fingerprint
                                    && r.number == *number
                                    && r.status == "completed"
                            })
                    }),
                    "This brief was already delivered"
                );
                store::claim(db, &binding, *number)?;
                // A fresh approval supersedes every resumable grant for this
                // issue, including one left in a different registered checkout.
                // An unresolved intent would have blocked claim() above.
                for other in db.projects.values_mut().filter(|other| {
                    other.binding.host == binding.host && other.binding.repo_id == binding.repo_id
                }) {
                    for run in other
                        .runs
                        .iter_mut()
                        .filter(|run| run.number == *number && run.status == "interrupted")
                    {
                        run.status = "cancelled".into();
                        run.note(
                            "cancelled",
                            "Superseded by a newer authorization for this issue",
                        );
                    }
                }
                let p = self.project(db)?;
                let id = self.request_id;
                let mut run = Run {
                    id,
                    number: *number,
                    revision: *revision,
                    approval: approval.clone(),
                    item,
                    status: "running".into(),
                    stage: String::new(),
                    message: String::new(),
                    repairs: 0,
                    events: vec![],
                    branch: format!("willdeep/issue-{number}-{}", id.simple()),
                    base_sha: base_sha.clone(),
                    head_sha: String::new(),
                    pushed: String::new(),
                    pr: None,
                    pr_url: String::new(),
                    updated_at: now(),
                    expires: now() + p.config.timeout_secs,
                    tokens: Some(0),
                    intent: None,
                    verified: String::new(),
                    generation: 0,
                    checkout_generation: 0,
                };
                run.note(
                    "approved",
                    "Approved for this issue, file scope and action set",
                );
                p.runs.push(run);
                Action::Start(Job::Delivery(id))
            }
            Operation::Cancel {
                revision,
                run_id,
                generation,
            } => {
                let p = self.project(db)?;
                current(p, *revision)?;
                let run = p.run_mut(*run_id)?;
                ensure!(
                    run.generation == *generation && run.live(),
                    "Delivery changed or is no longer active"
                );
                run.status = if run.status == "awaiting_ci" {
                    "cancelled"
                } else {
                    "cancelling"
                }
                .into();
                Action::Cancel(Job::Delivery(*run_id))
            }
            Operation::Resume {
                revision,
                run_id,
                generation,
            }
            | Operation::CheckCi {
                revision,
                run_id,
                generation,
            } => {
                ensure!(writable, "This workspace is read-only");
                let check_ci = matches!(self.operation, Operation::CheckCi { .. });
                let p = self.project(db)?;
                current(p, *revision)?;
                p.config.validate(writable).context(InvalidSetup)?;
                let timeout = p.config.timeout_secs;
                let binding = p.binding.clone();
                let r = p.run_mut(*run_id)?;
                ensure!(
                    r.revision == *revision && r.generation == *generation,
                    "Grant changed; review it again"
                );
                r.approval.validate()?;
                if check_ci {
                    ensure!(
                        r.status == "awaiting_ci" && r.pr.is_some(),
                        "Delivery is not awaiting checks"
                    );
                    ensure!(
                        r.expires > now(),
                        "Delivery authorization expired; renew before continuing"
                    );
                } else {
                    ensure!(
                        r.status == "interrupted"
                            || (r.status == "awaiting_ci" && r.expires <= now()),
                        "Delivery cannot be resumed"
                    );
                }
                let number = r.number;
                ensure!(
                    !db.projects.values().any(|p| p.binding.host == binding.host
                        && p.binding.repo_id == binding.repo_id
                        && p.runs.iter().any(|other| other.id != *run_id
                            && other.number == number
                            && (other.live() || other.intent.is_some()))),
                    "Issue is owned by another delivery"
                );
                let r = self.project(db)?.run_mut(*run_id)?;
                r.generation = r
                    .generation
                    .checked_add(1)
                    .context("Generation exhausted")?;
                if !check_ci {
                    r.expires = now() + timeout;
                }
                r.status = "running".into();
                if check_ci {
                    r.note("check_ci", "Checking the approved candidate");
                } else {
                    r.note(
                        "resume",
                        "Explicit resume with the original scope and remaining repair allowance",
                    );
                }
                Action::Start(Job::Delivery(*run_id))
            }
        };
        db.requests.insert(self.request_id, self.fingerprint);
        Ok(action)
    }
}

fn can_scan(p: &Project, revision: u64, scheduled: bool) -> Result<()> {
    current(p, revision)?;
    ensure!(!p.scanning(), "A scan is already running");
    if scheduled {
        ensure!(
            p.config.enabled
                && now().saturating_sub(p.last_tick) >= u64::from(p.config.interval_minutes) * 60,
            "Scan is paused or not due"
        );
        ensure!(
            !p.scan
                .as_ref()
                .is_some_and(|s| matches!(s.status.as_str(), "interrupted" | "failed")),
            "Manual scan required after interruption"
        );
    }
    Ok(())
}
