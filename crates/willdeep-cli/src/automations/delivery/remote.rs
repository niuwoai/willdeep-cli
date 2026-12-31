//! The two outbound writes each have an intent and an independently checked
//! receipt. Absence of a receipt after interruption is never permission to retry.
use super::*;
use github::PullRequest;

const PUSH: &str = "push";
const PR: &str = "pr";
const MAX_BASE_SHIFTS: usize = 4;

fn expected_head<'a>(
    intent: Option<&str>,
    pushed: &'a str,
    head: &'a str,
) -> Result<Option<&'a str>> {
    match intent {
        Some(PUSH) if !head.is_empty() => Ok(Some(head)),
        Some(PR) if !head.is_empty() && pushed == head => Ok(Some(head)),
        None => Ok((!pushed.is_empty()).then_some(pushed)),
        _ => bail!(Block("Invalid remote intent. Reconcile this run manually.")),
    }
}

fn confirm_receipt(
    intent: Option<&str>,
    expected: Option<&str>,
    actual: Option<&str>,
    pr: Option<u64>,
    found: Option<u64>,
) -> Result<()> {
    ensure!(
        expected == actual,
        Block("Remote branch differs from the expected commit. Reconcile before continuing.")
    );
    if intent == Some(PR) {
        ensure!(
            pr.is_none() && found.is_some(),
            Block("PR creation remains unconfirmed. Check the source branch manually.")
        );
    } else {
        ensure!(
            found == pr,
            Block("An unrelated PR exists or the recorded PR changed.")
        );
    }
    Ok(())
}

impl Delivery {
    async fn reconcile(&mut self, current: &Binding) -> Result<()> {
        let r = &self.run;
        ensure!(
            r.approval.allow_pr || (r.pr.is_none() && r.intent.as_deref() != Some(PR)),
            Block("PR permission no longer matches this run")
        );
        if !r.approval.allow_push {
            ensure!(
                r.pushed.is_empty() && r.intent.is_none(),
                Block("Push approval is missing for a previous write")
            );
            return Ok(());
        }
        ensure!(
            r.intent.is_none() || r.verified == r.head_sha,
            Block("Pending remote write lacks verified evidence")
        );
        let expected = expected_head(r.intent.as_deref(), &r.pushed, &r.head_sha)?;
        let actual = self
            .remote(github::get_remote_head(&self.root, current, &r.branch))
            .await?;
        let found = self
            .remote(github::find_pr(
                &self.root,
                current,
                &r.branch,
                expected.unwrap_or(&current.base_sha),
            ))
            .await
            .context(Block(
                "Unable to confirm a unique, unchanged PR on the delivery branch",
            ))?;
        confirm_receipt(
            r.intent.as_deref(),
            expected,
            actual.as_deref(),
            r.pr,
            found.as_ref().map(|p| p.number),
        )?;
        match r.intent.as_deref() {
            Some(PUSH) => self.pushed(),
            Some(PR) => self.published(found.context("Missing confirmed PR")?),
            _ => Ok(()),
        }
    }

    async fn current_binding(&self) -> Result<Binding> {
        let b = &self.binding;
        let current = self
            .remote(github::bind(&self.root, &b.remote, &b.branch))
            .await?;
        ensure!(
            store::same_repo(b, &current),
            Block("GitHub account, repository or target changed. Renew approval.")
        );
        Ok(current)
    }

    async fn check_issue(&self, current: &Binding) -> Result<()> {
        for approved in self.run.items() {
            let item = self
                .remote(github::issue(&self.root, current, approved.issue.number))
                .await?;
            ensure!(
                item.number == approved.issue.number
                    && item.fingerprint == approved.issue_hash
                    && (!self.run.automatic || self.config.accepts(&item))
                    && !item.blocked_except(self.run.pr),
                Block(
                    "The issue changed, closed or was claimed by another writer. Review it again."
                )
            );
        }
        Ok(())
    }

    /// True means all in-memory failure reports also belong to an obsolete base.
    pub(super) async fn refresh(&mut self) -> Result<bool> {
        let current = self.current_binding().await?;
        self.reconcile(&current).boxed().await?;
        self.check_issue(&current).boxed().await?;
        if current.base_sha == self.run.base_sha {
            return Ok(false);
        }
        self.guard()?;
        self.record(
            "drift",
            &format!(
                "Target advanced to {}. Previous verification invalidated.",
                current.base_sha
            ),
            |r| r.verified.clear(),
        )?;
        ensure!(
            self.run
                .events
                .iter()
                .filter(|e| e.stage == "drift")
                .count()
                <= MAX_BASE_SHIFTS,
            Block("The base keeps changing. Wait for a stable target and renew approval.")
        );
        ensure!(
            !self.run.approval.autonomous,
            Block("Target changed during autonomous repair. Scan and review the new base.")
        );
        let old = self.run.base_sha.clone();
        let new = current.clone();
        let scope = self.run.approval.files.clone();
        let root = self.root.clone();
        let mode = self.config.approval;
        ensure!(
            mode != policy::Mode::Strict,
            Block("Strict approval requires confirmation of the new base")
        );
        let safe = blocking(move || {
            checkout::inspect(&root, &new.remote, &new.branch, &old, &new.base_sha, &scope)
        })
        .await
        .context(Block(
            "Cannot establish the relationship between the old and new base",
        ))?;
        let forward = safe
            || candidate::fast_forward(&self.root, &self.run.base_sha, &current.base_sha).await?;
        let action = policy::drift(mode, safe, forward, !self.run.pushed.is_empty());
        let mut head = self.run.head_sha.clone();
        let mut generation = self.run.checkout_generation;
        match action {
            policy::Drift::Reapprove => bail!(Block("Target changes require a new approval")),
            policy::Drift::Restart => {
                generation = generation
                    .checked_add(1)
                    .context("Invalid delivery generation")?;
                head.clear();
            }
            policy::Drift::Recheck => {
                let dir = self.dir();
                if !head.is_empty() || dir.try_exists()? {
                    self.verify_checkout().await?;
                    let old = self.run.base_sha.clone();
                    let new = current.clone();
                    let scope = self.run.approval.files.clone();
                    self.guard()?;
                    let integrated = blocking(move || {
                        checkout::advance(
                            &dir,
                            &new.remote,
                            &new.branch,
                            &old,
                            &new.base_sha,
                            &scope,
                        )
                    })
                    .await?
                    .context(Block("The new base no longer permits safe integration"))?;
                    if !head.is_empty() {
                        head = integrated;
                    } else {
                        ensure!(
                            integrated == current.base_sha,
                            Block("Unexpected changes before implementation")
                        );
                    }
                }
            }
        }
        self.record(
            "base",
            &format!("Adopted {}. Rechecking tests and review.", current.base_sha),
            |r| {
                r.base_sha.clone_from(&current.base_sha);
                r.checkout_generation = generation;
                r.head_sha = head;
            },
        )?;
        self.binding = current;
        Ok(true)
    }

    fn pushed(&mut self) -> Result<()> {
        self.record(
            "pushed",
            &format!("Remote branch confirmed at {}", self.run.head_sha),
            |r| {
                r.pushed.clone_from(&r.head_sha);
                r.intent = None;
            },
        )
    }

    fn published(&mut self, pr: PullRequest) -> Result<()> {
        self.record(
            "published",
            &format!("PR #{} confirmed at {}", pr.number, self.run.head_sha),
            |r| {
                r.pr = Some(pr.number);
                r.pr_url = pr.url;
                r.intent = None;
            },
        )
    }

    async fn authorize_write(&mut self, action: &'static str) -> Result<()> {
        let r = &self.run;
        ensure!(
            r.approval.allow_push
                && r.approval.exclusive_writer
                && r.intent.is_none()
                && !r.head_sha.is_empty()
                && r.verified == r.head_sha
                && match action {
                    PUSH => r.pushed != r.head_sha,
                    PR => r.approval.allow_pr && r.pr.is_none() && r.head_sha == r.pushed,
                    _ => false,
                },
            Block("Remote action lacks explicit approval or current verification")
        );
        self.verify_checkout().await?;
        self.guard()?;
        self.record(
            action,
            &format!("Recording {action} intent for {}", self.run.head_sha),
            |r| r.intent = Some(action.into()),
        )
    }

    pub(super) async fn push(&mut self) -> Result<()> {
        self.authorize_write(PUSH).await?;
        let r = &self.run;
        self.remote(github::push(
            &self.root,
            &self.binding,
            &r.branch,
            &r.head_sha,
            (!r.pushed.is_empty()).then_some(r.pushed.as_str()),
            &r.item.issue_hash,
            r.pr,
        ))
        .await?;
        self.pushed()
    }

    pub(super) async fn open_pr(&mut self) -> Result<()> {
        self.authorize_write(PR).await?;
        let r = &self.run;
        let title = format!("Regression fix for {}", r.references());
        // Do not copy issue markdown, check output, command arguments or model
        // text into a public write. The adapter supplies only the approved issue links.
        let body = if r.approval.autonomous {
            let checks = match self.config.verification() {
                VerificationMode::CiOnly => "Local tests deferred to GitHub CI.",
                VerificationMode::Skip => "Tests skipped by policy. Manual merge required.",
                VerificationMode::Smart if self.native_tests() => {
                    "Release metadata and native XCTest passed."
                }
                VerificationMode::Smart if !r.builtin => {
                    "The implementation executor reported passing tests."
                }
                _ => "The host sandbox reported passing tests.",
            };
            format!(
                "Candidate change for issue #{} against `{}`.\n\n\
                - {checks}\n\
                - Independent review accepted `{}`. The host did not replay a baseline regression.\n\n\
                Verify CI before merging.",
                r.number, r.base_sha, r.head_sha
            )
        } else {
            format!(
                "Restores the behavior requested in issue #{}.\n\n\
            - Replayed the approved regression against `{}` and observed the expected failure.\n\
            - The same test command passed on `{}`.\n\
            - Independent review accepted the diff.\n\n\
            CI and merge status are tracked separately. No release was requested.",
                r.number, r.base_sha, r.head_sha
            )
        };
        let pr = self
            .remote(github::publish(&self.root, &self.binding, r, &title, &body))
            .await?;
        self.published(pr)
    }

    fn merge_permission(&self) -> Result<u64> {
        let r = &self.run;
        self.check_proof()?;
        ensure!(
            self.config.auto_merge
                && self.config.verification() != VerificationMode::Skip
                && self.config.continuous
                && self.config.enabled
                && r.automatic
                && r.approval.autonomous
                && r.approval.allow_pr
                && r.approval.allow_push
                && r.approval.exclusive_writer
                && !r.head_sha.is_empty()
                && r.verified == r.head_sha
                && r.pushed == r.head_sha,
            Block("Missing automatic merge permission or evidence")
        );
        r.pr.context("Missing PR")
    }

    pub(super) async fn merge_verified(&mut self) -> Result<()> {
        let pr = self.merge_permission()?;
        ensure!(
            self.run.intent.is_none(),
            Block("Pending write must be reconciled")
        );
        if !self
            .remote(github::merge_ready(
                &self.root,
                &self.binding,
                pr,
                &self.run.branch,
                &self.run.head_sha,
                &self.run.numbers(),
            ))
            .await?
        {
            return self.finish(
                "awaiting_ci",
                "Waiting for GitHub branch protection and merge checks",
            );
        }
        self.check_issue(&self.binding).await?;
        self.guard()?;
        self.record("merge", "Requesting merge of the verified PR head", |r| {
            r.intent = Some("merge".into())
        })?;
        self.remote(github::merge(
            &self.root,
            &self.binding,
            pr,
            &self.run.head_sha,
        ))
        .await?;
        self.confirm_merge().await
    }

    pub(super) async fn confirm_merge(&mut self) -> Result<()> {
        let pr = self.merge_permission()?;
        let binding = self.current_binding().await?;
        self.remote(github::confirm_merge(
            &self.root,
            &binding,
            pr,
            &self.run.branch,
            &self.run.head_sha,
        ))
        .await?;
        self.record(
            "completed",
            "Merge confirmed for the verified candidate",
            |r| {
                r.merged = true;
                r.merged_into = Some(binding);
                r.intent = None;
                r.status = "completed".into();
            },
        )
    }

    pub(super) async fn check_ci(&self) -> Result<github::Checks> {
        let pr = self.run.pr.context("Missing PR for CI query")?;
        self.remote(github::checks(
            &self.root,
            &self.binding,
            pr,
            &self.run.branch,
            &self.run.head_sha,
        ))
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_push_can_only_be_adopted_at_the_exact_new_commit() {
        let expected = expected_head(Some(PUSH), "old", "new").unwrap();
        for remote in [None, Some("old"), Some("someone-else")] {
            assert!(confirm_receipt(Some(PUSH), expected, remote, None, None).is_err());
        }
        assert!(confirm_receipt(Some(PUSH), expected, Some("new"), Some(7), Some(7)).is_ok());
        assert!(expected_head(Some("unexpected"), "old", "new").is_err());
    }

    #[test]
    fn a_missing_or_unowned_pr_never_permits_replay() {
        let head = Some("confirmed");
        assert!(expected_head(Some(PR), "old", "new").is_err());
        assert!(confirm_receipt(Some(PR), head, head, None, None).is_err());
        assert!(confirm_receipt(Some(PR), head, head, None, Some(1)).is_ok());
        assert!(confirm_receipt(None, head, head, None, Some(1)).is_err());
        assert!(confirm_receipt(None, head, head, Some(1), Some(2)).is_err());
        assert!(confirm_receipt(None, None, head, None, None).is_err());
    }
}
