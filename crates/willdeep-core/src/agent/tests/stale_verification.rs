#![cfg(unix)]

use super::*;
use std::fs;
use std::os::unix::fs::PermissionsExt;

struct Workspace(std::path::PathBuf);

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Inspect what reaches the provider before accepting its scripted recheck.
struct RecheckingProvider(ScriptedGoalProvider);

#[async_trait]
impl Provider for RecheckingProvider {
    async fn complete(
        &self,
        messages: &[Message],
        tools: &[ToolDefinition],
    ) -> Result<Completion, ProviderError> {
        if self.0.script.lock().unwrap().len() == 2 {
            let feedback = messages
                .iter()
                .find(|message| {
                    message
                        .content
                        .contains("[completion-verification-required]")
                })
                .expect("the premature final answer must be rejected");
            assert!(feedback.content.contains("./gradlew test"), "{feedback:?}");
            assert!(
                feedback.content.contains(r#""status":"stale""#),
                "{feedback:?}"
            );
        }
        self.0.complete(messages, tools).await
    }
}

#[tokio::test]
async fn stale_verification_prompts_the_provider_to_rerun_the_original_check_after_an_edit() {
    let workspace =
        Workspace(std::env::temp_dir().join(format!("willdeep-recheck-{}", uuid::Uuid::new_v4())));
    fs::create_dir(&workspace.0).unwrap();
    // Use a workspace-local test entry point so no Gradle installation is needed.
    let check = workspace.0.join("gradlew");
    fs::write(
        &check,
        r#"#!/bin/sh
[ "$1" = test ] || exit 1
if [ -f feature.rs ]; then echo checked-after; else echo checked-before; fi
"#,
    )
    .unwrap();
    fs::set_permissions(&check, fs::Permissions::from_mode(0o700)).unwrap();

    let source = workspace.0.join("feature.rs");
    let tools = ToolRegistry::new(&workspace.0, ApprovalMode::FullAccess)
        .unwrap()
        .with_verification_snapshot(move || Some(source.exists().to_string()));
    let run = || {
        (
            String::new(),
            Some((
                "run_command".into(),
                r#"{"command":"./gradlew test"}"#.into(),
            )),
        )
    };
    let provider = RecheckingProvider(ScriptedGoalProvider {
        script: Mutex::new(VecDeque::from([
            run(),
            (
                String::new(),
                Some((
                    "create_file".into(),
                    r#"{"path":"feature.rs","content":"fn feature() {}"}"#.into(),
                )),
            ),
            ("premature".into(), None),
            run(),
            ("rechecked".into(), None),
        ])),
        systems: Mutex::new(Vec::new()),
        tails: Mutex::new(Vec::new()),
        tool_names: Mutex::new(Vec::new()),
    });
    let agent = Agent::new(
        Arc::new(provider),
        tools,
        AgentConfig {
            max_turns: 6,
            system_prompt: "test".into(),
            context_window: 32_000,
            token_budget: None,
        },
    );

    let outcome = agent.run("Add feature.rs and verify it").await.unwrap();
    assert_eq!(outcome.stop_reason, AgentStopReason::Finished);
    assert_eq!(outcome.final_text, "rechecked");
    assert_eq!(agent.tools.verification_count(), 2);
    for marker in ["checked-before", "checked-after"] {
        assert!(
            outcome.messages.iter().any(|message| {
                message.role == crate::Role::Tool && message.content.contains(marker)
            }),
            "{marker}"
        );
    }
}
