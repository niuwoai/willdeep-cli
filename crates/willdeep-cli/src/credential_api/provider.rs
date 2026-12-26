//! Provider files carry routing metadata. A new key is installed under the
//! exact profile and origin before switching the file to the managed route.
use super::{credentials, provider_origin};
use crate::{config, model_routing};
use anyhow::{Context, Result, ensure};
use std::path::Path;

pub(crate) async fn install(
    home: &Path,
    path: &Path,
    previous: &str,
    patched: &str,
    service: &str,
    target: &str,
    key: credentials::Secret,
) -> Result<()> {
    ensure!(
        service != crate::magpie_integration::PROFILE_ID,
        "integration credentials are managed separately"
    );
    let file = config::parse_config_text(patched).context("invalid provider update")?;
    config::validate(&file, path)?;
    let profile = file.providers.get(service).context("missing provider")?;
    ensure!(
        profile.api_key.is_none()
            && profile.api_key_env.is_none()
            && profile.api_base_env.is_none()
            && provider_origin(
                service,
                profile
                    .api_base
                    .as_deref()
                    .context("explicit API base required")?
            )? == target,
        "credential target mismatch"
    );
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let unchanged = || -> Result<()> {
        let contents = match std::fs::read_to_string(path) {
            Ok(contents) => contents,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(error) => return Err(error.into()),
        };
        ensure!(contents == previous, model_routing::STALE_CONFIG_MESSAGE);
        Ok(())
    };
    unchanged()?;
    // Never overwrite an existing password. A retry after an interrupted
    // config write is safe when the entry is already identical.
    credentials::install_new(home, service, target, key).await?;
    unchanged()?;
    model_routing::write_private_atomic(path, patched.as_bytes())
}

pub(crate) async fn migrate(home: &Path, path: &Path, service: &str, target: &str) -> Result<()> {
    ensure!(
        crate::web::safe_provider_id(service),
        "invalid profile name"
    );
    let previous = zeroize::Zeroizing::new(std::fs::read_to_string(path)?);
    let mut file =
        config::parse_config_text(&previous).context("invalid provider configuration")?;
    config::validate(&file, path)?;
    let profile = file
        .providers
        .get_mut(service)
        .context("missing provider")?;
    let key = credentials::Secret::new(profile.api_key.take().context("no inline API key")?)?;
    let section = format!("providers.{service}");
    let patched = model_routing::patch_key(&previous, Some(&section), "api_key", None);
    install(home, path, &previous, &patched, service, target, key).await
}
