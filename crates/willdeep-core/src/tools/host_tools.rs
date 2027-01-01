//! Parent-only host services. Identity, storage scope and dispatch authority stay in the host.
use super::*;

#[async_trait]
pub trait AgentDefinitionHost: Send + Sync {
    async fn execute(
        &self,
        operation: &str,
        params: serde_json::Value,
    ) -> Result<serde_json::Value, ToolError>;
}

/// Parent-bound configuration service. The host owns plan identity, scope and redaction.
#[async_trait]
pub trait ConfigurationHost: Send + Sync {
    async fn execute(
        &self,
        operation: &str,
        params: serde_json::Value,
    ) -> Result<serde_json::Value, ToolError>;

    /// Validate a saved plan and return its redacted target and change preview.
    /// Applying the plan must use the same host-owned target and edits.
    fn approval_description(&self, plan_id: &str) -> Result<String, ToolError>;
}

/// Parent-bound plugin settings service. Secret values stay redacted in reads and approvals.
#[async_trait]
pub trait PluginSettingsHost: Send + Sync {
    async fn execute(
        &self,
        operation: &str,
        params: serde_json::Value,
    ) -> Result<serde_json::Value, ToolError>;

    /// Validate a mutation and return a redacted human-readable approval description.
    fn approval_description(
        &self,
        operation: &str,
        params: &serde_json::Value,
    ) -> Result<String, ToolError>;
}

#[derive(Default)]
pub(super) struct HostServices {
    pub(super) schedules: Option<Arc<dyn ScheduleHost>>,
    pub(super) agent_definition: Option<Arc<dyn AgentDefinitionHost>>,
    pub(super) configuration: Option<Arc<dyn ConfigurationHost>>,
    pub(super) workflow: Option<Arc<dyn WorkflowHost>>,
    pub(super) group_conversation: Option<Arc<dyn GroupConversationHost>>,
    pub(super) plugin_settings: Option<Arc<dyn PluginSettingsHost>>,
}

pub(super) fn is_host_tool(name: &str) -> bool {
    matches!(
        name,
        "agent_library_read"
            | "agent_library_manage"
            | "workflow_read"
            | "workflow_control"
            | "configuration_read"
            | "configuration_write"
            | "plugin_settings_read"
            | "plugin_settings_write"
    )
}

#[derive(Clone, Debug)]
pub struct WorkflowNotice {
    pub run_id: uuid::Uuid,
    pub report: String,
}

/// 群会话里能改的那一小组设置。宿主按当前会话定位群，改动只落在那个群上。
#[async_trait]
pub trait GroupConversationHost: Send + Sync {
    /// 把这个群的 @ 传递上限改成 `limit`。会话不是群会话时返回错误。
    async fn set_mention_limit(
        &self,
        session_id: &str,
        limit: u32,
    ) -> Result<serde_json::Value, ToolError>;
}

#[async_trait]
pub trait WorkflowHost: Send + Sync {
    /// A queued leaf may recover only while its owning graph still authorizes it.
    fn allows_queued_recovery(
        &self,
        _run: &willdeep_runtime_protocol::AgentRun,
    ) -> Result<bool, ToolError> {
        Ok(false)
    }

    /// Called only after the parent owns its execution session and restores its team.
    fn activate(&self) {}

    async fn execute(
        &self,
        operation: &str,
        params: serde_json::Value,
    ) -> Result<serde_json::Value, ToolError>;

    fn has_pending(&self) -> bool;

    fn pending_reports(&self) -> Result<Vec<WorkflowNotice>, ToolError> {
        Ok(Vec::new())
    }

    fn acknowledge_report(&self, _run_id: uuid::Uuid) -> Result<(), ToolError> {
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HostArgs {
    operation: String,
    #[serde(default = "empty_params")]
    params: serde_json::Value,
}

fn empty_params() -> serde_json::Value {
    json!({})
}

const LIBRARY_READ: &[&str] = &["list", "get", "history"];
const LIBRARY_MANAGE: &[&str] = &["create", "update", "fork", "bind", "enable"];
const WORKFLOW_READ: &[&str] = &["list", "get", "history", "validate", "schema"];
const WORKFLOW_CONTROL: &[&str] = &["save", "run", "stop", "retry", "resume"];
const CONFIGURATION_READ: &[&str] = &["schema", "snapshot", "plan"];
const CONFIGURATION_WRITE: &[&str] = &["apply"];
const PLUGIN_SETTINGS_READ: &[&str] = &["list", "get"];
const PLUGIN_SETTINGS_WRITE: &[&str] = &["set", "unset", "set_batch"];

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConfigurationApplyParams {
    plan_id: String,
}

fn host_definition(name: &str, description: &str, operations: &[&str]) -> ToolDefinition {
    definition(
        name,
        description,
        json!({"type":"object","properties":{
            "operation":{"type":"string","enum":operations},
            "params":{"type":"object","description":"Operation parameters. Read before updating; pass the returned installation_revision as expected_revision. A request_id UUID makes mutations idempotent. Identity and storage scope are supplied by the host."}
        },"required":["operation"],"additionalProperties":false}),
    )
}

impl ToolRegistry {
    pub fn with_configuration_host(mut self, host: Arc<dyn ConfigurationHost>) -> Self {
        if !self.delegation_read_only && self.parent_approval_mode.is_none() {
            self.host_services.configuration = Some(host);
        }
        self
    }

    pub fn with_plugin_settings_host(mut self, host: Arc<dyn PluginSettingsHost>) -> Self {
        if !self.delegation_read_only && self.parent_approval_mode.is_none() {
            self.host_services.plugin_settings = Some(host);
        }
        self
    }

    pub fn with_agent_definition_host(mut self, host: Arc<dyn AgentDefinitionHost>) -> Self {
        if !self.delegation_read_only {
            self.host_services.agent_definition = Some(host);
        }
        self
    }

    pub fn with_workflow_host(mut self, host: Arc<dyn WorkflowHost>) -> Self {
        if !self.delegation_read_only {
            self.host_services.workflow = Some(host);
        }
        self
    }

    pub fn with_group_conversation_host(mut self, host: Arc<dyn GroupConversationHost>) -> Self {
        if !self.delegation_read_only {
            self.host_services.group_conversation = Some(host);
        }
        self
    }

    /// 只在挂了群会话宿主时出现，所以普通会话的工具清单里没有它。
    pub(super) fn group_conversation_definitions(&self) -> Vec<ToolDefinition> {
        if self.host_services.group_conversation.is_none() {
            return Vec::new();
        }
        vec![definition(
            "set_group_mention_limit",
            "Set how many times agents in this federation group may @-mention each other before automatic replies stop. The change applies only to the group this session belongs to, takes effect on the next message, and resets when a person speaks. Allowed values are 1 to 20. Fails outside a federation group session.",
            json!({"type":"object","properties":{"limit":{"type":"integer","minimum":1,"maximum":20}},"required":["limit"],"additionalProperties":false}),
        )]
    }

    pub(super) async fn group_conversation_tool(
        &self,
        call: &ToolCall,
    ) -> Result<String, ToolError> {
        let Some(host) = &self.host_services.group_conversation else {
            return Err(ToolError::UnknownTool(call.name.clone()));
        };
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Args {
            limit: u32,
        }
        let args: Args = parse(call)?;
        let Some(session_id) = self.session_id.as_deref() else {
            return Err(invalid_host_args(
                call,
                "this tool needs a session and this turn has none",
            ));
        };
        Ok(host
            .set_mention_limit(session_id, args.limit)
            .await?
            .to_string())
    }

    pub(crate) async fn workflow_operation(
        &self,
        operation: &str,
        params: serde_json::Value,
    ) -> Result<serde_json::Value, ToolError> {
        let call = ToolCall {
            id: uuid::Uuid::new_v4().to_string(),
            name: if WORKFLOW_READ.contains(&operation) {
                "workflow_read"
            } else {
                "workflow_control"
            }
            .into(),
            arguments: json!({"operation":operation,"params":params}).to_string(),
        };
        let result = self.host_tool(&call).await?;
        serde_json::from_str(&result).map_err(|source| ToolError::InvalidArguments {
            tool: call.name,
            source,
        })
    }

    pub(crate) fn allows_workflow_recovery(
        &self,
        run: &willdeep_runtime_protocol::AgentRun,
    ) -> Result<bool, ToolError> {
        self.host_services
            .workflow
            .as_ref()
            .map_or(Ok(false), |host| host.allows_queued_recovery(run))
    }

    pub(crate) fn activate_workflows(&self) {
        if let Some(host) = &self.host_services.workflow {
            host.activate();
        }
    }

    pub fn has_pending_workflows(&self) -> bool {
        self.host_services
            .workflow
            .as_ref()
            .is_some_and(|host| host.has_pending())
    }

    pub(crate) fn workflow_reports(&self) -> Result<Vec<WorkflowNotice>, ToolError> {
        self.host_services
            .workflow
            .as_ref()
            .map_or_else(|| Ok(Vec::new()), |host| host.pending_reports())
    }

    pub(crate) fn acknowledge_workflow_report(&self, id: uuid::Uuid) -> Result<(), ToolError> {
        self.host_services
            .workflow
            .as_ref()
            .map_or(Ok(()), |host| host.acknowledge_report(id))
    }

    pub(super) fn host_definitions(&self) -> Vec<ToolDefinition> {
        let mut definitions = Vec::new();
        if let Some(host) = &self.host_services.schedules {
            definitions.extend(host.definitions());
        }
        if self.host_services.agent_definition.is_some() {
            definitions.push(host_definition(
                "agent_library_read",
                "Read this host's specialist Agent library: list available definition ids, get a definition and its installation_revision, or inspect history. An installation binding of null inherits the model; it does not describe the built-in responsibilities, whose provider and model live in [subagents.*] and are read with configuration_read. list/get record each selected local/private installation in the host for subsequent management CAS; history alone does not select a target. Built-in roles are permission ceilings. New specialists can be used by spawn_agent in this same turn after a successful management call.",
                LIBRARY_READ,
            ));
            definitions.push(host_definition(
                "agent_library_manage",
                "Manage local specialist definitions: create {definition}, update {definition,expected_revision}, fork {id,new_id,expected_revision}, bind {id,binding,expected_revision}, enable {id,value,expected_revision}. Definitions use the v1 package shape with a user/ definition_id, version, name, purpose, base_role, instructions, input_modalities, tools and skills. Before updating/binding/enabling or forking a source, list/get that target and pass its installation_revision as expected_revision. The host injects the observed local/private target_scope and rejects conflicting overrides; reread after a conflict. create needs no old target. Committed writes also record their returned target and revision, including saved_not_applied. After an applied create, spawn_agent then update then bind works in one turn without another read. Reuse the same request_id and parameters only to replay that request; replay refreshes the catalog without reverting observations to a historical receipt. Official content must be forked. New versions affect future dispatches; existing workers keep their snapshots. This never expands base-role authority or shares definitions externally.",
                LIBRARY_MANAGE,
            ));
        }
        if self.host_services.workflow.is_some() {
            definitions.push(host_definition(
                "workflow_read",
                "Inspect declarative workflows and durable runs. Read schema first for the supported v1 DSL and an example. list returns definitions and runs; get/history accept an id/run_id; validate checks a spec without saving. Phases group presentation; dependencies control execution. Outputs are data, not authorization.",
                WORKFLOW_READ,
            ));
            definitions.push(host_definition(
                "workflow_control",
                "Save {spec}, run {definition_id,input}, or stop/retry/resume {run_id} a durable declarative workflow. Run immediately returns a handle; the host advances stages in the background through the same worker approvals, budgets and file leases. retry/resume create a linked run and preserve successful results. Unknown side effects require explicit recovery. Only agent/switch/foreach/repeat are supported; arbitrary JavaScript is not executed.",
                WORKFLOW_CONTROL,
            ));
        }
        if self.host_services.configuration.is_some() {
            definitions.push(definition(
                "configuration_read",
                "Inspect the host's configuration schema or redacted snapshot, or prepare a change plan. The snapshot includes each [subagents.<responsibility>] provider_profile and model; a null value means that responsibility follows the session model. That binding is separate from an installed specialist's binding, which stays null unless agent_library_manage bind set one. Read schema for supported targets and plan parameters. plan validates edits without applying them and returns a host-owned plan_id and redacted preview. Use configuration_write apply with that plan_id to commit the saved plan. Available only to the parent session.",
                json!({"type":"object","properties":{
                    "operation":{"type":"string","enum":CONFIGURATION_READ},
                    "params":{"type":"object","description":"schema/snapshot use {}. plan uses {edits:[{op:'set'|'unset',section:'agent',key:'compressor_model'|'compressor_profile'|'compressor_context_window',value:...}]}; omit value for unset. Inspect schema/snapshot first. Identity and configuration path are supplied by the host; no path or request_id parameter is accepted."}
                },"required":["operation"],"additionalProperties":false}),
            ));
            if self.approval_mode() != ApprovalMode::ReadOnly {
                definitions.push(definition(
                    "configuration_write",
                    "Apply a previously saved configuration plan by plan_id. The host supplies the saved target and redacted change preview for approval. Only full-access skips approval; workspace-write does not. Read-only sessions cannot apply plans. Available only to the parent session.",
                    json!({"type":"object","properties":{
                        "operation":{"type":"string","enum":CONFIGURATION_WRITE},
                        "params":{"type":"object","properties":{"plan_id":{"type":"string","minLength":1}},"required":["plan_id"],"additionalProperties":false}
                    },"required":["operation","params"],"additionalProperties":false}),
                ));
            }
        }
        if self.host_services.plugin_settings.is_some() {
            definitions.push(definition(
                "plugin_settings_read",
                "Inspect installed plugins' declared settings schemas and current non-secret values. Secret settings (such as API keys) always return value=null with configured=true/false and are never echoed. Use operation='list' with {} to list all plugins that have settings, or operation='get' with {plugin_id} for one plugin. Available only to the parent session.",
                json!({"type":"object","properties":{
                    "operation":{"type":"string","enum":PLUGIN_SETTINGS_READ},
                    "params":{"type":"object","description":"list uses {} (or optional {plugin_id}); get uses {plugin_id}.","properties":{"plugin_id":{"type":"string","minLength":1}},"additionalProperties":false}
                },"required":["operation"],"additionalProperties":false}),
            ));
            if self.approval_mode() != ApprovalMode::ReadOnly {
                definitions.push(definition(
                    "plugin_settings_write",
                    "Update or clear settings declared by an installed plugin. Always inspect the plugin with plugin_settings_read first to check valid keys, types, and enum option values. Supported operations: set {plugin_id, key, value}, unset {plugin_id, key}, set_batch {plugin_id, settings: {<key>: <string|boolean|null>}}. Secret values are redacted in approval prompts and receipts. Changes apply immediately to subsequent plugin calls. Available only to the parent session.",
                    json!({"type":"object","properties":{
                        "operation":{"type":"string","enum":PLUGIN_SETTINGS_WRITE},
                        "params":{"type":"object","description":"set: {plugin_id, key, value}; unset: {plugin_id, key}; set_batch: {plugin_id, settings: {key: value_or_null}}."}
                    },"required":["operation","params"],"additionalProperties":false}),
                ));
            }
        }
        definitions
    }

    pub(super) async fn host_tool(&self, call: &ToolCall) -> Result<String, ToolError> {
        if !self.allows_agent_tool(&call.name) {
            return Err(ToolError::UnknownTool(call.name.clone()));
        }
        let mut args: HostArgs = parse(call)?;
        let operations = match call.name.as_str() {
            "agent_library_read" => LIBRARY_READ,
            "agent_library_manage" => LIBRARY_MANAGE,
            "workflow_read" => WORKFLOW_READ,
            "workflow_control" => WORKFLOW_CONTROL,
            "configuration_read" => CONFIGURATION_READ,
            "configuration_write" => CONFIGURATION_WRITE,
            "plugin_settings_read" => PLUGIN_SETTINGS_READ,
            "plugin_settings_write" => PLUGIN_SETTINGS_WRITE,
            _ => return Err(ToolError::UnknownTool(call.name.clone())),
        };
        if !operations.contains(&args.operation.as_str()) {
            return Err(invalid_host_args(call, "unsupported host operation"));
        }
        if matches!(
            call.name.as_str(),
            "configuration_read" | "configuration_write"
        ) {
            return self.configuration_tool(call, args).await;
        }
        if matches!(
            call.name.as_str(),
            "plugin_settings_read" | "plugin_settings_write"
        ) {
            return self.plugin_settings_tool(call, args).await;
        }
        let Some(params) = args.params.as_object_mut() else {
            return Err(invalid_host_args(call, "params must be an object"));
        };
        let mutation = matches!(
            call.name.as_str(),
            "agent_library_manage" | "workflow_control"
        );
        if mutation {
            if self.approval_mode() == ApprovalMode::ReadOnly {
                return Err(ToolError::ReadOnlyPolicy(call.name.clone()));
            }
            let request_id = uuid::Uuid::new_v5(
                &uuid::Uuid::NAMESPACE_OID,
                format!(
                    "{}:{}:{}",
                    self.session_id.as_deref().unwrap_or(""),
                    call.name,
                    call.id
                )
                .as_bytes(),
            );
            params
                .entry("request_id")
                .or_insert_with(|| json!(request_id));
            let target = params
                .get("id")
                .or_else(|| params.get("definition_id"))
                .or_else(|| params.get("run_id"))
                .and_then(serde_json::Value::as_str)
                .unwrap_or("");
            let action = format!("{} {} {target}", call.name, args.operation);
            if !self.allowed_by_full_access(&action) {
                let local_execution = call.name == "workflow_control" && args.operation != "save";
                self.require_approval(&action, local_execution).await?;
            }
        }
        let result = match call.name.as_str() {
            "agent_library_read" | "agent_library_manage" => {
                self.host_services
                    .agent_definition
                    .as_ref()
                    .ok_or_else(|| ToolError::UnknownTool(call.name.clone()))?
                    .execute(&args.operation, args.params)
                    .await?
            }
            _ => {
                self.host_services
                    .workflow
                    .as_ref()
                    .ok_or_else(|| ToolError::UnknownTool(call.name.clone()))?
                    .execute(&args.operation, args.params)
                    .await?
            }
        };
        Ok(result.to_string())
    }

    pub(super) fn configuration_write_description(
        &self,
        call: &ToolCall,
    ) -> Result<String, ToolError> {
        if call.name != "configuration_write" || !self.allows_agent_tool(&call.name) {
            return Err(ToolError::UnknownTool(call.name.clone()));
        }
        let args: HostArgs = parse(call)?;
        if args.operation != "apply" {
            return Err(invalid_host_args(
                call,
                "unsupported configuration operation",
            ));
        }
        let params: ConfigurationApplyParams =
            serde_json::from_value(args.params).map_err(|_| {
                invalid_host_args(call, "apply params must contain only a plan_id string")
            })?;
        if params.plan_id.trim().is_empty() {
            return Err(invalid_host_args(call, "plan_id must not be empty"));
        }
        let description = self
            .host_services
            .configuration
            .as_ref()
            .ok_or_else(|| ToolError::UnknownTool(call.name.clone()))?
            .approval_description(&params.plan_id)?;
        if self.approval_mode() == ApprovalMode::ReadOnly {
            return Err(ToolError::ReadOnlyPolicy(call.name.clone()));
        }
        Ok(description)
    }

    async fn configuration_tool(
        &self,
        call: &ToolCall,
        args: HostArgs,
    ) -> Result<String, ToolError> {
        if !args.params.is_object() {
            return Err(invalid_host_args(call, "params must be an object"));
        }
        let host = self
            .host_services
            .configuration
            .as_ref()
            .ok_or_else(|| ToolError::UnknownTool(call.name.clone()))?;
        if call.name == "configuration_write" {
            // Validate plan identity and current policy before any approval path.
            let description = self.configuration_write_description(call)?;
            if !self.allowed_by_full_access(&description) {
                self.require_approval(&description, false).await?;
            }
            // A shared mode may change while the approval card is open.
            if self.approval_mode() == ApprovalMode::ReadOnly {
                return Err(ToolError::ReadOnlyPolicy(call.name.clone()));
            }
        }
        Ok(host
            .execute(&args.operation, args.params)
            .await?
            .to_string())
    }

    async fn plugin_settings_tool(
        &self,
        call: &ToolCall,
        args: HostArgs,
    ) -> Result<String, ToolError> {
        if !args.params.is_object() {
            return Err(invalid_host_args(call, "params must be an object"));
        }
        let host = self
            .host_services
            .plugin_settings
            .as_ref()
            .ok_or_else(|| ToolError::UnknownTool(call.name.clone()))?;
        if call.name == "plugin_settings_write" {
            if self.approval_mode() == ApprovalMode::ReadOnly {
                return Err(ToolError::ReadOnlyPolicy(call.name.clone()));
            }
            let description = host.approval_description(&args.operation, &args.params)?;
            if !self.allowed_by_full_access(&description) {
                self.require_approval(&description, false).await?;
            }
            if self.approval_mode() == ApprovalMode::ReadOnly {
                return Err(ToolError::ReadOnlyPolicy(call.name.clone()));
            }
        }
        Ok(host
            .execute(&args.operation, args.params)
            .await?
            .to_string())
    }
}

fn invalid_host_args(call: &ToolCall, message: &str) -> ToolError {
    ToolError::InvalidArguments {
        tool: call.name.clone(),
        source: <serde_json::Error as serde::de::Error>::custom(message),
    }
}

#[cfg(test)]
mod tests;
