use super::*;
use crate::provider_settings::ProviderEnvironment;
use std::path::Path;

pub(super) mod local;

#[derive(Serialize)]
pub(super) struct SetupStatus {
    ready: bool,
    ruby_available: bool,
    config_path: String,
}

pub(super) async fn setup_status(State(state): State<Arc<WebState>>) -> Json<SetupStatus> {
    let path = state.config_path.clone();
    let mut cli = crate::Cli::bare();
    cli.profile = state.profile.clone();
    cli.config = crate::magpie_integration::custom_config(&path);
    let ready = if crate::magpie_integration::claims_configuration(&cli) {
        match crate::config::LoadedConfig::load(cli.config.as_deref()) {
            Ok(loaded) => crate::magpie_integration::EffectiveProviders::load(&loaded.file)
                .await
                .config(crate::magpie_integration::PROFILE_ID)
                .is_ok(),
            Err(_) => false,
        }
    } else {
        setup_ready(
            &path,
            &cli,
            state.settings_writable.then_some(state.home.as_path()),
        )
        .await
    };
    let ruby_available = tokio::task::spawn_blocking(|| {
        std::process::Command::new("/usr/bin/ruby")
            .arg("--version")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    })
    .await
    .unwrap_or(false);
    Json(SetupStatus {
        ready,
        ruby_available,
        config_path: path.display().to_string(),
    })
}

pub(crate) async fn setup_ready(path: &Path, cli: &crate::Cli, home: Option<&Path>) -> bool {
    setup_ready_with_env(path, cli, home, &ProviderEnvironment::read()).await
}

async fn setup_ready_with_env(
    path: &Path,
    cli: &crate::Cli,
    home: Option<&Path>,
    env: &ProviderEnvironment,
) -> bool {
    let Ok(loaded) = crate::config::LoadedConfig::load(Some(path)) else {
        return false;
    };
    if cli.profile.as_deref() == Some(crate::magpie_integration::PROFILE_ID) {
        return crate::harness::resolve_parent_provider_config(cli, &loaded, None).is_ok();
    }
    let Ok(profile) = loaded.select_provider(cli.profile.as_deref()) else {
        return false;
    };
    // Match main chat's saved-key eligibility. An explicit connection override
    // must not cause setup to approve reuse of a profile's local vault entry.
    let allow_saved_key = home.is_some()
        && profile.is_some_and(|p| env.allows_saved_key(p))
        && cli.api_base.is_none()
        && cli.provider.is_none()
        && cli.api.is_none();
    let Ok(provider) = env.resolve_inner(profile, Some(cli), allow_saved_key) else {
        return false;
    };
    if provider.model.trim().is_empty() {
        return false;
    }
    if !provider.api_key.is_empty() {
        return true;
    }
    let name = cli
        .profile
        .as_deref()
        .or(loaded.file.default_provider.as_deref())
        .or_else(|| loaded.file.providers.keys().next().map(String::as_str));
    let (Some(home), Some(service), Some(profile)) = (home, name, profile) else {
        return false;
    };
    let Ok(target) = crate::credential_api::provider_origin(service, &provider.base_url) else {
        return false;
    };
    if profile_origin(env, service, profile).as_deref() != Some(target.as_str()) {
        return false;
    }
    crate::credentials::configured(home, service, &target)
        .await
        .unwrap_or(false)
}

pub(super) fn profile_origin(
    env: &ProviderEnvironment,
    service: &str,
    profile: &crate::config::ProviderProfile,
) -> Option<String> {
    if service == crate::magpie_integration::PROFILE_ID {
        return None;
    }
    let base = env.profile_base(profile).ok()?;
    crate::credential_api::provider_origin(service, &base).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn setup_requires_saved_default_provider_and_respects_requested_profile() {
        let home = std::env::temp_dir().join(format!("setup-ready-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&home).unwrap();
        let path = home.join("custom.toml");
        let mut cli = crate::Cli::bare();
        cli.api_base = None;
        cli.api_key = None;
        cli.model = None;
        let env = ProviderEnvironment::from_values(Default::default());
        assert!(!setup_ready_with_env(&path, &cli, Some(&home), &env).await);
        std::fs::write(&path, "version = 1\ndefault_provider = 'missing'\n").unwrap();
        assert!(!setup_ready_with_env(&path, &cli, Some(&home), &env).await);
        std::fs::write(&path, "version = 1\ndefault_provider = 'configured'\n[providers.configured]\nprovider = 'openai-compatible'\napi_base = 'https://example.invalid/v1'\napi_key = 'test-placeholder'\nmodel = 'test-model'\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        assert!(setup_ready_with_env(&path, &cli, Some(&home), &env).await);
        cli.profile = Some("not-configured".into());
        assert!(!setup_ready_with_env(&path, &cli, Some(&home), &env).await);
        std::fs::remove_dir_all(home).unwrap();
    }

    #[tokio::test]
    async fn setup_accepts_only_the_saved_key_for_the_selected_profile_and_origin() {
        let home = std::env::temp_dir().join(format!("setup-ready-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&home).unwrap();
        let path = home.join("custom.toml");
        let contents = "version = 1\ndefault_provider = 'example'\n[providers.example]\nprovider = 'openai-compatible'\napi_base = 'https://example.invalid/v1'\nmodel = 'test-model'\n";
        std::fs::write(&path, contents).unwrap();
        let mut cli = crate::Cli::bare();
        cli.api_base = None;
        cli.api_key = None;
        cli.model = None;
        let env = ProviderEnvironment::from_values(
            [("OPENAI_API_KEY".into(), "unrelated-key".into())].into(),
        );
        assert!(!setup_ready_with_env(&path, &cli, Some(&home), &env).await);
        crate::credentials::save(
            &home,
            "example",
            "https://example.invalid",
            "mock-key".into(),
        )
        .await
        .unwrap();
        assert!(setup_ready_with_env(&path, &cli, Some(&home), &env).await);
        assert!(!setup_ready_with_env(&path, &cli, None, &env).await);
        cli.profile = Some("example".into());
        cli.api_base = Some("https://example.invalid/override".into());
        assert!(!setup_ready_with_env(&path, &cli, Some(&home), &env).await);
        cli.api_base = None;
        std::fs::write(&path, contents.replace("example.invalid", "other.invalid")).unwrap();
        assert!(!setup_ready_with_env(&path, &cli, Some(&home), &env).await);
        std::fs::remove_dir_all(home).unwrap();
    }
}
