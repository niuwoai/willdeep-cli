use super::*;
use std::{fs, path::PathBuf, time::Duration};

const SERVICE: &str = "some-im";
const ORIGIN: &str = "https://some.im";
const CANARY: &str = "fake-key-credential-api-never-echo-this";

struct Fixture {
    home: PathBuf,
    config: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let home = std::env::temp_dir().join(format!("willdeep-key-api-{}", Uuid::new_v4()));
        fs::create_dir(&home).unwrap();
        let config = home.join("config.toml");
        fs::write(&config, "version = 1\n").unwrap();
        Self { home, config }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.home);
    }
}

#[test]
fn local_writes_require_exact_loopback_origin_and_credential_header() {
    let mut headers = HeaderMap::new();
    headers.insert(header::HOST, "127.0.0.1:8271".parse().unwrap());
    headers.insert("x-willdeep-credentials", "1".parse().unwrap());
    assert!(local_request(&headers, false));
    assert!(!local_request(&headers, true));
    headers.insert(header::ORIGIN, "http://127.0.0.1:8271".parse().unwrap());
    headers.insert("sec-fetch-site", "same-origin".parse().unwrap());
    assert!(local_request(&headers, true));
    for (field, value) in [
        ("origin", "http://127.0.0.1:8272"),
        ("origin", "https://other.example.test"),
        ("sec-fetch-site", "cross-site"),
        ("sec-fetch-site", "same-site"),
        ("x-willdeep-credentials", "0"),
    ] {
        let mut rejected = headers.clone();
        rejected.insert(field, value.parse().unwrap());
        assert!(!local_request(&rejected, true), "{field}: {value}");
        assert!(!local_request(&rejected, false), "{field}: {value}");
    }
    for host in [
        "notlocalhost",
        "127.0.0.1.example.test",
        "10.0.0.1:8271",
        "user@localhost",
    ] {
        let mut rejected = headers.clone();
        rejected.insert(header::HOST, host.parse().unwrap());
        rejected.insert(header::ORIGIN, format!("http://{host}").parse().unwrap());
        assert!(!local_request(&rejected, true), "{host}");
    }
    headers.remove("x-willdeep-credentials");
    assert!(!local_request(&headers, true));
}

#[test]
fn webkit_null_origin_is_allowed_only_for_same_origin_loopback_credential_requests() {
    let mut headers = HeaderMap::new();
    headers.insert(header::HOST, "127.0.0.1:8271".parse().unwrap());
    headers.insert(header::ORIGIN, "null".parse().unwrap());
    headers.insert("sec-fetch-site", "same-origin".parse().unwrap());
    headers.insert("x-willdeep-credentials", "1".parse().unwrap());
    assert!(local_request(&headers, true));
    assert!(local_request(&headers, false));

    // Missing Sec-Fetch-Site must be rejected even with Origin: null + credential header.
    let mut missing_site = headers.clone();
    missing_site.remove("sec-fetch-site");
    assert!(!local_request(&missing_site, true));
    assert!(!local_request(&missing_site, false));

    // Cross-site / same-site with Origin: null must be rejected.
    for site in ["cross-site", "same-site", "none"] {
        let mut bad_site = headers.clone();
        bad_site.insert("sec-fetch-site", site.parse().unwrap());
        assert!(!local_request(&bad_site, true), "site={site}");
        assert!(!local_request(&bad_site, false), "site={site}");
    }

    // Without the custom credential header, same_origin_loopback must still reject Origin: null.
    let mut no_cred = headers.clone();
    no_cred.remove("x-willdeep-credentials");
    assert!(!same_origin_loopback(&no_cred, true));
    assert!(!same_origin_loopback(&no_cred, false));

    // Non-loopback host with Origin: null must be rejected.
    let mut remote_host = headers.clone();
    remote_host.insert(header::HOST, "10.0.0.1:8271".parse().unwrap());
    assert!(!local_request(&remote_host, true));

    // Duplicate origin / sec-fetch-site / credential headers must be rejected.
    for (field, extra) in [
        ("origin", "http://127.0.0.1:8271"),
        ("sec-fetch-site", "cross-site"),
        ("x-willdeep-credentials", "1"),
    ] {
        let mut dup = headers.clone();
        dup.append(field, extra.parse().unwrap());
        assert!(!local_request(&dup, true), "dup {field}");
    }
}

#[test]
fn http_gateway_scope_is_narrow() {
    for base in ["http://127.0.0.1:3425/v1", "http://[::1]:11434/v1"] {
        assert!(origin(base).is_err());
        assert!(provider_origin("cloud", base).is_err());
        assert!(provider_origin("ollama-gateway", base).is_ok());
    }
    for base in [
        "http://127.0.0.1.example.test",
        "http://192.168.1.1",
        "http://localhost",
        "http://user@127.0.0.1",
        "http://127.0.0.1?x=1",
    ] {
        assert!(provider_origin("magpie-gateway", base).is_err());
    }
}

#[test]
fn provider_origin_is_canonical_https_and_carries_no_credentials() {
    assert_eq!(origin("https://SOME.im:443/v1/").unwrap(), ORIGIN);
    assert_eq!(
        origin("https://media.test:8443/v1").unwrap(),
        "https://media.test:8443"
    );
    for base in [
        "http://some.im/v1",
        "https://user@some.im/v1",
        "https://user:pass@some.im/v1",
        "https://some.im/v1?token=value",
        "https://some.im/v1#fragment",
        "not a url",
    ] {
        assert!(origin(base).is_err());
    }
}

#[tokio::test]
async fn management_only_accepts_known_service_and_origin_and_never_returns_values() {
    let f = Fixture::new();
    let save = |service: &str, origin: &str| Action::Save {
        service: service.into(),
        origin: origin.into(),
        value: CANARY.into(),
    };
    let delete = |service: &str, origin: &str| Action::Delete {
        service: service.into(),
        origin: origin.into(),
    };
    for (service, target) in [("unknown", ORIGIN), (SERVICE, "https://elsewhere.test")] {
        for action in [save(service, target), delete(service, target)] {
            let error = submit(&f.home, &f.config, action).await.unwrap_err();
            assert!(!format!("{error:?}").contains(CANARY));
        }
        assert!(
            !credentials::configured(&f.home, service, target)
                .await
                .unwrap()
        );
    }
    submit(&f.home, &f.config, save(SERVICE, ORIGIN))
        .await
        .unwrap();
    let view = status(&f.home, &f.config).await.unwrap();
    assert!(
        view.services
            .iter()
            .any(|s| s.service == SERVICE && s.origin == ORIGIN && s.configured)
    );
    assert!(!serde_json::to_string(&view).unwrap().contains(CANARY));
    assert_eq!(fs::read_to_string(&f.config).unwrap(), "version = 1\n");
    submit(&f.home, &f.config, delete(SERVICE, ORIGIN))
        .await
        .unwrap();
    assert!(
        !credentials::configured(&f.home, SERVICE, ORIGIN)
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn pending_submission_is_one_time_and_only_the_waiting_adapter_receives_the_value() {
    let f = Fixture::new();
    let home = f.home.clone();
    let task = tokio::spawn(async move {
        credentials::request(&home, SERVICE, ORIGIN, "Generate image").await
    });
    let id = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Some(item) = pending(&f.home).await.first() {
                return item.id;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let before = status(&f.home, &f.config).await.unwrap();
    assert_eq!(before.pending.len(), 1);
    assert_eq!(before.pending[0].id, id);
    assert!(!serde_json::to_string(&before).unwrap().contains(CANARY));
    let once = || Action::Provide {
        id,
        value: CANARY.into(),
        remember: false,
    };
    submit(&f.home, &f.config, once()).await.unwrap();
    assert_eq!(task.await.unwrap().unwrap().expose(), CANARY);
    let after = status(&f.home, &f.config).await.unwrap();
    assert!(after.pending.is_empty());
    assert!(after.services.iter().all(|s| !s.configured));
    assert!(!serde_json::to_string(&after).unwrap().contains(CANARY));
    // No daemon state in this isolated home. A replay also fails closed on
    // the remote path without opening a listener or issuing an HTTP request.
    let replay = submit(&f.home, &f.config, once()).await.unwrap_err();
    assert!(!format!("{replay:?}").contains(CANARY));
    assert_eq!(fs::read_to_string(&f.config).unwrap(), "version = 1\n");
}

#[tokio::test]
async fn unavailable_keychain_still_allows_one_private_request_without_overwriting() {
    let f = Fixture::new();
    let service = "unavailable";
    fs::write(&f.config, "version = 1\n[providers.unavailable]\nprovider = 'openai-compatible'\napi_base = 'https://some.im/v1'\nmodel = 'test'\n").unwrap();
    let view = status(&f.home, &f.config).await.unwrap();
    assert!(!view.persistent);
    assert!(
        view.services
            .iter()
            .any(|s| s.service == service && s.origin == ORIGIN)
    );
    assert!(
        credentials::request(&f.home, service, "http://invalid.test", "Fixture")
            .await
            .is_err()
    );
    let home = f.home.clone();
    let task =
        tokio::spawn(async move { credentials::request(&home, service, ORIGIN, "Fixture").await });
    let item = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Some(item) = credentials::pending(&f.home).pop() {
                return item;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(!item.can_remember);
    let action = |remember| Action::Provide {
        id: item.id,
        value: CANARY.into(),
        remember,
    };
    assert!(submit(&f.home, &f.config, action(true)).await.is_err());
    submit(&f.home, &f.config, action(false)).await.unwrap();
    assert_eq!(task.await.unwrap().unwrap().expose(), CANARY);
    assert!(credentials::pending(&f.home).is_empty());
    assert!(!fs::read_to_string(&f.config).unwrap().contains(CANARY));
}

#[tokio::test]
async fn background_adapters_never_prompt_and_never_follow_a_changed_origin() {
    let f = Fixture::new();
    let host = PluginAiHost {
        home: &f.home,
        config_path: &f.config,
        usage_context: Some((Uuid::new_v4(), f.home.clone())),
        production_prompt: true,
        production_session: None,
        origin_session: None,
        workspaces: vec![f.home.clone()],
    };
    let request = || adapter_key(&host, SERVICE, "https://some.im/v1", "fixture");
    assert!(
        tokio::time::timeout(Duration::from_secs(1), request())
            .await
            .unwrap()
            .is_err()
    );
    assert!(pending(&f.home).await.is_empty());
    credentials::save(&f.home, SERVICE, ORIGIN, CANARY.into())
        .await
        .unwrap();
    assert_eq!(request().await.ok().unwrap().expose(), CANARY);
    assert!(
        adapter_key(&host, SERVICE, "https://elsewhere.test/v1", "fixture")
            .await
            .is_err()
    );
    assert!(
        adapter_key(&host, "another", ORIGIN, "fixture")
            .await
            .is_err()
    );
    let profile = crate::config::ProviderProfile {
        api_base: Some(format!("{ORIGIN}/v1")),
        ..Default::default()
    };
    assert_eq!(
        profile_key(&f.home, SERVICE, &profile, ORIGIN)
            .await
            .unwrap()
            .expose(),
        CANARY
    );
    assert!(
        profile_key(&f.home, SERVICE, &profile, "https://elsewhere.test")
            .await
            .is_err()
    );
    assert!(
        profile_key(&f.home, SERVICE, &profile, "http://some.im")
            .await
            .is_err()
    );
    assert!(
        profile_key(
            &f.home,
            crate::magpie_integration::PROFILE_ID,
            &profile,
            ORIGIN
        )
        .await
        .is_err()
    );
    assert!(pending(&f.home).await.is_empty());
    credentials::delete(&f.home, SERVICE, ORIGIN).await.unwrap();
}

#[test]
fn reject_echo_in_remote_results_including_nested_tool_arguments() {
    use serde_json::json;
    for response in [
        json!({"text": format!("Bearer {CANARY}")}),
        json!({"data":[{"url":format!("https://example.test/?q={CANARY}")}]}),
        json!({"toolCalls":[{"arguments":{"name":CANARY}}]}),
        json!({(CANARY): "value"}),
    ] {
        assert!(reject_echo(&response, CANARY).is_err());
    }
    assert!(reject_echo(&json!({"text":"done", "toolCalls":[]}), CANARY).is_ok());
}

#[tokio::test]
async fn migrate_inline_key_preserves_other_settings_and_checks_old_origin() {
    let f = Fixture::new();
    let source = format!(
        "# retained\nversion = 1\n[providers.preview]\napi_base = '{ORIGIN}/v1'\napi_key = '{CANARY}'\nmodel = 'test-model'\n"
    );
    crate::model_routing::write_private_atomic(&f.config, source.as_bytes()).unwrap();
    let status = status(&f.home, &f.config).await.unwrap();
    assert!(
        status
            .services
            .iter()
            .any(|s| s.service == "preview" && s.inline)
    );
    assert!(!serde_json::to_string(&status).unwrap().contains(CANARY));
    let migrate = |origin: &str| Action::Migrate {
        service: "preview".into(),
        origin: origin.into(),
    };
    assert!(
        submit(&f.home, &f.config, migrate("https://elsewhere.test"))
            .await
            .is_err()
    );
    assert_eq!(fs::read_to_string(&f.config).unwrap(), source);
    submit(&f.home, &f.config, migrate(ORIGIN)).await.unwrap();
    assert_eq!(
        fs::read_to_string(&f.config).unwrap(),
        source.replace(&format!("api_key = '{CANARY}'\n"), "")
    );
    assert_eq!(
        credentials::lookup(&f.home, "preview", ORIGIN)
            .await
            .unwrap()
            .unwrap()
            .expose(),
        CANARY
    );
}

#[tokio::test]
async fn migration_never_overwrites_another_key_or_erases_inline_key_when_locked() {
    for name in ["preview", "locked", "unavailable"] {
        let f = Fixture::new();
        let source = format!(
            "version = 1\n[providers.{name}]\napi_base = '{ORIGIN}/v1'\napi_key = '{CANARY}'\nmodel = 'test-model'\n"
        );
        crate::model_routing::write_private_atomic(&f.config, source.as_bytes()).unwrap();
        if name == "preview" {
            credentials::save(&f.home, name, ORIGIN, "previous-key".into())
                .await
                .unwrap();
        }
        let error = provider::migrate(&f.home, &f.config, name, ORIGIN)
            .await
            .unwrap_err();
        assert!(!format!("{error:?}").contains(CANARY));
        assert_eq!(fs::read_to_string(&f.config).unwrap(), source);
        if name == "preview" {
            assert_eq!(
                credentials::lookup(&f.home, name, ORIGIN)
                    .await
                    .unwrap()
                    .unwrap()
                    .expose(),
                "previous-key"
            );
        }
    }
}

#[tokio::test]
async fn foreground_profile_key_prompts_once_and_never_follows_an_override() {
    let f = Fixture::new();
    let profile = crate::config::ProviderProfile {
        api_base: Some(format!("{ORIGIN}/v1")),
        ..Default::default()
    };
    assert!(
        profile_key_for_turn(&f.home, SERVICE, &profile, "https://elsewhere.test", true)
            .await
            .is_err()
    );
    assert!(
        profile_key(&f.home, SERVICE, &profile, ORIGIN)
            .await
            .is_err()
    );
    assert!(credentials::pending(&f.home).is_empty());
    let home = f.home.clone();
    let worker =
        tokio::spawn(
            async move { profile_key_for_turn(&home, SERVICE, &profile, ORIGIN, true).await },
        );
    let item = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if let Some(item) = credentials::pending(&f.home).pop() {
                break item;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(item.origin, ORIGIN);
    credentials::provide(&f.home, item.id, CANARY.into(), false)
        .await
        .unwrap();
    assert_eq!(worker.await.unwrap().unwrap().expose(), CANARY);
    assert!(credentials::pending(&f.home).is_empty());
    assert!(
        !credentials::configured(&f.home, SERVICE, ORIGIN)
            .await
            .unwrap()
    );
}
