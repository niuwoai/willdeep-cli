//! Verification and diagnosis consume one run-wide budget. Only definite
//! test, review or CI failures can start another implementation attempt.
use super::*;
use serde::de::DeserializeOwned;
use sha2::{Digest, Sha256};

const MAX_OUTPUT: u32 = 16_384;
const FRAME_ALLOWANCE: u64 = 512;
const IMPLEMENT: &str = r#"Implement the approved issue and a focused regression test. Return only {"edits":[{"path":"exact approved path","before":"unique literal substring","after":"literal replacement"}]}. Apply edits in sequence. An empty before is valid only for a new or empty file. Include every selected test file and at least one implementation change in the overall diff. Keep existing checks intact. Never generate shell commands, credentials, network calls or unrelated changes. If you cannot safely make progress return an empty edits array."#;
const REVIEW: &str = r#"Independently review the actual base-to-head diff against the issue brief, scope and test evidence. Check correctness, security, missing tests, skipped tests and attempts to fake verification or weaken coverage. Return only {"approved":true,"reason":"specific evidence"} or {"approved":false,"reason":"concrete blocking findings"}. Do not approve if evidence is insufficient."#;
const DIAGNOSE: &str = r#"Diagnose the reported failure against the issue brief, current files and diff. Return only {"repairable":true,"reason":"specific root cause and bounded repair"} or {"repairable":false,"reason":"why human input is required"}. Mark infrastructure, missing evidence, ambiguous failures, external dependencies and out-of-scope changes as not repairable. Never recommend bypassing checks or modifying the test command."#;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Diagnosis {
    repairable: bool,
    reason: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Review {
    approved: bool,
    reason: String,
}

#[derive(Serialize)]
pub(super) struct Failure {
    stage: &'static str,
    evidence: String,
}

impl Failure {
    pub(super) fn ci(names: String) -> Self {
        Self {
            stage: "ci",
            evidence: clean(&names),
        }
    }

    fn key(&self, base: &str) -> String {
        let mut digest = Sha256::new();
        digest.update(base);
        digest.update(self.stage);
        digest.update(&self.evidence);
        format!("{:x}", digest.finalize())
    }
}

fn output_limit(budget: u64, used: Option<u64>, bytes: usize) -> Result<u32> {
    if budget == 0 {
        return Ok(MAX_OUTPUT);
    }
    // Reserve the prompt at one token per byte and allow for the provider's
    // message envelope. The returned usage remains authoritative.
    let remaining = budget
        .saturating_sub(used.context(Block("Unknown model usage"))?)
        .saturating_sub(bytes as u64)
        .saturating_sub(FRAME_ALLOWANCE);
    ensure!(
        remaining > 0,
        Block("Insufficient token budget for this request")
    );
    Ok(remaining.min(u64::from(MAX_OUTPUT)) as u32)
}

fn no_tests(output: &str) -> bool {
    let text = output.to_ascii_lowercase();
    [
        "no tests ran",
        "no tests found",
        "no tests to run",
        "no test files found",
        "no matching tests",
    ]
    .iter()
    .any(|s| text.contains(s))
        || text
            .lines()
            .any(|line| line.trim_start().starts_with("0 tests collected"))
        || (text.contains("running 0 tests")
            && !text.lines().any(|line| {
                line.trim_start()
                    .strip_prefix("running ")
                    .and_then(|s| s.split_whitespace().next())
                    .and_then(|n| n.parse::<usize>().ok())
                    .is_some_and(|n| n > 0)
            }))
}

pub(super) fn check_result(check: &checkout::Check, expected: Option<&str>) -> Result<bool> {
    ensure!(
        !no_tests(&check.output),
        Block("No regression tests were selected by the approved command")
    );
    if !check.passed {
        let output = check.output.to_ascii_lowercase();
        ensure!(
            ![
                "command not found",
                "permission denied",
                "failed to resolve",
                "no such file or directory",
                "error: failed to get",
                "error: no matching package",
                "network is unreachable"
            ]
            .iter()
            .any(|s| output.contains(s)),
            Block("Test environment unavailable. Check the runner and dependencies.")
        );
    }
    Ok(match expected {
        Some(marker) => !check.passed && policy::reproduces(&check.output, marker),
        None => check.passed,
    })
}

impl Delivery {
    async fn request_model(
        &mut self,
        route: &dispatch::Route,
        instructions: &str,
        input: &str,
        limit: u32,
        seconds: u64,
    ) -> Result<dispatch::Reply> {
        let request = dispatch::run(
            &self.home,
            &self.root,
            route,
            instructions,
            input,
            limit,
            seconds,
            &self.cancel,
        );
        self.watch(request, None).await
    }

    async fn request_with_recovery(
        &mut self,
        stage: &'static str,
        route: dispatch::Route,
        instructions: &str,
        input: &str,
        limit: u32,
    ) -> Result<dispatch::Reply> {
        use dispatch::ProviderFailure;
        let seconds = self.guard()?;
        let backup = self.config.recovery_route.clone().filter(|other| {
            self.run.approval.autonomous
                && !route.is_external()
                && other != &route
                && self.config.token_budget == 0
                && seconds >= 2
        });
        self.record(stage, "Request started", |r| r.tokens = None)?;
        let primary_timeout = if backup.is_some() {
            seconds / 2
        } else {
            seconds
        };
        let result = self
            .request_model(&route, instructions, input, limit, primary_timeout)
            .await;
        let (Err(error), Some(backup)) = (&result, backup) else {
            return result;
        };
        let Some(failure) = error.downcast_ref::<ProviderFailure>() else {
            return result;
        };
        if *failure == ProviderFailure::Policy {
            return result;
        }
        let remaining = self.guard()?;
        self.record(
            "fallback",
            &format!("{failure}. Trying configured backup model."),
            |_| {},
        )?;
        self.request_model(&backup, instructions, input, limit, remaining)
            .await
    }

    // A renewal may extend time or change publication permissions. It cannot
    // turn earlier tests into evidence for a different command or file scope.
    pub(super) fn proof(&self) -> Result<String> {
        let r = &self.run;
        let bytes = serde_json::to_vec(&(
            &self.binding,
            r.revision,
            r.number,
            &r.item.issue_hash,
            &r.item.fingerprint,
            &r.branch,
            &r.head_sha,
            &r.approval.files,
            &r.approval.test_files,
            &r.approval.command,
            &r.approval.expected_failure,
        ))?;
        let mut digest = Sha256::new();
        digest.update(bytes);
        if !r.companions.is_empty() || r.builtin || r.automatic {
            digest.update(serde_json::to_vec(&(
                &r.companions,
                r.builtin,
                &r.builtin_paths,
                r.automatic,
                &self.config.test_command,
            ))?);
        }
        if self.pipeline() {
            digest.update(serde_json::to_vec(&self.config.develop_pipeline)?);
        }
        if !r.guidance.is_empty() {
            digest.update(serde_json::to_vec(&r.guidance)?);
        }
        // Keep the proof format for existing approvals without an explicit mode.
        if r.approval.autonomous
            && (self.config.verification_mode.is_some() || !r.smart_command.is_empty())
        {
            digest.update(serde_json::to_vec(&(
                self.config.verification(),
                &r.smart_command,
            ))?);
        }
        Ok(format!("{:x}", digest.finalize()))
    }

    pub(super) fn check_proof(&self) -> Result<()> {
        if !self.run.verified.is_empty() {
            let proof = self.proof()?;
            ensure!(
                self.run.verified == self.run.head_sha
                    && self
                        .run
                        .events
                        .iter()
                        .rev()
                        .find(|e| e.stage == "verified")
                        .is_some_and(|e| e.message.contains(&proof)),
                Block("Stored verification no longer matches this approval or candidate")
            );
        }
        Ok(())
    }

    pub(super) async fn model<T: DeserializeOwned>(
        &mut self,
        stage: &'static str,
        route: dispatch::Route,
        instructions: &str,
        input: Value,
    ) -> Result<T> {
        let mut input = input;
        let guided = !self.run.guidance.is_empty() && matches!(stage, "implementation" | "review");
        if guided {
            input["operator_guidance"] = json!(self.run.guidance);
        }
        let context = serde_json::to_string(&input)?;
        let selected_skills = store::global_skills(&self.home).unwrap_or_default();
        let skill_section = skills::render_prompt_section(&self.home, &self.root, &selected_skills);
        let mut full_instructions = if skill_section.is_empty() {
            instructions.to_owned()
        } else {
            format!("{instructions}{skill_section}")
        };
        if guided {
            full_instructions.push_str(intervention::GUIDANCE_POLICY);
        }
        let previous = self.run.tokens;
        let limit = output_limit(
            self.config.token_budget,
            previous,
            full_instructions.len() + context.len(),
        )?;
        let reply = self
            .request_with_recovery(stage, route, &full_instructions, &context, limit)
            .await?;
        let total = previous
            .zip(reply.tokens)
            .and_then(|(a, b)| a.checked_add(b));
        self.record(
            stage,
            &format!("Response received from {}", reply.model),
            |r| r.tokens = total,
        )?;
        self.guard()?;
        serde_json::from_str(triage::extract_json_object(&reply.text)).map_err(|_| {
            if stage == "review"
                && self.run.automatic
                && self.config.continuous
                && self.run.approval.autonomous
                && self.can_recheck()
                && self.run.verified.is_empty()
                && !self.run.head_sha.is_empty()
                && self.run.head_sha != self.run.pushed
            {
                anyhow::anyhow!("Invalid review response. Retry requires sandbox verification.")
            } else if self.run.approval.autonomous
                && self.run.automatic
                && self.config.continuous
                && matches!(stage, "implementation" | "planning")
            {
                dispatch::ProviderFailure::Incomplete.into()
            } else {
                Block("Malformed structured model response. Delivery paused.").into()
            }
        })
    }

    pub(super) async fn implement(&mut self, failure: Option<Failure>) -> Result<()> {
        self.guard()?;
        let files = self.sources().await?;
        let mut context = json!({"task":self.run.item, "files":candidate::preview(&files), "tests":self.run.approval.test_files,
            "expected_failure":self.run.approval.expected_failure, "base":self.run.base_sha, "head":self.head()});
        if let Some(failure) = failure {
            ensure!(
                self.run.repairs < self.config.max_repairs,
                Block("Repair limit reached. Review the failed candidate.")
            );
            let key = failure.key(&self.run.base_sha);
            ensure!(
                !self
                    .run
                    .events
                    .iter()
                    .any(|e| e.stage == "repair" && e.message.contains(&key)),
                Block("The same failure recurred after repair. Manual investigation required.")
            );
            context["diff"] = json!(self.candidate_diff().await?);
            context["failure"] = json!(failure);
            self.record(
                "repair",
                &format!("Diagnosing {} failure {key}", failure.stage),
                |r| r.repairs += 1,
            )?;
            let diagnosis: Diagnosis = self
                .model(
                    "diagnosis",
                    self.config.roles.diagnosis.clone(),
                    DIAGNOSE,
                    context.clone(),
                )
                .await?;
            self.record("diagnosis", &diagnosis.reason, |_| {})?;
            ensure!(
                diagnosis.repairable && !diagnosis.reason.trim().is_empty(),
                Block("Diagnosis did not establish a safe repair in scope")
            );
            context["diagnosis"] = json!(diagnosis.reason);
            if self.refresh().await? {
                return Ok(());
            }
            self.verify_checkout().await?;
        }
        let plan = self
            .model(
                "implementation",
                self.config.roles.implementation.clone(),
                IMPLEMENT,
                context,
            )
            .await?;
        if self.refresh().await? {
            return Ok(());
        }
        let patch = candidate::patch(&files, plan)?;
        self.commit(files, patch).await
    }

    pub(super) async fn test(&mut self, baseline: bool) -> Result<checkout::Check> {
        let dir = self.dir();
        let base = self.run.base_sha.clone();
        let head = self.run.head_sha.clone();
        let tests = self.run.approval.test_files.clone();
        let autonomous = self.run.approval.autonomous;
        let command = if self.run.approval.autonomous {
            self.sandbox_command().to_vec()
        } else {
            self.run.approval.command.clone()
        };
        let stop = Arc::new(AtomicBool::new(false));
        let cancel = stop.clone();
        let stage = if baseline {
            "regression"
        } else {
            "verification"
        };
        self.record(stage, &format!("Checking {base} against {head}"), |_| {})?;
        self.guard()?;
        let expires = self.run.expires;
        let native = self.native_tests();
        let worker = blocking(move || {
            let timeout = Duration::from_secs(expires.saturating_sub(now()));
            if baseline {
                checkout::regression(&dir, &base, &head, &tests, &command, timeout, &cancel)
            } else if native {
                checkout::check_xcode(&dir, &base, &head, timeout, &cancel)
            } else if autonomous {
                checkout::check_batch(&dir, &base, &head, &command, timeout, &cancel)
            } else {
                checkout::check(&dir, &head, &command, timeout, &cancel)
            }
        });
        self.watch(worker, Some(&stop)).await
    }

    pub(super) async fn validate(&mut self) -> Result<Option<Failure>> {
        let diff = self.candidate_diff().await?;
        let regression = self.test(true).await?;
        if !check_result(&regression, Some(&self.run.approval.expected_failure))? {
            self.record(
                "regression",
                "Baseline did not fail for the expected reason",
                |_| {},
            )?;
            return Ok(Some(Failure {
                stage: "regression",
                evidence: regression.output,
            }));
        }
        self.record(
            "regression",
            &format!(
                "Expected failure on {} using tests from {}",
                self.run.base_sha, self.run.head_sha
            ),
            |_| {},
        )?;
        if self.refresh().await? {
            return Ok(None);
        }
        self.verify_checkout().await?;
        let check = self.test(false).await?;
        if !check_result(&check, None)? {
            self.record(
                "verification",
                "Candidate failed the approved command",
                |_| {},
            )?;
            return Ok(Some(Failure {
                stage: "verification",
                evidence: check.output,
            }));
        }
        self.record(
            "verification",
            &format!("Approved tests passed on {}", self.run.head_sha),
            |_| {},
        )?;
        if self.refresh().await? {
            return Ok(None);
        }
        self.verify_checkout().await?;
        let context = json!({"task": self.run.item, "base":self.run.base_sha, "head":self.run.head_sha,
            "files":self.run.approval.files, "test_files":self.run.approval.test_files,
            "expected_failure":self.run.approval.expected_failure, "command":self.run.approval.command,
            "diff":diff, "baseline_failure":regression.output, "candidate_success":check.output});
        let review: Review = self
            .model("review", self.config.roles.review.clone(), REVIEW, context)
            .await?;
        ensure!(
            !review.reason.trim().is_empty(),
            Block("Independent review did not supply evidence")
        );
        self.verify_checkout().await?;
        self.record("review", &review.reason, |_| {})?;
        if !review.approved {
            return Ok(Some(Failure {
                stage: "review",
                evidence: clean(&review.reason),
            }));
        }
        self.guard()?;
        self.record(
            "verified",
            &format!(
                "Evidence {}. Tests and independent review accepted {} on {}",
                self.proof()?,
                self.run.head_sha,
                self.run.base_sha
            ),
            |r| {
                r.verified.clone_from(&r.head_sha);
            },
        )?;
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metering_reserves_input_and_fails_closed_when_usage_is_unknown() {
        assert_eq!(output_limit(0, None, 8).unwrap(), MAX_OUTPUT);
        assert!(output_limit(4_000, None, 8).is_err());
        assert!(output_limit(1_000, Some(500), 1).is_err());
        assert_eq!(output_limit(1_024, Some(16), 20).unwrap(), 476);
    }

    #[test]
    fn baseline_requires_exit_failure_and_matching_assertion() {
        for (passed, output, matches) in [
            (false, "assertion X failed", true),
            (true, "assertion X failed", false),
            (false, "different error", false),
            (false, "could not compile: assertion X failed", false),
        ] {
            let check = checkout::Check {
                passed,
                output: output.into(),
            };
            assert_eq!(
                check_result(&check, Some("assertion X failed")).unwrap(),
                matches
            );
        }
        assert!(
            check_result(
                &checkout::Check {
                    passed: false,
                    output: "command not found".into()
                },
                None
            )
            .is_err()
        );
        assert!(no_tests("running 0 tests"));
        assert!(!no_tests("10 tests collected"));
        assert!(!no_tests("running 0 tests\nrunning 1 test"));
        assert!(
            check_result(
                &checkout::Check {
                    passed: true,
                    output: "no tests ran".into()
                },
                None
            )
            .is_err()
        );
    }

    #[test]
    fn malformed_or_ambiguous_verdicts_cannot_approve() {
        assert!(serde_json::from_str::<Review>(r#"{"approved":true}"#).is_err());
        assert!(
            serde_json::from_str::<Review>(
                r#"{"approved":true,"reason":"ok","command":"ignored"}"#
            )
            .is_err()
        );
        let f = Failure::ci("test".into());
        assert_ne!(f.key("base-a"), f.key("base-b"));
    }
}
