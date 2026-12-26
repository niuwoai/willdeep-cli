use super::*;

struct Fixture {
    root: std::path::PathBuf,
    path: std::path::PathBuf,
}

impl Fixture {
    fn new(contents: &str) -> Self {
        let root =
            std::env::temp_dir().join(format!("reasoning-settings-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("config.toml");
        std::fs::write(&path, contents).unwrap();
        Self { root, path }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.root).unwrap();
    }
}

fn update(contents: &str, reasoning: serde_json::Value) -> ProviderUpdate {
    serde_json::from_value(serde_json::json!({
        "revision": crate::model_routing::revision(contents),
        "id": "preview",
        "provider": "openai-compatible",
        "api": "chat-completions",
        "api_base": "",
        "api_key": "",
        "model": "summary-model",
        "set_default": true,
        "reasoning_only": true,
        "reasoning": reasoning,
    }))
    .unwrap()
}

fn without_reasoning(contents: &str) -> toml::Value {
    let mut value: toml::Value = toml::from_str(contents).unwrap();
    value["providers"]["preview"]
        .as_table_mut()
        .unwrap()
        .remove("reasoning");
    value
}

#[tokio::test]
async fn reasoning_only_preserves_hidden_connection_fields_and_default_provider() {
    for connection in [
        "api_base_env = 'TEST_PROVIDER_BASE'\napi_key_env = 'TEST_PROVIDER_KEY'\n",
        "api_base = 'https://api.anthropic.com'\napi_key_env = 'TEST_PROVIDER_KEY'\n",
        "provider = 'anthropic'\napi_base = 'https://api.anthropic.com'\napi_key_env = 'TEST_PROVIDER_KEY'\n",
    ] {
        let source = format!(
            "version = 1\ndefault_provider = 'other'\n[providers.other]\nmodel = 'other-model'\n[providers.preview]\n{connection}model = 'existing-model'\nmax_output_tokens = 8192\n"
        );
        let fixture = Fixture::new(&source);
        let profile = serde_json::json!({
            "default_level": "balanced", "parameter": "reasoning_effort",
            "levels": {"balanced": "medium", "deep": "high"}
        });
        save_provider(
            &fixture.path,
            &fixture.root,
            update(&source, profile.clone()),
        )
        .await
        .unwrap();
        let saved = std::fs::read_to_string(&fixture.path).unwrap();
        assert_eq!(without_reasoning(&saved), without_reasoning(&source));
        let settings = read_settings(&fixture.path, Some(&fixture.root))
            .await
            .unwrap();
        let reasoning = settings
            .providers
            .iter()
            .find(|p| p.id == "preview")
            .unwrap()
            .reasoning
            .as_ref()
            .unwrap();
        assert_eq!(serde_json::to_value(reasoning).unwrap(), profile);
    }
}

#[tokio::test]
async fn reasoning_only_replaces_scalar_mappings_and_clears_the_profile() {
    let source = "version = 1\n[providers.preview]\napi_base_env = 'TEST_PROVIDER_BASE'\napi_key_env = 'TEST_PROVIDER_KEY'\nmodel = 'existing-model'\n[providers.preview.reasoning]\ndefault_level = 'old'\nparameter = 'reasoning_effort'\n[providers.preview.reasoning.levels]\nold = 'low'\n";
    let fixture = Fixture::new(source);
    let profile = serde_json::json!({
        "default_level": "__proto__", "parameter": "reasoning.effort",
        "levels": {"__proto__": "high", "budget": 4096, "disabled": false}
    });
    save_provider(
        &fixture.path,
        &fixture.root,
        update(source, profile.clone()),
    )
    .await
    .unwrap();
    let saved = std::fs::read_to_string(&fixture.path).unwrap();
    let settings = read_settings(&fixture.path, Some(&fixture.root))
        .await
        .unwrap();
    assert_eq!(
        serde_json::to_value(settings.providers[0].reasoning.as_ref().unwrap()).unwrap(),
        profile
    );
    assert_eq!(without_reasoning(&saved), without_reasoning(source));

    save_provider(
        &fixture.path,
        &fixture.root,
        update(&saved, serde_json::Value::Null),
    )
    .await
    .unwrap();
    let cleared = read_settings(&fixture.path, Some(&fixture.root))
        .await
        .unwrap();
    let reasoning = cleared.providers[0].reasoning.as_ref().unwrap();
    assert!(reasoning.levels.is_empty());
    assert_eq!(reasoning.default_level, None);
    assert_eq!(reasoning.parameter, None);
    assert_eq!(
        without_reasoning(&std::fs::read_to_string(&fixture.path).unwrap()),
        without_reasoning(source)
    );
}

#[tokio::test]
async fn reasoning_only_rejects_stale_missing_or_invalid_updates_without_writing() {
    let source = "version = 1\n[providers.preview]\nmodel = 'existing-model'\n";
    let fixture = Fixture::new(source);
    let profile = serde_json::json!({"default_level": "deep", "levels": {"deep": "high"}});
    for case in [
        "stale",
        "missing_provider",
        "omitted_reasoning",
        "invalid_default",
    ] {
        let mut request = update(source, profile.clone());
        match case {
            "stale" => request.revision = "stale".into(),
            "missing_provider" => request.id = "missing".into(),
            "omitted_reasoning" => request.reasoning = None,
            "invalid_default" => {
                request
                    .reasoning
                    .as_mut()
                    .unwrap()
                    .as_mut()
                    .unwrap()
                    .default_level = Some("unknown".into())
            }
            _ => unreachable!(),
        }
        assert!(
            save_provider(&fixture.path, &fixture.root, request)
                .await
                .is_err(),
            "{case}"
        );
        assert_eq!(
            std::fs::read_to_string(&fixture.path).unwrap(),
            source,
            "{case}"
        );
    }
}

#[tokio::test]
async fn inline_reasoning_tables_can_be_updated_and_cleared_without_touching_connections() {
    for mapping in [
        "[providers.preview.reasoning]\ndefault_level = 'balanced'\nparameter = 'reasoning_effort'\nlevels = { balanced = 'medium', deep = 'high' } # keep this comment\n",
        "reasoning = { default_level = 'balanced', parameter = 'reasoning_effort', levels = { balanced = 'medium', deep = 'high' } } # keep this comment\n",
    ] {
        let source = format!(
            "version = 1\n[providers.preview]\napi_base_env = 'TEST_PROVIDER_BASE'\napi_key_env = 'TEST_PROVIDER_KEY'\nmodel = 'existing-model'\n{mapping}"
        );
        let fixture = Fixture::new(&source);
        let profile = serde_json::json!({
            "default_level": "budget", "parameter": "thinking.budget_tokens",
            "levels": {"budget": 8192, "disabled": false, "__proto__": "high"}
        });
        save_provider(
            &fixture.path,
            &fixture.root,
            update(&source, profile.clone()),
        )
        .await
        .unwrap();
        let saved = std::fs::read_to_string(&fixture.path).unwrap();
        assert!(saved.contains("# keep this comment"));
        assert_eq!(without_reasoning(&saved), without_reasoning(&source));
        let settings = read_settings(&fixture.path, Some(&fixture.root))
            .await
            .unwrap();
        assert_eq!(
            serde_json::to_value(settings.providers[0].reasoning.as_ref().unwrap()).unwrap(),
            profile
        );

        save_provider(
            &fixture.path,
            &fixture.root,
            update(&saved, serde_json::Value::Null),
        )
        .await
        .unwrap();
        let cleared = std::fs::read_to_string(&fixture.path).unwrap();
        let settings = read_settings(&fixture.path, Some(&fixture.root))
            .await
            .unwrap();
        let reasoning = settings.providers[0].reasoning.as_ref().unwrap();
        assert!(reasoning.levels.is_empty());
        assert_eq!(reasoning.default_level, None);
        assert_eq!(reasoning.parameter, None);
        assert!(cleared.contains("# keep this comment"));
        assert_eq!(without_reasoning(&cleared), without_reasoning(&source));
    }
}

#[test]
fn omitted_reasoning_preserves_the_existing_mapping() {
    let source = "[providers.preview.reasoning]\ndefault_level = 'deep'\n[providers.preview.reasoning.levels]\ndeep = 'high'\n";
    let old: crate::config::ConfigFile = toml::from_str(source).unwrap();
    let existing = old.providers["preview"].reasoning.as_ref();
    assert_eq!(
        patch_reasoning(source, "providers.preview", existing, &None).unwrap(),
        source
    );
}

#[tokio::test]
async fn provider_source_distinguishes_local_markers_without_exposing_keys() {
    let source = r#"version = 1
[providers.local]
api_base = "http://127.0.0.1:19849/v1"
api_key = "magpie-willdeep"
[providers.cloud]
api_base = "https://example.invalid/v1"
api_key = "magpie-willdeep"
[providers.env]
api_key_env = "TEST_PROVIDER_KEY"
"#;
    let fixture = Fixture::new(source);
    let snapshot = read_settings(&fixture.path, None).await.unwrap();
    for (id, expected) in [
        ("local", "gateway"),
        ("cloud", "inline"),
        ("env", "environment"),
    ] {
        let item = snapshot
            .providers
            .iter()
            .find(|item| item.id == id)
            .unwrap();
        assert_eq!(item.credential_source, expected);
    }
    let json = serde_json::to_string(&snapshot).unwrap();
    assert!(!json.contains("magpie-willdeep") && !json.contains("TEST_PROVIDER_KEY"));
}

#[tokio::test]
async fn managed_provider_reports_presence_and_keeps_secrets_out_of_the_legacy_form() {
    let source = "version = 1\n[providers.preview]\nprovider = 'openai-compatible'\napi_base = 'https://example.invalid/v1'\nmodel = 'existing-model'\n";
    let fixture = Fixture::new(source);
    crate::credentials::save(
        &fixture.root,
        "preview",
        "https://example.invalid",
        "mock-saved-key".into(),
    )
    .await
    .unwrap();
    let snapshot = read_settings(&fixture.path, Some(&fixture.root))
        .await
        .unwrap();
    assert!(snapshot.providers[0].api_key_configured);
    assert_eq!(snapshot.providers[0].credential_source, "vault");
    assert!(
        !serde_json::to_string(&snapshot)
            .unwrap()
            .contains("mock-saved-key")
    );
    assert!(!read_settings(&fixture.path, None).await.unwrap().providers[0].api_key_configured);

    let request = || {
        let mut request = update(source, serde_json::Value::Null);
        request.reasoning_only = false;
        request.reasoning = None;
        request.api_base = "https://example.invalid/v1".into();
        request
    };
    let mut replacement = request();
    replacement.api_key = "plaintext-key".into();
    assert!(
        save_provider(&fixture.path, &fixture.root, replacement)
            .await
            .is_err()
    );
    let mut moved = request();
    moved.api_base = "https://other.invalid/v1".into();
    assert!(
        save_provider(&fixture.path, &fixture.root, moved)
            .await
            .is_err()
    );
    assert_eq!(std::fs::read_to_string(&fixture.path).unwrap(), source);
    save_provider(&fixture.path, &fixture.root, request())
        .await
        .unwrap();
    let saved = std::fs::read_to_string(&fixture.path).unwrap();
    assert!(saved.contains("summary-model"));
    assert!(!saved.contains("api_key"));
    assert!(!saved.contains("mock-saved-key"));
    let changed = saved.replace("example.invalid", "other.invalid");
    std::fs::write(&fixture.path, changed).unwrap();
    assert!(
        !read_settings(&fixture.path, Some(&fixture.root))
            .await
            .unwrap()
            .providers[0]
            .api_key_configured
    );
}

#[tokio::test]
async fn quick_setup_stores_new_provider_key_only_in_keychain() {
    let source = "# keep\nversion = 1\n";
    let fixture = Fixture::new(source);
    let mut request = update(source, serde_json::Value::Null);
    request.api_base = "https://example.invalid/v3/".into();
    request.api_key = "new-test-provider-secret".into();
    request.reasoning_only = false;
    request.reasoning = None;
    save_provider(&fixture.path, &fixture.root, request)
        .await
        .unwrap();
    let saved = std::fs::read_to_string(&fixture.path).unwrap();
    assert!(saved.contains("# keep"));
    assert!(saved.contains("https://example.invalid/v3/"));
    assert!(!saved.contains("api_key"));
    assert!(!saved.contains("new-test-provider-secret"));
    assert_eq!(
        crate::credentials::lookup(&fixture.root, "preview", "https://example.invalid")
            .await
            .unwrap()
            .unwrap()
            .expose(),
        "new-test-provider-secret"
    );
    let settings = read_settings(&fixture.path, Some(&fixture.root))
        .await
        .unwrap();
    assert!(settings.providers[0].api_key_configured);
    assert!(
        !serde_json::to_string(&settings)
            .unwrap()
            .contains("new-test-provider-secret")
    );
}

#[tokio::test]
async fn invalid_or_locked_provider_updates_preserve_configuration_and_do_not_echo() {
    let source = "version = 1\n";
    let fixture = Fixture::new(source);
    for (id, base) in [
        ("locked", "https://example.invalid"),
        ("preview", "http://example.invalid"),
        ("preview", "https://example.invalid/?key=a"),
    ] {
        let mut request = update(source, serde_json::Value::Null);
        request.id = id.into();
        request.api_base = base.into();
        request.api_key = "canary-provider-key".into();
        request.reasoning_only = false;
        request.reasoning = None;
        let error = save_provider(&fixture.path, &fixture.root, request)
            .await
            .unwrap_err();
        assert!(!format!("{error:?}").contains("canary-provider-key"));
        assert_eq!(std::fs::read_to_string(&fixture.path).unwrap(), source);
    }
}

#[tokio::test]
async fn save_provider_returns_structured_field_errors_without_echoing_secret() {
    let source = "version = 1\n";
    let fixture = Fixture::new(source);
    let base_request = || {
        let mut request = update(source, serde_json::Value::Null);
        request.id = "cloud".into();
        request.api_base = "https://example.invalid/api/v3/".into();
        request.api_key = "canary-field-secret-value".into();
        request.model = "demo-model".into();
        request.reasoning_only = false;
        request.reasoning = None;
        request
    };

    let cases: Vec<(&str, &str, ProviderUpdate)> = vec![
        ("id", "invalid_id", {
            let mut r = base_request();
            r.id = "bad id!".into();
            r
        }),
        ("id", "reserved_id", {
            let mut r = base_request();
            r.id = crate::magpie_integration::PROFILE_ID.into();
            r
        }),
        ("api_base", "https_required", {
            let mut r = base_request();
            r.api_base = "http://example.invalid/v3/".into();
            r
        }),
        ("api_base", "invalid_api_base", {
            let mut r = base_request();
            r.api_base = "https://example.invalid/v3/?q=1".into();
            r
        }),
        ("api", "protocol_mismatch", {
            let mut r = base_request();
            r.provider = "anthropic".into();
            r.api = "chat-completions".into();
            r
        }),
        ("model", "invalid_model", {
            let mut r = base_request();
            r.model = "   ".into();
            r
        }),
        ("api_key", "api_key_required", {
            let mut r = base_request();
            r.api_key = String::new();
            r
        }),
        ("api_key", "invalid_api_key", {
            let mut r = base_request();
            r.api_key = "Bearer canary-field-secret-value".into();
            r
        }),
    ];

    for (expected_field, expected_code, req) in cases {
        let error = save_provider(&fixture.path, &fixture.root, req)
            .await
            .unwrap_err();
        let structured = error
            .downcast_ref::<ProviderFieldError>()
            .unwrap_or_else(|| panic!("expected ProviderFieldError for {expected_field}/{expected_code}, got {error:?}"));
        assert_eq!(structured.field, expected_field);
        assert_eq!(structured.code, expected_code);
        assert!(!structured.message.contains("canary-field-secret-value"));
    }
    assert_eq!(std::fs::read_to_string(&fixture.path).unwrap(), source);
}
