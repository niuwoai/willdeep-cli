use super::*;

const FAIL_AFTER_ACK: &str = "check saved receipt before provider failure";

pub(super) fn fail_after_ack(body: &[u8]) -> bool {
    let text = String::from_utf8_lossy(body);
    text.contains(FAIL_AFTER_ACK)
        && text.contains("read-after-ack")
        && !text.contains("check again")
}

pub(super) fn background_response(body: &[u8], index: usize) -> String {
    let request = String::from_utf8_lossy(body);
    if request.contains(FAIL_AFTER_ACK)
        && !request.contains("check again")
        && !request.contains("<verdict>")
    {
        return serde_json::json!({"choices":[{"message":{"content":null,"tool_calls":[{"id":"read-after-ack","type":"function","function":{"name":"read_file","arguments":"{\"path\":\"missing.txt\"}"}}]},"finish_reason":"tool_calls"}]}).to_string();
    }
    if index == 0
        || request.contains("<verdict>")
        || request.matches("partial evidence").count() >= 3
    {
        return detached_background::response(body, index, false);
    }
    serde_json::json!({
        "choices": [{"message": {"content": "partial evidence"}, "finish_reason": "length"}],
        "usage": {"prompt_tokens": 5, "completion_tokens": 3, "total_tokens": 8}
    })
    .to_string()
}

#[test]
fn background_receipt_does_not_restart_an_incomplete_local_run() {
    check_saved_receipt(false);
}

#[test]
fn acknowledged_receipt_survives_a_later_provider_failure() {
    check_saved_receipt(true);
}

fn check_saved_receipt(fail: bool) {
    let _serial = process_test_guard();
    let root = temporary_root();
    let home = root.join("home");
    let workspace = root.join("workspace");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    let provider = MockProvider::start_with_mode(MockMode::BackgroundJobThenIncomplete);
    let config = root.join("config.toml");
    write_private_config(&config, provider.api_base());
    let _guard = TestGuard::new(root, home.clone());
    let output = willdeep(&home)
        .args([
            "run",
            "--local",
            "--config",
            path_text(&config),
            "--workspace",
            path_text(&workspace),
            "--output",
            "json",
            "start the job in the background",
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(5));
    let result: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["stop_reason"], "incomplete");
    let jobs = willdeep_core::DetachedJobStore::new(&home).list();
    assert_eq!(jobs.len(), 1);
    let id = result["session_id"].as_str().unwrap().parse().unwrap();
    let events = willdeep_core::kernel_store::KernelStore::new(&home)
        .load_session(id)
        .unwrap();
    let key = format!("job:{}", jobs[0].id);
    assert!(events.iter().any(|e| e.dedup_key.as_ref() == Some(&key)
        && e.delivery.state == willdeep_runtime_protocol::kernel_event::DeliveryState::Pending));
    let requests = provider.captured_requests.lock().unwrap();
    assert_eq!(
        requests
            .iter()
            .filter(|r| !r.to_string().contains("<verdict>"))
            .count(),
        4
    );
    drop(requests);
    let first = if fail {
        FAIL_AFTER_ACK
    } else {
        "receive saved result"
    };
    for (prompt, expected) in [(first, 1), ("check again", 0)] {
        let before = provider.captured_requests.lock().unwrap().len();
        let resumed = willdeep(&home)
            .args([
                "run",
                "--local",
                "--config",
                path_text(&config),
                "--workspace",
                path_text(&workspace),
                "--session",
                &id.to_string(),
                "--output",
                "json",
                prompt,
            ])
            .output()
            .unwrap();
        if prompt == FAIL_AFTER_ACK {
            assert!(!resumed.status.success());
            let saved = willdeep_core::SessionStore::new(&home).load(id).unwrap();
            assert!(
                saved
                    .messages
                    .iter()
                    .any(|m| m.tool_call_id.as_deref() == Some("read-after-ack"))
            );
        } else {
            assert_success(&resumed, "resume after background receipt");
        }
        let events = willdeep_core::kernel_store::KernelStore::new(&home)
            .load_session(id)
            .unwrap();
        let receipt = events
            .iter()
            .find(|e| e.dedup_key.as_ref() == Some(&key))
            .unwrap();
        assert_eq!(
            receipt.delivery.state,
            willdeep_runtime_protocol::kernel_event::DeliveryState::Handled
        );
        let captured = provider.captured_requests.lock().unwrap();
        let messages = captured[before..]
            .iter()
            .find(|r| !r.to_string().contains("<verdict>"))
            .unwrap()["messages"]
            .as_array()
            .unwrap();
        let start = messages
            .iter()
            .rposition(|m| m["content"] == prompt)
            .unwrap();
        let notice = format!("<background-task-notification>\n  id: {}", jobs[0].id);
        assert_eq!(
            messages[start..]
                .iter()
                .filter(|m| m["content"].as_str().is_some_and(|s| s.contains(&notice)))
                .count(),
            expected
        );
    }
}

#[test]
fn local_partial_returns_nonzero_and_keeps_resumable_json() {
    let _serial = process_test_guard();
    let root = temporary_root();
    let home = root.join("home");
    let workspace = root.join("workspace");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    let provider = MockProvider::start_with_mode(MockMode::IncompleteThenSuccess);
    let config = root.join("config.toml");
    write_private_config(&config, provider.api_base());
    let _guard = TestGuard::new(root, home.clone());
    let output = willdeep(&home)
        .args([
            "run",
            "--local",
            "--config",
            path_text(&config),
            "--workspace",
            path_text(&workspace),
            "--output",
            "json",
            "complete the objective",
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(5));
    let result: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["type"], "partial");
    assert_eq!(result["stop_reason"], "incomplete");
    let id = result["session_id"].as_str().unwrap();
    let store = willdeep_core::SessionStore::new(&home);
    assert_eq!(
        store
            .load(id.parse().unwrap())
            .unwrap()
            .execution_checkpoint
            .unwrap()
            .status,
        willdeep_core::checkpoint::CheckpointStatus::Partial
    );
    let resumed = willdeep(&home)
        .args([
            "run",
            "--local",
            "--config",
            path_text(&config),
            "--workspace",
            path_text(&workspace),
            "--session",
            id,
            "--output",
            "json",
            "continue the remaining work",
        ])
        .output()
        .unwrap();
    assert_success(&resumed, "resume partial local execution");
    let completed: serde_json::Value = serde_json::from_slice(&resumed.stdout).unwrap();
    assert_eq!(completed["type"], "completed");
    assert_eq!(completed["session_id"], id);
    assert_eq!(provider.requests(), 4);
}
