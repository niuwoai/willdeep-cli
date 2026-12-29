//! The host resolves credentials and checks the same loopback catalog on both
//! discovery and use. No previously returned model ID grants future access.
use crate::magpie_integration::{EffectiveProviders, PROFILE_ID};
use std::collections::HashSet;
use std::time::Duration;
use willdeep_core::provider::{self, ProviderConfig, magpie};

const LOOKUP_TIMEOUT: Duration = Duration::from_secs(4);

pub(super) fn profile(id: &str) -> bool {
    id.eq_ignore_ascii_case("magpie") || id == PROFILE_ID
}

pub(super) fn resolve(directory: &EffectiveProviders, id: &str) -> anyhow::Result<ProviderConfig> {
    if id == PROFILE_ID {
        return directory.config(id);
    }
    crate::provider_settings::ProviderEnvironment::read().for_host_adapter(directory.profile(id)?)
}

fn eligible(id: &str, config: &ProviderConfig) -> bool {
    profile(id)
        && !config.api_key.trim().is_empty()
        && magpie::integration_url(&config.base_url).is_ok()
        && provider::is_magpie_gateway(&config.base_url, &config.api_key)
}

pub(super) async fn lookup(id: &str, config: &ProviderConfig) -> Option<Vec<String>> {
    if !eligible(id, config) {
        return None;
    }
    let mut probe = config.clone();
    probe.allow_request_replay = false;
    let models = tokio::time::timeout(LOOKUP_TIMEOUT, provider::list_models(&probe))
        .await
        .ok()?
        .ok()?;
    if models.is_empty() || models.iter().any(|m| m.contains(&config.api_key)) {
        return None;
    }
    Some(models)
}

pub(super) fn merge(configured: &mut Vec<String>, catalog: Vec<String>) {
    let existing: HashSet<_> = configured.iter().cloned().collect();
    // list_models already validates, sorts and deduplicates its response.
    configured.extend(catalog.into_iter().filter(|item| !existing.contains(item)));
}

#[cfg(test)]
mod tests {
    use super::*;
    use willdeep_core::provider::{ApiDialect, ProviderKind};

    fn probe(base: &str) -> ProviderConfig {
        ProviderConfig::new(
            ProviderKind::OpenAiCompatible,
            ApiDialect::ChatCompletions,
            base,
            magpie::CLI_MARKER,
            "configured",
        )
    }

    #[test]
    fn requires_recognized_gateway_and_profile() {
        let local = probe("http://127.0.0.1:3425/v1");
        assert!(eligible("magpie", &local));
        assert!(eligible(PROFILE_ID, &local));
        assert!(!eligible("q4", &local));
        assert!(!eligible("magpie", &probe("https://example.org/v1")));
        assert!(!eligible(
            "magpie",
            &probe("http://127.0.0.1:3425/v1?other")
        ));
    }

    #[test]
    fn preserves_configured_model_and_group_ids() {
        let mut models = vec!["current".into(), "vision".into()];
        merge(
            &mut models,
            vec!["current".into(), "group/never-stuck".into()],
        );
        assert_eq!(models, ["current", "vision", "group/never-stuck"]);
    }
}
