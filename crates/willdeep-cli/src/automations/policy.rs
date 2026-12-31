//! Policy changes never silently expand an existing grant.
use super::*;
use dispatch::Route;

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub(super) enum DevelopPipeline {
    #[default]
    Off,
    Standard,
    Xcode,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub(super) enum DeliveryTarget {
    #[default]
    Local,
    Push,
    Pr,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum VerificationMode {
    Smart,
    Custom,
    CiOnly,
    Skip,
}

impl VerificationMode {
    pub fn local(self) -> bool {
        matches!(self, Self::Smart | Self::Custom)
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum Mode {
    Strict,
    Smart,
    Autonomous,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Roles {
    pub triage: Route,
    pub implementation: Route,
    pub review: Route,
    pub diagnosis: Route,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Config {
    pub revision: u64,
    pub enabled: bool,
    pub interval_minutes: u32,
    pub remote: String,
    pub branch: String,
    pub approval: Mode,
    pub max_repairs: u32,
    pub timeout_secs: u64,
    pub token_budget: u64,
    pub allow_external: bool,
    pub roles: Roles,
    pub page_size: u32,
    #[serde(default)]
    pub auto_comment: bool,
    #[serde(default)]
    pub auto_deliver: bool,
    #[serde(default)]
    pub delivery_target: DeliveryTarget,
    #[serde(default)]
    pub continuous: bool,
    #[serde(default)]
    pub auto_merge: bool,
    #[serde(default = "one")]
    pub batch_size: usize,
    #[serde(default)]
    pub builtin_fallback: bool,
    #[serde(default)]
    pub fallback_route: Route,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovery_route: Option<Route>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification_mode: Option<VerificationMode>,
    #[serde(default)]
    pub test_command: Vec<String>,
    #[serde(default = "external_timeout")]
    pub executor_timeout_secs: u64,
    #[serde(default)]
    pub issue_scope: IssueScope,
    #[serde(default)]
    pub develop_pipeline: DevelopPipeline,
}
fn one() -> usize {
    1
}
fn external_timeout() -> u64 {
    600
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum IssueScope {
    #[default]
    All,
    Members,
    Label,
}

impl Config {
    pub fn accepts(&self, issue: &github::Issue) -> bool {
        match self.issue_scope {
            IssueScope::All => true,
            IssueScope::Members => issue.member,
            IssueScope::Label => issue
                .labels
                .iter()
                .any(|l| l.eq_ignore_ascii_case("willdeep-auto")),
        }
    }

    // Old projects with a saved command must keep running that exact command.
    pub fn verification(&self) -> VerificationMode {
        self.verification_mode
            .unwrap_or(if self.test_command.is_empty() {
                VerificationMode::Smart
            } else {
                VerificationMode::Custom
            })
    }

    pub fn validate_delivery(&self, approval: &Approval) -> Result<()> {
        ensure!(
            self.verification() != VerificationMode::CiOnly || approval.allow_pr,
            "CI-only verification requires PR authorization"
        );
        Ok(())
    }

    pub fn external_timeout(&self, remaining: u64) -> u64 {
        if self.builtin_fallback {
            self.executor_timeout_secs.min((remaining / 2).max(1))
        } else {
            remaining
        }
    }

    pub fn validate(&self, writable: bool) -> Result<()> {
        ensure!(
            (15..=10080).contains(&self.interval_minutes)
                && (1..=30).contains(&self.page_size)
                && self.max_repairs <= 6
                && (30..=86400).contains(&self.timeout_secs),
            "Invalid interval, page size, repair limit or timeout"
        );
        ensure!(
            self.remote.len() <= 255
                && self.branch.len() <= 255
                && clean(&self.remote) == self.remote
                && clean(&self.branch) == self.branch,
            "Invalid repository settings"
        );
        ensure!(
            writable || !(self.auto_comment || self.auto_deliver),
            "Automatic actions require a writable workspace"
        );
        ensure!(
            (1..=3).contains(&self.batch_size)
                && (10..=86400).contains(&self.executor_timeout_secs),
            "Invalid batch size or executor timeout"
        );
        ensure!(
            !self.continuous || (self.enabled && self.auto_deliver),
            "Continuous delivery requires scheduled scans and auto delivery"
        );
        let verification = self.verification();
        if self.develop_pipeline != DevelopPipeline::Off {
            ensure!(
                self.branch == "develop"
                    && self.issue_scope == IssueScope::Label
                    && self.auto_merge
                    && self.auto_deliver
                    && !self.roles.implementation.is_external()
                    && verification.local(),
                "Develop delivery requires label scope, built-in implementation, tests and automatic merge"
            );
            ensure!(
                self.develop_pipeline != DevelopPipeline::Xcode
                    || (cfg!(target_os = "macos") && verification == VerificationMode::Smart),
                "Native XCTest requires macOS and smart verification"
            );
        }
        ensure!(
            verification != VerificationMode::CiOnly || self.delivery_target == DeliveryTarget::Pr,
            "CI-only verification requires PR delivery"
        );
        ensure!(
            verification != VerificationMode::Skip || !self.auto_merge,
            "Skipped tests cannot authorize automatic merge"
        );
        if verification == VerificationMode::Custom {
            checkout::Runner::parse(&self.test_command)?;
            ensure!(
                checkout::verification_programs().contains(&self.test_command[0].as_str()),
                "Unsupported verification runner"
            );
        } else {
            ensure!(
                self.test_command.is_empty(),
                "Only custom verification accepts a test command"
            );
        }
        ensure!(
            !self.builtin_fallback || writable,
            "Read-only workspace cannot enable fallback"
        );
        ensure!(
            !self.auto_merge || (self.continuous && self.delivery_target == DeliveryTarget::Pr),
            "Automatic merge requires continuous PR delivery"
        );
        self.fallback_route.validate()?;
        if let Some(route) = &self.recovery_route {
            route.validate()?;
            ensure!(
                writable && !route.is_external() && self.token_budget == 0,
                "Backup requires a writable workspace, built-in route and no hard token budget"
            );
        }
        ensure!(
            !self.fallback_route.is_external(),
            "Fallback must use a built-in provider"
        );
        self.roles.triage.validate()?;
        ensure!(
            self.roles.triage.executor == "builtin"
                || (self.allow_external && self.token_budget == 0),
            "External triage routing requires explicit permission and no hard token budget"
        );
        for r in [
            &self.roles.implementation,
            &self.roles.review,
            &self.roles.diagnosis,
        ] {
            r.validate()?;
            ensure!(
                r.executor == "builtin"
                    || (self.allow_external && writable && self.token_budget == 0),
                "External routing requires a writable project, explicit permission and no hard token budget"
            );
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Approval {
    #[serde(default)]
    pub autonomous: bool,
    #[serde(default)]
    pub files: Vec<String>,
    #[serde(default)]
    pub command: Vec<String>,
    #[serde(default)]
    pub test_files: Vec<String>,
    #[serde(default)]
    pub expected_failure: String,
    pub allow_push: bool,
    pub allow_pr: bool,
    pub exclusive_writer: bool,
}
pub(super) fn safe_path(file: &str) -> bool {
    !file.is_empty()
        && file.len() <= 512
        && !file.contains(['\\', ':'])
        && !file.chars().any(char::is_control)
        && file.split('/').all(|p| {
            !p.is_empty()
                && !p.starts_with('.')
                && !p.ends_with([' ', '.'])
                && !matches!(
                    p.to_ascii_lowercase().as_str(),
                    "id_rsa"
                        | "id_ed25519"
                        | "credentials"
                        | "credentials.json"
                        | "secrets.json"
                        | "secrets.toml"
                )
        })
        && ![".key", ".pem", ".p12", ".pfx"]
            .iter()
            .any(|e| file.to_ascii_lowercase().ends_with(e))
}
impl Approval {
    pub fn autonomous_for(target: DeliveryTarget) -> Self {
        let allow_push = matches!(target, DeliveryTarget::Push | DeliveryTarget::Pr);
        let allow_pr = matches!(target, DeliveryTarget::Pr);
        Self {
            autonomous: true,
            files: vec![],
            command: vec![],
            test_files: vec![],
            expected_failure: String::new(),
            allow_push,
            allow_pr,
            exclusive_writer: allow_push,
        }
    }

    pub fn validate(&self) -> Result<()> {
        ensure!(
            !self.allow_pr || self.allow_push,
            "Creating a PR requires authorized push"
        );
        ensure!(
            !self.allow_push || self.exclusive_writer,
            "Confirm that the old writer has stopped and drained its queue"
        );
        if self.autonomous {
            ensure!(
                self.files.is_empty()
                    && self.test_files.is_empty()
                    && self.command.is_empty()
                    && self.expected_failure.is_empty(),
                "Autonomous repair cannot accept manual scope or commands"
            );
            return Ok(());
        }
        ensure!(
            (1..=16).contains(&self.files.len())
                && self.files.iter().all(|s| safe_path(s))
                && self
                    .files
                    .iter()
                    .collect::<std::collections::HashSet<_>>()
                    .len()
                    == self.files.len(),
            "Provide 1–16 unique relative file names, without hidden paths or credentials"
        );
        ensure!(
            !self.test_files.is_empty()
                && self.test_files.iter().all(|s| self.files.contains(s))
                && self
                    .test_files
                    .iter()
                    .collect::<std::collections::HashSet<_>>()
                    .len()
                    == self.test_files.len()
                && self.test_files.len() < self.files.len(),
            "Select regression tests and implementation files separately"
        );
        ensure!(
            (1..=64).contains(&self.command.len())
                && !self.command[0].trim().is_empty()
                && self
                    .command
                    .iter()
                    .all(|s| s.len() <= 1024 && !s.chars().any(char::is_control) && clean(s) == *s),
            "A bounded test command without credentials is required"
        );
        let joined = self.command.join(" ");
        ensure!(
            willdeep_core::judge::redact_credentials_preserving_layout(&joined) == joined,
            "Do not include credentials in test commands"
        );
        checkout::Runner::parse(&self.command)?;
        ensure!(
            (3..=256).contains(&self.expected_failure.trim().len())
                && !self.expected_failure.contains(['\r', '\n'])
                && clean(&self.expected_failure) == self.expected_failure,
            "Expected regression failure must be a specific single line without secrets"
        );
        Ok(())
    }
}
#[derive(Debug, PartialEq)]
pub(super) enum Drift {
    Recheck,
    Restart,
    Reapprove,
}
pub(super) fn drift(mode: Mode, safe: bool, fast_forward: bool, already_pushed: bool) -> Drift {
    match mode {
        Mode::Strict => Drift::Reapprove,
        _ if !fast_forward => Drift::Reapprove,
        _ if safe => Drift::Recheck,
        Mode::Autonomous if !already_pushed => Drift::Restart,
        _ => Drift::Reapprove,
    }
}
pub(super) fn reproduces(output: &str, expected: &str) -> bool {
    let lowered = output.to_ascii_lowercase();
    output.contains(expected.trim())
        && ![
            "could not compile",
            "syntaxerror:",
            "compilation failed",
            "no tests found",
            "command not found",
            "no tests ran",
            "permission denied",
            "failed to resolve",
            "no such file or directory",
            "error[e0",
            "error: failed to get",
            "error: no matching package",
            "no tests to run",
            "build failed",
        ]
        .iter()
        .any(|s| lowered.contains(s))
}
