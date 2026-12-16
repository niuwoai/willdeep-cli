use super::*;
use std::error::Error;

#[tokio::test]
async fn missing_process_reports_server_and_stage_without_configuration_secrets() {
    // A bare name searches the runner's PATH, whose inaccessible directories
    // can produce PermissionDenied instead of NotFound on Unix.
    let directory = std::env::temp_dir().join(format!(
        "willdeep-missing-mcp-{}",
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::create_dir(&directory).expect("private missing-executable fixture");
    let missing_program = directory.join("missing-mcp");
    let config = McpServerConfig {
        command: Some(missing_program.to_string_lossy().into_owned()),
        args: vec!["argument-canary".to_owned()],
        env: BTreeMap::from([("TEST_SECRET".to_owned(), "environment-canary".to_owned())]),
        ..McpServerConfig::default()
    };
    let configs = BTreeMap::from([("broken-server".to_owned(), config)]);
    let result = McpRegistry::connect(&configs).await;
    std::fs::remove_dir(&directory).expect("remove private missing-executable fixture");
    let error = match result {
        Ok(_) => panic!("missing executable unexpectedly started"),
        Err(error) => error,
    };
    let text = error.to_string();
    assert!(text.contains("\"broken-server\" (stdio)"), "{text}");
    assert!(text.contains("process spawn"), "{text}");
    assert!(!text.contains("argument-canary"), "{text}");
    assert!(!text.contains("environment-canary"), "{text}");
    let source = error.source().expect("original MCP error");
    assert!(matches!(
        source.downcast_ref::<Box<McpError>>().map(Box::as_ref),
        Some(McpError::Io(error)) if error.kind() == std::io::ErrorKind::NotFound
    ));
}

#[test]
fn startup_context_preserves_os_error_and_distinguishes_stages() {
    for stage in [
        "process spawn",
        "initialize handshake",
        "notifications/initialized",
    ] {
        let error = McpError::from(std::io::Error::from_raw_os_error(35)).during_startup(
            "resource-server",
            McpTransportKind::Stdio,
            stage,
        );
        let text = error.to_string();
        assert!(text.contains("\"resource-server\" (stdio)"), "{text}");
        assert!(text.contains(stage), "{text}");
        assert!(text.contains("os error 35"), "{text}");
        assert!(matches!(
            error.source().and_then(|source| source.downcast_ref::<Box<McpError>>().map(Box::as_ref)),
            Some(McpError::Io(error)) if error.raw_os_error() == Some(35)
        ));
    }
}

#[test]
fn startup_context_escapes_control_characters_in_server_names() {
    let error = McpError::MissingPipe.during_startup(
        "bad\nserver\u{1b}[31m",
        McpTransportKind::Stdio,
        "stdio pipe setup",
    );
    let text = error.to_string();
    assert!(!text.contains('\n'), "{text:?}");
    assert!(!text.contains('\u{1b}'), "{text:?}");
    assert!(text.contains("bad\\nserver"), "{text}");
}

#[test]
fn wrapped_http_authorization_failure_retains_status() {
    let configs = BTreeMap::from([(
        "remote".to_owned(),
        McpServerConfig {
            url: Some("https://example.invalid/mcp".to_owned()),
            ..McpServerConfig::default()
        },
    )]);
    let registry = McpRegistry::configuration_only(&configs);
    let error = McpError::Unauthorized {
        server: "remote".to_owned(),
        hint: None,
    }
    .during_startup(
        "remote",
        McpTransportKind::StreamableHttp,
        "initialize handshake",
    );
    registry.read_state().status["remote"]
        .observation
        .record::<()>(&Err(error));
    let status = registry.configuration_status();
    assert_eq!(
        status["servers"][0]["last_request"],
        "authorization_required"
    );
    assert_eq!(status["servers"][0]["authentication"]["state"], "required");
}

#[tokio::test]
async fn recoverable_http_failure_is_delivered_to_startup_warning_sink() {
    let variable = format!("WILLDEEP_TEST_MCP_{}", uuid::Uuid::new_v4().simple());
    let configs = BTreeMap::from([(
        "remote".to_owned(),
        McpServerConfig {
            url: Some("http://127.0.0.1:1/mcp".to_owned()),
            bearer_token_env: Some(variable.clone()),
            ..McpServerConfig::default()
        },
    )]);
    assert!(std::env::var_os(&variable).is_none());
    let mut warnings = Vec::new();
    let registry = McpRegistry::connect_in_with_warnings(None, &configs, |kind, name, error| {
        warnings.push((kind, name.to_owned(), error.to_string()));
    })
    .await
    .expect("a remote configuration failure is recoverable");
    assert_eq!(warnings.len(), 1);
    let (kind, name, detail) = &warnings[0];
    assert_eq!(*kind, McpStartupWarningKind::Unavailable);
    assert_eq!(name, "remote");
    assert!(detail.contains(&format!("environment variable {variable} is not set")));
    assert!(registry.server_names().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn independent_servers_initialize_concurrently() {
    use super::test_http::{Response, spawn_http_server};
    use std::sync::{Mutex, mpsc};

    let (last_started, last_start) = mpsc::channel();
    let last_start = Mutex::new(last_start);
    let (address, listener) = spawn_http_server(move |request| {
        let body: Value = serde_json::from_str(&request.body).unwrap();
        let (status, result) = match body["method"].as_str() {
            Some("initialize") => {
                if request.path == "/a" {
                    // A waits for the fifth service. Completed handshakes must
                    // free a slot even when an earlier service is still in flight.
                    let last_ready = tokio::task::block_in_place(|| {
                        last_start
                            .lock()
                            .unwrap()
                            .recv_timeout(Duration::from_secs(5))
                            .is_ok()
                    });
                    if !last_ready {
                        return Response {
                            status: 500,
                            headers: vec![],
                            body: vec![],
                        };
                    }
                } else if request.path == "/e" {
                    last_started.send(()).unwrap();
                }
                (200, json!({"protocolVersion": PROTOCOL_VERSION}))
            }
            Some("notifications/initialized") => (202, Value::Null),
            Some("tools/list") => (200, json!({"tools":[{"name":"echo"}]})),
            method => panic!("unexpected MCP fixture method {method:?}"),
        };
        Response {
            status,
            headers: vec![("Content-Type".to_owned(), "application/json".to_owned())],
            body: if status == 202 {
                Vec::new()
            } else {
                serde_json::to_vec(&json!({"jsonrpc":"2.0","id":body["id"],"result":result}))
                    .unwrap()
            },
        }
    })
    .await;
    let configs = ["a", "b", "c", "d", "e"]
        .into_iter()
        .map(|name| {
            (
                name.to_owned(),
                McpServerConfig {
                    url: Some(format!("http://{address}/{name}")),
                    ..McpServerConfig::default()
                },
            )
        })
        .collect();
    let registry = McpRegistry::connect_in_with_warnings(None, &configs, |kind, name, error| {
        panic!("unexpected warning {kind:?} for {name}: {error}")
    })
    .await;
    listener.abort();
    let tools = registry
        .unwrap()
        .definitions()
        .into_iter()
        .map(|tool| tool.name)
        .collect::<Vec<_>>();
    assert_eq!(
        tools,
        [
            "mcp__a__echo",
            "mcp__b__echo",
            "mcp__c__echo",
            "mcp__d__echo",
            "mcp__e__echo"
        ]
    );
}

#[cfg(unix)]
#[tokio::test]
async fn remote_handshake_error_reports_named_server_and_protocol_stage() {
    let script = r#"read init
printf '%s\n' '{"jsonrpc":"2.0","id":1,"error":{"code":-32603,"message":"handshake rejected"}}'
"#;
    let configs = BTreeMap::from([(
        "rejecting-server".to_owned(),
        McpServerConfig {
            command: Some("/bin/sh".to_owned()),
            args: vec!["-c".to_owned(), script.to_owned()],
            startup_timeout_seconds: 5,
            ..McpServerConfig::default()
        },
    )]);
    let error = match McpRegistry::connect(&configs).await {
        Ok(_) => panic!("rejected initialization unexpectedly succeeded"),
        Err(error) => error,
    };
    let text = error.to_string();
    assert!(text.contains("\"rejecting-server\" (stdio)"), "{text}");
    assert!(text.contains("initialize handshake"), "{text}");
    assert!(text.contains("handshake rejected"), "{text}");
}

#[tokio::test]
async fn deferred_registry_skips_disabled_servers_and_finishes_after_failures() {
    let configs = BTreeMap::from([(
        "off".to_owned(),
        McpServerConfig {
            enabled: false,
            command: Some("never-start".into()),
            ..Default::default()
        },
    )]);
    let registry = McpRegistry::deferred_in(std::env::temp_dir(), configs, |_, _, _| panic!());
    assert!(registry.is_empty());
    registry.ensure_connected().await;
    assert_eq!(
        registry.configuration_status()["servers"][0]["connection"],
        "disabled"
    );

    let invalid = BTreeMap::from([("broken".into(), McpServerConfig::default())]);
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let registry = McpRegistry::deferred_in(std::env::temp_dir(), invalid, move |kind, name, _| {
        tx.send((kind, name.to_owned())).unwrap();
    });
    assert!(rx.try_recv().is_err());
    registry.ensure_connected().await;
    assert_eq!(
        rx.try_recv().unwrap(),
        (McpStartupWarningKind::Unavailable, "broken".into())
    );
    assert!(registry.is_empty());
    assert_eq!(
        registry.configuration_status()["servers"][0]["connection"],
        "invalid_configuration"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn reload_in_updates_shared_registry_for_added_and_removed_servers() {
    let script = r#"while IFS= read -r line; do
  case "$line" in
    *'"method":"initialize"'*)
      printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-06-18","capabilities":{},"serverInfo":{"name":"demo","version":"1"}}}'
      ;;
    *'"method":"tools/list"'*)
      printf '%s\n' '{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"ping","description":"Ping tool","inputSchema":{"type":"object"}}]}}'
      ;;
  esac
done"#;
    let registry = McpRegistry::default();
    let consumer = registry.clone();
    assert!(consumer.is_empty());

    let added = BTreeMap::from([(
        "demo".to_owned(),
        McpServerConfig {
            command: Some("/bin/sh".to_owned()),
            args: vec!["-c".to_owned(), script.to_owned()],
            startup_timeout_seconds: 5,
            ..McpServerConfig::default()
        },
    )]);
    let mut warnings = Vec::new();
    registry
        .reload_in(None, &added, |kind, name, error| {
            warnings.push(format!("{kind:?}:{name}:{error}"));
        })
        .await;
    assert!(warnings.is_empty(), "{warnings:?}");
    assert!(!consumer.is_empty());
    assert!(consumer.has_server("demo"));
    assert_eq!(consumer.server_names(), vec!["demo".to_owned()]);
    assert!(consumer.handles("mcp__demo__ping"));

    registry
        .reload_in(None, &BTreeMap::new(), |_, _, _| {
            panic!("unexpected warning")
        })
        .await;
    assert!(consumer.is_empty());
    assert!(!consumer.has_server("demo"));
    assert!(!consumer.handles("mcp__demo__ping"));
}
