//! One trusted local helper. No generic MCP requests, aliases or reverse host calls.

use std::{collections::BTreeMap, path::Path, time::Duration};

use serde_json::{Value, json};
use tokio::time::timeout;

use super::{McpError, initialize_params, stdio::StdioConnection};
use crate::types::ToolDefinition;

const HELPER_DEADLINE: Duration = Duration::from_secs(4);

pub struct ScopedStdioTools {
    name: String,
    connection: StdioConnection,
    tools: BTreeMap<String, ToolDefinition>,
}

impl ScopedStdioTools {
    pub async fn connect(
        name: &str,
        executable: &Path,
        directory: &Path,
        environment: &BTreeMap<String, String>,
        allowed: &[&str],
    ) -> Result<Self, McpError> {
        if !(executable.is_absolute() && directory.is_absolute()) || allowed.is_empty() {
            return Err(McpError::InvalidConfig("invalid scoped MCP helper".into()));
        }
        let connection = StdioConnection::spawn_scoped(name, executable, directory, environment)?;
        connection
            .request(name, "initialize", initialize_params(), HELPER_DEADLINE)
            .await?;
        timeout(
            HELPER_DEADLINE,
            connection.notify("notifications/initialized", json!({})),
        )
        .await
        .map_err(|_| McpError::Timeout(name.to_owned()))??;
        let catalog = connection
            .request(name, "tools/list", json!({}), HELPER_DEADLINE)
            .await?;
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
                .filter(|tool| allowed.contains(tool))
            else {
                continue;
            };
            let Some(parameters) = item.get("inputSchema").filter(|schema| schema.is_object())
            else {
                return Err(McpError::InvalidConfig(
                    "scoped MCP tool lacks input schema".into(),
                ));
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
                return Err(McpError::InvalidConfig("duplicate scoped MCP tool".into()));
            }
        }
        if !allowed.iter().all(|tool| tools.contains_key(*tool)) {
            return Err(McpError::InvalidConfig(
                "scoped MCP helper lacks required tools".into(),
            ));
        }
        Ok(Self {
            name: name.to_owned(),
            connection,
            tools,
        })
    }

    pub fn definitions(&self) -> Vec<ToolDefinition> {
        self.tools.values().cloned().collect()
    }

    pub async fn call(&self, name: &str, arguments: Value) -> Result<Value, McpError> {
        if !self.tools.contains_key(name) {
            return Err(McpError::UnknownTool(name.to_owned()));
        }
        if !arguments.is_object() {
            return Err(McpError::InvalidConfig(
                "scoped MCP arguments must be an object".into(),
            ));
        }
        self.connection
            .request(
                &self.name,
                "tools/call",
                json!({"name":name,"arguments":arguments}),
                HELPER_DEADLINE,
            )
            .await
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
                Err(McpError::UnknownTool(_))
            ));
        }
        assert!(tools.call("list_tabs", json!([])).await.is_err());
        let _ = std::fs::remove_dir_all(root);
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
        assert!(matches!(error, McpError::InvalidConfig(_)));
        let _ = std::fs::remove_dir_all(root);
    }
}
