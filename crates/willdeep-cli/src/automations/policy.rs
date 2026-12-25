//! Policy changes never silently expand an existing grant.
use super::*;
use dispatch::Route;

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
}
impl Config {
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
    pub files: Vec<String>,
    pub command: Vec<String>,
    pub test_files: Vec<String>,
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
    pub fn validate(&self) -> Result<()> {
        ensure!(
            !self.allow_pr || self.allow_push,
            "Creating a PR requires authorized push"
        );
        ensure!(
            !self.allow_push || self.exclusive_writer,
            "Confirm that the old writer has stopped and drained its queue"
        );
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
