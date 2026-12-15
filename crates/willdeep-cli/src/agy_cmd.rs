//! `willdeep agy` — inspect Antigravity (`agy`) CLI and configure `agy` as a WillDeep subagent.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand};
use serde::Serialize;
use tokio::io::AsyncReadExt;
use tokio::process::Command;

use crate::config::{LoadedConfig, default_config_path, is_known_subagent_profile};

const QUERY_TIMEOUT_SECONDS: u64 = 30;
const MAX_QUERY_OUTPUT_BYTES: usize = 64 * 1024;

#[derive(Clone, Debug, Subcommand)]
pub enum AgyAction {
    /// Inspect `agy` availability and WillDeep subagent bindings.
    Status,
    /// List available models reported by `agy models`.
    Models,
    /// List available agents reported by `agy agents`.
    Agents,
    /// Configure `agy` as the executor for WillDeep subagent roles.
    Subagent {
        #[command(subcommand)]
        action: AgySubagentAction,
    },
}

#[derive(Clone, Debug, Subcommand)]
pub enum AgySubagentAction {
    /// Bind a WillDeep subagent role (e.g. generalist, implementer, reviewer, scout) to `agy`.
    Set(SetAgySubagentArgs),
    /// Remove the `agy` external executor binding from a WillDeep subagent role.
    Unset {
        /// WillDeep subagent role name (e.g. generalist, implementer, reviewer, scout, tester).
        role: String,
    },
    /// List all WillDeep subagent roles currently configured to use `agy`.
    List,
}

#[derive(Clone, Debug, Args)]
pub struct SetAgySubagentArgs {
    /// WillDeep subagent role name (e.g. generalist, implementer, reviewer, scout, tester).
    pub role: String,
    /// Model name passed to `agy --model`.
    #[arg(long)]
    pub model: Option<String>,
    /// Execution mode passed to `agy --mode` (plan, accept-edits, auto). Read-only roles always run in `plan`.
    #[arg(long)]
    pub mode: Option<String>,
    /// Reasoning effort passed to `agy --effort` (none, low, medium, high, xhigh, max).
    #[arg(long)]
    pub effort: Option<String>,
    /// Named agent passed to `agy --agent`.
    #[arg(long)]
    pub agent: Option<String>,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
struct AgySubagentBinding {
    role: String,
    external_executor: String,
    model: Option<String>,
    external_mode: Option<String>,
    external_effort: Option<String>,
    external_agent: Option<String>,
}

fn target_config_path(explicit: Option<&Path>) -> Result<PathBuf> {
    match explicit {
        Some(path) => Ok(path.to_path_buf()),
        None => default_config_path(),
    }
}

fn read_or_init_table(path: &Path) -> Result<toml::map::Map<String, toml::Value>> {
    if !path.exists() {
        let mut root = toml::map::Map::new();
        root.insert("version".to_owned(), toml::Value::Integer(1));
        return Ok(root);
    }
    let contents = std::fs::read_to_string(path)
        .with_context(|| format!("failed to read config {}", path.display()))?;
    let parsed: toml::Value = toml::from_str(&contents)
        .with_context(|| format!("failed to parse TOML in {}", path.display()))?;
    match parsed {
        toml::Value::Table(mut table) => {
            table
                .entry("version".to_owned())
                .or_insert(toml::Value::Integer(1));
            Ok(table)
        }
        _ => bail!("config root must be a TOML table: {}", path.display()),
    }
}

fn write_config_atomic(path: &Path, table: &toml::map::Map<String, toml::Value>) -> Result<()> {
    let rendered = toml::to_string_pretty(&toml::Value::Table(table.clone()))
        .context("failed to serialize updated config TOML")?;
    // Validate the rendered TOML against WillDeep's real config parser before touching disk.
    let (parsed, _) = crate::config::parse_config_text_with_ignored(&rendered)
        .context("updated config failed schema validation")?;
    crate::config::validate(&parsed, path)?;

    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("failed to create config directory {}", parent.display()))?;
    }
    let tmp = path.with_extension(format!("toml.{}.tmp", uuid::Uuid::new_v4()));
    std::fs::write(&tmp, rendered)
        .with_context(|| format!("failed to write temporary config {}", tmp.display()))?;
    if let Err(error) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(error).with_context(|| format!("failed to replace {}", path.display()));
    }
    Ok(())
}

fn collect_agy_bindings(config_path: Option<&Path>) -> Result<Vec<AgySubagentBinding>> {
    let loaded = LoadedConfig::load(config_path)?;
    let mut bindings = Vec::new();
    for (role, settings) in &loaded.file.subagents {
        let Some(executor) = settings.external_executor.as_deref() else {
            continue;
        };
        let normalized = executor.trim().to_ascii_lowercase();
        if matches!(normalized.as_str(), "agy" | "antigravity") {
            bindings.push(AgySubagentBinding {
                role: role.clone(),
                external_executor: normalized,
                model: settings
                    .model
                    .clone()
                    .or_else(|| loaded.file.external_agents.agy_model.clone()),
                external_mode: settings.external_mode.clone(),
                external_effort: settings.external_effort.clone(),
                external_agent: settings.external_agent.clone(),
            });
        }
    }
    Ok(bindings)
}

fn set_subagent(
    config_path: Option<&Path>,
    args: SetAgySubagentArgs,
) -> Result<AgySubagentBinding> {
    let role = args.role.trim().to_owned();
    if !is_known_subagent_profile(&role) {
        bail!("unknown WillDeep subagent role '{role}'");
    }
    if role == "ops_runner" {
        bail!("ops_runner cannot be bound to an external CLI");
    }
    if let Some(model) = &args.model {
        willdeep_core::subagent::ExternalAgents::validate_model(model)
            .map_err(anyhow::Error::msg)?;
    }
    if let Some(mode) = args.mode.as_deref() {
        willdeep_core::subagent::validate_agy_mode(mode.trim()).map_err(anyhow::Error::msg)?;
    }
    if let Some(effort) = args.effort.as_deref() {
        willdeep_core::subagent::validate_agy_effort(effort.trim()).map_err(anyhow::Error::msg)?;
    }
    if args
        .agent
        .as_deref()
        .is_some_and(|value| value.trim().is_empty())
    {
        bail!("--agent cannot be empty");
    }
    if args
        .model
        .as_deref()
        .is_some_and(|value| value.trim().is_empty())
    {
        bail!("--model cannot be empty");
    }

    let path = target_config_path(config_path)?;
    let mut root = read_or_init_table(&path)?;
    let subagents = root
        .entry("subagents".to_owned())
        .or_insert_with(|| toml::Value::Table(toml::map::Map::new()))
        .as_table_mut()
        .context("[subagents] must be a TOML table")?;
    let entry = subagents
        .entry(role.clone())
        .or_insert_with(|| toml::Value::Table(toml::map::Map::new()))
        .as_table_mut()
        .with_context(|| format!("[subagents.{role}] must be a TOML table"))?;

    entry.insert(
        "external_executor".to_owned(),
        toml::Value::String("agy".to_owned()),
    );
    if let Some(model) = args.model.as_deref().map(str::trim) {
        entry.insert("model".to_owned(), toml::Value::String(model.to_owned()));
        entry.remove("models");
    }
    if let Some(mode) = args.mode.as_deref().map(str::trim) {
        entry.insert(
            "external_mode".to_owned(),
            toml::Value::String(mode.to_owned()),
        );
    }
    if let Some(effort) = args.effort.as_deref().map(str::trim) {
        entry.insert(
            "external_effort".to_owned(),
            toml::Value::String(effort.to_owned()),
        );
    }
    if let Some(agent) = args.agent.as_deref().map(str::trim) {
        entry.insert(
            "external_agent".to_owned(),
            toml::Value::String(agent.to_owned()),
        );
    }

    let binding = AgySubagentBinding {
        role: role.clone(),
        external_executor: "agy".to_owned(),
        model: entry
            .get("model")
            .and_then(toml::Value::as_str)
            .map(ToOwned::to_owned),
        external_mode: entry
            .get("external_mode")
            .and_then(toml::Value::as_str)
            .map(ToOwned::to_owned),
        external_effort: entry
            .get("external_effort")
            .and_then(toml::Value::as_str)
            .map(ToOwned::to_owned),
        external_agent: entry
            .get("external_agent")
            .and_then(toml::Value::as_str)
            .map(ToOwned::to_owned),
    };
    write_config_atomic(&path, &root)?;
    Ok(binding)
}

fn unset_subagent(config_path: Option<&Path>, role: &str) -> Result<bool> {
    let role = role.trim();
    if !is_known_subagent_profile(role) {
        bail!("unknown WillDeep subagent role '{role}'");
    }
    let path = target_config_path(config_path)?;
    if !path.exists() {
        return Ok(false);
    }
    let mut root = read_or_init_table(&path)?;
    let Some(subagents) = root
        .get_mut("subagents")
        .and_then(toml::Value::as_table_mut)
    else {
        return Ok(false);
    };
    let Some(entry) = subagents.get_mut(role).and_then(toml::Value::as_table_mut) else {
        return Ok(false);
    };
    if !entry
        .get("external_executor")
        .and_then(toml::Value::as_str)
        .is_some_and(|v| {
            matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "agy" | "antigravity"
            )
        })
    {
        return Ok(false);
    }
    let mut changed = false;
    for key in [
        "external_executor",
        "external_mode",
        "external_effort",
        "external_agent",
    ] {
        changed |= entry.remove(key).is_some();
    }
    if entry.is_empty() {
        subagents.remove(role);
    }
    if changed {
        write_config_atomic(&path, &root)?;
    }
    Ok(changed)
}

async fn run_agy_query(subcommand: &str) -> Result<()> {
    let binary = willdeep_core::subagent::resolve_agy_binary()
        .context("agy executable not found on absolute PATH")?;
    let mut command = Command::new(binary);
    command
        .arg(subcommand)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = command
        .spawn()
        .with_context(|| format!("failed to run `agy {subcommand}`"))?;
    let mut stdout = child
        .stdout
        .take()
        .context("missing stdout pipe")?
        .take(MAX_QUERY_OUTPUT_BYTES as u64);
    let mut stderr = child
        .stderr
        .take()
        .context("missing stderr pipe")?
        .take(MAX_QUERY_OUTPUT_BYTES as u64);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(QUERY_TIMEOUT_SECONDS);
    let read_result = tokio::time::timeout_at(deadline, async {
        let mut out = Vec::new();
        let mut err = Vec::new();
        let (o, e, status) = tokio::join!(
            stdout.read_to_end(&mut out),
            stderr.read_to_end(&mut err),
            child.wait()
        );
        o?;
        e?;
        Ok::<_, std::io::Error>((out, err, status?))
    })
    .await
    .with_context(|| format!("`agy {subcommand}` timed out after {QUERY_TIMEOUT_SECONDS}s"))??;
    let (out, err, status) = read_result;
    let stdout_text =
        willdeep_core::judge::redact_credentials_preserving_layout(&String::from_utf8_lossy(&out));
    let stderr_text =
        willdeep_core::judge::redact_credentials_preserving_layout(&String::from_utf8_lossy(&err));
    if !status.success() {
        bail!(
            "`agy {subcommand}` failed ({}): {}",
            status
                .code()
                .map_or_else(|| "signal".to_owned(), |c| c.to_string()),
            stderr_text.trim()
        );
    }
    print!("{stdout_text}");
    Ok(())
}

pub async fn run(action: AgyAction, config_path: Option<&Path>) -> Result<()> {
    match action {
        AgyAction::Status => {
            let binary = willdeep_core::subagent::resolve_agy_binary();
            let bindings = collect_agy_bindings(config_path)?;
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "executor": "agy",
                    "status": if binary.is_some() { "ready" } else { "unavailable" },
                    "executable_present": binary.is_some(),
                    "subagents": bindings,
                }))?
            );
            Ok(())
        }
        AgyAction::Models => run_agy_query("models").await,
        AgyAction::Agents => run_agy_query("agents").await,
        AgyAction::Subagent { action } => match action {
            AgySubagentAction::Set(args) => {
                let path = target_config_path(config_path)?;
                let binding = set_subagent(config_path, args)?;
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "status": "configured",
                        "config": path,
                        "binding": binding,
                    }))?
                );
                Ok(())
            }
            AgySubagentAction::Unset { role } => {
                let path = target_config_path(config_path)?;
                let removed = unset_subagent(config_path, &role)?;
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "status": if removed { "removed" } else { "unchanged" },
                        "config": path,
                        "role": role.trim(),
                    }))?
                );
                Ok(())
            }
            AgySubagentAction::List => {
                let bindings = collect_agy_bindings(config_path)?;
                println!("{}", serde_json::to_string_pretty(&bindings)?);
                Ok(())
            }
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agy_unset_leaves_a_codex_binding_intact() {
        let path = std::env::temp_dir().join(format!("wd-unset-{}.toml", uuid::Uuid::new_v4()));
        let source = "[subagents.reviewer]\nexternal_executor='codex'\n";
        std::fs::write(&path, source).unwrap();
        assert!(!unset_subagent(Some(&path), "reviewer").unwrap());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), source);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn set_list_and_unset_agy_subagent_round_trip() {
        let dir =
            std::env::temp_dir().join(format!("willdeep-agy-cmd-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let config_path = dir.join("config.toml");

        let binding = set_subagent(
            Some(&config_path),
            SetAgySubagentArgs {
                role: "implementer".into(),
                model: Some("gemini-4-pro".into()),
                mode: Some("accept-edits".into()),
                effort: Some("high".into()),
                agent: Some("coder".into()),
            },
        )
        .unwrap();
        assert_eq!(binding.role, "implementer");
        assert_eq!(binding.external_executor, "agy");
        assert_eq!(binding.model.as_deref(), Some("gemini-4-pro"));
        assert_eq!(binding.external_mode.as_deref(), Some("accept-edits"));
        assert_eq!(binding.external_effort.as_deref(), Some("high"));
        assert_eq!(binding.external_agent.as_deref(), Some("coder"));

        let listed = collect_agy_bindings(Some(&config_path)).unwrap();
        assert_eq!(listed, vec![binding]);

        // Reject invalid role and invalid mode without corrupting config.
        assert!(
            set_subagent(
                Some(&config_path),
                SetAgySubagentArgs {
                    role: "unknown-role".into(),
                    model: None,
                    mode: None,
                    effort: None,
                    agent: None,
                },
            )
            .is_err()
        );
        assert!(
            set_subagent(
                Some(&config_path),
                SetAgySubagentArgs {
                    role: "reviewer".into(),
                    model: None,
                    mode: Some("unsafe-mode".into()),
                    effort: None,
                    agent: None,
                },
            )
            .is_err()
        );

        assert!(unset_subagent(Some(&config_path), "implementer").unwrap());
        assert!(!unset_subagent(Some(&config_path), "implementer").unwrap());
        assert!(collect_agy_bindings(Some(&config_path)).unwrap().is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
