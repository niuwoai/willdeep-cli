#![cfg(unix)]

use super::*;
use std::fs;
use std::os::unix::fs::PermissionsExt;

use serde_json::{Value, json};

const BEFORE: &str = "def add(left, right):\n    # Return the sum.\n    return left - right\n";
const AFTER: &str = "def add(left, right):\n    # Return the sum.\n    return left + right\n";
const CHECK: &str = "./gradlew test";

struct Workspace(std::path::PathBuf);

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Drive the next step from the tool result actually delivered to the model.
struct RepairProvider;

#[async_trait]
impl Provider for RepairProvider {
    async fn complete(
        &self,
        messages: &[Message],
        _: &[ToolDefinition],
    ) -> Result<Completion, ProviderError> {
        let results: Vec<_> = messages
            .iter()
            .filter(|message| message.role == crate::Role::Tool)
            .map(|message| message.content.as_str())
            .collect();
        let call = |name: &str, args: Value| crate::ToolCall {
            id: format!("repair-{}", results.len()),
            name: name.to_owned(),
            arguments: args.to_string(),
        };
        let check = || call("run_command", json!({"command": CHECK}));
        let step = match results.as_slice() {
            [] => Some(check()),
            [failed] => {
                assert!(failed.contains("exit_code: 1\n"), "{failed}");
                assert!(failed.contains("</delegation-hint>"), "{failed}");
                let tail = &failed[failed.ceil_char_boundary(failed.len().saturating_sub(512))..];
                let (_, raw) = tail
                    .split_once("[verification-diagnosis]")
                    .expect("the failed command should include a diagnosis in its own tool result");
                let diagnosis: Value =
                    serde_json::from_str(raw.trim_start().lines().next().unwrap()).unwrap();
                assert_eq!(diagnosis["kind"], "assertion");
                assert_eq!(diagnosis["location"], "src/calc.py:3");
                let (path, _) = diagnosis["location"]
                    .as_str()
                    .unwrap()
                    .rsplit_once(':')
                    .unwrap();
                Some(call("read_file", json!({"path": path})))
            }
            [_, source] => {
                assert!(source.contains("return left - right"), "{source}");
                Some(call(
                    "edit_file",
                    json!({
                        "path": "src/calc.py",
                        "old_string": "return left - right",
                        "new_string": "return left + right"
                    }),
                ))
            }
            [_, _, _] => Some(check()),
            [_, _, _, passed] => {
                assert!(
                    passed.contains("exit_code: 0\n") && passed.contains("1 passed"),
                    "{passed}"
                );
                assert!(!passed.contains("[verification-diagnosis]"), "{passed}");
                None
            }
            _ => panic!("unexpected extra tool call after successful verification"),
        };
        let (content, finish_reason) = if step.is_some() {
            ("", "tool_calls")
        } else {
            ("Fixed and verified.", "stop")
        };
        Ok(Completion {
            reasoning: None,
            content: content.into(),
            tool_calls: step.into_iter().collect(),
            usage: None,
            finish_reason: Some(finish_reason.into()),
        })
    }
}

#[tokio::test]
async fn failure_recovery_uses_the_diagnosed_location_then_rechecks_the_edit() {
    let workspace =
        Workspace(std::env::temp_dir().join(format!("willdeep-repair-{}", uuid::Uuid::new_v4())));
    fs::create_dir_all(workspace.0.join("src")).unwrap();
    let source = workspace.0.join("src/calc.py");
    fs::write(&source, BEFORE).unwrap();

    // The result depends on the file, never on a call counter. No Gradle or
    // Python installation is needed to reproduce this pytest diagnostic.
    let runner = workspace.0.join("gradlew");
    fs::write(
        &runner,
        r#"#!/bin/sh
[ "$1" = test ] || exit 2
case "$(sed -n '3p' src/calc.py)" in
    '    return left - right')
        echo 'src/calc.py:3: AssertionError: assert -1 == 5' >&2
        echo '1 failed in 0.01s' >&2
        exit 1 ;;
    '    return left + right')
        echo '1 passed in 0.01s' ;;
    *) exit 2 ;;
esac
"#,
    )
    .unwrap();
    fs::set_permissions(&runner, fs::Permissions::from_mode(0o700)).unwrap();

    let captured = source.clone();
    let tools = ToolRegistry::new(&workspace.0, ApprovalMode::FullAccess)
        .unwrap()
        .with_delegation_hints(true)
        .with_verification_snapshot(move || fs::read_to_string(&captured).ok());
    let agent = Agent::new(
        Arc::new(RepairProvider),
        tools,
        AgentConfig {
            max_turns: 6,
            system_prompt: "test".into(),
            context_window: 32_000,
            token_budget: None,
        },
    );
    let outcome = agent
        .run("Fix the failing addition check and verify it")
        .await
        .unwrap();
    assert_eq!(outcome.stop_reason, AgentStopReason::Finished);
    assert_eq!(outcome.final_text, "Fixed and verified.");
    assert_eq!(outcome.turns, 5);
    assert_eq!(fs::read_to_string(source).unwrap(), AFTER);
    assert_eq!(
        agent.tools.run_verification(Some(BEFORE), 0),
        (crate::tools::RunVerification::Passed, 2)
    );
}

#[tokio::test]
async fn real_unittest_distinguishes_a_failed_fix_from_a_pass() {
    if std::process::Command::new("python3")
        .arg("--version")
        .output()
        .is_err()
    {
        return;
    }
    let workspace =
        Workspace(std::env::temp_dir().join(format!("willdeep-unittest-{}", uuid::Uuid::new_v4())));
    fs::create_dir_all(&workspace.0).unwrap();
    let source = workspace.0.join("calc.py");
    fs::write(&source, BEFORE).unwrap();
    fs::write(
        workspace.0.join("test_calc.py"),
        "import unittest\nfrom calc import add\nclass Math(unittest.TestCase):\n    def test_sum(self):\n        self.assertEqual(add(2, 3), 5)\n",
    ).unwrap();
    let captured = source.clone();
    let tools = ToolRegistry::new(&workspace.0, ApprovalMode::FullAccess)
        .unwrap()
        .with_verification_snapshot(move || fs::read_to_string(&captured).ok());
    let check = crate::ToolCall {
        id: "unittest".into(),
        name: "run_command".into(),
        arguments: json!({"command":"python3 -m unittest test_calc"}).to_string(),
    };
    for change in ["first", "repeated", "persists_after_change"] {
        if change == "persists_after_change" {
            // Change size as well as content to invalidate timestamp-based .pyc files.
            fs::write(&source, "def add(left, right):\n    return left * right\n").unwrap();
        }
        let result = tools.execute(&check).await.unwrap().text;
        assert!(result.starts_with("exit_code: 1\n"), "{result}");
        assert!(
            result.contains(&format!(r#""change":"{change}""#)),
            "{result}"
        );
        assert!(
            result.contains(r#""location":"test_calc.py:5""#),
            "{result}"
        );
        assert!(result.contains(r#""kind":"assertion""#), "{result}");
    }
    fs::write(&source, AFTER).unwrap();
    let result = tools.execute(&check).await.unwrap().text;
    assert!(result.starts_with("exit_code: 0\n"), "{result}");
    assert!(!result.contains("[verification-diagnosis]"));
    assert_eq!(
        tools.run_verification(Some(BEFORE), 0),
        (crate::tools::RunVerification::Passed, 4)
    );
}
