//! A delivery is a sequence of durable checkpoints. Network requests, model
//! calls and checkout operations always run outside the ledger transaction.
use super::*;
use policy::VerificationMode;
use std::future::Future;

mod autonomous;
mod builtin;
mod candidate;
mod evidence;
mod remote;
mod scope;
mod verification;

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
struct Block(&'static str);

struct Delivery {
    home: PathBuf,
    project: Uuid,
    root: PathBuf,
    config: Config,
    binding: Binding,
    run: Run,
    access: Access,
    cancel: Arc<AtomicBool>,
}

pub(super) fn preflight(approval: &Approval) -> Result<()> {
    approval.validate()?;
    if approval.autonomous {
        return Ok(());
    }
    candidate::scope(approval)?;
    ensure!(
        checkout::verification_programs().contains(&approval.command[0].as_str()),
        Block("This test runner is unavailable in the local sandbox")
    );
    Ok(())
}

pub(super) async fn run(
    home: &Path,
    id: Uuid,
    run_id: Uuid,
    access: Access,
    cancel: Arc<AtomicBool>,
) -> Result<()> {
    let (root, config, mut binding, run) = store::transaction(home, false, |db| {
        let p = db.projects.get_mut(&id).context("Unknown project")?;
        let run = p.run_mut(run_id)?.clone();
        Ok((p.root.clone(), p.config.clone(), p.binding.clone(), run))
    })?;
    binding.base_sha.clone_from(&run.base_sha);
    let mut task = Delivery {
        home: home.canonicalize()?,
        project: id,
        root,
        config,
        binding,
        run,
        access,
        cancel,
    };
    match task.execute().boxed().await {
        Err(e)
            if task.run.intent.is_none()
                && e.is::<dispatch::ProviderFailure>()
                && (task.config.token_budget > 0
                    || matches!(
                        e.downcast_ref::<dispatch::ProviderFailure>(),
                        Some(
                            dispatch::ProviderFailure::Access
                                | dispatch::ProviderFailure::Setup
                                | dispatch::ProviderFailure::Policy
                        )
                    )) =>
        {
            task.finish("blocked", &e.to_string())
        }
        // An outstanding write must remain resumable for read-back. The outer
        // job finalizer records it as interrupted without clearing its intent.
        Err(e) if e.is::<Block>() && task.run.intent.is_none() => {
            task.finish("blocked", &e.to_string())
        }
        result => result,
    }
}

impl Delivery {
    // Always update the live record. In particular, a receipt must never
    // restore a pre-cancellation status or overwrite a renewed approval.
    fn ledger<T>(&self, write: bool, f: impl FnOnce(&mut Run) -> T) -> Result<T> {
        store::transaction(&self.home, write, |db| {
            let p = db
                .projects
                .get_mut(&self.project)
                .context("Unknown project")?;
            ensure!(
                p.root == self.root
                    && store::same_repo(&p.binding, &self.binding)
                    && p.config.revision == self.run.revision,
                "Delivery policy or workspace changed"
            );
            let live = p.run_mut(self.run.id)?;
            ensure!(
                live.status == "running"
                    && live.revision == self.run.revision
                    && live.expires == self.run.expires
                    && live.number == self.run.number
                    && !live.merged
                    && live.builtin_paths == self.run.builtin_paths
                    && live.smart_command == self.run.smart_command
                    && live.builtin == self.run.builtin
                    && live.automatic == self.run.automatic
                    && live.targeted == self.run.targeted
                    && serde_json::to_vec(&live.companions)?
                        == serde_json::to_vec(&self.run.companions)?
                    && live.item.fingerprint == self.run.item.fingerprint
                    && live.item.issue_hash == self.run.item.issue_hash
                    && live.branch == self.run.branch
                    && live.generation == self.run.generation
                    && live.checkout_generation == self.run.checkout_generation
                    && live.base_sha == self.run.base_sha
                    && live.head_sha == self.run.head_sha
                    && live.pushed == self.run.pushed
                    && live.pr == self.run.pr
                    && live.verified == self.run.verified
                    && live.intent == self.run.intent
                    && live.tokens == self.run.tokens
                    && live.repairs == self.run.repairs
                    && serde_json::to_vec(&live.approval)?
                        == serde_json::to_vec(&self.run.approval)?,
                "Delivery stopped or approval changed"
            );
            let value = f(live);
            if live.merged {
                // Re-plan the rest against the merge commit, never stale briefs.
                let targeted = live.targeted;
                p.after_merge(targeted);
            }
            Ok(value)
        })
    }

    fn record(&mut self, stage: &str, message: &str, change: impl FnOnce(&mut Run)) -> Result<()> {
        self.run = self.ledger(true, |r| {
            change(r);
            r.note(stage, message);
            r.clone()
        })?;
        Ok(())
    }

    fn finish(&mut self, status: &str, message: &str) -> Result<()> {
        if status != "blocked" {
            self.guard()?;
        }
        self.record(status, message, |r| r.status = status.into())
    }

    fn active(&self) -> Result<u64> {
        ensure!(!self.cancel.load(Ordering::Acquire), "Delivery cancelled");
        ensure!((self.access)()?, Block("Workspace is now read-only"));
        self.ledger(false, |_| ())?;
        let seconds = self.run.expires.saturating_sub(now());
        ensure!(seconds > 0, Block("Delivery approval expired"));
        Ok(seconds)
    }

    fn guard(&self) -> Result<u64> {
        let seconds = self.active()?;
        let budget = self.config.token_budget;
        ensure!(
            budget == 0 || self.run.tokens.is_some_and(|n| n < budget),
            Block("Delivery token budget exhausted or usage unknown")
        );
        Ok(seconds)
    }

    async fn remote<T>(&self, request: impl Future<Output = Result<T>> + Send) -> Result<T> {
        self.guard()?;
        self.watch(request, None).await
    }

    // While inference is in flight, the ledger deliberately has unknown token
    // usage. Recheck revocation and expiry independently of that reservation.
    async fn watch<T>(
        &self,
        request: impl Future<Output = Result<T>> + Send,
        worker: Option<&AtomicBool>,
    ) -> Result<T> {
        const RECHECK: Duration = Duration::from_millis(500);
        tokio::pin!(request);
        loop {
            tokio::select! {
                result = &mut request => return result,
                () = tokio::time::sleep(RECHECK) => {
                    if let Err(error) = self.active() {
                        if let Some(stop) = worker {
                            stop.store(true, Ordering::Release);
                            // A blocking task outlives a dropped JoinHandle. Keep
                            // the execution slot until the test runner has exited.
                            let _ = request.await;
                        }
                        return Err(error);
                    }
                }
            }
        }
    }

    fn dir(&self) -> PathBuf {
        self.home
            .join("runtime/automations/worktrees")
            .join(format!("{}-{}", self.run.id, self.run.checkout_generation))
    }

    fn local_branch(&self) -> String {
        self.run.local_branch()
    }

    fn head(&self) -> &str {
        if self.run.head_sha.is_empty() {
            &self.run.base_sha
        } else {
            &self.run.head_sha
        }
    }

    async fn execute(&mut self) -> Result<()> {
        if self.run.approval.autonomous {
            return self.execute_autonomous().await;
        }
        self.guard()?;
        self.config.validate(true)?;
        preflight(&self.run.approval)?;
        self.check_proof()?;
        ensure!(
            self.run.number == self.run.item.issue.number
                && self.run.number > 0
                && !self.run.item.issue.blocked
                && self.run.branch
                    == format!(
                        "willdeep/issue-{}-{}",
                        self.run.number,
                        self.run.id.simple()
                    )
                && self.run.branch != self.binding.branch
                && self.run.branch != self.binding.default_branch,
            Block("Issue or delivery branch does not match approval")
        );

        let mut query_ci = self.run.stage == "check_ci";
        ensure!(
            !query_ci
                || (self.run.pr.is_some()
                    && self.run.intent.is_none()
                    && !self.run.head_sha.is_empty()
                    && self.run.head_sha == self.run.pushed
                    && self.run.verified == self.run.head_sha),
            Block("CI requires an already confirmed PR and verified head")
        );
        let mut failure = None;
        loop {
            // Reconcile before doing new work, including on explicit resume.
            if self.refresh().boxed().await? {
                failure = None;
                query_ci = false;
            }
            self.prepare().await?;
            if self.run.head_sha.is_empty() || failure.is_some() {
                self.implement(failure.take()).await?;
                continue;
            }
            if self.run.verified != self.run.head_sha {
                failure = self.validate().await?;
                continue;
            }
            if !self.run.approval.allow_push {
                return self.finish(
                    "completed",
                    "Verified local commit retained. Push was not approved.",
                );
            }
            if self.run.pushed != self.run.head_sha {
                self.push().await?;
                continue;
            }
            if !self.run.approval.allow_pr {
                return self.finish(
                    "completed",
                    "Verified branch pushed. PR creation was not approved.",
                );
            }
            if self.run.pr.is_none() {
                self.open_pr().await?;
                continue;
            }
            if !query_ci {
                return self.finish(
                    "awaiting_ci",
                    "PR confirmed. Check CI to inspect this commit.",
                );
            }
            query_ci = false;
            let checks = self.check_ci().await?;
            if self.refresh().boxed().await? {
                continue;
            }
            match checks {
                github::Checks::Passed => {
                    self.verify_checkout().await?;
                    return self.finish(
                        "completed",
                        "All reported CI checks passed on the verified PR head.",
                    );
                }
                github::Checks::Missing => {
                    return self.finish(
                        "awaiting_ci",
                        "CI checks are missing, skipped or inconclusive.",
                    );
                }
                github::Checks::Pending => {
                    return self.finish("awaiting_ci", "CI checks are still pending.");
                }
                github::Checks::Failed(names) => {
                    self.record(
                        "ci",
                        &format!("Checks failed on {}. {names}", self.run.head_sha),
                        |_| {},
                    )?;
                    failure = Some(evidence::Failure::ci(names));
                }
            }
        }
    }
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    // Never detach a test worker on cancellation. The checkout runner owns
    // both the process group and the machine-wide verification lock.
    tokio::task::spawn_blocking(f)
        .await
        .context("Delivery worker stopped unexpectedly")?
}
