//! Both explicit approvals and scheduled repairs pass through the same admission checks.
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
        #[serde(default)]
        issue_numbers: Vec<u64>,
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
    Comment {
        revision: u64,
        number: u64,
        fingerprint: String,
        base_sha: String,
        body: String,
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
    Takeover {
        revision: u64,
        run_id: Uuid,
        generation: u32,
    },
    Release {
        revision: u64,
        run_id: Uuid,
        generation: u32,
    },
    Resume {
        #[serde(default)]
        guidance: Option<String>,
        #[serde(default)]
        restart_builtin: bool,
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

pub(super) enum Probe {
    None,
    Binding(Binding),
    Commented { url: String, issue_hash: String },
}

impl From<Option<Binding>> for Probe {
    fn from(value: Option<Binding>) -> Self {
        match value {
            Some(binding) => Self::Binding(binding),
            None => Self::None,
        }
    }
}

pub(super) fn admit_auto_delivery(
    db: &mut Ledger,
    project_id: Uuid,
    root: &Path,
    number: u64,
    fingerprint: &str,
    base_sha: &str,
    writable: bool,
) -> Result<Option<Uuid>> {
    if !writable {
        return Ok(None);
    }
    let (binding, revision, target) = {
        let Some(p) = db.projects.get(&project_id) else {
            return Ok(None);
        };
        if p.root != root || !p.config.auto_deliver || p.binding.base_sha != base_sha {
            return Ok(None);
        }
        let Some(item) = p
            .items
            .iter()
            .find(|i| {
                i.issue.number == number && i.fingerprint == fingerprint && i.base_sha == base_sha
            })
            .cloned()
        else {
            return Ok(None);
        };
        if item.assessment.classification != "ready" || item.issue.blocked {
            return Ok(None);
        }
        (
            p.binding.clone(),
            p.config.revision,
            p.config.delivery_target,
        )
    };
    if !available(db, &binding, number, fingerprint, revision) {
        return Ok(None);
    }
    let id = Uuid::new_v4();
    let request = Request::new(
        project_id,
        root,
        "automation.approve",
        id,
        json!({
                "revision":revision,"number":number,"fingerprint":fingerprint,"base_sha":base_sha,
                "approval":Approval::autonomous_for(target)
        }),
    )?;
    match request.admit(db, Probe::None, writable)? {
        Action::Start(Job::Delivery(run)) => {
            db.projects
                .get_mut(&project_id)
                .context("Missing project")?
                .run_mut(run)?
                .automatic = true;
            Ok(Some(run))
        }
        _ => Ok(None),
    }
}

// Claims cover every member, including across separate local checkouts.
// A new policy revision may retry a blocked grant, never a cancellation.
pub(super) fn available(
    db: &Ledger,
    binding: &Binding,
    number: u64,
    fingerprint: &str,
    revision: u64,
) -> bool {
    !db.projects.values().any(|project| {
        project.binding.host == binding.host
            && project.binding.repo_id == binding.repo_id
            && project.runs.iter().any(|r| {
                r.owns(number)
                    && (r.live()
                        || r.intent.is_some()
                        || r.held()
                        || r.status == "interrupted"
                        || (r
                            .items()
                            .any(|i| i.issue.number == number && i.fingerprint == fingerprint)
                            && !(r.status == "blocked"
                                && r.revision < revision
                                && r.pushed.is_empty())))
            })
    })
}

pub(super) fn group(
    db: &mut Ledger,
    id: Uuid,
    run_id: Uuid,
    targets: &[triage::AutoDeliverTarget],
) -> Result<String> {
    let p = db.projects.get(&id).context("Missing automation project")?;
    let primary = p
        .runs
        .iter()
        .find(|r| r.id == run_id)
        .context("Missing primary")?;
    // Old persisted queues have no batch keys and keep their original order.
    let batch = targets
        .iter()
        .find(|t| t.number == primary.number && t.fingerprint == primary.item.fingerprint)
        .context("Missing batch anchor")?
        .batch;
    let mut companions = Vec::new();
    for target in targets {
        if companions.len() + 1 >= p.config.batch_size {
            break;
        }
        if target.batch != batch
            || target.base_sha != primary.base_sha
            || target.number == primary.number
            || companions
                .iter()
                .any(|i: &Item| i.issue.number == target.number)
            || !available(
                db,
                &p.binding,
                target.number,
                &target.fingerprint,
                p.config.revision,
            )
        {
            continue;
        }
        if let Ok(item) = selected(p, target.number, &target.fingerprint, &target.base_sha)
            && !item.issue.blocked
            && item.assessment.classification == "ready"
        {
            companions.push(item);
        }
    }
    let run = db
        .projects
        .get_mut(&id)
        .context("Missing project")?
        .run_mut(run_id)?;
    run.companions = companions;
    let refs = run.references();
    run.note(
        "approved",
        &format!("Scheduled one isolated candidate for {refs}"),
    );
    Ok(refs)
}

pub(super) struct Request<'a> {
    id: Uuid,
    root: &'a Path,
    request_id: Uuid,
    fingerprint: String,
    operation: Operation,
}

// Called only after admission has validated the runner and write access.
pub(super) fn supersede_provider_failures(p: &mut Project, config: &Config, binding: &Binding) {
    // A new fallback route can replace an exhausted automatic attempt
    // only before publication. Keep its original grant and files intact.
    if config.continuous
        && store::same_repo(&p.binding, binding)
        && ((config.builtin_fallback && config.fallback_route != p.config.fallback_route)
            || config.recovery_route != p.config.recovery_route
            || config.roles.implementation != p.config.roles.implementation
            || config.roles.review != p.config.roles.review
            || config.builtin_fallback != p.config.builtin_fallback)
    {
        for r in p.runs.iter_mut().filter(|r| {
            r.automatic
                && r.approval.autonomous
                && r.status == "interrupted"
                && r.pushed.is_empty()
                && r.pr.is_none()
                && r.intent.is_none()
                && continuous::provider_interrupted(r)
        }) {
            r.status = "blocked".into();
            r.note("blocked", "Provider unavailable. Superseded by a new fallback route; retained local worktrees.");
        }
    }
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
        if let Some(ids) = params.get("issue_numbers") {
            ensure!(
                valid_issue_selection(ids)
                    && params["restart"] != true
                    && params["scheduled"] != true,
                "Invalid targeted scan"
            );
        }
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
        let mut operation = serde_json::from_value(params)
            .map_err(|_| anyhow::anyhow!("Invalid automation parameters"))?;
        // A blank optional override means automatic selection. Keep invalid
        // nonempty commands subject to the normal runner and argument checks.
        if let Operation::Save { config } = &mut operation
            && config.verification_mode == Some(policy::VerificationMode::Custom)
            && config.test_command.is_empty()
        {
            config.verification_mode = Some(policy::VerificationMode::Smart);
        }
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

    pub(super) async fn probe(&self, home: &Path, access: &Access) -> Result<Probe> {
        let writable = access()?;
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
                if let Some(binding) = paused {
                    return Ok(Probe::Binding(binding));
                }
                Ok(Probe::Binding(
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
                Ok(Probe::Binding(actual))
            }
            Operation::Comment {
                revision,
                number,
                fingerprint,
                base_sha,
                body,
            } => {
                ensure!(writable, "This workspace is read-only");
                let (binding, issue_hash) = store::transaction(home, false, |db| {
                    let project = self.project(db)?;
                    current(project, *revision)?;
                    let item = selected(project, *number, fingerprint, base_sha)?;
                    ensure!(
                        !project.scanning()
                            && project.binding.base_sha == *base_sha
                            && !item.issue.blocked
                            && item.assessment.classification == "needs-human",
                        "Scan again before posting a clarification"
                    );
                    Ok((project.binding.clone(), item.issue_hash))
                })?;
                let url =
                    github::comment_issue(self.root, &binding, *number, &issue_hash, body, || {
                        access()
                    })
                    .await
                    .context(InvalidSetup)?;
                Ok(Probe::Commented { url, issue_hash })
            }
            Operation::Approve { approval, .. } => {
                ensure!(writable, "This workspace is read-only");
                delivery::preflight(approval).context(InvalidSetup)?;
                Ok(Probe::None)
            }
            _ => Ok(Probe::None),
        }
    }

    pub(super) fn admit(
        self,
        db: &mut Ledger,
        probe: impl Into<Probe>,
        writable: bool,
    ) -> Result<Action> {
        let probe = probe.into();
        if self.replayed(db)? {
            return Ok(Action::None);
        }
        let action = match &self.operation {
            Operation::Save { config } => {
                config.validate(writable).context(InvalidSetup)?;
                let mut config = *config.clone();
                let Probe::Binding(binding) = probe else {
                    bail!("Missing verified binding");
                };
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
                    pending: vec![],
                    rejected: Default::default(),
                    commented: Default::default(),
                });
                ensure!(p.root == self.root, "Registered workspace changed");
                ensure!(
                    !p.scanning() && !p.runs.iter().any(|r| r.live() || r.intent.is_some()),
                    "Finish or cancel active work before editing settings"
                );
                if !store::same_repo(&p.binding, &binding) {
                    ensure!(
                        !p.runs.iter().any(Run::held),
                        "Release manual control before rebinding"
                    );
                    p.commented.clear();
                }
                if !store::same_repo(&p.binding, &binding)
                    || p.binding.base_sha != binding.base_sha
                    || p.config.roles.triage != config.roles.triage
                    || p.config.page_size != config.page_size
                {
                    p.items.clear();
                    p.rejected.clear();
                    p.scan = None;
                }
                supersede_provider_failures(p, &config, &binding);
                p.pending.clear();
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
                issue_numbers,
            } => {
                let p = self.project(db)?;
                can_scan(p, *revision, *scheduled)?;
                let targeted = !issue_numbers.is_empty();
                ensure!(
                    !targeted || (p.pending.is_empty() && !p.runs.iter().any(Run::live)),
                    "Finish active deliveries before a targeted scan"
                );
                ensure!(
                    !targeted || !p.config.auto_merge || issue_numbers.len() <= p.config.batch_size,
                    "Targeted auto-merge must fit in one batch"
                );
                let Probe::Binding(binding) = probe else {
                    bail!("Missing scan snapshot");
                };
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
                let mut scan = Scan {
                    id: self.request_id,
                    status: "running".into(),
                    message: String::new(),
                    updated_at: p.last_tick,
                    next_page: if targeted {
                        previous.as_ref().and_then(|s| s.next_page)
                    } else {
                        Some(page)
                    },
                    issue_numbers: issue_numbers.clone(),
                    seen: previous.map(|s| s.seen).unwrap_or_default(),
                    stage: "fetch".into(),
                    current_issue: None,
                    steps: vec![],
                    summary: None,
                };
                let message = if targeted {
                    format!("Starting targeted scan for issues {issue_numbers:?}")
                } else {
                    format!("Starting scan on page {page}")
                };
                scan.note("fetch", None, &message);
                p.scan = Some(scan);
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
            Operation::Comment {
                revision,
                number,
                fingerprint,
                base_sha,
                ..
            } => {
                ensure!(writable, "This workspace is read-only");
                let Probe::Commented { url, issue_hash } = probe else {
                    bail!("Missing posted comment receipt");
                };
                let p = self.project(db)?;
                current(p, *revision)?;
                selected(p, *number, fingerprint, base_sha)?;
                p.commented.insert(
                    *number,
                    store::CommentReceipt {
                        issue_hash,
                        url,
                        at: now(),
                    },
                );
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
                if approval.autonomous {
                    p.config.validate_delivery(approval)?;
                    let limit = Approval::autonomous_for(p.config.delivery_target);
                    ensure!(
                        (!approval.allow_push || limit.allow_push)
                            && (!approval.allow_pr || limit.allow_pr),
                        "Autonomous approval exceeds saved executor or publication permissions"
                    );
                }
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
                                r.items().any(|i| {
                                    i.fingerprint == *fingerprint && i.issue.number == *number
                                }) && r.status == "completed"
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
                        .filter(|run| run.owns(*number) && run.status == "interrupted")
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
                    companions: vec![],
                    automatic: false,
                    targeted: p
                        .scan
                        .as_ref()
                        .is_some_and(|s| s.issue_numbers.contains(number)),
                    merged: false,
                    merged_into: None,
                    builtin: false,
                    builtin_paths: vec![],
                    smart_command: vec![],
                    verification_mode: approval.autonomous.then(|| p.config.verification()),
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
                    guidance: String::new(),
                };
                run.note(
                    "approved",
                    "Approved for this issue, file scope and action set",
                );
                p.runs.push(run);
                Action::Start(Job::Delivery(id))
            }
            Operation::Takeover {
                revision,
                run_id,
                generation,
            } => {
                ensure!(writable, "This workspace is read-only");
                current(self.project(db)?, *revision)?;
                intervention::takeover(db, self.id, *run_id, *generation)?
            }
            Operation::Release {
                revision,
                run_id,
                generation,
            } => {
                ensure!(writable, "This workspace is read-only");
                let p = self.project(db)?;
                current(p, *revision)?;
                intervention::release(p, *run_id, *generation)?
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
                    run.generation == *generation && run.live() && !run.held(),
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
                ..
            }
            | Operation::CheckCi {
                revision,
                run_id,
                generation,
            } => {
                ensure!(writable, "This workspace is read-only");
                let restart = matches!(
                    self.operation,
                    Operation::Resume {
                        restart_builtin: true,
                        ..
                    }
                );
                let guidance = match &self.operation {
                    Operation::Resume { guidance, .. } => guidance.as_deref(),
                    _ => None,
                };
                ensure!(!restart || guidance.is_none(), InvalidSetup);
                let check_ci = matches!(self.operation, Operation::CheckCi { .. });
                let p = self.project(db)?;
                current(p, *revision)?;
                p.config.validate(writable).context(InvalidSetup)?;
                let timeout = p.config.timeout_secs;
                let binding = p.binding.clone();
                if restart || guidance.is_some() {
                    check_restart(p, *run_id, restart)?;
                }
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
                        restart
                            || guidance.is_some()
                            || r.status == "interrupted"
                            || (r.status == "awaiting_ci" && r.expires <= now()),
                        "Delivery cannot be resumed"
                    );
                }
                let numbers = r.numbers();
                ensure!(
                    !db.projects.values().any(|p| p.binding.host == binding.host
                        && p.binding.repo_id == binding.repo_id
                        && p.runs.iter().any(|other| other.id != *run_id
                            && numbers.iter().any(|&n| other.owns(n))
                            && (other.live()
                                || other.held()
                                || other.intent.is_some()
                                || ((restart || guidance.is_some())
                                    && (other.merged
                                        || other.pr.is_some()
                                        || !other.pushed.is_empty()
                                        || other.status == "completed")
                                    && other
                                        .items()
                                        .any(|item| numbers.contains(&item.issue.number)
                                            && item.base_sha == binding.base_sha))))),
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
                if restart {
                    restart_builtin(r)?;
                } else if let Some(text) = guidance {
                    intervention::guide(r, text)?;
                } else if check_ci {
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

fn check_restart(project: &Project, id: Uuid, builtin: bool) -> Result<()> {
    let index = project
        .runs
        .iter()
        .position(|r| r.id == id)
        .context("Unknown delivery")?;
    let run = &project.runs[index];
    let newer = &project.runs[index + 1..];
    ensure!(
        !project.scanning()
            && (!builtin || run.approval.autonomous)
            && matches!(run.status.as_str(), "blocked" | "interrupted")
            && run.intent.is_none()
            && run.pushed.is_empty()
            && run.pr.is_none()
            && run.pr_url.is_empty()
            && !run.merged
            && run.base_sha == project.binding.base_sha
            && (!builtin
                || !project.config.roles.implementation.is_external()
                || project.config.builtin_fallback)
            && run
                .items()
                .all(|i| !newer.iter().any(|r| r.owns(i.issue.number))
                    && !project.rejected.contains_key(&i.issue.number)),
        "Delivery cannot restart. Check current settings, publication and Issue status."
    );
    ensure!(
        project.config.token_budget == 0
            || run.tokens.is_some_and(|n| n < project.config.token_budget),
        "Delivery token budget exhausted or usage unknown"
    );
    Ok(())
}

fn restart_builtin(run: &mut store::Run) -> Result<()> {
    run.checkout_generation = run
        .checkout_generation
        .checked_add(1)
        .context("Too many worktrees")?;
    run.builtin = true;
    run.builtin_paths.clear();
    run.smart_command.clear();
    run.head_sha.clear();
    run.verified.clear();
    run.note(
        "restart_builtin",
        "Previous checkout retained. Restarting from approved base with built-in model.",
    );
    Ok(())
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
            p.config.continuous
                || !p
                    .scan
                    .as_ref()
                    .is_some_and(|s| matches!(s.status.as_str(), "interrupted" | "failed")),
            "Manual scan required after interruption"
        );
    }
    Ok(())
}
