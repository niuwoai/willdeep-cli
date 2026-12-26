//! Startup discovery is credential-free. Only explicit Web verification accepts a gateway key.
use std::io::IsTerminal;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result};
use serde_json::Value;
use willdeep_core::provider::{ApiDialect, ModelPolicyContext, ProviderConfig, ProviderKind};

/// Resolve durable ownership before the startup probe, including resumed children
/// whose execution worktree differs from their original project.
pub(crate) async fn discover_for_cli(cli: &crate::Cli) -> Result<usize> {
    let store = willdeep_core::SessionStore::new(crate::willdeep_home()?);
    let context = policy_context_for_cli(cli, &store)?;
    discover(cli.config.as_deref(), &context).await
}

fn policy_context_for_cli(
    cli: &crate::Cli,
    store: &willdeep_core::SessionStore,
) -> Result<ModelPolicyContext> {
    if cli.web {
        let mut roots = Vec::new();
        if let Some(project) = cli.project.as_deref() {
            roots.extend(crate::projects::resolve_folders(project)?);
        }
        roots.extend(cli.workspace.iter().cloned());
        roots.extend(cli.web_workspaces.iter().cloned());
        if roots.is_empty() {
            roots.push(std::env::current_dir()?);
        }
        let roots = roots
            .into_iter()
            .map(std::fs::canonicalize)
            .collect::<std::io::Result<Vec<_>>>()?;
        return ModelPolicyContext::unambiguous_workspace(None, &roots)?
            .context("local Provider discovery requires project ownership");
    }
    if let Some(session) = crate::load_session(store, cli.resume.as_deref())? {
        return Ok(store.model_policy_context(&session)?);
    }
    let workspace = crate::harness::resolve_workspace(cli, None)?;
    let interactive = cli.prompt.is_empty()
        && !cli.no_tui
        && std::io::stdin().is_terminal()
        && std::io::stdout().is_terminal();
    if crate::session_startup::eligible(cli, interactive, false)
        && cli.session_startup != Some(crate::session_startup::StartupMode::New)
    {
        return policy_context_before_startup_selection(store, &workspace);
    }
    Ok(ModelPolicyContext::for_workspace(&workspace)?)
}

fn policy_context_before_startup_selection(
    store: &willdeep_core::SessionStore,
    workspace: &Path,
) -> Result<ModelPolicyContext> {
    // The chooser has not run yet. Discovery must be safe for either a fresh
    // session or the latest eligible saved session, including a legacy child.
    let latest = store.latest_project_digest(workspace);
    let mut roots = vec![workspace.to_path_buf()];
    if let Some(digest) = latest {
        let session = store.load(digest.id)?;
        let owner = store.model_policy_context(&session)?;
        let root = owner
            .workspace()
            .context("local Provider discovery requires project ownership")?;
        if root != workspace {
            roots.push(root.to_path_buf());
        }
    }
    ModelPolicyContext::unambiguous_workspace(None, &roots)?
        .context("local Provider discovery requires project ownership")
}

const PROBE_TIMEOUT: Duration = Duration::from_millis(700);
const MAX_RESPONSE_BYTES: usize = 2 * 1024 * 1024;

#[derive(Clone, Debug, serde::Serialize)]
pub(crate) struct LocalProvider {
    pub name: &'static str,
    pub base: String,
    pub models: Vec<String>,
}

#[derive(serde::Serialize)]
pub(crate) struct Preview {
    #[serde(flatten)]
    pub provider: LocalProvider,
    pub requires_key: bool,
}

/// Explicit Web setup never accepts a client-supplied probe destination.
pub(crate) async fn preview(
    name: &str,
    roots: &[std::path::PathBuf],
    binding: Option<(&str, &crate::credentials::Secret)>,
) -> Result<Option<Preview>> {
    anyhow::ensure!(
        !std::env::var("WILLDEEP_LOCAL_DISCOVERY").is_ok_and(|value| value == "0"),
        "discovery disabled"
    );
    let (name, base) = match name {
        "magpie" => ("magpie", magpie_base()),
        "ollama" => (
            "ollama",
            loopback_base(
                &std::env::var("OLLAMA_HOST").unwrap_or_else(|_| "http://127.0.0.1:11434".into()),
            ),
        ),
        _ => anyhow::bail!("unknown gateway"),
    };
    let base = base
        .context("gateway unavailable")?
        .replace("http://localhost", "http://127.0.0.1");
    if let Some((expected, _)) = binding {
        anyhow::ensure!(expected == format!("{base}/v1"), "gateway changed");
    }
    let context =
        ModelPolicyContext::unambiguous_workspace(None, roots)?.context("missing project")?;
    let config = probe_config(&base, &context);
    willdeep_core::provider::policy::check_route(
        &config,
        "",
        &reqwest::Url::parse(&config.base_url)?,
    )?;
    let mut auth = ProbeAuth {
        key: binding.map(|(_, key)| key),
        rejected: false,
    };
    let result = inspect_gateway(&probe_client()?, name, &base, &context, &mut auth).await;
    if auth.rejected {
        return Ok(Some(Preview {
            provider: LocalProvider {
                name,
                base: format!("{base}/v1"),
                models: vec![],
            },
            requires_key: true,
        }));
    }
    Ok(result.map(|provider| Preview {
        provider,
        requires_key: false,
    }))
}

fn probe_client() -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(PROBE_TIMEOUT)
        .build()?)
}

pub(crate) async fn discover(
    config: Option<&Path>,
    policy_context: &ModelPolicyContext,
) -> Result<usize> {
    if std::env::var("WILLDEEP_LOCAL_DISCOVERY").is_ok_and(|value| value == "0") {
        return Ok(0);
    }
    discover_with_bases(
        config,
        policy_context,
        loopback_base(
            &std::env::var("OLLAMA_HOST").unwrap_or_else(|_| "http://127.0.0.1:11434".into()),
        ),
        magpie_base(),
    )
    .await
}

async fn discover_with_bases(
    config: Option<&Path>,
    policy_context: &ModelPolicyContext,
    ollama: Option<String>,
    magpie: Option<String>,
) -> Result<usize> {
    let Some(base) = ollama.as_deref().or(magpie.as_deref()) else {
        return Ok(0);
    };
    let unknown_model = probe_config(base, policy_context);
    let endpoint = reqwest::Url::parse(&unknown_model.base_url)?;
    // Skip before config loading too: a first-run load may seed bundled files.
    if willdeep_core::provider::policy::check_route(&unknown_model, "", &endpoint).is_err() {
        return Ok(0);
    }
    let path = config
        .map(Path::to_path_buf)
        .map(Ok)
        .unwrap_or_else(crate::config::default_config_path)?;
    // Validate before probing or appending to a user file.
    crate::config::LoadedConfig::load(config)?;
    let client = probe_client()?;
    let (ollama, magpie) = tokio::join!(
        probe(&client, "ollama", ollama, policy_context),
        probe(&client, "magpie", magpie, policy_context),
    );
    let providers = [magpie, ollama].into_iter().flatten().collect::<Vec<_>>();
    if providers.is_empty() {
        return Ok(0);
    }
    tokio::task::spawn_blocking(move || persist(&path, &providers)).await?
}

pub(crate) fn is_gateway_profile(profile: &crate::config::ProviderProfile) -> bool {
    matches!(
        profile.api_key.as_deref(),
        Some("magpie-willdeep" | "magpie" | "ollama")
    ) && profile
        .api_base
        .as_deref()
        .and_then(loopback_base)
        .is_some()
}

fn loopback_base(value: &str) -> Option<String> {
    let value = if value.contains("://") {
        value.to_owned()
    } else {
        format!("http://{value}")
    };
    let mut url = reqwest::Url::parse(&value).ok()?;
    if url.host_str() == Some("0.0.0.0") {
        url.set_host(Some("127.0.0.1")).ok()?;
    }
    if url.host_str() == Some("[::]") {
        url.set_host(Some("[::1]")).ok()?;
    }
    let host = url.host_str()?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
        || !(host == "localhost"
            || host
                .trim_matches(['[', ']'])
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback()))
    {
        return None;
    }
    url.set_path("");
    url.set_query(None);
    url.set_fragment(None);
    Some(url.as_str().trim_end_matches('/').to_owned())
}

fn magpie_base() -> Option<String> {
    if crate::magpie_integration::has_connection_file() {
        return None;
    }
    if let Ok(address) = std::env::var("MAGPIE_ADDR") {
        return loopback_base(&address);
    }
    let settings = std::env::var_os("XDG_CONFIG_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .or_else(|| std::env::var_os("USERPROFILE"))
                .map(|home| std::path::PathBuf::from(home).join(".config"))
        })
        .map(|directory| directory.join("magpie/settings.json"))
        .and_then(|path| std::fs::read(path).ok())
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
    let port = settings
        .as_ref()
        .and_then(|settings| settings.get("port"))
        .and_then(Value::as_u64)
        .filter(|port| (1024..=65535).contains(port))
        .unwrap_or(3425);
    loopback_base(&format!("http://127.0.0.1:{port}"))
}

#[derive(Default)]
struct ProbeAuth<'a> {
    key: Option<&'a crate::credentials::Secret>,
    rejected: bool,
}

#[cfg(test)]
async fn json(client: &reqwest::Client, config: &ProviderConfig, url: String) -> Option<Value> {
    probe_json(client, config, url, &mut ProbeAuth::default()).await
}

async fn probe_json(
    client: &reqwest::Client,
    config: &ProviderConfig,
    url: String,
    auth: &mut ProbeAuth<'_>,
) -> Option<Value> {
    let mut request = client.get(url);
    if let Some(key) = auth.key {
        request = request.bearer_auth(key.expose());
    }
    let mut response =
        willdeep_core::provider::policy::send_bound_request(config, request, &config.model)
            .await
            .ok()?;
    auth.rejected = matches!(response.status().as_u16(), 401 | 403);
    if !response.status().is_success() {
        return None;
    }
    if response
        .content_length()
        .is_some_and(|size| size > MAX_RESPONSE_BYTES as u64)
    {
        return None;
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if bytes.len() + chunk.len() > MAX_RESPONSE_BYTES {
            return None;
        }
        bytes.extend_from_slice(&chunk);
    }
    let value = serde_json::from_slice(&bytes).ok()?;
    if let Some(key) = auth.key {
        crate::credential_api::reject_echo(&value, key.expose()).ok()?;
    }
    Some(value)
}

fn probe_config(base: &str, policy_context: &ModelPolicyContext) -> ProviderConfig {
    // Discovery has no selected model. Empty model attribution cannot match a
    // valid policy rule, so policy-bound projects skip every probe before HTTP.
    // The normal transport remains available to projects without a policy.
    let mut config = ProviderConfig::new(
        ProviderKind::OpenAiCompatible,
        ApiDialect::ChatCompletions,
        format!("{base}/v1"),
        "",
        "",
    );
    config.policy_context = Some(policy_context.clone());
    config
}

async fn probe(
    client: &reqwest::Client,
    name: &'static str,
    base: Option<String>,
    policy_context: &ModelPolicyContext,
) -> Option<LocalProvider> {
    inspect_gateway(
        client,
        name,
        &base?,
        policy_context,
        &mut ProbeAuth::default(),
    )
    .await
}

async fn inspect_gateway(
    client: &reqwest::Client,
    name: &'static str,
    base: &str,
    policy_context: &ModelPolicyContext,
    auth: &mut ProbeAuth<'_>,
) -> Option<LocalProvider> {
    let config = probe_config(base, policy_context);
    let (path, field, id) = if name == "ollama" {
        ("/api/tags", "models", "name")
    } else {
        let info = probe_json(client, &config, format!("{base}/api/hello"), auth).await?;
        if info.get("name")?.as_str()? != "magpie" {
            return None;
        }
        ("/v1/models", "data", "id")
    };
    let value = probe_json(client, &config, format!("{base}{path}"), auth).await?;
    let items = value.get(field)?.as_array()?;
    let mut models = items
        .iter()
        .filter_map(|item| item.get(id)?.as_str())
        .filter(|model| {
            !model.trim().is_empty()
                && model.trim() == *model
                && model.len() <= 256
                && !model.chars().any(char::is_control)
        })
        .map(str::to_owned)
        .collect::<Vec<_>>();
    models.sort();
    models.dedup();
    Some(LocalProvider {
        name,
        base: format!("{base}/v1"),
        models,
    })
}

fn persist(path: &Path, providers: &[LocalProvider]) -> Result<usize> {
    let parent = path
        .parent()
        .context("local Provider configuration has no parent")?;
    std::fs::create_dir_all(parent)?;
    let lock_path = parent.join(".local-provider-discovery.lock");
    let lock = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)?;
    lock.lock().context("lock local Provider discovery")?;
    persist_locked(path, providers)
}

fn persist_locked(path: &Path, providers: &[LocalProvider]) -> Result<usize> {
    let original = match std::fs::read_to_string(path) {
        Ok(contents) => contents,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(error).context("read local Provider configuration"),
    };
    let parsed = crate::config::parse_config_text(&original)?;
    crate::config::validate(&parsed, path)?;
    let mut patched = original.clone();
    let mut added = 0;
    for provider in providers {
        let duplicate = parsed.providers.values().any(|profile| {
            profile
                .api_base
                .as_ref()
                .is_some_and(|value| same_endpoint(value, &provider.base))
                || profile
                    .api_base_env
                    .as_ref()
                    .and_then(|key| std::env::var(key).ok())
                    .is_some_and(|value| same_endpoint(&value, &provider.base))
        });
        if duplicate {
            continue;
        }
        let mut name = provider.name.to_owned();
        let mut suffix = 1;
        while parsed.providers.contains_key(&name) {
            name = format!("{}-local-{suffix}", provider.name);
            suffix += 1;
        }
        if parsed.providers.is_empty() && added == 0 && parsed.default_provider.is_none() {
            patched = format!("default_provider = {}\n{patched}", quote(&name));
        }
        patched.push_str(&format!("\n# Automatically discovered local {}\n[providers.{}]\nprovider = 'openai-compatible'\napi = 'chat-completions'\napi_base = {}\napi_key = {}\n",
            provider.name, quote(&name), quote(&provider.base), quote(provider.name)));
        if let Some(model) = provider.models.first() {
            patched.push_str(&format!("model = {}\n", quote(model)));
        }
        added += 1;
    }
    if added == 0 {
        return Ok(0);
    }
    validate_local_update(path, &patched)?;
    let current = std::fs::read_to_string(path).unwrap_or_default();
    anyhow::ensure!(
        current == original,
        "configuration changed during local Provider discovery; retry on next model refresh"
    );
    crate::model_routing::write_private_atomic(path, patched.as_bytes())?;
    Ok(added)
}

pub(crate) fn validate_local_update(path: &Path, patched: &str) -> Result<()> {
    let validated = crate::config::parse_config_text(patched)
        .context("parse discovered Provider configuration")?;
    // Existing credentials were validated above. New values are public local
    // placeholders; the atomic writer creates the final file with mode 0600.
    let mut semantic = validated.clone();
    for provider in semantic.providers.values_mut() {
        provider.api_key = None;
    }
    crate::config::validate(&semantic, path)
}

fn quote(value: &str) -> String {
    toml::Value::String(value.to_owned()).to_string()
}

fn same_endpoint(left: &str, right: &str) -> bool {
    if reqwest::Url::parse(left)
        .ok()
        .is_none_or(|url| !matches!(url.path().trim_end_matches('/'), "" | "/v1"))
    {
        return false;
    }
    let (Some(left), Some(right)) = (loopback_base(left), loopback_base(right)) else {
        return false;
    };
    let normalize = |value: String| value.replace("localhost", "127.0.0.1");
    normalize(left) == normalize(right)
}

#[cfg(test)]
#[path = "local_provider_discovery_tests.rs"]
mod tests;
