use super::*;
use serde_json::{Value, json};

#[test]
fn send_now_runs_the_priority_turn_after_the_active_provider_stream_finishes() {
    const ACTIVE: &str = "active message";
    const ORDINARY: &str = "ordinary queued message";
    const PRIORITY: &str = "held priority message";

    let _serial = process_test_guard();
    let root = temporary_root();
    let home = root.join("home");
    let workspace = root.join("workspace");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    let workspace = workspace.canonicalize().unwrap();
    let provider = MockProvider::start_with_mode(MockMode::StreamingUntilReleased);
    let config = root.join("config.toml");
    write_private_config(&config, provider.api_base());
    let mut session = willdeep_core::Session::new(workspace.clone(), None, "Queue priority");
    session.config = Some(config.clone());
    willdeep_core::SessionStore::new(&home)
        .save(&mut session)
        .unwrap();
    let mut guard = TestGuard::new(root, home.clone());
    let mut active = ChildGuard(Some(
        willdeep(&home)
            .args([
                "run",
                "--config",
                path_text(&config),
                "--workspace",
                path_text(&workspace),
                "--session",
                &session.id.to_string(),
                ACTIVE,
            ])
            .spawn()
            .unwrap(),
    ));
    wait_until(Duration::from_secs(10), || provider.requests() == 1);

    let runtime = tokio::runtime::Runtime::new().unwrap();
    let client = runtime_client(&home);
    let call = |operation: &str, params: Value, request_id| {
        runtime
            .block_on(client.call::<_, Value>(operation, &params, request_id))
            .unwrap()
            .into_result()
            .unwrap()
    };
    let head = call("turn.list", json!({"session_id": session.id}), None)[0]["id"].clone();
    let submission = |prompt, held| {
        json!({"session_id": session.id, "prompt": prompt, "turn_request_id": uuid::Uuid::new_v4(),
            "attachments": [], "defer_until_released": held})
    };
    let submit = |params| call("turn.submit", params, Some(uuid::Uuid::new_v4()))["id"].clone();
    let ordinary = submit(submission(ORDINARY, false));
    let priority_submission = submission(PRIORITY, true);
    let priority = submit(priority_submission.clone());
    assert_eq!(submit(priority_submission.clone()), priority);
    let priority_request =
        json!({"session_id": session.id, "action": "send_now", "message_id": priority});
    let priority_request_id = Some(uuid::Uuid::new_v4());
    let pending = call(
        "turn.queue.update",
        priority_request.clone(),
        priority_request_id,
    );
    assert_eq!(pending[0]["id"], priority);
    assert_eq!(pending[0]["held"], false);
    assert_eq!(pending[0]["delivery_uncertain"], false);
    assert_eq!(pending[1]["id"], ordinary);
    let turn = |id: &Value| call("turn.get", json!({"id": id}), None);
    assert_eq!(turn(&head)["status"], "running");
    assert_eq!(provider.requests(), 1);
    // The active stream keeps ownership: the priority item is not a reason to
    // cancel the Turn, and it stays queued until the current model round ends.
    assert_eq!(turn(&head)["status"], "running");

    provider.release_stream.store(true, Ordering::SeqCst);
    let prompt = PRIORITY.to_owned();
    wait_until(Duration::from_secs(15), || {
        provider
            .captured_requests
            .lock()
            .unwrap()
            .iter()
            .any(|request| {
                request["messages"].as_array().is_some_and(|messages| {
                    messages.iter().any(|message| {
                        message["role"] == "user" && message["content"] == json!(prompt)
                    })
                })
            })
    });
    // The queue item leaves the pending list after the conversation checkpoint.
    wait_until(Duration::from_secs(15), || {
        let queue = call("turn.queue.list", json!({"session_id": session.id}), None);
        queue
            .as_array()
            .is_none_or(|items| items.iter().all(|item| item["id"] != priority))
    });
    wait_until(Duration::from_secs(15), || {
        turn(&ordinary)["status"] == "completed"
    });
    assert!(active.0.as_mut().unwrap().wait().unwrap().success());
    assert_eq!(turn(&head)["status"], "completed");
    // The priority prompt was absorbed into the active Turn instead of getting
    // its own Turn record; only the ordinary follow-up was claimed separately.
    let absorbed = runtime
        .block_on(client.call::<_, Value>("turn.get", &json!({"id": priority}), None))
        .unwrap()
        .into_result();
    assert!(
        absorbed.is_err(),
        "committed queue rows are not Turns: {absorbed:?}"
    );
    let assert_delivered = |client: &willdeep_runtime_client::RuntimeClient| {
        let error = runtime
            .block_on(client.call::<_, Value>(
                "turn.submit",
                &priority_submission,
                Some(uuid::Uuid::new_v4()),
            ))
            .unwrap()
            .into_result()
            .unwrap_err();
        assert_eq!(error.code, willdeep_runtime_protocol::ErrorCode::Conflict);
        assert!(!error.retryable);
        assert!(error.message.contains(priority.as_str().unwrap()));
    };
    assert_delivered(&client);
    guard.stop_daemon();
    assert_success(
        &willdeep(&home).args(["daemon", "start"]).output().unwrap(),
        "restart isolated Runtime",
    );
    let client = runtime_client(&home);
    let replayed = runtime
        .block_on(client.call::<_, Value>(
            "turn.queue.update",
            &priority_request,
            priority_request_id,
        ))
        .unwrap()
        .into_result()
        .unwrap();
    assert_eq!(replayed, pending);
    assert_delivered(&client);
    let events = read_ndjson_values(&home.join("runtime/events.ndjson"));
    assert_eq!(
        events
            .iter()
            .filter(|event| event["kind"] == "turn.queued"
                && event["message"]
                    .as_str()
                    .unwrap()
                    .contains(priority.as_str().unwrap()))
            .count(),
        1
    );
    let queue = runtime
        .block_on(client.call::<_, Value>(
            "turn.queue.list",
            &json!({"session_id": session.id}),
            None,
        ))
        .unwrap()
        .into_result()
        .unwrap();
    assert_eq!(queue, json!([]));

    let captured = provider.captured_requests.lock().unwrap();
    let prompts: Vec<_> = captured
        .iter()
        .map(|request| {
            request["messages"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|message| message["role"] == "user")
                .filter_map(|message| message["content"].as_str())
                .filter(|content| [ACTIVE, PRIORITY, ORDINARY].contains(content))
                .collect::<Vec<_>>()
        })
        .collect();
    assert_eq!(
        prompts,
        [
            vec![ACTIVE],
            vec![ACTIVE, PRIORITY],
            vec![ACTIVE, PRIORITY, ORDINARY]
        ]
    );
}
