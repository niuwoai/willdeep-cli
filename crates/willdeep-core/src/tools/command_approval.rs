//! Apply worker constraints before the approval policy of the main session.
use super::*;

impl ToolRegistry {
    /// Approval gate for shell commands.
    ///
    /// Subagent narrowing (preapproved commands, read-only git, verifier
    /// allowlists, reviewed child shells) runs first because no approval mode
    /// may widen a worker. The main agent then goes through the per-mode gate
    /// in [`approval`]: static rules, and depending on the mode the AI judge,
    /// the OS write fence, or nothing but the destructive-shape denylist.
    pub(super) async fn gate_command(
        &self,
        command: &str,
        description: &str,
    ) -> Result<(), ToolError> {
        self.gate_command_at(command, description, &self.workspace)
            .await
    }

    pub(super) async fn gate_command_at(
        &self,
        command: &str,
        description: &str,
        cwd: &Path,
    ) -> Result<(), ToolError> {
        self.gate_scoped_command(command, description, cwd, None)
            .await
    }

    pub(super) async fn gate_scoped_command(
        &self,
        command: &str,
        description: &str,
        cwd: &Path,
        task: Option<&mut task_approval::TaskGrant>,
    ) -> Result<(), ToolError> {
        let trimmed = command.trim();
        // A worker with an allowlist runs its verifier and nothing else. This
        // gate is first because it is the narrowest: no approval mode, static
        // rule or judge verdict can widen a worker past the exact command its
        // dispatcher declared.
        if self.read_only_git_shell {
            let is_git = trimmed == "git" || trimmed.starts_with("git ");
            if !is_git || crate::safety::classify(trimmed) != CommandSafety::AlwaysSafe {
                return Err(ToolError::ApprovalDenied(format!(
                    "this subagent may only run read-only git commands, not: {command}"
                )));
            }
            return Ok(());
        }
        if let Some(allowed) = &self.command_allowlist {
            if allowed.contains(trimmed) {
                return Ok(());
            }
            // Name the command it *may* run. The live-fire range showed the
            // typical near-miss is a decorated verifier — `cargo build 2>&1`
            // instead of `cargo build` — and a refusal that only says "not
            // that" invites the worker to guess again, one turn per guess.
            let allowed_list = {
                let mut allowed = allowed.iter().cloned().collect::<Vec<_>>();
                allowed.sort();
                allowed.join(", ")
            };
            return Err(ToolError::ApprovalDenied(format!(
                "this subagent may only run its declared verifier command verbatim ({allowed_list}), not: {command}"
            )));
        }
        // Keep spent grants until this worker ends so even an affirmative AI
        // verdict cannot accidentally convert a single parent grant into a loop.
        let grant = self
            .preapproved_commands
            .lock()
            .expect("parent command grants")
            .get_mut(trimmed)
            .map(std::mem::take);
        if let Some(unused) = grant {
            if !unused || cwd != self.workspace {
                return Err(ToolError::ApprovalDenied(
                    "One-time parent authorization expired or out of scope. Check the prior result before requesting approval again.".into()
                ));
            }
            self.report_approval(
                command,
                ApprovalSource::ParentOnce,
                "consumed one-time parent authorization for this exact command".into(),
            );
            return Ok(());
        }
        // 父会话在 full-access：子 Agent 跟着免审。上面那几道收窄（只许跑 verifier、
        // 只读 git）是工种的职责边界，照旧生效；这里跳过的只是「请判官 / 请人」。
        if self.reviewed_subagent_shell && !self.inherits_full_access() {
            if child_command_is_sensitive(trimmed) {
                return Err(reviewed_subagent_denial(
                    command,
                    "credential-sensitive command; AI review was bypassed",
                ));
            }
            match crate::safety::classify(trimmed) {
                CommandSafety::AlwaysSafe => {
                    self.report_approval(
                        command,
                        ApprovalSource::StaticAllowlist,
                        "subagent static rule: read-only or bounded command".to_owned(),
                    );
                    return Ok(());
                }
                CommandSafety::AlwaysDangerous => {
                    return Err(reviewed_subagent_denial(
                        command,
                        "destructive command shape; AI review was bypassed",
                    ));
                }
                CommandSafety::NeedsJudgment => {}
            }
            let Some(judge) = &self.safety_judge else {
                return Err(reviewed_subagent_denial(
                    command,
                    "no AI safety judge is configured",
                ));
            };
            let task_context = self.task_context.lock().expect("task context").clone();
            let verdict = judge
                .judge(JudgeRequest {
                    tool: "subagent_run_command".to_owned(),
                    command: command.to_owned(),
                    task_context,
                })
                .await;
            return match verdict {
                JudgeVerdict::Allow => {
                    self.report_approval(
                        command,
                        ApprovalSource::Judge,
                        format!(
                            "subagent AI review ({}): bounded and consistent with the delegated task",
                            judge.model()
                        ),
                    );
                    Ok(())
                }
                JudgeVerdict::Deny => Err(reviewed_subagent_denial(
                    command,
                    &format!("AI safety judge ({}) declined", judge.model()),
                )),
                JudgeVerdict::Unavailable(reason) => Err(reviewed_subagent_denial(
                    command,
                    &format!("AI safety judge ({}) unavailable: {reason}", judge.model()),
                )),
            };
        }
        self.gate_main_command_at(command, description, cwd, task)
            .await
    }
}
