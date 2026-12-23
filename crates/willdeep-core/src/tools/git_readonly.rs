//! Read-only Git diagnostics and workspace verification state controls.
//!
//! All read-only Git queries run with `--no-optional-locks`,
//! `core.fsmonitor=false`, `core.untrackedCache=false`, and
//! `GIT_TERMINAL_PROMPT=0` so diagnostics never trigger implicit index writes
//! or untrusted repository-configured external helpers.

use super::*;

#[derive(Deserialize)]
pub(super) struct GitDiffArgs {
    pub(super) path: Option<String>,
    pub(super) staged: Option<bool>,
    pub(super) stat_only: Option<bool>,
}

#[derive(Deserialize)]
pub(super) struct GitLogArgs {
    pub(super) path: Option<String>,
    pub(super) max_count: Option<usize>,
    pub(super) author: Option<String>,
    pub(super) since: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct GitBlameArgs {
    pub(super) path: String,
    pub(super) start_line: Option<usize>,
    pub(super) end_line: Option<usize>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct WorkspaceVerificationStatusArgs {
    pub(super) recheck: Option<bool>,
    pub(super) request_temporary_write: Option<bool>,
    pub(super) revoke_temporary_write: Option<bool>,
    pub(super) reason: Option<String>,
}

impl ToolRegistry {
    /// Structured workspace verification probe returning Ready / Unsupported /
    /// Degraded / Unavailable with classified diagnostics.
    pub fn with_verification_state_probe<F>(mut self, probe: F) -> Self
    where
        F: Fn() -> crate::VerificationState + Send + Sync + 'static,
    {
        let probe: VerificationStateProbe = Arc::new(probe);
        let legacy_probe = probe.clone();
        self.verification_probe = Some(probe);
        self.verification_snapshot = Some(Arc::new(move || legacy_probe().to_legacy_result()));
        self.goal_evidence
            .set_snapshot(self.verification_snapshot.clone());
        self
    }

    pub fn probe_verification_state(&self) -> crate::VerificationState {
        match &self.verification_probe {
            Some(probe) => probe(),
            None => {
                crate::VerificationState::unsupported("verification snapshot is not configured")
            }
        }
    }

    pub fn refresh_verification_state(&self) -> crate::VerificationState {
        let state = self.probe_verification_state();
        self.set_verification_state(state.clone());
        state
    }

    pub fn set_verification_state(&self, state: crate::VerificationState) {
        if !state.is_degraded_or_unavailable() {
            self.verification_write_override
                .store(false, std::sync::atomic::Ordering::SeqCst);
        }
        let mut guard = self
            .verification_state
            .write()
            .unwrap_or_else(|error| error.into_inner());
        *guard = Some(state);
    }

    pub fn current_verification_state(&self) -> Option<crate::VerificationState> {
        self.verification_state
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }

    pub fn is_verification_degraded(&self) -> bool {
        self.verification_state
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .as_ref()
            .is_some_and(crate::VerificationState::is_degraded_or_unavailable)
    }

    pub fn is_verification_write_override_active(&self) -> bool {
        self.is_verification_degraded()
            && self
                .verification_write_override
                .load(std::sync::atomic::Ordering::SeqCst)
    }

    pub fn is_verification_write_blocked(&self) -> bool {
        self.is_verification_degraded() && !self.is_verification_write_override_active()
    }

    pub fn revoke_verification_write_override(&self) {
        self.verification_write_override
            .store(false, std::sync::atomic::Ordering::SeqCst);
    }

    pub(crate) fn verification_degraded_reason(&self) -> Option<String> {
        self.verification_state
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .as_ref()
            .filter(|state| state.is_degraded_or_unavailable())
            .map(crate::VerificationState::compact_summary)
    }

    pub(crate) fn verification_write_blocked_reason(&self) -> Option<String> {
        if !self.is_verification_write_blocked() {
            return None;
        }
        self.verification_degraded_reason()
    }

    pub(super) async fn git_status(&self) -> Result<String, ToolError> {
        let branch = safe_readonly_git_command(&self.workspace)
            .args(["branch", "--show-current"])
            .output()
            .await?;
        let status = safe_readonly_git_command(&self.workspace)
            .args(["status", "--short"])
            .output()
            .await?;
        Ok(format!(
            "branch: {}\nstatus:\n{}",
            String::from_utf8_lossy(&branch.stdout).trim(),
            String::from_utf8_lossy(&status.stdout)
        ))
    }

    pub(super) async fn git_diff(&self, args: GitDiffArgs) -> Result<String, ToolError> {
        let mut command = safe_readonly_git_command(&self.workspace);
        command.args(["diff", "--no-ext-diff", "--no-textconv"]);
        if args.staged.unwrap_or(false) {
            command.arg("--cached");
        }
        if args.stat_only.unwrap_or(false) {
            command.arg("--stat");
        }
        if let Some(path) = args.path.as_deref() {
            self.resolve_existing(path)?;
            command.args(["--", path]);
        }
        let output = command.output().await?;
        if !output.status.success() {
            return Err(ToolError::Io(std::io::Error::other(
                String::from_utf8_lossy(&output.stderr).into_owned(),
            )));
        }
        Ok(truncate_bytes(
            String::from_utf8_lossy(&output.stdout).into_owned(),
            self.command_output_limit(),
        ))
    }

    pub(super) async fn git_log(&self, args: GitLogArgs) -> Result<String, ToolError> {
        let mut command = safe_readonly_git_command(&self.workspace);
        command.args([
            "log",
            "--no-color",
            "--date=iso-strict",
            "--format=%H%x09%an%x09%aI%x09%s",
        ]);
        command.arg(format!(
            "--max-count={}",
            args.max_count.unwrap_or(20).clamp(1, 100)
        ));
        if let Some(author) = args
            .author
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
        {
            command.arg(format!("--author={author}"));
        }
        if let Some(since) = args
            .since
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
        {
            command.arg(format!("--since={since}"));
        }
        if let Some(path) = args.path.as_deref() {
            self.resolve_existing(path)?;
            command.args(["--", path]);
        }
        let output = command.output().await?;
        git_output(output, self.command_output_limit())
    }

    pub(super) async fn git_blame(&self, args: GitBlameArgs) -> Result<String, ToolError> {
        self.resolve_existing(&args.path)?;
        let start = args.start_line.unwrap_or(1);
        let end = args.end_line;
        if start == 0 || end.is_some_and(|end| end < start || end.saturating_sub(start) >= 2_000) {
            return Err(ToolError::Io(std::io::Error::other(
                "git_blame lines must be a 1-based ordered range of at most 2000 lines",
            )));
        }
        let range = end.map_or_else(|| format!("{start},+200"), |end| format!("{start},{end}"));
        let output = safe_readonly_git_command(&self.workspace)
            .args([
                "-c",
                "color.ui=false",
                "blame",
                "--date=iso-strict",
                "-L",
                &range,
                "--",
                &args.path,
            ])
            .output()
            .await?;
        git_output(output, self.command_output_limit())
    }

    pub(super) async fn list_worktrees(&self) -> Result<String, ToolError> {
        let output = safe_readonly_git_command(&self.workspace)
            .args(["worktree", "list", "--porcelain"])
            .output()
            .await?;
        if !output.status.success() {
            return Err(ToolError::Io(std::io::Error::other(
                String::from_utf8_lossy(&output.stderr).into_owned(),
            )));
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }

    pub(super) async fn workspace_verification_status(
        &self,
        args: WorkspaceVerificationStatusArgs,
    ) -> Result<String, ToolError> {
        let state = if args.recheck.unwrap_or(false) {
            self.refresh_verification_state()
        } else if let Some(existing) = self.current_verification_state() {
            existing
        } else {
            self.refresh_verification_state()
        };
        if args.revoke_temporary_write.unwrap_or(false) {
            self.revoke_verification_write_override();
        } else if args.request_temporary_write.unwrap_or(false) {
            if self.delegation_read_only || self.approval_mode() == ApprovalMode::ReadOnly {
                return Err(ToolError::ReadOnlyPolicy(
                    "workspace_verification_status request_temporary_write".to_owned(),
                ));
            }
            if state.is_degraded_or_unavailable() && !self.is_verification_write_override_active() {
                let reason = args
                    .reason
                    .as_deref()
                    .map(str::trim)
                    .filter(|text| !text.is_empty())
                    .map(|text| crate::verification_state::sanitize_diagnostic(text, 240))
                    .unwrap_or_else(|| {
                        "temporary cleanup or edits requested by the user".to_owned()
                    });
                let description = format!(
                    "temporarily unlock write and command tools for this session while workspace Git verification is {} ({})\nreason: {reason}\nnote: verified completion stays disabled until Git verification recovers",
                    state.status_str(),
                    state.compact_summary()
                );
                // Always prompt the human interactively — never auto-approved even in FullAccess.
                self.require_interactive_approval(&description).await?;
                self.verification_write_override
                    .store(true, std::sync::atomic::Ordering::SeqCst);
            }
        }
        Ok(serde_json::to_string_pretty(
            &state.to_diagnostic_json_with_override(self.is_verification_write_override_active()),
        )
        .expect("verification status serializes"))
    }
}

fn safe_readonly_git_command(workspace: &Path) -> Command {
    let mut command = Command::new("git");
    command
        .args([
            "--no-optional-locks",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.untrackedCache=false",
        ])
        .env("LC_ALL", "C")
        .env("GIT_TERMINAL_PROMPT", "0")
        .current_dir(workspace);
    command
}
