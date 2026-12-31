//! The daemon serializes admission, authorization and side effect receipts.
//! No network, model, test or human wait takes place under the ledger lock.
use super::*;
use fs2::FileExt;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct GlobalSettings {
    #[serde(default = "skills::default_skill_ids")]
    pub skills: Vec<String>,
}

impl Default for GlobalSettings {
    fn default() -> Self {
        Self {
            skills: skills::default_skill_ids(),
        }
    }
}

#[derive(Default, Serialize, Deserialize)]
pub(super) struct Ledger {
    pub projects: BTreeMap<Uuid, Project>,
    pub requests: BTreeMap<Uuid, String>,
    #[serde(default)]
    pub global: GlobalSettings,
    #[serde(default)]
    pub tracked: BTreeMap<Uuid, PathBuf>,
    #[serde(default)]
    pub removed: BTreeSet<Uuid>,
}

impl Ledger {
    pub(super) fn is_tracked(&self, id: Uuid, root: &Path) -> bool {
        if self.removed.contains(&id) {
            return false;
        }
        self.tracked.get(&id).is_some_and(|saved| saved == root)
            || self.projects.get(&id).is_some_and(|p| p.root == root)
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct CommentReceipt {
    pub issue_hash: String,
    pub url: String,
    pub at: u64,
}
#[derive(Serialize, Deserialize)]
pub(super) struct Project {
    pub root: PathBuf,
    pub config: Config,
    pub binding: Binding,
    pub last_tick: u64,
    pub scan: Option<Scan>,
    pub items: Vec<Item>,
    pub runs: Vec<Run>,
    #[serde(default)]
    pub pending: Vec<triage::AutoDeliverTarget>,
    pub rejected: BTreeMap<u64, String>,
    #[serde(default)]
    pub commented: BTreeMap<u64, CommentReceipt>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Scan {
    pub id: Uuid,
    pub status: String,
    pub message: String,
    pub updated_at: u64,
    pub next_page: Option<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub issue_numbers: Vec<u64>,
    pub seen: Vec<u64>,
    #[serde(default)]
    pub stage: String,
    #[serde(default)]
    pub current_issue: Option<u64>,
    #[serde(default)]
    pub steps: Vec<Event>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<ScanSummary>,
}

// Per-page outcome survives truncation of the activity log. The scheduler's
// status and pagination cursor remain independent of individual issue failures.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(super) struct ScanSummary {
    pub page: Option<u32>,
    pub reviewed: usize,
    pub cached: Vec<u64>,
    pub comments: usize,
    pub classification_failed: Vec<u64>,
    pub comment_failed: Vec<u64>,
}
impl Scan {
    pub(super) fn note(&mut self, stage: &str, issue: Option<u64>, message: &str) {
        self.stage = stage.into();
        self.current_issue = issue;
        self.message = clean(message);
        self.updated_at = now();
        self.steps.push(Event {
            stage: self.stage.clone(),
            message: self.message.clone(),
            at: self.updated_at,
        });
        if self.steps.len() > 64 {
            let overflow = self.steps.len() - 64;
            self.steps.drain(..overflow);
        }
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Source {
    pub number: u64,
    pub title: String,
    pub url: String,
    pub blocked: bool,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Item {
    pub issue: Source,
    pub fingerprint: String,
    pub issue_hash: String,
    pub base_sha: String,
    #[serde(flatten)]
    pub assessment: triage::Assessment,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Event {
    pub stage: String,
    pub message: String,
    pub at: u64,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Run {
    pub id: Uuid,
    pub number: u64,
    pub revision: u64,
    pub approval: Approval,
    pub item: Item,
    #[serde(default)]
    pub companions: Vec<Item>,
    #[serde(default)]
    pub automatic: bool,
    #[serde(default)]
    pub targeted: bool,
    #[serde(default)]
    pub merged: bool,
    #[serde(default)]
    pub merged_into: Option<Binding>,
    #[serde(default)]
    pub builtin: bool,
    #[serde(default)]
    pub builtin_paths: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub smart_command: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification_mode: Option<policy::VerificationMode>,
    pub status: String,
    pub stage: String,
    pub message: String,
    pub repairs: u32,
    pub events: Vec<Event>,
    pub branch: String,
    pub base_sha: String,
    pub head_sha: String,
    pub pushed: String,
    pub pr: Option<u64>,
    pub pr_url: String,
    pub updated_at: u64,
    pub expires: u64,
    pub tokens: Option<u64>,
    pub intent: Option<String>,
    pub verified: String,
    pub generation: u32,
    // Only autonomous restarts allocate another checkout. Renewals and CI
    // inspections invalidate old controls but must reuse the verified tree.
    #[serde(default)]
    pub checkout_generation: u32,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub guidance: String,
}
impl Run {
    pub(super) fn merged_into(&self, binding: &Binding) -> bool {
        self.merged
            && self.merged_into.as_ref().is_some_and(|b| {
                b.host == binding.host && b.repo_id == binding.repo_id && b.branch == binding.branch
            })
    }

    pub fn items(&self) -> impl Iterator<Item = &Item> {
        std::iter::once(&self.item).chain(self.companions.iter())
    }
    pub fn owns(&self, number: u64) -> bool {
        self.items().any(|item| item.issue.number == number)
    }
    pub fn numbers(&self) -> Vec<u64> {
        self.items().map(|i| i.issue.number).collect()
    }
    pub fn references(&self) -> String {
        self.numbers()
            .iter()
            .map(|n| format!("#{n}"))
            .collect::<Vec<_>>()
            .join(", ")
    }

    pub fn local_branch(&self) -> String {
        if self.checkout_generation == 0 {
            self.branch.clone()
        } else {
            format!("{}-g{}", self.branch, self.checkout_generation)
        }
    }

    pub fn note(&mut self, stage: &str, message: &str) {
        self.stage = stage.into();
        self.message = clean(message);
        self.updated_at = now();
        self.events.push(Event {
            stage: self.stage.clone(),
            message: self.message.clone(),
            at: self.updated_at,
        });
    }
    pub fn live(&self) -> bool {
        matches!(
            self.status.as_str(),
            "running" | "cancelling" | "handing_over" | "queued" | "awaiting_ci"
        )
    }
}
impl Project {
    pub(super) fn after_merge(&mut self, targeted: bool) {
        if targeted {
            // The continuous queue can rescan remaining targets, never the entire project.
            return;
        }
        self.pending.clear();
        self.last_tick = now().saturating_sub(u64::from(self.config.interval_minutes) * 60);
        self.scan = None;
    }

    fn view(&self, delivered: &BTreeSet<&str>, held: &BTreeSet<u64>) -> Value {
        // Retain the assessment in the page cache, but do not offer a brief
        // whose exact fingerprint admission will refuse, even in another root.
        let items: Vec<_> = self
            .items
            .iter()
            .filter(|item| {
                !delivered.contains(item.fingerprint.as_str()) && !held.contains(&item.issue.number)
            })
            .map(|item| {
                let mut value = serde_json::to_value(item).unwrap_or(Value::Null);
                if let Some(receipt) = self.commented.get(&item.issue.number)
                    && let Some(obj) = value.as_object_mut()
                {
                    obj.insert(
                        "comment".into(),
                        json!({
                            "url": receipt.url,
                            "at": receipt.at,
                            "current": receipt.issue_hash == item.issue_hash,
                        }),
                    );
                }
                value
            })
            .collect();
        // Do not ship the unbounded scan cursor or a second copy of every
        // historical brief on each progress refresh. Keep audit data on disk.
        let scan = self.scan.as_ref().map(|s| {
            json!({
                "id":s.id,"status":s.status,"message":s.message,"updated_at":s.updated_at,
                "next_page":s.next_page,"stage":s.stage,"current_issue":s.current_issue,
                "issue_numbers":s.issue_numbers,
                "steps":s.steps, "summary":s.summary
            })
        });
        let runs = self
            .runs
            .iter()
            .map(|r| {
                json!({
                    "id":r.id,"number":r.number,"numbers":r.numbers(),"automatic":r.automatic,"merged":r.merged,"builtin":r.builtin,"revision":r.revision,"approval":r.approval,
                    "status":r.status,"stage":r.stage,"message":r.message,"repairs":r.repairs,
                    "verification_mode":r.verification_mode,
                    "events":r.events,"branch":r.branch,"base_sha":r.base_sha,"head_sha":r.head_sha,
                    "pushed":r.pushed,"pr":r.pr,"pr_url":r.pr_url,"updated_at":r.updated_at,
                    "expires":r.expires,"tokens":r.tokens,"intent":r.intent,"verified":r.verified,
                    "generation":r.generation,"local_branch":r.local_branch(),"guidance_length":r.guidance.chars().count()
                })
            })
            .collect::<Vec<_>>();
        json!({"config":self.config,"binding":self.binding,"items":items,
            "runs":runs,"scan":scan})
    }
    pub fn run_mut(&mut self, id: Uuid) -> Result<&mut Run> {
        self.runs
            .iter_mut()
            .find(|r| r.id == id)
            .context("Unknown delivery")
    }
    pub fn scanning(&self) -> bool {
        self.scan
            .as_ref()
            .is_some_and(|s| matches!(s.status.as_str(), "running" | "cancelling"))
    }
}

pub(super) fn transaction<T>(
    home: &Path,
    write: bool,
    f: impl FnOnce(&mut Ledger) -> Result<T>,
) -> Result<T> {
    let dir = home.join("runtime/automations");
    if !dir.exists() && !write {
        return f(&mut Ledger::default());
    }
    fs::create_dir_all(&dir)?;
    let mut options = fs::OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let lock = options.open(dir.join("ledger.lock"))?;
    FileExt::lock_exclusive(&lock)?;
    let path = dir.join("ledger.json");
    let mut ledger = match fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .context("Invalid automation ledger; refusing to replace it")?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ledger::default(),
        Err(e) => return Err(e.into()),
    };
    let result = f(&mut ledger)?;
    if write {
        crate::model_routing::write_private_atomic(&path, &serde_json::to_vec(&ledger)?)?;
    }
    Ok(result)
}
pub(super) fn view_in_ledger(db: &Ledger, id: Uuid, root: &Path) -> Result<Value> {
    let Some(project) = db.projects.get(&id) else {
        return Ok(json!({"config":null,"binding":null,"items":[],"runs":[],"scan":null}));
    };
    ensure!(project.root == root, "Registered workspace changed");
    let delivered = db
        .projects
        .values()
        .filter(|p| {
            p.binding.host == project.binding.host && p.binding.repo_id == project.binding.repo_id
        })
        .flat_map(|p| &p.runs)
        .filter(|run| run.status == "completed")
        .flat_map(|run| run.items().map(|i| i.fingerprint.as_str()))
        .collect();
    let held = intervention::held_numbers(db, &project.binding);
    Ok(project.view(&delivered, &held))
}

pub(super) fn view(home: &Path, id: Uuid, root: &Path, writable: bool) -> Result<Value> {
    let (mut result, paths) = transaction(home, false, |db| {
        let view = view_in_ledger(db, id, root)?;
        let paths = db
            .projects
            .get(&id)
            .into_iter()
            .flat_map(|p| &p.runs)
            .filter(|r| writable && r.status == "manual_hold")
            .map(|r| (r.id.to_string(), r.worktree(home)))
            .collect::<HashMap<_, _>>();
        Ok((view, paths))
    })?;
    if !paths.is_empty()
        && let Some(runs) = result["runs"].as_array_mut()
    {
        for run in runs {
            if let Some(path) = run["id"].as_str().and_then(|key| paths.get(key))
                && path.is_dir()
                && path.canonicalize().as_ref().ok() == Some(path)
            {
                run["worktree"] = json!(path);
            }
        }
    }
    Ok(result)
}

pub(super) fn global_skills(home: &Path) -> Result<Vec<String>> {
    transaction(home, false, |db| Ok(db.global.skills.clone()))
}
pub(super) fn same_repo(a: &Binding, b: &Binding) -> bool {
    a.host == b.host
        && a.repo_id == b.repo_id
        && a.login == b.login
        && a.remote == b.remote
        && a.repo == b.repo
        && a.branch == b.branch
        && a.default_branch == b.default_branch
}

pub(super) fn claim(db: &Ledger, b: &Binding, number: u64) -> Result<()> {
    ensure!(
        !db.projects.values().any(|p| p.binding.repo_id == b.repo_id
            && p.binding.host == b.host
            && p.runs
                .iter()
                .any(|r| r.owns(number) && (r.live() || r.held() || r.intent.is_some()))),
        "An active delivery or an unresolved remote write already owns this issue"
    );
    Ok(())
}

pub(crate) fn schedules(home: &Path) -> Result<Vec<(PathBuf, u64, u32, u64)>> {
    transaction(home, false, |db| {
        Ok(db
            .projects
            .iter()
            .filter(|(id, p)| {
                !db.removed.contains(id)
                    && p.config.enabled
                    && !p.scanning()
                    && (!p.config.continuous
                        || (p.pending.is_empty() && !p.runs.iter().any(Run::live)))
                    && (p.config.continuous
                        || !p
                            .scan
                            .as_ref()
                            .is_some_and(|s| matches!(s.status.as_str(), "interrupted" | "failed")))
            })
            .map(|(_, p)| {
                (
                    p.root.clone(),
                    p.config.revision,
                    p.config.interval_minutes,
                    p.last_tick,
                )
            })
            .collect())
    })
}
pub(crate) fn recover(home: &Path) -> Result<()> {
    if !home.join("runtime/automations/ledger.json").exists() {
        return Ok(());
    }
    transaction(home, true, |db| {
        for project in db.projects.values_mut() {
            if project.scanning()
                && let Some(s) = project.scan.as_mut()
            {
                s.status = "interrupted".into();
                s.message = if project.config.continuous {
                    "Runtime restarted; scan will retry on schedule"
                } else {
                    "Runtime restarted; resume this scan manually"
                }
                .into();
            }
            // Waiting for a manual CI check has no worker to interrupt. Keep
            // the original expiry and claim, including across an idle exit.
            for r in project
                .runs
                .iter_mut()
                .filter(|r| r.live() && r.status != "awaiting_ci")
            {
                if r.status == "handing_over" {
                    r.hold();
                    continue;
                }
                r.status = "interrupted".into();
                r.note(
                    "interrupted",
                    "Runtime restarted; review evidence and explicitly renew authorization",
                );
            }
        }
        Ok(())
    })
}
