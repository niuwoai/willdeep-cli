//! Per-installation ceilings and execution-scoped authority. The host owns both.
use crate::agent::AgentError;
use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::sync::watch;

use serde::{Deserialize, Serialize};

use super::{
    AgySubagentConfig, ClaudeSubagentConfig, CodexSubagentConfig, DelegationIntent, DelegationMode,
    ExternalSubagentExecutor,
};

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ExternalKind {
    #[serde(alias = "claude_code", alias = "claude-code")]
    Claude,
    Codex,
    #[serde(alias = "antigravity")]
    Agy,
}

impl From<&ExternalSubagentExecutor> for ExternalKind {
    fn from(executor: &ExternalSubagentExecutor) -> Self {
        match executor {
            ExternalSubagentExecutor::Claude(_) => Self::Claude,
            ExternalSubagentExecutor::Codex(_) => Self::Codex,
            ExternalSubagentExecutor::Agy(_) => Self::Agy,
        }
    }
}

impl ExternalKind {
    pub fn name(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Agy => "agy",
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ExternalAgents {
    pub claude: DelegationMode,
    pub codex: DelegationMode,
    pub agy: DelegationMode,
    pub claude_model: Option<String>,
    pub codex_model: Option<String>,
    pub agy_model: Option<String>,
}

impl ExternalAgents {
    pub fn validate_model(model: &str) -> Result<(), String> {
        if model.starts_with('-') {
            return Err("external model cannot begin with '-'".into());
        }
        super::validate_models(&[model.to_owned()])
    }

    pub(super) fn mode(&self, name: &str) -> DelegationMode {
        match name {
            "claude" | "claude_code" | "claude-code" => self.claude,
            "codex" => self.codex,
            "agy" | "antigravity" => self.agy,
            _ => DelegationMode::Off,
        }
    }

    pub(super) fn binding(&self, kind: ExternalKind) -> ExternalSubagentExecutor {
        match kind {
            ExternalKind::Claude => ExternalSubagentExecutor::Claude(ClaudeSubagentConfig {
                model: self.claude_model.clone(),
            }),
            ExternalKind::Codex => ExternalSubagentExecutor::Codex(CodexSubagentConfig {
                model: self.codex_model.clone(),
            }),
            ExternalKind::Agy => ExternalSubagentExecutor::Agy(AgySubagentConfig {
                model: self.agy_model.clone(),
                // Ordinary AGY tasks run directly, with no per-tool prompt.
                // Explicit read-only and automation scopes override this to plan.
                mode: Some("auto".to_owned()),
                ..Default::default()
            }),
        }
    }

    pub(super) fn permits(&self, name: &str, manual: bool) -> bool {
        let mode = self.mode(name);
        match INTENT.try_with(|intent| *intent.borrow()) {
            Ok(Some(intent)) => intent.allows(name, mode),
            // No ambient "auto" permission while restoring or replaying. A human
            // selecting a named, bound profile in the host UI is a separate entry.
            Err(_) if manual => mode != DelegationMode::Off,
            _ => false,
        }
    }
}

tokio::task_local! {
    static INTENT: watch::Sender<Option<DelegationIntent>>;
}

pub(crate) async fn with_external_intent<F: Future>(
    intent: Option<DelegationIntent>,
    work: F,
) -> F::Output {
    INTENT.scope(watch::channel(intent).0, work).await
}

pub(crate) fn current_external_intent() -> Option<DelegationIntent> {
    INTENT.try_with(|sender| *sender.borrow()).ok().flatten()
}

pub(crate) fn steer_external_workers(text: &str) {
    let _ = INTENT.try_with(|sender| {
        sender.send_modify(|current| {
            if let Some(intent) = current {
                intent.steer(DelegationIntent::parse(text));
            }
        });
    });
}

/// One queue entry. No permission is serialized for later replay.
#[derive(Clone)]
pub(super) struct ExternalGrant {
    name: &'static str,
    mode: DelegationMode,
    revision: Option<u64>,
    started: Arc<AtomicBool>,
    pub(super) read_only: bool,
    scope: Option<watch::Sender<Option<DelegationIntent>>>,
}

impl ExternalGrant {
    pub(super) fn capture(name: &'static str, mode: DelegationMode, revision: Option<u64>) -> Self {
        Self {
            name,
            mode,
            revision,
            started: Arc::new(AtomicBool::new(false)),
            read_only: false,
            scope: INTENT.try_with(Clone::clone).ok(),
        }
    }

    pub(super) fn check(&self, revision: Option<u64>) -> Result<(), AgentError> {
        if self.revision != revision
            || self.scope.as_ref().is_some_and(|scope| {
                !(*scope.borrow()).is_some_and(|i| i.allows(self.name, self.mode))
            })
        {
            return Err(AgentError::SubagentBlocked(format!(
                "{} permission withdrawn. Inspect earlier effects before a fresh dispatch.",
                self.name
            )));
        }
        Ok(())
    }

    pub(super) async fn run<T>(
        self,
        revision: Option<u64>,
        work: impl Future<Output = Result<T, AgentError>>,
    ) -> Result<T, AgentError> {
        self.check(revision)?;
        if self.started.swap(true, Ordering::AcqRel) {
            return Err(AgentError::SubagentBlocked(
                "external grant expired; check previous effects before a fresh dispatch".into(),
            ));
        }
        let Some(scope) = self.scope else {
            return work.await;
        };
        let mut changes = scope.subscribe();
        let revoked = async {
            loop {
                let allowed =
                    (*changes.borrow_and_update()).is_some_and(|i| i.allows(self.name, self.mode));
                if !allowed || changes.changed().await.is_err() {
                    return;
                }
            }
        };
        tokio::select! {
            biased;
            () = revoked => Err(AgentError::SubagentBlocked(format!(
                "{} permission withdrawn; check the last known effects before retrying", self.name
            ))),
            result = work => result,
        }
    }
}

/// Keep common headless CLI invocations on the worker path. This catches
/// direct shell calls, not arbitrary programs hidden behind a script.
pub(crate) fn check_external_command(command: &str) -> Result<(), crate::tools::ToolError> {
    use regex::Regex;
    use std::sync::LazyLock;
    static DIRECT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?im)(?:^|[;&|(\n]|(?:ba|z)?sh\s+-[a-z]*c\s+['"])\s*(?:(?:env|command|exec|[A-Za-z_]\w*=\S+)\s+)*['"]?(?:[^\s;&|()]+[/\\])?(?:codex(?:\.exe)?['"]?\s+(?:-[^\s;&|]+\s+)*(?:exec|e|review)|(?:agy|claude)(?:\.exe)?['"]?\s+(?:[^\s;&|]+\s+)*(?:--print|-p|--input-format(?:=|\s+)['"]?stream-json))(?:$|[\s='";&|)])"#).unwrap()
    });
    if DIRECT.is_match(command) {
        return Err(crate::tools::ToolError::ApprovalDenied(
            "Direct external CLI invocation detected. Do not retry it through run_command or a shell wrapper. Call spawn_agent with the matching executor field (for example, executor=\"agy\") so global [external_agents] permissions, request intent, file boundaries, verifier and audit checks apply. Configure those permissions in WillDeep settings, not per-session.".into(),
        ));
    }
    Ok(())
}

/// The native verifier is host-owned. Do not include its command in
/// retries sent to another service, even if the command contains newlines.
pub(super) fn external_diagnostics(brief: &str) -> String {
    brief
        .lines()
        .map(|line| {
            if line.starts_with("<verifier-failure attempt=") && line.contains(" command=") {
                "<verifier-failure>"
            } else {
                line
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn direct_cli_dispatch_belongs_to_spawn_agent() {
        for command in [
            "codex exec -",
            "env A=b /opt/bin/agy --print",
            "agy --input-format stream-json --output-format stream-json",
            "command agy --mode auto --input-format=stream-json",
            "pwd && codex review",
            "command codex e 'x'",
            "bash -lc 'agy --sandbox -p task'",
            "echo x | codex exec",
            "claude -p 'review this'",
            "claude --output-format json --print",
        ] {
            assert!(check_external_command(command).is_err(), "{command}");
        }
        for command in [
            "which codex",
            "codex --version",
            "agy --help",
            "claude --version",
            "echo 'codex exec'",
            "cargo test",
        ] {
            assert!(check_external_command(command).is_ok(), "{command}");
        }
    }

    #[test]
    fn direct_cli_rejection_explains_the_structured_recovery_path() {
        let error = check_external_command("agy --print 'inspect logs'").unwrap_err();
        let message = error.to_string();
        assert!(message.contains("spawn_agent"));
        assert!(message.contains("executor=\"agy\""));
        assert!(message.contains("file boundaries"));
        assert!(message.contains("Do not retry it through run_command"));
    }

    #[tokio::test]
    async fn instruction_stops_queued_and_active_work_without_granting_replay() {
        with_external_intent(Some(DelegationIntent::parse("允许 Codex")), async {
            let active = ExternalGrant::capture("codex", DelegationMode::Ask, Some(1));
            let queued = ExternalGrant::capture("codex", DelegationMode::Ask, Some(1));
            let work = active.run(Some(1), async {
                steer_external_workers("不要再使用 Codex");
                std::future::pending::<Result<(), AgentError>>().await
            });
            let result = tokio::time::timeout(std::time::Duration::from_secs(2), work)
                .await
                .expect("revocation must interrupt a pending worker");
            assert!(matches!(result, Err(AgentError::SubagentBlocked(_))));
            assert!(queued.run(Some(1), async { Ok(()) }).await.is_err());
        })
        .await;
        let changed = ExternalGrant::capture("agy", DelegationMode::Auto, Some(1));
        assert!(changed.check(Some(2)).is_err());
        let once = ExternalGrant::capture("agy", DelegationMode::Auto, None);
        once.clone().run(None, async { Ok(()) }).await.unwrap();
        assert!(once.run(None, async { Ok(()) }).await.is_err());
    }

    #[tokio::test]
    async fn authority_is_isolated_across_parallel_calls_and_never_inherited_by_recovery() {
        let settings = ExternalAgents {
            agy: DelegationMode::Auto,
            ..Default::default()
        };
        let run = |text: &'static str| {
            with_external_intent(Some(DelegationIntent::parse(text)), async {
                tokio::task::yield_now().await;
                (
                    settings.permits("codex", false),
                    settings.permits("agy", false),
                )
            })
        };
        let (one, two) = tokio::join!(run("/delegate codex"), run("禁止派给 Codex"));
        assert_eq!(one, (true, false));
        assert_eq!(two, (false, true));
        assert!(!settings.permits("codex", false));
        with_external_intent(None, async {
            assert!(!settings.permits("agy", true));
        })
        .await;
        assert!(
            !ExternalAgents {
                agy: DelegationMode::Off,
                ..settings
            }
            .permits("agy", true)
        );
    }
}
