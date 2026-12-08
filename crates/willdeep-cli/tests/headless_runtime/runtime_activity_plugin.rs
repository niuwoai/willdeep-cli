use super::*;
use reqwest::StatusCode;
use serde_json::{Value, json};

const PLUGIN: &str = "willdeep-runtime-activity";

#[test]
fn runtime_activity_plugin_uses_bundled_assets_and_the_host_attention_scope() {
    let _serial = process_test_guard();
    let root = temporary_root();
    let home = root.join("home");
    let workspace = root.join("workspace");
    let other = root.join("other");
    for dir in [&home, &workspace, &other] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let workspace = workspace.canonicalize().unwrap();
    let other = other.canonicalize().unwrap();
    let provider = MockProvider::start_with_mode(MockMode::WaitRootThenRetryChild);
    let config = root.join("config.toml");
    write_private_config(&config, provider.api_base());
    let mut guard = TestGuard::new(root.clone(), home.clone());
    let mut session =
        willdeep_core::Session::new(workspace.clone(), None, "Runtime activity fixture");
    session.config = Some(config.clone());
    willdeep_core::SessionStore::new(&home)
        .save(&mut session)
        .unwrap();
    let turn = willdeep(&home)
        .args([
            "run",
            "--config",
            path_text(&config),
            "--workspace",
            path_text(&workspace),
            "--session",
            &session.id.to_string(),
            "wait for user input",
        ])
        .output()
        .unwrap();
    assert_eq!(
        turn.status.code(),
        Some(4),
        "{}",
        String::from_utf8_lossy(&turn.stderr)
    );

    let listen = free_loopback_address();
    let mut web = ChildGuard(Some(
        willdeep(&home)
            .args([
                "--web",
                "--listen",
                &listen,
                "--config",
                path_text(&config),
                "--workspace",
                path_text(&workspace),
                "--web-workspace",
                path_text(&other),
            ])
            .spawn()
            .unwrap(),
    ));
    let base = format!("http://{listen}");
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .build()
            .unwrap();
        await_web_health(&client, &base).await;
        let plugin = format!("{base}/api/plugins/{PLUGIN}");
        let scope = json!({"workspace":workspace, "session":session.id});
        let activity = || {
            client
                .post(format!("{plugin}/runtime-activity"))
                .json(&scope)
        };
        let agent_runs = |workspace: &std::path::Path, session: uuid::Uuid, agent: uuid::Uuid| {
            client
                .post(format!("{plugin}/runtime-activity/agent-runs"))
                .json(&json!({"workspace":workspace,"session":session,"agent_id":agent}))
        };
        let workflows = |workspace: &std::path::Path, session: uuid::Uuid| {
            client
                .post(format!("{plugin}/runtime-activity/workflows"))
                .json(&json!({"workspace":workspace,"session":session}))
        };
        let catalog: Value = client
            .get(format!("{base}/api/plugins?locale=zh-CN&review=true"))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        let package = catalog["plugins"]
            .as_array()
            .unwrap()
            .iter()
            .find(|package| package["id"] == PLUGIN)
            .expect("discover bundled activity without a separate install");
        assert_eq!(package["enabled"], false);
        assert_eq!(
            package["permissions"],
            json!(["runtime.activity.read", "runtime.activity.control"])
        );
        assert_eq!(package["mcp_servers"], json!([]));
        assert_eq!(
            activity().send().await.unwrap().status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            agent_runs(&workspace, session.id, uuid::Uuid::new_v4())
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            workflows(&workspace, session.id)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::FORBIDDEN
        );

        client.post(format!("{plugin}/approve")).json(&json!({
            "source": package["source"], "version": package["version"], "digest": package["digest"],
        })).send().await.unwrap().error_for_status().unwrap();
        let toggle = |enabled| {
            client
                .post(format!("{plugin}/enabled"))
                .json(&json!({"enabled": enabled}))
        };
        toggle(true)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        let catalog: Value = client
            .get(format!("{base}/api/plugins?locale=zh-CN"))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        let package = catalog["plugins"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["id"] == PLUGIN)
            .unwrap();
        let destination = &package["destinations"][0];
        assert_eq!(destination["title"], "Runtime 活动");
        let page_url = destination["page_url"].as_str().unwrap();
        let assets_url = page_url.rsplit_once('/').unwrap().0;
        let page = client
            .get(format!("{base}{page_url}"))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        assert!(
            page.headers()["content-security-policy"]
                .to_str()
                .unwrap()
                .contains("connect-src 'none'")
        );
        assert!(page.text().await.unwrap().contains("runtimeActivityRead"));
        for file in ["activity.js", "activity.css", "strings.js"] {
            assert!(
                !client
                    .get(format!("{base}{assets_url}/{file}"))
                    .send()
                    .await
                    .unwrap()
                    .error_for_status()
                    .unwrap()
                    .bytes()
                    .await
                    .unwrap()
                    .is_empty()
            );
        }
        let summary: Value = activity()
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(summary["attention"]["total"], 1);
        assert_eq!(
            summary["attention"]["items"][0]["session_id"],
            session.id.to_string()
        );
        assert_eq!(
            summary["attention"]["items"][0]["statuses"],
            json!(["waiting_answer"])
        );
        assert!(
            summary["session"]["tasks"]["items"]
                .as_array()
                .is_some_and(|items| !items.is_empty())
        );
        assert!(!summary.to_string().contains("keep the root active?"));

        let agent_id = summary["session"]["agents"]["items"]
            .as_array()
            .and_then(|items| items.first())
            .and_then(|agent| agent["id"].as_str())
            .expect("runtime activity exposes an Agent in the current session")
            .parse::<uuid::Uuid>()
            .unwrap();
        assert!(
            summary["session"]["agents"]["items"][0]
                .get("profile")
                .is_some()
        );
        assert!(
            summary["session"]["tasks"]["items"]
                .as_array()
                .unwrap()
                .iter()
                .all(|task| task.get("exit_code").is_some() && task.get("profile").is_some())
        );
        let runs: Value = agent_runs(&workspace, session.id, agent_id)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(runs["runs"].is_array());
        assert!(
            runs["runs"]
                .as_array()
                .unwrap()
                .iter()
                .all(|run| { run.get("report").is_none() && run.get("request_id").is_none() })
        );
        assert!(!runs.to_string().contains("keep the root active?"));
        let workflow_runs: Value = workflows(&workspace, session.id)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(workflow_runs["runs"]["total"], json!(0));
        assert!(
            workflow_runs["runs"]["items"]
                .as_array()
                .unwrap()
                .is_empty()
        );

        for (path, body) in [
            (
                format!("{plugin}/runtime-activity/agent-runs"),
                json!({"workspace":other,"session":session.id,"agent_id":agent_id}),
            ),
            (
                format!("{plugin}/runtime-activity/agent-runs"),
                json!({"workspace":workspace,"session":session.id,"agent_id":uuid::Uuid::new_v4()}),
            ),
            (
                format!("{plugin}/runtime-activity/agent-runs"),
                json!({"workspace":workspace,"session":uuid::Uuid::new_v4(),"agent_id":agent_id}),
            ),
            (
                format!("{plugin}/runtime-activity/workflows"),
                json!({"workspace":other,"session":session.id}),
            ),
            (
                format!("{plugin}/runtime-activity/workflows"),
                json!({"workspace":workspace,"session":uuid::Uuid::new_v4()}),
            ),
            (
                format!("{base}/api/plugins/willdeep-token-stats/runtime-activity/agent-runs"),
                json!({"workspace":workspace,"session":session.id,"agent_id":agent_id}),
            ),
        ] {
            let result = client.post(path).json(&body).send().await.unwrap();
            assert_eq!(result.status(), StatusCode::FORBIDDEN, "{body}");
        }

        for (path, expected) in [
            (format!("{plugin}/runtime-activity"), StatusCode::FORBIDDEN),
            (
                format!("{base}/api/plugins/willdeep-token-stats/runtime-activity"),
                StatusCode::FORBIDDEN,
            ),
        ] {
            let result = client
                .post(path)
                .json(&json!({"workspace":other, "session":session.id}))
                .send()
                .await
                .unwrap();
            assert_eq!(result.status(), expected);
        }
        let other_scope: Value = client
            .post(format!("{plugin}/runtime-activity"))
            .json(&json!({"workspace":other,"session":null}))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        // The page lists every registered Workspace: a scope naming another
        // directory does not narrow the pending list anymore.
        assert_eq!(other_scope["attention"]["total"], json!(1));
        assert_eq!(
            other_scope["attention"]["items"][0]["project"],
            json!("workspace")
        );
        assert_eq!(other_scope["session"], Value::Null);
        toggle(false)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        assert_eq!(
            activity().send().await.unwrap().status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            agent_runs(&workspace, session.id, agent_id)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            workflows(&workspace, session.id)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::FORBIDDEN
        );
        toggle(true)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        assert_eq!(activity().send().await.unwrap().status(), StatusCode::OK);
        assert_eq!(
            agent_runs(&workspace, session.id, agent_id)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
        assert_eq!(
            workflows(&workspace, session.id)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );

        let current_session = session.id.to_string();
        let host_activity: Value = client
            .get(format!("{base}/api/runtime/activity"))
            .query(&[
                ("workspace", path_text(&workspace)),
                ("session", &current_session),
            ])
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(
            host_activity["attention_count"],
            summary["attention"]["total"]
        );
        let question = host_activity["gates"]
            .as_array()
            .unwrap()
            .iter()
            .find(|gate| gate["kind"] == "question")
            .expect("host keeps the original question");
        let question_id = question["id"].as_str().unwrap();
        assert!(!summary.to_string().contains(question_id));
        let host_answer = format!("{base}/api/runtime/questions/{question_id}/answer");
        let reply = client
            .post(host_answer)
            .json(&json!({
                "workspace":workspace, "session":session.id, "answer":"yes",
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(reply.status(), StatusCode::NO_CONTENT);
        let refreshed: Value = activity()
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(
            refreshed["attention"]["items"]
                .as_array()
                .unwrap()
                .iter()
                .all(|item| {
                    !item["statuses"]
                        .as_array()
                        .unwrap()
                        .contains(&json!("waiting_answer"))
                })
        );
    });
    web.stop();
    guard.stop_daemon();
}
