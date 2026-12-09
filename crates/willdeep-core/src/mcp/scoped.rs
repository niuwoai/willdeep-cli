//! One trusted local helper. No generic MCP requests, aliases or reverse host calls.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    time::Duration,
};

use serde_json::{Value, json};
use tokio::time::timeout;

use super::{McpError, initialize_params, stdio::StdioConnection};
use crate::types::ToolDefinition;

const CONNECT_DEADLINE: Duration = Duration::from_secs(15);
const CALL_DEADLINE: Duration = Duration::from_secs(25);

/// Scoped helper errors carry stable classifications without subprocess data.
#[derive(Clone, Copy, Debug, thiserror::Error, PartialEq, Eq)]
pub enum ScopedHelperError {
    #[error("helper_invalid_contract")]
    InvalidContract,
    #[error("helper_start_failed")]
    StartFailed,
    #[error("helper_connect_timed_out")]
    ConnectTimedOut,
    #[error("helper_call_timed_out")]
    CallTimedOut,
    #[error("helper_disconnected")]
    Disconnected,
    #[error("helper_request_failed")]
    RequestFailed,
    #[error("helper_tool_denied")]
    ToolDenied,
}

impl ScopedHelperError {
    pub fn code(self) -> &'static str {
        match self {
            Self::InvalidContract => "helper_invalid_contract",
            Self::StartFailed => "helper_start_failed",
            Self::ConnectTimedOut => "helper_connect_timed_out",
            Self::CallTimedOut => "helper_call_timed_out",
            Self::Disconnected => "helper_disconnected",
            Self::RequestFailed => "helper_request_failed",
            Self::ToolDenied => "helper_tool_denied",
        }
    }

    fn from_request(error: McpError, deadline: Self) -> Self {
        match error {
            McpError::Timeout(_) => deadline,
            McpError::Exited(_) | McpError::Io(_) => Self::Disconnected,
            _ => Self::RequestFailed,
        }
    }
}

pub struct ScopedStdioTools {
    name: String,
    connection: StdioConnection,
    tools: BTreeMap<String, ToolDefinition>,
    /// Narrowly-privileged tools reachable by an explicit `tools/call` only. They are
    /// never advertised through `definitions()`, so a model cannot discover or
    /// request them; the host is the sole caller.
    direct: BTreeSet<String>,
    terminal_tabs: bool,
    terminal_control: bool,
}

impl ScopedStdioTools {
    pub async fn connect(
        name: &str,
        executable: &Path,
        directory: &Path,
        environment: &BTreeMap<String, String>,
        allowed: &[&str],
    ) -> Result<Self, ScopedHelperError> {
        Self::connect_with_optional(name, executable, directory, environment, allowed, &[], &[])
            .await
    }

    /// `direct` lists tool names the host may call without discovery. A missing
    /// name is not an error here: the host probes it with `call` and treats the
    /// safe failure as "this Mac cannot do it".
    pub async fn connect_direct(
        name: &str,
        executable: &Path,
        directory: &Path,
        environment: &BTreeMap<String, String>,
        required: &[&str],
        direct: &[&str],
    ) -> Result<Self, ScopedHelperError> {
        Self::connect_with_optional(
            name,
            executable,
            directory,
            environment,
            required,
            &[],
            direct,
        )
        .await
    }

    /// Connects to a scoped helper requiring `required` tools and additionally
    /// keeping any listed tools from `optional` when the helper exposes them.
    pub async fn connect_with_optional(
        name: &str,
        executable: &Path,
        directory: &Path,
        environment: &BTreeMap<String, String>,
        required: &[&str],
        optional: &[&str],
        direct: &[&str],
    ) -> Result<Self, ScopedHelperError> {
        if !(executable.is_absolute() && directory.is_absolute()) || required.is_empty() {
            return Err(ScopedHelperError::InvalidContract);
        }
        let connection = StdioConnection::spawn_scoped(name, executable, directory, environment)
            .map_err(|_| ScopedHelperError::StartFailed)?;
        let (initialization, catalog) = timeout(CONNECT_DEADLINE, async {
            let initialization = connection
                .request(name, "initialize", initialize_params(), CONNECT_DEADLINE)
                .await?;
            connection
                .notify("notifications/initialized", json!({}))
                .await?;
            let catalog = connection
                .request(name, "tools/list", json!({}), CONNECT_DEADLINE)
                .await?;
            Ok::<_, McpError>((initialization, catalog))
        })
        .await
        .map_err(|_| ScopedHelperError::ConnectTimedOut)?
        .map_err(|error| {
            ScopedHelperError::from_request(error, ScopedHelperError::ConnectTimedOut)
        })?;
        let terminal_tabs =
            initialization["capabilities"]["experimental"]["museterm_terminal_tabs"] == true;
        let terminal_control =
            initialization["capabilities"]["experimental"]["museterm_terminal_control"] == true;
        let mut tools = BTreeMap::new();
        for item in catalog
            .get("tools")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let Some(tool) = item
                .get("name")
                .and_then(Value::as_str)
                .filter(|tool| required.contains(tool) || optional.contains(tool))
            else {
                continue;
            };
            let Some(parameters) = item.get("inputSchema").filter(|schema| schema.is_object())
            else {
                return Err(ScopedHelperError::InvalidContract);
            };
            let definition = ToolDefinition {
                name: tool.to_owned(),
                description: item
                    .get("description")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
                parameters: parameters.clone(),
            };
            if tools.insert(tool.to_owned(), definition).is_some() {
                return Err(ScopedHelperError::InvalidContract);
            }
        }
        if !required.iter().all(|tool| tools.contains_key(*tool)) {
            return Err(ScopedHelperError::InvalidContract);
        }
        // Only the MuseTerm private lane has a direct call, and only when the
        // trusted helper explicitly opts in. Never accept arbitrary hidden tools.
        if direct.iter().any(|tool| *tool != "create_mobile_tab") {
            return Err(ScopedHelperError::InvalidContract);
        }
        let direct: BTreeSet<String> = direct
            .iter()
            .copied()
            .filter(|_| terminal_tabs)
            .map(str::to_owned)
            .collect();
        Ok(Self {
            name: name.to_owned(),
            connection,
            tools,
            direct,
            terminal_tabs,
            terminal_control,
        })
    }

    /// Host-only: may the caller address this tool directly, even though it is
    /// absent from `definitions()`? False means the Mac cannot serve it.
    pub fn allows_direct_call(&self, name: &str) -> bool {
        self.direct.contains(name)
    }

    pub fn supports_terminal_tabs(&self) -> bool {
        self.terminal_tabs
    }

    pub fn supports_terminal_control(&self) -> bool {
        self.terminal_control
    }

    pub fn has_tool(&self, name: &str) -> bool {
        self.tools.contains_key(name)
    }

    pub fn definitions(&self) -> Vec<ToolDefinition> {
        self.tools.values().cloned().collect()
    }

    pub async fn call(&self, name: &str, arguments: Value) -> Result<Value, ScopedHelperError> {
        if !self.tools.contains_key(name) && !self.direct.contains(name) {
            return Err(ScopedHelperError::ToolDenied);
        }
        if !arguments.is_object() {
            return Err(ScopedHelperError::InvalidContract);
        }
        let result = timeout(
            CALL_DEADLINE,
            self.connection.request(
                &self.name,
                "tools/call",
                json!({"name":name,"arguments":arguments}),
                CALL_DEADLINE,
            ),
        )
        .await
        .map_err(|_| ScopedHelperError::CallTimedOut)?
        .map_err(|error| ScopedHelperError::from_request(error, ScopedHelperError::CallTimedOut))?;
        if !result.is_object() || result["isError"] == true {
            return Err(ScopedHelperError::RequestFailed);
        }
        Ok(result)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn tool(name: &str) -> String {
        format!(
            r#"{{"name":"{name}","description":"fixture {name}","inputSchema":{{"type":"object","properties":{{}}}}}}"#
        )
    }

    fn fixture(tools: &[&str]) -> (PathBuf, PathBuf) {
        fixture_with_capability(tools, false)
    }

    fn fixture_with_capability(tools: &[&str], terminal_tabs: bool) -> (PathBuf, PathBuf) {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("willdeep-scoped-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let listed = tools
            .iter()
            .map(|name| tool(name))
            .collect::<Vec<_>>()
            .join(",");
        // The client only requests initialize, tools/list and tools/call. Their
        // JSON-RPC ids are 1, 2, then 3+ in that order, so the fixture can answer
        // without a JSON parser.
        let script = format!(
            r#"#!/bin/sh
n=0
while IFS= read -r line; do
  case "$line" in
    *'"method":"initialize"'*)
      n=$((n+1))
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"protocolVersion":"2025-06-18","capabilities":{{}},"serverInfo":{{"name":"fixture","version":"0"}}}}}}\n' "$n" ;;
    *'"method":"tools/list"'*)
      n=$((n+1))
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"tools":[{listed}]}}}}\n' "$n" ;;
    *'"method":"tools/call"'*)
      n=$((n+1))
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"content":[{{"type":"text","text":"ok"}}],"isError":false}}}}\n' "$n" ;;
  esac
done
"#
        );
        let script = if terminal_tabs {
            script.replace(
                "\"capabilities\":{}",
                "\"capabilities\":{\"experimental\":{\"museterm_terminal_tabs\":true}}",
            )
        } else {
            script
        };
        let helper = root.join("helper.sh");
        std::fs::write(&helper, script).unwrap();
        std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o700)).unwrap();
        (root, helper)
    }

    #[tokio::test]
    async fn only_the_contract_tools_survive_discovery_and_generic_calls_are_denied() {
        let (root, helper) = fixture(&[
            "list_tabs",
            "get_agent_state",
            "bind_agent",
            "run_command",
            "mcp__other__read_file",
        ]);
        let tools = ScopedStdioTools::connect(
            "museterm",
            &helper,
            &root,
            &BTreeMap::new(),
            &["list_tabs", "get_agent_state", "bind_agent"],
        )
        .await
        .unwrap();
        let names = tools
            .definitions()
            .into_iter()
            .map(|definition| definition.name)
            .collect::<Vec<_>>();
        assert_eq!(
            names,
            ["bind_agent", "get_agent_state", "list_tabs"]
                .map(str::to_owned)
                .to_vec()
        );
        assert!(
            tools
                .call("list_tabs", json!({}))
                .await
                .unwrap()
                .to_string()
                .contains("ok")
        );
        for forged in [
            "run_command",
            "mcp__other__read_file",
            "shell",
            "create_file",
            "list_mcp_tools",
            "call_mcp_tool",
            "mcp__museterm__list_tabs",
        ] {
            assert!(matches!(
                tools.call(forged, json!({})).await,
                Err(ScopedHelperError::ToolDenied)
            ));
        }
        assert!(tools.call("list_tabs", json!([])).await.is_err());
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn hidden_creation_requires_explicit_capability_and_never_enters_definitions() {
        for supported in [false, true] {
            let (root, helper) =
                fixture_with_capability(&["list_tabs", "create_mobile_tab"], supported);
            let tools = ScopedStdioTools::connect_direct(
                "museterm",
                &helper,
                &root,
                &BTreeMap::new(),
                &["list_tabs"],
                &["create_mobile_tab"],
            )
            .await
            .unwrap();
            assert_eq!(tools.supports_terminal_tabs(), supported);
            assert_eq!(tools.allows_direct_call("create_mobile_tab"), supported);
            assert_eq!(tools.definitions().len(), 1);
            assert_eq!(tools.definitions()[0].name, "list_tabs");
            assert_eq!(
                tools
                    .call("create_mobile_tab", json!({"tab":uuid::Uuid::new_v4()}))
                    .await
                    .is_ok(),
                supported
            );
            drop(tools);
            std::fs::remove_dir_all(root).unwrap();
        }
    }

    #[tokio::test]
    async fn scoped_path_overrides_even_an_explicit_environment_and_errors_are_typed() {
        let (root, helper) = fixture(&["list_tabs"]);
        let script = std::fs::read_to_string(&helper)
            .unwrap()
            .lines()
            .map(|line| {
                if line.contains("isError") {
                    line.replace("\"text\":\"ok\"", "\"text\":\"%s\"")
                        .replace("\"$n\" ;;", "\"$n\" \"$PATH\" ;;")
                } else {
                    line.to_owned()
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        std::fs::write(&helper, script).unwrap();
        let tools = ScopedStdioTools::connect(
            "museterm",
            &helper,
            &root,
            &BTreeMap::from([("PATH".into(), "/untrusted/bin".into())]),
            &["list_tabs"],
        )
        .await
        .unwrap();
        let output = tools.call("list_tabs", json!({})).await.unwrap();
        assert_eq!(
            output["content"][0]["text"],
            "/usr/bin:/bin:/usr/sbin:/sbin"
        );
        drop(tools);
        let script = std::fs::read_to_string(&helper)
            .unwrap()
            .replace("\"isError\":false", "\"isError\":true");
        std::fs::write(&helper, script).unwrap();
        let tools =
            ScopedStdioTools::connect("museterm", &helper, &root, &BTreeMap::new(), &["list_tabs"])
                .await
                .unwrap();
        assert_eq!(
            tools.call("list_tabs", json!({})).await.unwrap_err(),
            ScopedHelperError::RequestFailed
        );
        drop(tools);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn stalled_handshake_and_call_have_wall_clock_deadlines() {
        let (root, helper) = fixture(&["list_tabs"]);
        let original = std::fs::read_to_string(&helper).unwrap();
        std::fs::write(&helper, "#!/bin/sh\nwhile IFS= read -r line; do :; done\n").unwrap();
        let error =
            ScopedStdioTools::connect("museterm", &helper, &root, &BTreeMap::new(), &["list_tabs"])
                .await
                .err()
                .unwrap();
        assert_eq!(error, ScopedHelperError::ConnectTimedOut);
        // The helper keeps reading but never answers tools/call. Keep shell syntax
        // POSIX by removing the remainder of that branch with an exact replacement.
        let start = original.find("    *'\"method\":\"tools/call\"'*)").unwrap();
        let end = original[start..].find("  esac").unwrap() + start;
        let stalled_call = format!(
            "{}    *'\"method\":\"tools/call\"'*) : ;;\n{}",
            &original[..start],
            &original[end..]
        );
        std::fs::write(&helper, stalled_call).unwrap();
        let tools =
            ScopedStdioTools::connect("museterm", &helper, &root, &BTreeMap::new(), &["list_tabs"])
                .await
                .unwrap();
        assert_eq!(
            tools.call("list_tabs", json!({})).await.unwrap_err(),
            ScopedHelperError::CallTimedOut
        );
        drop(tools);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn a_helper_missing_a_required_tool_fails_closed() {
        let (root, helper) = fixture(&["list_tabs", "bind_agent"]);
        let error = ScopedStdioTools::connect(
            "museterm",
            &helper,
            &root,
            &BTreeMap::new(),
            &["list_tabs", "get_agent_state", "bind_agent"],
        )
        .await
        .err()
        .expect("missing tool must fail");
        assert_eq!(error, ScopedHelperError::InvalidContract);
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn optional_tools_and_terminal_control_capability_are_discovered_without_breaking_legacy()
    {
        let (root, helper) = fixture(&["list_tabs", "read_screen", "send_text"]);
        let script = std::fs::read_to_string(&helper).unwrap().replace(
            "\"capabilities\":{}",
            "\"capabilities\":{\"experimental\":{\"museterm_terminal_tabs\":true,\"museterm_terminal_control\":true}}",
        );
        std::fs::write(&helper, script).unwrap();
        let tools = ScopedStdioTools::connect_with_optional(
            "museterm",
            &helper,
            &root,
            &BTreeMap::new(),
            &["list_tabs"],
            &["read_screen", "send_text", "wait_tab"],
            &["create_mobile_tab"],
        )
        .await
        .unwrap();
        assert!(tools.supports_terminal_tabs());
        assert!(tools.supports_terminal_control());
        assert!(tools.has_tool("read_screen"));
        assert!(tools.has_tool("send_text"));
        assert!(!tools.has_tool("wait_tab"));
        assert!(tools.allows_direct_call("create_mobile_tab"));
        drop(tools);
        let _ = std::fs::remove_dir_all(root);
    }
}
