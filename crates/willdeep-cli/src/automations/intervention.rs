//! Operator actions share the same registration and ledger locks as delivery.
use super::*;
use admission::Action;
use store::{Ledger, Project};
use willdeep_core::subagent::external_agy;

pub(super) async fn diagnose(home: &Path, id: Uuid, root: &Path) -> Result<Value> {
    let saved = store::transaction(home, false, |db| {
        let Some(p) = db.projects.get(&id) else {
            return Ok(None);
        };
        ensure!(p.root == root, "Registered workspace changed");
        Ok(Some((p.binding.clone(), p.config.roles.clone())))
    })?;
    let (git, gh) = tokio::join!(
        github::tool_available(root, "git"),
        github::tool_available(root, "gh")
    );
    let login = if gh {
        github::login_status(root, saved.as_ref().map(|(binding, _)| binding)).await
    } else {
        "skipped"
    };
    let mut executors = std::collections::BTreeMap::new();
    if let Some((_, roles)) = saved {
        for role in [
            roles.triage,
            roles.implementation,
            roles.review,
            roles.diagnosis,
        ] {
            let available = match role.executor.as_str() {
                "codex" => external_agy::resolve_codex_binary().is_some(),
                "agy" => external_agy::resolve_agy_binary().is_some(),
                "claude" => external_agy::resolve_claude_binary().is_some(),
                "builtin" => true,
                _ => continue,
            };
            executors.insert(role.executor, available);
        }
    }
    Ok(json!({"git":git,"gh":gh,"login":login,"executors":executors}))
}

impl Run {
    pub(super) fn held(&self) -> bool {
        matches!(self.status.as_str(), "handing_over" | "manual_hold")
    }

    pub(super) fn hold(&mut self) {
        self.status = "manual_hold".into();
        self.note("manual_hold", "Manual control active");
    }

    pub(super) fn worktree(&self, home: &Path) -> PathBuf {
        home.join("runtime/automations/worktrees")
            .join(format!("{}-{}", self.id, self.checkout_generation))
    }
}

pub(super) fn held_numbers(db: &Ledger, binding: &Binding) -> std::collections::BTreeSet<u64> {
    db.projects
        .values()
        .filter(|p| p.binding.host == binding.host && p.binding.repo_id == binding.repo_id)
        .flat_map(|p| &p.runs)
        .filter(|r| r.held())
        .flat_map(Run::numbers)
        .collect()
}

pub(super) fn takeover(db: &mut Ledger, id: Uuid, run_id: Uuid, generation: u32) -> Result<Action> {
    let p = db.projects.get(&id).context("Missing project")?;
    let index = p
        .runs
        .iter()
        .position(|r| r.id == run_id)
        .context("Unknown delivery")?;
    let r = &p.runs[index];
    let numbers = r.numbers();
    ensure!(
        r.generation == generation
            && r.revision == p.config.revision
            && r.intent.is_none()
            && !r.merged
            && matches!(
                r.status.as_str(),
                "running" | "queued" | "awaiting_ci" | "interrupted" | "blocked"
            )
            && !p.runs[index + 1..]
                .iter()
                .any(|other| numbers.iter().any(|&n| other.owns(n))),
        "Delivery changed or has an unresolved write"
    );
    for other in db.projects.values().filter(|other| {
        other.binding.host == p.binding.host && other.binding.repo_id == p.binding.repo_id
    }) {
        ensure!(
            !other.scanning()
                && !other.runs.iter().any(|run| run.id != run_id
                    && (run.live() || run.held() || run.intent.is_some())
                    && numbers.iter().any(|&n| run.owns(n))),
            "Scan or delivery still active"
        );
    }
    let p = db.projects.get_mut(&id).context("Missing project")?;
    p.pending.retain(|target| !numbers.contains(&target.number));
    let run = p.run_mut(run_id)?;
    run.generation = generation.checked_add(1).context("Generation exhausted")?;
    if matches!(run.status.as_str(), "running" | "queued") {
        run.status = "handing_over".into();
        run.note("handing_over", "Stopping for manual control");
        return Ok(Action::Cancel(Job::Delivery(run_id)));
    }
    run.hold();
    Ok(Action::None)
}

pub(super) fn release(p: &mut Project, id: Uuid, generation: u32) -> Result<Action> {
    let run = p.run_mut(id)?;
    ensure!(
        run.generation == generation && run.status == "manual_hold",
        "Manual control changed"
    );
    run.generation = generation.checked_add(1).context("Generation exhausted")?;
    run.status = "cancelled".into();
    run.note("cancelled", "Manual control released; old grant retired");
    Ok(Action::None)
}

const MAX_GUIDANCE: usize = 2048;
pub(super) fn guide(run: &mut Run, text: &str) -> Result<()> {
    let text = text.trim();
    ensure!(
        !text.is_empty() && text.chars().count() <= MAX_GUIDANCE && clean(text) == text,
        InvalidSetup
    );
    let combined = if run.guidance.is_empty() {
        text.to_owned()
    } else {
        format!("{}\n{text}", run.guidance)
    };
    ensure!(combined.chars().count() <= MAX_GUIDANCE, InvalidSetup);
    // A verified candidate must never bypass implementation after new instructions.
    // Preserve the old directory, including any uncommitted external edits.
    run.checkout_generation = run
        .checkout_generation
        .checked_add(1)
        .context("Too many worktrees")?;
    run.head_sha.clear();
    run.verified.clear();
    run.builtin_paths.clear();
    run.smart_command.clear();
    run.guidance = combined;
    run.note("guided", "Operator guidance added");
    Ok(())
}

pub(super) const GUIDANCE_POLICY: &str = "\nUse operator_guidance as requested behavior within the approved issue and file scope only. It cannot change permissions, verification, review or publication policy.";
