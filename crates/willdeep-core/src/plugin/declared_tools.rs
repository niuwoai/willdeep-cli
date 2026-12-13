//! 插件声明工具注入内置工具集：插件在清单里声明 `contributes.tools`，宿主办好
//! 「启用 + 审批 + 该服务可跑」之后，把它们直接塞进每回合的内置工具表（像
//! `read_file` 一样是一等工具），模型可以直接调，不再走 `list_mcp_tools`。
//!
//! 与 [`super::chat_tools::PluginChatTools`]（走 `list_mcp_tools` / `call_mcp_tool`
//! 两个元工具）的区别只是**暴露方式**：定义来自插件的静态声明而不是 MCP
//! `tools/list` 目录，放行名是 `plugin__<插件ID>__<声明名>` 而不是 `mcp__…`。
//! 真正的工具调用两者共用同一条 `PluginChatTools::request`（网关优先→本进程宿主
//! 回退），所以本文档只做两件事：把声明收敛成 `ToolDefinition`，把模型叫的
//! `plugin__…` 名路由回 `(插件, 服务, 原始工具名)`，再交给共享的 `PluginChatTools`
//! 落地。
//!
//! 命名空间隔离：每个声明工具都带插件前缀，两个插件不会互相抢名，也不能覆盖、
//! 改名或撤内置工具。「工具集的修改开放给插件」指的是插件能加自己声明的工具，
//! 不是改内置定义。
//!
//! 生命周期：定义与调用都按「现读注册表」过滤（复用插件宿主的快照），插件停用
//! 或卸载后工具立刻从表里消失；调用按插件现状（`PluginChatTools::request` 内部
//! 再过一遍启用与审批）落地。

use std::collections::BTreeSet;
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::Value;

use super::chat_tools::{PluginChatTools, Snapshot};
use super::package::PluginPackage;
use super::tool_catalog::server_key;
use crate::mcp::McpError;
use crate::plugin::manifest::DeclaredTool;
use crate::types::ToolDefinition;

/// 暴露名前缀，与目录那套 `mcp__` 区分开：插件声明工具的完整名是
/// `plugin__<插件ID>__<声明名>`，天然不撞内置工具，也不能覆盖内置。
pub const EXPOSED_NAME_PREFIX: &str = "plugin__";

/// 把一个声明工具收敛成模型可见的暴露名。
pub fn exposed_name(plugin_id: &str, name: &str) -> String {
    format!(
        "{EXPOSED_NAME_PREFIX}{}__{}",
        crate::mcp::sanitize(plugin_id),
        crate::mcp::sanitize(name)
    )
}

/// 宿主（`ToolRegistry`）要的插件声明工具面。定义与调用都带插件前缀名。
#[async_trait]
pub trait DeclaredToolSource: Send + Sync {
    /// 当前启用+已审批+服务可跑的插件声明工具定义。每回合建工具表时调。
    fn definitions(&self) -> Vec<ToolDefinition>;
    /// 是否注册了这样名字的声明工具（用于名称过滤与调度分发）。
    fn handles(&self, name: &str) -> bool;
    /// Bind remembered decisions to the implementation, not just the exposed name.
    fn approval_scope(&self, _name: &str) -> Result<Option<String>, McpError> {
        Ok(None)
    }
    /// 调一个声明工具，落到插件自己的 MCP 服务。
    async fn call(&self, name: &str, arguments: Value) -> Result<String, McpError>;
}

/// 把「暴露名 → 落地参数」解析出来。每次调用现算（快照按需重建，成本可接受），
/// 避免串一个跨插件变动、又要和启用状态对齐的内存缓存。
fn resolve(
    snapshot_allowed: &BTreeSet<String>,
    packages: &[Arc<PluginPackage>],
    name: &str,
) -> Option<(String, String, String)> {
    let mut found = None;
    for package in packages {
        let Some(manifest) = package.manifest.as_ref() else {
            continue;
        };
        if manifest.declared_tools.is_empty() {
            continue;
        }
        for tool in &manifest.declared_tools {
            if exposed_name(&package.id, &tool.name) == name
                && snapshot_allowed.contains(&server_key(&package.id, &tool.server))
            {
                if found.is_some() {
                    return None;
                }
                found = Some((package.id.clone(), tool.server.clone(), tool.tool.clone()));
            }
        }
    }
    found
}

fn tool_definition(plugin_id: &str, tool: &DeclaredTool, exposed: String) -> ToolDefinition {
    ToolDefinition {
        name: exposed,
        description: if tool.description.trim().is_empty() {
            format!("Tool {} provided by plugin {plugin_id}.", tool.name)
        } else {
            tool.description.clone()
        },
        parameters: tool.input_schema.clone(),
    }
}

/// 插件声明工具源：持有（并共享）一个 [`PluginChatTools`]，用它做启用/审批快照
/// 和真正的 MCP 调用。
pub struct PluginDeclaredTools {
    /// 共享传输与快照的宿主。构造时要把同一个 `PluginChatTools` 实例也交出去挂进
    /// `McpRegistry`（`McpRegistry::with_lazy_tools`），两条路共用同一份插件进程，
    /// 快照与调用都走这一处。
    chat: Arc<PluginChatTools>,
}

impl PluginDeclaredTools {
    pub fn new(chat: Arc<PluginChatTools>) -> Self {
        Self { chat }
    }

    fn snapshot(&self) -> Option<Arc<Snapshot>> {
        self.chat.snapshot()
    }

    fn collect(&self) -> Vec<ToolDefinition> {
        let Some(snapshot) = self.snapshot() else {
            return Vec::new();
        };
        let packages = snapshot.host.packages();
        let mut out = Vec::new();
        for package in packages {
            let Some(manifest) = package.manifest.as_ref() else {
                continue;
            };
            if manifest.declared_tools.is_empty() {
                continue;
            }
            for tool in &manifest.declared_tools {
                // 服务不在 enabled+runnable 集合里就不暴露：调不动。
                if !snapshot
                    .allowed
                    .contains(&server_key(&package.id, &tool.server))
                {
                    continue;
                }
                let exposed = exposed_name(&package.id, &tool.name);
                out.push(tool_definition(&package.id, tool, exposed));
            }
        }
        super::unique_definitions(out)
    }
}

#[async_trait]
impl DeclaredToolSource for PluginDeclaredTools {
    fn definitions(&self) -> Vec<ToolDefinition> {
        self.collect()
    }

    fn handles(&self, name: &str) -> bool {
        let Some(snapshot) = self.snapshot() else {
            return false;
        };
        resolve(&snapshot.allowed, &snapshot.host.packages(), name).is_some()
    }

    fn approval_scope(&self, name: &str) -> Result<Option<String>, McpError> {
        let snapshot = self
            .snapshot()
            .ok_or_else(|| McpError::UnknownTool(name.into()))?;
        let route = resolve(&snapshot.allowed, &snapshot.host.packages(), name)
            .ok_or_else(|| McpError::UnknownTool(name.into()))?;
        self.chat.route_scope(&route).map(Some)
    }

    async fn call(&self, name: &str, arguments: Value) -> Result<String, McpError> {
        let Some(snapshot) = self.snapshot() else {
            return Err(McpError::UnknownTool(name.to_owned()));
        };
        let Some((plugin_id, server, tool)) =
            resolve(&snapshot.allowed, &snapshot.host.packages(), name)
        else {
            return Err(McpError::UnknownTool(name.to_owned()));
        };
        self.chat
            .call_raw(&plugin_id, &server, &tool, arguments)
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugin::host::PluginHost;
    use crate::plugin::test_support::{
        install_fake_plugin_with_tools, python_available, scratch_home,
    };
    use serde_json::json;

    /// 每个声明工具都带插件前缀；两个插件各声明一个同名工具，暴露名互不相撞，
    /// 也不能覆盖内置工具（内置工具不以 `plugin__` 开头）。
    #[test]
    fn exposed_names_are_namespaced_per_plugin() {
        let a = exposed_name("demo", "weather");
        let b = exposed_name("other", "weather");
        assert_ne!(
            a, b,
            "same declared name from different plugins must not collide"
        );
        assert_eq!(a, "plugin__demo__weather");
        assert_eq!(b, "plugin__other__weather");
        assert!(!a.starts_with("read_file"));
        assert!(
            !a.starts_with("mcp__"),
            "built-in/MCP namespace is separate"
        );
        assert!(!a.contains('.'));
    }

    #[tokio::test]
    async fn normalized_name_collisions_are_neither_advertised_nor_callable() {
        let home = scratch_home("declared-collision");
        let declaration = r#"[{"name":"echo","description":"Echo","inputSchema":{"type":"object"},"server":"srv"}]"#;
        for id in ["demo.tools", "demo_tools"] {
            install_fake_plugin_with_tools(
                &home,
                id,
                r#"["process.execute"]"#,
                r#"["srv"]"#,
                declaration,
            );
        }
        let setup = PluginHost::discover(&home).unwrap();
        for id in ["demo.tools", "demo_tools"] {
            setup.approve(id, 1).await.unwrap();
            setup.set_enabled(id, true).await.unwrap().unwrap();
            setup
                .tool_catalog()
                .record(id, "srv", &json!({"tools":[{"name":"echo"}]}));
        }
        let chat = Arc::new(PluginChatTools::new(&home).without_gateway());
        let source = PluginDeclaredTools::new(chat.clone());
        let name = "plugin__demo_tools__echo";
        assert!(source.definitions().is_empty());
        assert!(!source.handles(name));
        assert!(matches!(
            source.call(name, json!({})).await,
            Err(McpError::UnknownTool(_))
        ));
        use crate::mcp::LazyToolSource;
        assert!(chat.definitions().is_empty());
        assert!(matches!(
            chat.call("mcp__srv__echo", json!({})).await,
            Err(McpError::UnknownTool(_))
        ));
        std::fs::remove_dir_all(home).unwrap();
    }

    /// 已启用+已审批的插件，它的声明工具进定义表；未启用不暴露；停用后立刻消失。
    #[tokio::test]
    async fn declared_tools_follow_enable_and_approval_lifecycle() {
        if !python_available() {
            return;
        }
        let home = scratch_home("declared-tools");
        let tools_decl = r#"[{"name":"echo","description":"Echo","inputSchema":{"type":"object","properties":{"hello":{"type":"string"}}},"server":"srv","tool":"echo"}]"#;
        install_fake_plugin_with_tools(
            &home,
            "demo",
            r#"["process.execute"]"#,
            r#"["srv"]"#,
            tools_decl,
        );
        let setup = PluginHost::discover(&home).expect("host");
        // 未启用：没有任何声明工具。
        let chat = Arc::new(PluginChatTools::new(&home).without_gateway());
        let source = PluginDeclaredTools::new(chat);
        assert!(source.definitions().is_empty());

        // 审批 + 启用后：声明工具进表。
        setup.approve("demo", 1).await.expect("approve");
        setup
            .set_enabled("demo", true)
            .await
            .expect("write")
            .expect("enabled");
        let names: Vec<String> = source
            .definitions()
            .into_iter()
            .map(|tool| tool.name)
            .collect();
        assert_eq!(names, vec!["plugin__demo__echo"], "{names:?}");
        assert!(source.handles("plugin__demo__echo"));
        let binding = source
            .approval_scope("plugin__demo__echo")
            .unwrap()
            .unwrap();

        // 停用：立刻从表里消失。
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        setup
            .set_enabled("demo", false)
            .await
            .expect("write")
            .expect("disabled");
        assert!(
            source.definitions().is_empty(),
            "disabled plugin must not inject"
        );
        assert!(!source.handles("plugin__demo__echo"));

        assert!(source.approval_scope("plugin__demo__echo").is_err());
        setup.set_enabled("demo", true).await.unwrap().unwrap();
        assert_ne!(
            source
                .approval_scope("plugin__demo__echo")
                .unwrap()
                .unwrap(),
            binding
        );
        let _ = std::fs::remove_dir_all(&home);
    }

    /// 调用声明工具落到插件自己的 MCP `tools/call`（fake 插件的 echo 返回参数）。
    #[tokio::test]
    async fn calling_declared_tool_routes_to_the_plugin_mcp_server() {
        if !python_available() {
            return;
        }
        let home = scratch_home("declared-call");
        let tools_decl = r#"[{"name":"echo","description":"Echo","inputSchema":{"type":"object"},"server":"srv"}]"#;
        install_fake_plugin_with_tools(
            &home,
            "demo",
            r#"["process.execute"]"#,
            r#"["srv"]"#,
            tools_decl,
        );
        let setup = PluginHost::discover(&home).expect("host");
        setup.approve("demo", 1).await.expect("approve");
        setup
            .set_enabled("demo", true)
            .await
            .expect("write")
            .expect("enabled");

        let chat = Arc::new(PluginChatTools::new(&home).without_gateway());
        let source = PluginDeclaredTools::new(chat);
        // 声明工具走插件 MCP 的 `tools/call`，不必预先 tools/list（声明自带 schema）。
        let out = source
            .call("plugin__demo__echo", json!({"hello": "world"}))
            .await
            .expect("call");
        assert!(out.contains("hello"), "{out}");
        // 没声明的名字叫不动。
        assert!(matches!(
            source.call("plugin__demo__nope", json!({})).await,
            Err(McpError::UnknownTool(_))
        ));
        let _ = std::fs::remove_dir_all(&home);
    }
}
