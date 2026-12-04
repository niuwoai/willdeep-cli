use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use willdeep_core::{
    Message,
    mcp::ScopedStdioTools,
    provider::{Provider, build_provider},
    types::ToolCall,
};

use super::{
    Lease,
    disk::{Conversation, Role},
};

const MCP_SERVER: &str = "museterm";
const PERMITTED: &[&str] = &["list_tabs", "get_agent_state", "bind_agent"];
const SYSTEM: &str = "You are the assistant in the MuseTerm mobile workspace. Use its tools to list terminal tabs, check agent state, and associate an existing tab with an agent. This does not grant terminal input. Respond in the user's language.";
const MODEL_ROUNDS: usize = 8;
const TOOLS_PER_ROUND: usize = 12;
const MAX_TOOL_OUTPUT_CHARS: usize = 8_000;
const MAX_ANSWER_CHARS: usize = 16_384;
const HISTORY_BUDGET_BYTES: usize = 128 * 1024;
const TURN_TIMEOUT: Duration = Duration::from_secs(180);

pub(super) struct Model {
    provider: Arc<dyn Provider>,
    home: PathBuf,
    helper: PathBuf,
    environment: BTreeMap<String, String>,
}

impl Model {
    pub(super) async fn open(helper: &Path, home: &Path, provider_source: &Path) -> Result<Self> {
        ensure!(
            helper.is_absolute() && helper.is_file(),
            "mobile control requires an absolute MCP helper executable"
        );
        let helper = helper
            .canonicalize()
            .context("resolve mobile control MCP helper")?;
        let provider = load_provider(provider_source)?;
        let model = Self {
            provider,
            home: home.to_path_buf(),
            helper,
            environment: helper_environment(),
        };
        // Fail before advertising a room if the only permitted tool transport is unavailable.
        model
            .tools()
            .await
            .context("prepare the restricted MuseTerm MCP helper")?;
        Ok(model)
    }

    async fn tools(&self) -> Result<ScopedStdioTools> {
        ScopedStdioTools::connect(
            MCP_SERVER,
            &self.helper,
            &self.home,
            &self.environment,
            PERMITTED,
        )
        .await
        .map_err(|_| anyhow::anyhow!("required MuseTerm MCP tools unavailable"))
    }

    pub(super) async fn respond(
        &self,
        record: &Conversation,
        lease: &mut Lease,
    ) -> Result<String, &'static str> {
        tokio::time::timeout(TURN_TIMEOUT, self.run(record, lease))
            .await
            .map_err(|_| "turn_timed_out")?
    }

    async fn run(&self, record: &Conversation, lease: &Lease) -> Result<String, &'static str> {
        // Each turn owns its helper child. Dropping the turn on revoke or shutdown drops that child as well.
        let tools = self.tools().await.map_err(|_| "helper_unavailable")?;
        let definitions = tools.definitions();
        let mut used_bytes = 0;
        let tail = record
            .messages
            .iter()
            .rev()
            .take_while(|entry| {
                used_bytes += entry.text.len();
                used_bytes <= HISTORY_BUDGET_BYTES
            })
            .count();
        let mut messages = vec![Message::system(SYSTEM)];
        messages.extend(
            record
                .messages
                .iter()
                .skip(record.messages.len() - tail)
                .map(|entry| match entry.role {
                    Role::User => Message::user(entry.text.as_str()),
                    Role::Assistant => Message::assistant(entry.text.as_str(), Vec::new()),
                }),
        );
        for _ in 0..MODEL_ROUNDS {
            if !lease.active() {
                return Err("device_revoked");
            }
            let completion = self
                .provider
                .complete(&messages, &definitions)
                .await
                .map_err(|_| "provider_request_failed")?;
            if completion.tool_calls.is_empty() {
                if completion.content.trim().is_empty() {
                    return Err("provider_empty_reply");
                }
                return Ok(completion
                    .content
                    .chars()
                    .take(MAX_ANSWER_CHARS)
                    .collect::<String>());
            }
            if completion.tool_calls.len() > TOOLS_PER_ROUND {
                return Err("too_many_tool_calls");
            }
            if completion.is_incomplete() {
                return Err("incomplete_tool_calls");
            }
            let content: String = completion
                .content
                .chars()
                .take(MAX_ANSWER_CHARS)
                .collect::<String>();
            messages.push(Message::assistant(content, completion.tool_calls.clone()));
            for call in &completion.tool_calls {
                if !lease.active() {
                    return Err("device_revoked");
                }
                messages.push(Message::tool(call, dispatch(&tools, call).await));
            }
        }
        Err("model_round_limit")
    }
}

async fn dispatch(tools: &ScopedStdioTools, call: &ToolCall) -> String {
    // The model never reaches ToolRegistry or generic MCP dispatch. Check the exact
    // literal names again before calling into the scoped client's own allowlist.
    if !permitted(&call.name) {
        return "Tool denied: outside the MuseTerm mobile control allowlist.".into();
    }
    let Ok(arguments) = call.parsed_arguments() else {
        return "Tool denied: arguments must be a JSON object.".into();
    };
    match tools.call(&call.name, arguments).await {
        Ok(result) => {
            willdeep_core::judge::redact_credentials_preserving_layout(&result.to_string())
                .chars()
                .take(MAX_TOOL_OUTPUT_CHARS)
                .collect::<String>()
        }
        Err(_) => "MuseTerm tool request failed.".into(),
    }
}

fn permitted(name: &str) -> bool {
    PERMITTED.contains(&name)
}

fn helper_environment() -> BTreeMap<String, String> {
    // Do not forward model credentials, loader variables, shell initialization or WillDeep paths.
    ["HOME", "USER", "TMPDIR"]
        .into_iter()
        .filter_map(|name| {
            std::env::var(name)
                .ok()
                .map(|value| (name.to_owned(), value))
        })
        .collect()
}

fn load_provider(path: &Path) -> Result<Arc<dyn Provider>> {
    // Only the explicitly selected or sole [providers.*] table is decoded. Do not
    // use LoadedConfig: it can migrate MCP definitions and read/write normal state.
    let raw = fs::read_to_string(path).map_err(|_| {
        anyhow::anyhow!("mobile control needs a configured WillDeep model provider")
    })?;
    let raw: toml::Value = toml::from_str(&raw)
        .map_err(|_| anyhow::anyhow!("invalid model provider source configuration"))?;
    let providers = raw
        .get("providers")
        .and_then(toml::Value::as_table)
        .context("mobile control requires an explicit provider profile")?;
    let chosen = match raw.get("default_provider") {
        Some(name) => name.as_str().and_then(|name| providers.get(name)),
        None if providers.len() == 1 => providers.values().next(),
        None => None,
    }
    .context("choose one default WillDeep model provider for mobile control")?;
    let profile: crate::config::ProviderProfile = chosen
        .clone()
        .try_into()
        .map_err(|_| anyhow::anyhow!("invalid selected mobile control provider profile"))?;
    let variables = [profile.api_base_env.as_ref(), profile.api_key_env.as_ref()]
        .into_iter()
        .flatten()
        .filter_map(|name| {
            std::env::var(name.as_str())
                .ok()
                .map(|value| (name.clone(), value))
        })
        .collect();
    let mut config = crate::provider_settings::ProviderEnvironment::from_values(variables)
        .resolve(Some(&profile), None)
        .map_err(|_| {
            anyhow::anyhow!("selected mobile control provider has invalid or missing settings")
        })?;
    let endpoint = reqwest::Url::parse(&config.base_url)
        .map_err(|_| anyhow::anyhow!("invalid mobile control provider endpoint"))?;
    let loopback = endpoint.host_str().is_some_and(|host| {
        host == "localhost"
            || host
                .trim_matches(['[', ']'])
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback())
    });
    ensure!(
        endpoint.scheme() == "https" || loopback,
        "mobile control provider requires HTTPS or a local loopback endpoint"
    );
    config.allow_request_replay = false;
    build_provider(config)
        .map_err(|_| anyhow::anyhow!("cannot prepare selected mobile control provider"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_file_plugin_and_extra_mcp_names_never_pass_the_dispatch_gate() {
        assert_eq!(
            PERMITTED,
            ["list_tabs", "get_agent_state", "bind_agent"].as_slice()
        );
        for forged in [
            "run_command",
            "create_file",
            "edit_file",
            "shell",
            "bash",
            "exec",
            "mcp__github__get_issue",
            "mcp__museterm__list_tabs",
            "list_mcp_tools",
            "call_mcp_tool",
            "spawn_agent",
            "terminal.exec",
            "bind_agent ",
        ] {
            assert!(!permitted(forged), "{forged} must not be dispatchable");
        }
        for allowed in PERMITTED {
            assert!(permitted(allowed));
        }
    }
}
