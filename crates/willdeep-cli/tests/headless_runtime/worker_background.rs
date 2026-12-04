use super::*;
use axum::response::IntoResponse;
use serde_json::{Value, json};

const WORKER_PROMPT: &str = "inspect the isolated worker fixture";
const WORKER_REPORT: &str = "fixture worker finished with a unique result";
const PARENT_BEFORE_REPORT: &str = "parent continued before worker completion";
const PARENT_AFTER_REPORT: &str = "parent received the worker report";

pub(super) async fn response(
    state: MockProviderState,
    body: &[u8],
    index: usize,
) -> axum::response::Response {
    if index == 0 {
        let args = json!({"profile":"scout","prompt":WORKER_PROMPT}).to_string();
        return axum::Json(json!({"choices":[{
            "message":{"content":null,"tool_calls":[{"id":"default-worker","type":"function","function":{"name":"spawn_agent","arguments":args}}]},
            "finish_reason":"tool_calls"
        }]})).into_response();
    }
    let request: Value = serde_json::from_slice(body).unwrap();
    let messages = request["messages"].as_array().unwrap();
    let contains_user_text = |needle: &str| {
        messages.iter().any(|message| {
            message["role"] == "user"
                && message["content"]
                    .as_str()
                    .is_some_and(|text| text.contains(needle))
        })
    };
    let reply = if contains_user_text(WORKER_REPORT) {
        PARENT_AFTER_REPORT
    } else if contains_user_text(WORKER_PROMPT) {
        while !state.release_stream.load(Ordering::SeqCst) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        WORKER_REPORT
    } else {
        assert!(
            messages.iter().any(|message| {
                message["role"] == "tool"
                    && message["content"]
                        .as_str()
                        .is_some_and(|text| text.contains("background_task="))
            }),
            "parent must receive an accepted handle, not a synchronous report"
        );
        PARENT_BEFORE_REPORT
    };
    axum::Json(json!({"choices":[{"message":{"content":reply},"finish_reason":"stop"}]}))
        .into_response()
}

fn wait_for(label: &str, mut condition: impl FnMut() -> bool) {
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    while !condition() {
        assert!(std::time::Instant::now() < deadline, "timed out: {label}");
        thread::sleep(Duration::from_millis(25));
    }
}

fn runtime_outputs(home: &Path) -> Vec<Value> {
    std::fs::read_to_string(home.join("runtime/events.ndjson"))
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|event| event["kind"] == "task.output")
        .filter_map(|event| {
            let (_, payload) = event["message"].as_str()?.split_once(' ')?;
            serde_json::from_str(payload).ok()
        })
        .collect()
}

#[test]
fn runtime_parent_continues_while_default_worker_runs_and_receives_one_report() {
    let _serial = process_test_guard();
    let root = temporary_root();
    let home = root.join("home");
    let workspace = root.join("workspace");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    let mut guard = TestGuard::new(root.clone(), home.clone());
    guard.reap_on_abort();
    let provider = MockProvider::start_with_mode(MockMode::DefaultBackgroundWorker);
    let config = root.join("config.toml");
    write_private_config(&config, provider.api_base());
    let mut client = ChildGuard(Some(
        willdeep(&home)
            .args([
                "run",
                "--config",
                path_text(&config),
                "--workspace",
                path_text(&workspace),
                "--output",
                "json",
                "Delegate one task and continue with the remaining work",
            ])
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap(),
    ));
    wait_for(
        "worker progress and parent background wait before release",
        || {
            let events = runtime_outputs(&home);
            provider.requests() >= 3
                && events
                    .iter()
                    .any(|event| event["type"] == "subagent_started" && event["background"] == true)
                && events
                    .iter()
                    .any(|event| event["type"] == "subagent_turn_started" && event["turn"] == 1)
                && events
                    .iter()
                    .any(|event| event["type"] == "background_wait" && event["waiting"] == true)
        },
    );
    assert_eq!(
        provider.requests(),
        3,
        "initial spawn, worker, parent continuation"
    );
    assert!(
        !runtime_outputs(&home)
            .iter()
            .any(|event| event["type"] == "subagent_completed")
    );
    assert!(client.0.as_mut().unwrap().try_wait().unwrap().is_none());
    provider.release_stream.store(true, Ordering::SeqCst);
    wait_for("parent finished after receiving the report", || {
        client.0.as_mut().unwrap().try_wait().unwrap().is_some()
    });
    let output = client.0.take().unwrap().wait_with_output().unwrap();
    assert_success(
        &output,
        "parent should complete after resuming from the worker report",
    );
    assert_eq!(
        provider.requests(),
        4,
        "the report wakes the parent exactly once"
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains(PARENT_AFTER_REPORT));
    assert_eq!(
        runtime_outputs(&home)
            .iter()
            .filter(|event| event["type"] == "subagent_completed")
            .count(),
        1
    );
}
