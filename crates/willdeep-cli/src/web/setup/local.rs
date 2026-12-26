//! Select a model on a server-discovered loopback gateway. Never accept a probe URL.
use super::*;
use crate::credentials::Secret;
use crate::local_provider_discovery::{self, LocalProvider};
use crate::model_routing::{patch_key, revision, toml_string};
use axum::extract::Path as Route;
use axum::http::HeaderMap;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::web) struct Verification {
    base: String,
    api_key: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::web) struct Selection {
    revision: String,
    base: String,
    model: String,
    #[serde(default)]
    api_key: Option<String>,
}

async fn inspect(
    state: &WebState,
    headers: &HeaderMap,
    name: &str,
    write: bool,
    binding: Option<(&str, &Secret)>,
) -> Result<local_provider_discovery::Preview, WebError> {
    if !state.settings_writable
        || !crate::credential_api::local_request(headers, write)
        || state.profile.is_some()
    {
        return Err(WebError::forbidden("local_setup_unavailable"));
    }
    let roots = state
        .workspaces
        .read()
        .map_err(|_| WebError::internal("workspace_unavailable"))?
        .clone();
    local_provider_discovery::preview(name, &roots, binding)
        .await
        .map_err(|_| WebError::forbidden("local_setup_unavailable"))?
        .ok_or_else(|| WebError::not_found("gateway_offline"))
}

pub(in crate::web) async fn preview(
    State(state): State<Arc<WebState>>,
    Route(name): Route<String>,
    headers: HeaderMap,
) -> Result<Response, WebError> {
    let provider = inspect(&state, &headers, &name, false, None).await?;
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(provider)).into_response())
}

fn auth_error() -> WebError {
    WebError {
        status: StatusCode::UNAUTHORIZED,
        message: "gateway_auth_required".into(),
    }
}

fn secret(key: String) -> Result<Secret, WebError> {
    let secret = Secret::new(key).map_err(|_| auth_error())?;
    if secret.expose().eq_ignore_ascii_case("Bearer") {
        return Err(auth_error());
    }
    Ok(secret)
}

pub(in crate::web) async fn verify(
    State(state): State<Arc<WebState>>,
    Route(name): Route<String>,
    headers: HeaderMap,
    Json(request): Json<Verification>,
) -> Result<Response, WebError> {
    let key = secret(request.api_key)?;
    let check = inspect(&state, &headers, &name, true, Some((&request.base, &key))).await?;
    if check.requires_key {
        return Err(auth_error());
    }
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(check)).into_response())
}

pub(in crate::web) async fn save(
    State(state): State<Arc<WebState>>,
    Route(name): Route<String>,
    headers: HeaderMap,
    Json(mut selection): Json<Selection>,
) -> Result<StatusCode, WebError> {
    let key = selection.api_key.take().map(secret).transpose()?;
    let binding = key.as_ref().map(|key| (selection.base.as_str(), key));
    let check = inspect(&state, &headers, &name, true, binding).await?;
    if check.requires_key {
        return Err(auth_error());
    }
    let _guard = state.settings_write_lock.lock().await;
    install(
        &state.config_path,
        &state.home,
        &check.provider,
        &selection,
        key,
    )
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

fn read(path: &Path) -> Result<String, WebError> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(_) => Err(WebError::internal("config_unavailable")),
    }
}

async fn install(
    path: &Path,
    home: &Path,
    gateway: &LocalProvider,
    selection: &Selection,
    key: Option<Secret>,
) -> Result<(), WebError> {
    if gateway.base != selection.base || !gateway.models.contains(&selection.model) {
        return Err(WebError::bad_request("model_unavailable"));
    }
    let current = read(path)?;
    if revision(&current) != selection.revision {
        return Err(WebError::conflict("stale_config"));
    }
    let old = crate::config::parse_config_text(&current)
        .map_err(|_| WebError::bad_request("invalid_config"))?;
    crate::config::validate(&old, path).map_err(|_| WebError::bad_request("invalid_config"))?;
    if let Some(key) = key {
        let id = format!("{}-gateway", gateway.name);
        let target = crate::credential_api::provider_origin(&id, &gateway.base)
            .map_err(|_| WebError::bad_request("invalid_gateway"))?;
        if old.providers.get(&id).is_some_and(|profile| {
            profile.api_base.as_deref() != Some(gateway.base.as_str())
                || profile.api_key.is_some()
                || profile.api_key_env.is_some()
                || profile.provider.as_deref() != Some("openai-compatible")
                || profile.api.as_deref() != Some("chat-completions")
        }) {
            return Err(WebError::conflict("gateway_profile_exists"));
        }
        let patched = patch_provider(
            &current,
            &id,
            &gateway.base,
            &selection.model,
            None,
            old.version.is_none(),
        );
        return crate::credential_api::provider::install(
            home, path, &current, &patched, &id, &target, key,
        )
        .await
        .map_err(|error| {
            if error.to_string().contains("existing key differs") {
                WebError::conflict("gateway_profile_exists")
            } else if error
                .to_string()
                .contains(crate::model_routing::STALE_CONFIG_MESSAGE)
            {
                WebError::conflict("stale_config")
            } else {
                WebError::internal("save_failed")
            }
        });
    }
    let patched = configure(&current, gateway, &selection.model)
        .map_err(|_| WebError::bad_request("invalid_config"))?;
    local_provider_discovery::validate_local_update(path, &patched)
        .map_err(|_| WebError::bad_request("invalid_config"))?;
    if read(path)? != current {
        return Err(WebError::conflict("stale_config"));
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|_| WebError::internal("save_failed"))?;
    }
    crate::model_routing::write_private_atomic(path, patched.as_bytes())
        .map_err(|_| WebError::internal("save_failed"))
}

fn configure(current: &str, gateway: &LocalProvider, model: &str) -> Result<String> {
    let old = crate::config::parse_config_text(current)?;
    // These are public client markers, never a user's API key.
    let marker = match gateway.name {
        "magpie" => "magpie-willdeep",
        "ollama" => "ollama",
        _ => anyhow::bail!("unknown gateway"),
    };
    let mut id = gateway.name.to_owned();
    for index in 1.. {
        let Some(profile) = old.providers.get(&id) else {
            break;
        };
        if profile.api_base.as_deref() == Some(&gateway.base)
            && profile.api_key.as_deref() == Some(marker)
            && profile.provider.as_deref() == Some("openai-compatible")
            && profile.api.as_deref() == Some("chat-completions")
        {
            break;
        }
        id = format!("{}-local-{index}", gateway.name);
    }
    Ok(patch_provider(
        current,
        &id,
        &gateway.base,
        model,
        Some(marker),
        old.version.is_none(),
    ))
}

fn patch_provider(
    current: &str,
    id: &str,
    base: &str,
    model: &str,
    marker: Option<&str>,
    add_version: bool,
) -> String {
    let mut text = patch_key(current, None, "default_provider", Some(toml_string(id)));
    if add_version {
        text = patch_key(&text, None, "version", Some("1".to_owned()));
    }
    let section = format!("providers.{id}");
    for (field, value) in [
        ("provider", "openai-compatible"),
        ("api", "chat-completions"),
        ("api_base", base),
        ("model", model),
    ] {
        text = patch_key(&text, Some(&section), field, Some(toml_string(value)));
    }
    if let Some(marker) = marker {
        text = patch_key(&text, Some(&section), "api_key", Some(toml_string(marker)));
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> (LocalProvider, Selection) {
        let base = "http://127.0.0.1:3425/v1".to_owned();
        let model = "demo/coder".to_owned();
        (
            LocalProvider {
                name: "magpie",
                base: base.clone(),
                models: vec![model.clone()],
            },
            Selection {
                api_key: None,
                base,
                model,
                revision: revision(""),
            },
        )
    }

    #[tokio::test]
    async fn selected_gateway_is_ready_on_first_run() {
        let (gateway, selection) = fixture();
        let root = std::env::temp_dir().join(format!("wd-setup-{}", uuid::Uuid::new_v4()));
        let path = root.join("config.toml");
        assert!(
            install(&path, &root, &gateway, &selection, None)
                .await
                .is_ok()
        );
        let file = crate::config::LoadedConfig::load(Some(&path)).unwrap().file;
        assert_eq!(file.default_provider.as_deref(), Some("magpie"));
        assert_eq!(
            file.providers["magpie"].model.as_deref(),
            Some("demo/coder")
        );
        let env = ProviderEnvironment::from_values(Default::default());
        assert!(
            super::super::setup_ready_with_env(&path, &crate::Cli::bare(), Some(&root), &env).await
        );
        assert!(
            install(&path, &root, &gateway, &selection, None)
                .await
                .is_err()
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn authenticated_gateway_reopens_from_the_vault_without_plaintext() {
        for name in ["ollama", "magpie"] {
            let (mut gateway, selection) = fixture();
            gateway.name = name;
            let home = std::env::temp_dir().join(format!("wd-key-{}", uuid::Uuid::new_v4()));
            let path = home.join("config.toml");
            let value = uuid::Uuid::new_v4().to_string();
            let key = Secret::new(value.clone()).unwrap();
            assert!(
                install(&path, &home, &gateway, &selection, Some(key))
                    .await
                    .is_ok()
            );
            let text = std::fs::read_to_string(&path).unwrap();
            assert!(!text.contains(&value) && !text.contains("api_key"));
            let env = ProviderEnvironment::from_values(Default::default());
            assert!(
                super::super::setup_ready_with_env(&path, &crate::Cli::bare(), Some(&home), &env)
                    .await
            );
            let file = crate::config::parse_config_text(&text).unwrap();
            let id = file.default_provider.unwrap();
            let profile = &file.providers[&id];
            let route = env.resolve_bound(&home, &id, profile, None).unwrap();
            assert!(route.api_key == value);
            assert!(
                crate::credential_api::profile_key(&home, &id, profile, "http://127.0.0.1:4321/v1")
                    .await
                    .is_err()
            );
            std::fs::remove_dir_all(home).unwrap();
        }
    }

    #[test]
    fn preserves_unrelated_profiles_and_reuses_the_gateway() {
        let (gateway, choice) = fixture();
        let old = "[providers.magpie]\napi_key_env='EXISTING'\n";
        let first = configure(old, &gateway, &choice.model).unwrap();
        let second = configure(&first, &gateway, "demo/other").unwrap();
        let file = crate::config::parse_config_text(&second).unwrap();
        assert_eq!(file.providers.len(), 2);
        assert_eq!(
            file.providers["magpie"].api_key_env.as_deref(),
            Some("EXISTING")
        );
        assert_eq!(
            file.providers["magpie-local-1"].model.as_deref(),
            Some("demo/other")
        );
    }

    #[tokio::test]
    async fn rejects_changed_gateway_or_unlisted_model_before_writing() {
        let (mut gateway, selection) = fixture();
        let path = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        gateway.models.clear();
        assert!(
            install(&path, &path, &gateway, &selection, None)
                .await
                .is_err()
        );
        gateway.models.push(selection.model.clone());
        gateway.base.push_str("/other");
        assert!(
            install(&path, &path, &gateway, &selection, None)
                .await
                .is_err()
        );
        assert!(!path.exists());
    }
}
