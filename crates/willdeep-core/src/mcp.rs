//! MCP 客户端：stdio 子进程与 Streamable HTTP 两种传输，同一个注册表。
//!
//! - stdio：TOML 给 `command`，宿主拉起子进程，stdout 走 JSON-RPC、stderr 继承到终端。
//!   TUI 后台连接时丢弃子进程 stderr，以免破坏终端画面，单个失败由界面提示。
//! - Streamable HTTP：TOML 给 `url`，每条消息一个 POST（见 `http` 子模块）。凭据走
//!   `token`（明文）、`bearer_token_env`（环境变量名）或 OAuth（`willdeep mcp login <name>`，
//!   见 `oauth` 子模块），三者只能留一个。
//!   远程服务连不上不该让整个宿主起不来：连接失败只警告、跳过这一个。
//!
//! 工具名统一成 `mcp__<server>__<tool>`；模型看到的是 `list_mcp_tools` / `call_mcp_tool`
//! 两个固定工具，按需搜索，schema 不随每次请求进上下文。
//!
//! 插件来源的 stdio 服务额外能**反向请求宿主**（出图、问模型），见
//! [`HostRequestHandler`]；已启用插件的工具经 [`LazyToolSource`] 挂进同一张表，
//! 用到时才拉起插件进程。

mod http;
pub mod oauth;
mod scoped;
mod status;
mod stdio;
#[cfg(test)]
mod test_http;

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use futures_util::future::{BoxFuture, Shared};
use futures_util::{FutureExt, StreamExt, stream};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::Mutex;

use crate::types::ToolDefinition;

pub use scoped::{ScopedHelperError, ScopedStdioTools};
pub use stdio::HOST_REQUEST_MAX_SECONDS;

/// 我们向服务端声明的协议版本。服务端可以回一个更旧的；HTTP 传输之后的请求按它
/// 回的那个带 `MCP-Protocol-Version` 头。
pub const PROTOCOL_VERSION: &str = "2025-06-18";

const MAX_CONCURRENT_SERVER_STARTUPS: usize = 4;

/// 在 `initialize` 的 `capabilities.extensions` 里宣告反向请求能力用的键，
/// 与 macOS 宿主（`AgentMCPHostRequests.capabilityKey`）同名。
pub const HOST_REQUESTS_CAPABILITY: &str = "io.willdeep/host-requests";

/// 服务端（插件 MCP 进程）在连接上反向请求宿主时的处理器。
///
/// 只宣告真的实现了的方法：插件据此判断支不支持，没宣告的它会直接报
/// 「宿主不支持」，而不是发出来干等到超时。
#[async_trait]
pub trait HostRequestHandler: Send + Sync {
    /// 在 initialize 里宣告的方法。空表就不宣告扩展。
    fn methods(&self) -> Vec<String>;
    async fn handle(&self, method: &str, params: Value) -> Result<Value, HostRequestError>;
}

/// 反向请求的 JSON-RPC 错误。错误码与 macOS 宿主一致：
/// -32601 方法不存在、-32602 参数不对、-32000 处理失败、-32001 处理超时。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostRequestError {
    pub code: i64,
    pub message: String,
}

impl HostRequestError {
    pub const METHOD_NOT_FOUND: i64 = -32601;
    pub const INVALID_PARAMS: i64 = -32602;
    pub const FAILED: i64 = -32000;
    pub const TIMED_OUT: i64 = -32001;

    pub fn method_not_found(message: impl Into<String>) -> Self {
        Self {
            code: Self::METHOD_NOT_FOUND,
            message: message.into(),
        }
    }

    pub fn invalid_params(message: impl Into<String>) -> Self {
        Self {
            code: Self::INVALID_PARAMS,
            message: message.into(),
        }
    }

    pub fn failed(message: impl Into<String>) -> Self {
        Self {
            code: Self::FAILED,
            message: message.into(),
        }
    }
}

/// 不在配置里、而是按需拉起的一批工具（已启用插件的 MCP 工具）。
///
/// 定义来自持久化的工具目录，建工具表时不拉进程；调用时才拉起。
#[async_trait]
pub trait LazyToolSource: Send + Sync {
    /// 目录里当前该暴露的工具（只含已启用、有权限运行的服务）。
    fn definitions(&self) -> Vec<ToolDefinition>;
    /// 有没有可能提供工具：有已启用、能运行的服务就算，哪怕目录还空着——
    /// 否则 `list_mcp_tools` 不出现，目录就永远没有机会被填上。
    fn available(&self) -> bool;
    fn approval_scope(&self, _name: &str) -> Result<Option<String>, McpError> {
        Ok(None)
    }
    /// Sources with names containing double underscores must supply the exact owner.
    fn server_name(&self, name: &str) -> Option<String> {
        let (server, tool) = name.strip_prefix("mcp__")?.split_once("__")?;
        (!tool.contains("__")).then(|| server.to_owned())
    }
    /// Monotonic identity for a server's underlying connection so runtime lease
    /// tracking can detect reconnects or transport replacement.
    fn connection_generation(&self, _server: &str) -> usize {
        0
    }
    /// 给目录里还没有条目的服务补一次 `tools/list`（会拉起进程）。
    async fn refresh_missing(&self);
    async fn call(&self, name: &str, arguments: Value) -> Result<String, McpError>;
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpServerConfig {
    /// stdio 传输：要启动的命令。与 `url` 二选一。
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Streamable HTTP 传输：MCP 端点 URL。与 `command` 二选一。
    #[serde(default)]
    pub url: Option<String>,
    /// 随每个 HTTP 请求带上的静态头。值里可以写 `${env:NAME}`；名字看着像凭据
    /// （token / key / secret …）的头必须这么写，明文不收。
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    /// 静态 Bearer token，明文写在这个服务自己的 toml 里。与 `bearer_token_env`、
    /// `oauth` 三者只能留一个。文件是 `0600`，但 `Debug` 不打印这个值。
    #[serde(default)]
    pub token: Option<String>,
    /// 静态 Bearer token 所在的环境变量名。与 `token`、`oauth` 三者只能留一个。
    #[serde(default)]
    pub bearer_token_env: Option<String>,
    /// OAuth 2.1 授权码 + PKCE；用 `willdeep mcp login <name>` 登录，token 存在
    /// `$WILLDEEP_HOME/mcp-oauth/<name>.json`。
    #[serde(default)]
    pub oauth: Option<McpOAuthConfig>,
    #[serde(default = "default_timeout")]
    pub startup_timeout_seconds: u64,
    #[serde(default = "enabled")]
    pub enabled: bool,
}

impl Default for McpServerConfig {
    fn default() -> Self {
        Self {
            command: None,
            args: Vec::new(),
            env: BTreeMap::new(),
            url: None,
            headers: BTreeMap::new(),
            token: None,
            bearer_token_env: None,
            oauth: None,
            startup_timeout_seconds: default_timeout(),
            enabled: enabled(),
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpOAuthConfig {
    /// 预注册的 client_id；缺省走动态注册（RFC 7591）。
    #[serde(default)]
    pub client_id: Option<String>,
    /// 机密客户端的 client_secret 所在环境变量名；公共客户端不需要。
    #[serde(default)]
    pub client_secret_env: Option<String>,
    /// 申请的 scope；缺省用资源元数据里 `scopes_supported` 的全部。
    #[serde(default)]
    pub scopes: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum McpTransportKind {
    Stdio,
    StreamableHttp,
}

impl McpServerConfig {
    /// 校验并判定传输方式。错误信息带上服务名，配置校验与连接共用同一套规则。
    pub fn validated_transport(&self, name: &str) -> Result<McpTransportKind, McpError> {
        let invalid =
            |message: String| McpError::InvalidConfig(format!("mcp_servers.{name}: {message}"));
        let command = self
            .command
            .as_deref()
            .map(str::trim)
            .filter(|c| !c.is_empty());
        let url = self.url.as_deref().map(str::trim).filter(|u| !u.is_empty());
        let kind = match (command, url) {
            (Some(_), Some(_)) => {
                return Err(invalid(
                    "declares both command and url; pick one transport".to_owned(),
                ));
            }
            (None, None) => {
                return Err(invalid(
                    "needs command (stdio) or url (Streamable HTTP)".to_owned(),
                ));
            }
            (Some(_), None) => McpTransportKind::Stdio,
            (None, Some(_)) => McpTransportKind::StreamableHttp,
        };
        if !(1..=300).contains(&self.startup_timeout_seconds) {
            return Err(invalid(
                "startup_timeout_seconds must be between 1 and 300".to_owned(),
            ));
        }
        if kind == McpTransportKind::Stdio {
            if !self.headers.is_empty()
                || self.token.is_some()
                || self.bearer_token_env.is_some()
                || self.oauth.is_some()
            {
                return Err(invalid(
                    "headers, token, bearer_token_env and oauth only apply to url servers"
                        .to_owned(),
                ));
            }
            return Ok(kind);
        }
        if !self.args.is_empty() || !self.env.is_empty() {
            return Err(invalid(
                "args and env only apply to command servers".to_owned(),
            ));
        }
        let parsed = reqwest::Url::parse(url.unwrap_or_default())
            .map_err(|error| invalid(format!("url is not valid: {error}")))?;
        let loopback = matches!(
            parsed.host_str(),
            Some("127.0.0.1") | Some("localhost") | Some("[::1]") | Some("::1")
        );
        if !(parsed.scheme() == "https" || (parsed.scheme() == "http" && loopback)) {
            return Err(invalid(
                "url must be https (plain http is only allowed for loopback hosts)".to_owned(),
            ));
        }
        let declared = [
            self.token.is_some(),
            self.bearer_token_env.is_some(),
            self.oauth.is_some(),
        ]
        .into_iter()
        .filter(|present| *present)
        .count();
        if declared > 1 {
            return Err(invalid(
                "token, bearer_token_env and oauth are mutually exclusive; keep one".to_owned(),
            ));
        }
        if let Some(token) = self.token.as_deref() {
            let token = token.trim();
            if token.is_empty() {
                return Err(invalid(
                    "token is empty; remove it or write the bearer token".to_owned(),
                ));
            }
            // reqwest 对非法字节只在 send 时失败，错误文本可能带上被拒的值。
            if reqwest::header::HeaderValue::from_str(token).is_err() {
                return Err(invalid("token is not a valid HTTP header value".to_owned()));
            }
        }
        for (header, value) in &self.headers {
            if header.eq_ignore_ascii_case("authorization") {
                return Err(invalid(
                    "do not put Authorization in headers; use token, bearer_token_env or oauth"
                        .to_owned(),
                ));
            }
            if reqwest::header::HeaderName::from_bytes(header.as_bytes()).is_err() {
                return Err(invalid(format!("header name {header:?} is not valid")));
            }
            if crate::judge::key_looks_sensitive(header) && !value.trim().starts_with("${env:") {
                return Err(invalid(format!(
                    "header {header} looks like a credential; write its value as ${{env:NAME}}"
                )));
            }
            expand_env_placeholders(value)
                .map_err(|error| invalid(format!("header {header}: {error}")))?;
        }
        Ok(kind)
    }

    pub fn validate(&self, name: &str) -> Result<(), McpError> {
        self.validated_transport(name).map(|_| ())
    }
}

impl std::fmt::Debug for McpServerConfig {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // `token` 是明文凭据：日志、断言失败的 Debug 输出里只留「写了没有」。
        formatter
            .debug_struct("McpServerConfig")
            .field("command", &self.command)
            .field("args", &self.args)
            .field("env", &self.env)
            .field("url", &self.url)
            .field("headers", &self.headers)
            .field("token", &self.token.as_ref().map(|_| "[redacted]"))
            .field("bearer_token_env", &self.bearer_token_env)
            .field("oauth", &self.oauth)
            .field("startup_timeout_seconds", &self.startup_timeout_seconds)
            .field("enabled", &self.enabled)
            .finish()
    }
}

/// 把 `${env:NAME}` 换成环境变量的值。变量没设是错误，不是空串：一个空的
/// API key 头会让远端回一个让人摸不着头脑的 401。
pub(crate) fn expand_env_placeholders(value: &str) -> Result<String, McpError> {
    let mut output = String::with_capacity(value.len());
    let mut rest = value;
    while let Some(start) = rest.find("${env:") {
        output.push_str(&rest[..start]);
        let after = &rest[start + "${env:".len()..];
        let Some(end) = after.find('}') else {
            return Err(McpError::InvalidConfig(
                "unterminated ${env:...} placeholder".to_owned(),
            ));
        };
        let name = &after[..end];
        if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            return Err(McpError::InvalidConfig(format!(
                "invalid environment variable name {name:?}"
            )));
        }
        let found = std::env::var(name)
            .ok()
            .filter(|found| !found.is_empty())
            .ok_or_else(|| {
                McpError::InvalidConfig(format!("environment variable {name} is not set"))
            })?;
        output.push_str(&found);
        rest = &after[end + 1..];
    }
    output.push_str(rest);
    Ok(output)
}

fn default_timeout() -> u64 {
    30
}
fn enabled() -> bool {
    true
}

pub(super) fn initialize_params() -> Value {
    initialize_params_with(None)
}

/// `clientInfo.name` 必须保持 `willdeep`：短剧工坊按它认出 Web 宿主、切换媒体地址，
/// 并把 `mcp-http.json` 写到本宿主网关先读的目录（插件网关契约修订 1）。
/// 带了反向请求处理器时，在 `capabilities.extensions` 里宣告它实现的方法。
pub(crate) fn initialize_params_with(handler: Option<&dyn HostRequestHandler>) -> Value {
    let methods = handler.map(HostRequestHandler::methods).unwrap_or_default();
    let capabilities = if methods.is_empty() {
        json!({})
    } else {
        json!({"extensions": {HOST_REQUESTS_CAPABILITY: {"methods": methods}}})
    };
    json!({
        "protocolVersion": PROTOCOL_VERSION,
        "capabilities": capabilities,
        "clientInfo": {"name": "willdeep", "version": crate::VERSION}
    })
}

#[derive(Default)]
struct McpRegistryState {
    catalog: Arc<McpCatalog>,
    // Only the TUI defers discovery. Every consumer sees the same completed
    // catalog, including workers cloned before the first frame.
    startup: Option<Shared<BoxFuture<'static, Arc<McpCatalog>>>>,
    /// Offline, sanitized configuration and observations from existing startup.
    status: BTreeMap<String, status::ServerStatus>,
}

#[derive(Clone, Default)]
pub struct McpRegistry {
    state: Arc<std::sync::RwLock<McpRegistryState>>,
    lazy: Option<Arc<dyn LazyToolSource>>,
}

#[derive(Clone, Default)]
struct McpCatalog {
    servers: BTreeMap<String, Arc<McpServer>>,
    tools: BTreeMap<String, McpTool>,
    /// 连接时各服务 `tools/list` 的原始结果，插件宿主拿它刷新工具目录。
    listed: BTreeMap<String, Value>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum StartupMode {
    Standard,
    ParallelHttp,
    Background,
}

#[derive(Clone)]
struct McpTool {
    server: String,
    remote_name: String,
    definition: ToolDefinition,
}

struct McpServer {
    name: String,
    transport: Transport,
    timeout: Duration,
    observation: Arc<status::RequestObservation>,
}

/// 两个变体都装 Box：一个带子进程、读任务与管子，一个带 reqwest 客户端、头表与
/// 鉴权状态，哪个裸着都是几百字节；枚举只留两个指针。stdio 自己管并发（读任务
/// 常驻、请求内部排队），HTTP 仍然整条连接一把锁。
enum Transport {
    Stdio(Box<stdio::StdioConnection>),
    Http(Box<Mutex<http::HttpConnection>>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum McpStartupWarningKind {
    Unavailable,
    ToolListUnavailable,
}

fn print_startup_warning(kind: McpStartupWarningKind, name: &str, error: &McpError) {
    let problem = match kind {
        McpStartupWarningKind::Unavailable => "is unavailable",
        McpStartupWarningKind::ToolListUnavailable => "has no usable tool list",
    };
    eprintln!("warning: MCP server {name} {problem}: {error}");
}

impl McpRegistry {
    /// 没有家目录上下文的连接：插件宿主用它连插件自带的 stdio 服务。
    /// 配了 OAuth 的 url 服务在这条路上连不上（token 在家目录里）。
    pub async fn connect(configs: &BTreeMap<String, McpServerConfig>) -> Result<Self, McpError> {
        Self::connect_in(None, configs).await
    }

    /// 插件宿主的连接：stdio 服务可以反向请求宿主，`handler` 决定宣告哪些方法、
    /// 怎么处理。用户配置的服务不走这里，它们的反向请求一律回 method not found。
    pub async fn connect_with_host_requests(
        configs: &BTreeMap<String, McpServerConfig>,
        handler: Arc<dyn HostRequestHandler>,
    ) -> Result<Self, McpError> {
        Self::connect_inner(
            None,
            configs,
            Some(handler),
            StartupMode::Standard,
            print_startup_warning,
        )
        .await
    }

    /// 带家目录的连接：OAuth token 从 `<home>/mcp-oauth/<name>.json` 取。
    pub async fn connect_in(
        home: Option<&Path>,
        configs: &BTreeMap<String, McpServerConfig>,
    ) -> Result<Self, McpError> {
        Self::connect_inner(
            home,
            configs,
            None,
            StartupMode::Standard,
            print_startup_warning,
        )
        .await
    }

    /// Interactive startup batches independent HTTP endpoints and collects
    /// recoverable warnings for display when the session opens.
    pub async fn connect_in_with_warnings(
        home: Option<&Path>,
        configs: &BTreeMap<String, McpServerConfig>,
        warn: impl FnMut(McpStartupWarningKind, &str, &McpError),
    ) -> Result<Self, McpError> {
        Self::connect_inner(home, configs, None, StartupMode::ParallelHttp, warn).await
    }

    /// Prepare the interactive registry without starting a process or opening a
    /// connection. The UI drives the shared future after rendering its first frame.
    pub fn deferred_in(
        home: std::path::PathBuf,
        configs: BTreeMap<String, McpServerConfig>,
        warn: impl FnMut(McpStartupWarningKind, &str, &McpError) + Send + 'static,
    ) -> Self {
        let registry = Self::configuration_only(&configs);
        if configs.values().any(|config| config.enabled) {
            let status = registry.read_state().status.clone();
            let startup = async move {
                let _trace = crate::preparation::PreparationTrace::new("mcp_background");
                let catalog = McpCatalog::discover(
                    Some(&home),
                    &configs,
                    &status,
                    None,
                    StartupMode::Background,
                    warn,
                )
                .await
                .expect("background discovery reports individual failures as warnings");
                Arc::new(catalog)
            }
            .boxed()
            .shared();
            registry.write_state().startup = Some(startup);
        }
        registry
    }

    /// Hot-reload all configured MCP servers in place. Every clone of this
    /// registry (including active tool registries and subagents) immediately
    /// observes the refreshed servers, tools, and status.
    pub async fn reload_in(
        &self,
        home: Option<&Path>,
        configs: &BTreeMap<String, McpServerConfig>,
        warn: impl FnMut(McpStartupWarningKind, &str, &McpError),
    ) {
        let status: BTreeMap<String, status::ServerStatus> = configs
            .iter()
            .map(|(name, config)| (name.clone(), status::ServerStatus::configured(name, config)))
            .collect();
        let catalog =
            McpCatalog::discover(home, configs, &status, None, StartupMode::Background, warn)
                .await
                .expect("background discovery reports individual failures as warnings");
        let mut state = self.write_state();
        state.catalog = Arc::new(catalog);
        state.startup = None;
        state.status = status;
    }

    fn read_state(&self) -> std::sync::RwLockReadGuard<'_, McpRegistryState> {
        self.state
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn write_state(&self) -> std::sync::RwLockWriteGuard<'_, McpRegistryState> {
        self.state
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Only the background task and operations that actually need MCP wait here.
    pub async fn ensure_connected(&self) {
        let pending = {
            let state = self.read_state();
            state
                .startup
                .as_ref()
                .filter(|startup| startup.peek().is_none())
                .cloned()
        };
        if let Some(startup) = pending {
            let _ = startup.await;
        }
    }

    fn connecting(&self) -> bool {
        self.read_state()
            .startup
            .as_ref()
            .is_some_and(|startup| startup.peek().is_none())
    }

    fn catalog_snapshot(&self) -> Arc<McpCatalog> {
        let state = self.read_state();
        state
            .startup
            .as_ref()
            .and_then(Shared::peek)
            .cloned()
            .unwrap_or_else(|| Arc::clone(&state.catalog))
    }

    async fn connect_inner(
        home: Option<&Path>,
        configs: &BTreeMap<String, McpServerConfig>,
        handler: Option<Arc<dyn HostRequestHandler>>,
        mode: StartupMode,
        warn: impl FnMut(McpStartupWarningKind, &str, &McpError),
    ) -> Result<Self, McpError> {
        let registry = Self::configuration_only(configs);
        let status = registry.read_state().status.clone();
        let catalog = McpCatalog::discover(home, configs, &status, handler, mode, warn).await?;
        registry.write_state().catalog = Arc::new(catalog);
        Ok(registry)
    }
}

impl McpCatalog {
    async fn discover(
        home: Option<&Path>,
        configs: &BTreeMap<String, McpServerConfig>,
        status: &BTreeMap<String, status::ServerStatus>,
        handler: Option<Arc<dyn HostRequestHandler>>,
        mode: StartupMode,
        mut warn: impl FnMut(McpStartupWarningKind, &str, &McpError),
    ) -> Result<Self, McpError> {
        let mut catalog = Self::default();
        let enabled = configs
            .iter()
            .filter(|(_, config)| config.enabled)
            .map(|(name, config)| (name, config, config.validated_transport(name)))
            .collect::<Vec<_>>();
        let mut enabled = enabled.into_iter().peekable();
        while let Some((name, config, kind)) = enabled.next() {
            let kind = match kind {
                Err(error) if mode == StartupMode::Background => {
                    warn(McpStartupWarningKind::Unavailable, name, &error);
                    continue;
                }
                kind => kind?,
            };
            let mut group = vec![(name, config)];
            // Keep stdio, OAuth and repeated endpoints in serial order. Distinct
            // names may target a server that only permits one handshake at a time.
            let endpoint = |config: &McpServerConfig| {
                if config.oauth.is_some() {
                    return None;
                }
                let mut url = reqwest::Url::parse(config.url.as_deref()?.trim()).ok()?;
                url.set_fragment(None);
                Some(url)
            };
            if mode != StartupMode::Standard
                && kind == McpTransportKind::StreamableHttp
                && let Some(first) = endpoint(config)
            {
                let mut endpoints = std::collections::HashSet::from([first]);
                while let Some((name, config, _)) = enabled.next_if(|(_, config, kind)| {
                    matches!(kind, Ok(McpTransportKind::StreamableHttp))
                        && endpoint(config).is_some_and(|url| endpoints.insert(url))
                }) {
                    group.push((name, config));
                }
            }
            let mut pending = Vec::with_capacity(group.len());
            for (name, config) in group {
                let handler = handler.clone();
                let observation = status[name].observation.clone();
                pending.push(async move {
                    let started = McpServer::start(
                        home,
                        name,
                        config,
                        kind,
                        handler,
                        observation.clone(),
                        mode,
                    )
                    .await;
                    let discovered = match started {
                        Ok(server) => {
                            let listed = server.request("tools/list", json!({})).await;
                            Ok((Arc::new(server), listed))
                        }
                        Err(error) => {
                            let failed = Err(error);
                            observation.record(&failed);
                            failed
                        }
                    };
                    (name, discovered)
                });
            }
            let mut completed = stream::iter(pending)
                .buffer_unordered(MAX_CONCURRENT_SERVER_STARTUPS)
                .collect::<Vec<_>>()
                .await;
            // Keep warnings and sanitized tool-name collisions in configuration order.
            completed.sort_unstable_by_key(|(name, _)| *name);
            for (name, discovered) in completed {
                let (server, listed) = match discovered {
                    Ok(connected) => connected,
                    Err(error)
                        if mode == StartupMode::Background
                            || kind == McpTransportKind::StreamableHttp =>
                    {
                        warn(McpStartupWarningKind::Unavailable, name, &error);
                        continue;
                    }
                    Err(error) => return Err(error),
                };
                match listed {
                    Ok(listed) => catalog.register_tool_list(name, listed),
                    // Resource-only servers are useful even when tools/list fails.
                    Err(error) => warn(McpStartupWarningKind::ToolListUnavailable, name, &error),
                }
                catalog.servers.insert(name.clone(), server);
            }
        }
        Ok(catalog)
    }

    fn register_tool_list(&mut self, name: &str, listed: Value) {
        for item in listed
            .get("tools")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let Some(remote_name) = item.get("name").and_then(Value::as_str) else {
                continue;
            };
            let local_name = format!("mcp__{}__{}", sanitize(name), sanitize(remote_name));
            let definition = ToolDefinition {
                name: local_name.clone(),
                description: item
                    .get("description")
                    .and_then(Value::as_str)
                    .unwrap_or("MCP tool")
                    .to_owned(),
                parameters: item
                    .get("inputSchema")
                    .cloned()
                    .unwrap_or_else(|| json!({"type":"object"})),
            };
            self.tools.insert(
                local_name,
                McpTool {
                    server: name.to_owned(),
                    remote_name: remote_name.to_owned(),
                    definition,
                },
            );
        }
        self.listed.insert(name.to_owned(), listed);
    }
}
impl McpRegistry {
    /// 挂上一批按需拉起的工具（已启用插件的 MCP 工具）。与配置里的工具重名时
    /// 配置优先：那是用户亲手写的。
    pub fn with_lazy_tools(mut self, source: Arc<dyn LazyToolSource>) -> Self {
        self.lazy = Some(source);
        self
    }

    fn lazy_definitions(&self) -> Vec<ToolDefinition> {
        let catalog = self.catalog_snapshot();
        self.lazy
            .as_ref()
            .map(|lazy| {
                lazy.definitions()
                    .into_iter()
                    .filter(|definition| !catalog.tools.contains_key(&definition.name))
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn definitions(&self) -> Vec<ToolDefinition> {
        let catalog = self.catalog_snapshot();
        let mut definitions: Vec<ToolDefinition> = catalog
            .tools
            .values()
            .map(|v| v.definition.clone())
            .collect();
        definitions.extend(self.lazy_definitions());
        definitions
    }

    /// Estimated schema tokens per server for the catalog a `list_mcp_tools`
    /// search would see. This is catalog size, not the two fixed gateway
    /// schemas that ride in every turn.
    ///
    /// `None` marks a server that is configured but not connected (or whose
    /// catalog failed to load). Such a server has no known size; reporting it
    /// as zero would be wrong.
    pub fn schema_tokens_by_server(&self) -> BTreeMap<String, Option<u64>> {
        let catalog = self.catalog_snapshot();
        let mut result: BTreeMap<String, Option<u64>> = catalog
            .servers
            .keys()
            .map(|name| (name.clone(), Some(0)))
            .collect();
        for name in self.read_state().status.keys() {
            result.entry(name.clone()).or_insert(None);
        }
        for definition in self.definitions() {
            let server = if let Some(tool) = catalog.tools.get(&definition.name) {
                Some(tool.server.clone())
            } else {
                definition
                    .name
                    .strip_prefix("mcp__")
                    .and_then(|rest| rest.split_once("__"))
                    .map(|(server, _)| server.to_owned())
            };
            if let Some(server) = server {
                let entry = result.entry(server).or_insert(Some(0));
                let total = entry.get_or_insert(0);
                *total +=
                    crate::token_estimate::tool_schema_tokens(std::slice::from_ref(&definition));
            }
        }
        result
    }
    pub fn is_empty(&self) -> bool {
        !self.connecting()
            && self.catalog_snapshot().tools.is_empty()
            && !self.lazy.as_ref().is_some_and(|lazy| lazy.available())
    }

    /// 与 [`search`](Self::search) 相同，但先给目录里还空着的插件服务补一次
    /// `tools/list`。只在模型明确要找工具时走这条，建工具表不走。
    pub async fn search_refreshing(&self, query: Option<&str>, max_results: usize) -> String {
        self.search_refreshing_scoped(query, max_results, None)
            .await
    }

    pub async fn search_refreshing_scoped(
        &self,
        query: Option<&str>,
        max_results: usize,
        allowed: Option<&BTreeSet<String>>,
    ) -> String {
        self.ensure_connected().await;
        if let Some(lazy) = &self.lazy {
            lazy.refresh_missing().await;
        }
        self.search_scoped(query, max_results, allowed)
    }

    /// Search the MCP index on demand. Full input schemas are returned only
    /// for matching tools instead of riding in every provider request.
    pub fn search(&self, query: Option<&str>, max_results: usize) -> String {
        self.search_scoped(query, max_results, None)
    }

    /// Like [`search`](Self::search), but only tools from `allowed` servers.
    /// An empty set returns no tools; `None` keeps every server.
    pub fn search_scoped(
        &self,
        query: Option<&str>,
        max_results: usize,
        allowed: Option<&BTreeSet<String>>,
    ) -> String {
        let query = query.unwrap_or_default().trim().to_ascii_lowercase();
        let matches = self
            .definitions()
            .into_iter()
            .filter(|definition| self.tool_allowed(&definition.name, allowed))
            .filter(|definition| {
                query.is_empty()
                    || format!("{} {}", definition.name, definition.description)
                        .to_ascii_lowercase()
                        .contains(&query)
            })
            .take(max_results.clamp(1, 20))
            .collect::<Vec<_>>();
        if matches.is_empty() {
            return "No matching MCP tools.".to_owned();
        }
        let rendered = serde_json::to_string_pretty(&matches)
            .unwrap_or_else(|_| "MCP tool index serialization failed.".to_owned());
        const MAX_CHARS: usize = 48_000;
        if rendered.chars().count() <= MAX_CHARS {
            rendered
        } else {
            format!(
                "{}\n[truncated; narrow the query]",
                rendered.chars().take(MAX_CHARS).collect::<String>()
            )
        }
    }

    /// Connected and configured server names, for validating allowlists.
    pub fn known_server_names(&self) -> Vec<String> {
        let catalog = self.catalog_snapshot();
        let state = self.read_state();
        catalog
            .servers
            .keys()
            .chain(state.status.keys())
            .cloned()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }

    pub(crate) fn approval_scope(&self, name: &str) -> Result<Option<String>, McpError> {
        let catalog = self.catalog_snapshot();
        match &self.lazy {
            Some(lazy) if !catalog.tools.contains_key(name) => lazy.approval_scope(name),
            _ => Ok(None),
        }
    }

    /// Scoped workers require an exact server match, including for lazy tools.
    pub fn tool_allowed(&self, name: &str, allowed: Option<&BTreeSet<String>>) -> bool {
        let Some(allowed) = allowed else {
            return true;
        };
        if let Some(tool) = self.catalog_snapshot().tools.get(name) {
            return allowed.contains(&tool.server);
        }
        self.lazy
            .as_ref()
            .and_then(|lazy| lazy.server_name(name))
            .is_some_and(|server| allowed.contains(&server))
    }
    pub fn handles(&self, name: &str) -> bool {
        self.catalog_snapshot().tools.contains_key(name)
            || self
                .lazy_definitions()
                .iter()
                .any(|definition| definition.name == name)
    }

    /// Resolve an MCP tool name into `(server_name, remote_name, connection_id)`.
    /// `connection_id` changes whenever the underlying server instance is replaced.
    pub(crate) fn tool_route(&self, name: &str) -> Option<(String, String, usize)> {
        let catalog = self.catalog_snapshot();
        if let Some(tool) = catalog.tools.get(name) {
            let server = catalog.servers.get(&tool.server)?;
            let connection_id = Arc::as_ptr(server) as usize;
            return Some((tool.server.clone(), tool.remote_name.clone(), connection_id));
        }
        let lazy = self.lazy.as_ref()?;
        if !lazy.definitions().iter().any(|def| def.name == name) {
            return None;
        }
        let server = lazy.server_name(name)?;
        let prefix = format!("mcp__{server}__");
        let remote_name = name
            .strip_prefix(&prefix)
            .or_else(|| name.rsplit("__").next())?
            .to_owned();
        let connection_id = (Arc::as_ptr(lazy) as *const () as usize)
            .wrapping_mul(31)
            .wrapping_add(lazy.connection_generation(&server));
        Some((server, remote_name, connection_id))
    }

    /// Locate a sibling tool exposed by the same MCP server (e.g. `renew_tab_control`).
    pub(crate) fn tool_name_for(&self, server: &str, remote_name: &str) -> Option<String> {
        let catalog = self.catalog_snapshot();
        if let Some((full_name, _)) = catalog
            .tools
            .iter()
            .find(|(_, tool)| tool.server == server && tool.remote_name == remote_name)
        {
            return Some(full_name.clone());
        }
        let lazy = self.lazy.as_ref()?;
        let expected = format!("mcp__{server}__{remote_name}");
        lazy.definitions()
            .into_iter()
            .find(|def| {
                def.name == expected
                    || (lazy.server_name(&def.name).as_deref() == Some(server)
                        && def.name.ends_with(&format!("__{remote_name}")))
            })
            .map(|def| def.name)
    }
    pub async fn call(&self, name: &str, arguments: Value) -> Result<String, McpError> {
        self.ensure_connected().await;
        let catalog = self.catalog_snapshot();
        let Some(tool) = catalog.tools.get(name).cloned() else {
            return match &self.lazy {
                Some(lazy) if self.handles(name) => lazy.call(name, arguments).await,
                _ => Err(McpError::UnknownTool(name.to_owned())),
            };
        };
        let server = catalog
            .servers
            .get(&tool.server)
            .cloned()
            .ok_or_else(|| McpError::MissingServer(tool.server.clone()))?;
        let result = server
            .request(
                "tools/call",
                json!({"name": tool.remote_name, "arguments": arguments}),
            )
            .await?;
        Ok(serde_json::to_string_pretty(&result)?)
    }

    pub fn server_names(&self) -> Vec<String> {
        self.catalog_snapshot().servers.keys().cloned().collect()
    }

    pub fn has_server(&self, server: &str) -> bool {
        self.catalog_snapshot().servers.contains_key(server)
    }

    /// 连接时这个服务 `tools/list` 的原始结果；没列出来（只提供资源）返回 None。
    pub fn listed_tools(&self, server: &str) -> Option<Value> {
        self.catalog_snapshot().listed.get(server).cloned()
    }

    /// 全部 stdio 服务都还活着。插件进程被结束之后，宿主据此丢掉缓存的连接、
    /// 下一次用时重新拉起。
    pub fn is_alive(&self) -> bool {
        self.catalog_snapshot()
            .servers
            .values()
            .all(|server| match &server.transport {
                Transport::Stdio(connection) => connection.is_alive(),
                Transport::Http(_) => true,
            })
    }

    /// 对某个服务发一条任意方法的请求，返回原始结果。插件 MCP 网关的 stdio
    /// 中转走这里；方法由调用方把关。
    pub async fn request(
        &self,
        server: &str,
        method: &str,
        params: Value,
    ) -> Result<Value, McpError> {
        self.server(server).await?.request(method, params).await
    }

    async fn server(&self, server: &str) -> Result<Arc<McpServer>, McpError> {
        self.ensure_connected().await;
        self.catalog_snapshot()
            .servers
            .get(server)
            .cloned()
            .ok_or_else(|| McpError::MissingServer(server.to_owned()))
    }

    /// 直接对某个服务调用工具，返回原始结果。
    ///
    /// 与 `call` 的区别是不走 `mcp__server__tool` 命名空间：插件页面拿到的
    /// 是插件清单里的工具名，宿主必须自己确认这个服务属于这个插件——所以
    /// 每个插件持有的是**它自己的** registry 实例，隔离靠的是实例边界，
    /// 不是名字前缀。
    pub async fn call_tool_on(
        &self,
        server: &str,
        tool: &str,
        arguments: Value,
    ) -> Result<Value, McpError> {
        self.server(server)
            .await?
            .request("tools/call", json!({"name": tool, "arguments": arguments}))
            .await
    }

    pub async fn list_resources(&self, server: &str) -> Result<Value, McpError> {
        self.server(server)
            .await?
            .request("resources/list", json!({}))
            .await
    }

    pub async fn read_resource(&self, server: &str, uri: &str) -> Result<Value, McpError> {
        self.server(server)
            .await?
            .request("resources/read", json!({"uri": uri}))
            .await
    }

    /// 订阅一条资源。服务不支持订阅时返回错误，调用方按"不支持"处理即可——
    /// 宿主还有进入目的地与手动刷新两条读取时机，不做高频轮询。
    pub async fn subscribe_resource(&self, server: &str, uri: &str) -> Result<(), McpError> {
        self.server(server)
            .await?
            .request("resources/subscribe", json!({"uri": uri}))
            .await
            .map(|_| ())
    }
}

/// 从 `resources/read` 的结果里取出第一条内容的文本与 MIME。
/// 结构是 MCP 标准的 `{"contents":[{"uri":..,"mimeType":..,"text":..}]}`。
pub fn resource_text(result: &Value, expected_uri: &str) -> Option<(String, String)> {
    let contents = result.get("contents")?.as_array()?;
    let entry = contents
        .iter()
        .find(|item| item.get("uri").and_then(Value::as_str) == Some(expected_uri))
        .or_else(|| contents.first())?;
    let text = entry.get("text")?.as_str()?.to_owned();
    let mime = entry
        .get("mimeType")
        .and_then(Value::as_str)
        .unwrap_or("text/plain")
        .to_owned();
    Some((text, mime))
}

impl McpServer {
    async fn start(
        home: Option<&Path>,
        name: &str,
        config: &McpServerConfig,
        kind: McpTransportKind,
        handler: Option<Arc<dyn HostRequestHandler>>,
        observation: Arc<status::RequestObservation>,
        mode: StartupMode,
    ) -> Result<Self, McpError> {
        // 反向请求只开给 stdio：宿主要把响应写回这条连接的 stdin。
        let (transport, initialize) = match kind {
            McpTransportKind::Stdio => (
                Transport::Stdio(Box::new(stdio::StdioConnection::spawn(
                    name,
                    config,
                    handler.clone(),
                    mode != StartupMode::Background,
                )?)),
                initialize_params_with(handler.as_deref()),
            ),
            McpTransportKind::StreamableHttp => (
                Transport::Http(Box::new(Mutex::new(
                    http::HttpConnection::open(home, name, config)
                        .await
                        .map_err(|error| {
                            error.during_startup(name, kind, "HTTP connection setup")
                        })?,
                ))),
                initialize_params(),
            ),
        };
        let server = Self {
            name: name.to_owned(),
            transport,
            timeout: Duration::from_secs(config.startup_timeout_seconds.clamp(1, 300)),
            observation,
        };
        let result = server
            .request("initialize", initialize)
            .await
            .map_err(|error| error.during_startup(name, kind, "initialize handshake"))?;
        if let Transport::Http(http) = &server.transport {
            http.lock().await.note_initialized(&result);
        }
        server
            .notify("notifications/initialized", json!({}))
            .await
            .map_err(|error| error.during_startup(name, kind, "notifications/initialized"))?;
        Ok(server)
    }
    fn request_timeout_for(base: Duration, method: &str, params: &Value) -> Duration {
        const INTERACTIVE_SECRET_TIMEOUT: Duration = Duration::from_secs(150);
        if method == "tools/call"
            && let Some(tool_name) = params.get("name").and_then(Value::as_str)
        {
            let is_secret_tool = matches!(
                tool_name,
                "secret_request"
                    | "secret_run_in_tab"
                    | "secret_generate"
                    | "secret_use"
                    | "secret_capture_kubernetes"
            );
            let is_secret_placeholder_send = matches!(tool_name, "send_text" | "input")
                && params
                    .get("arguments")
                    .and_then(|args| args.get("text"))
                    .and_then(Value::as_str)
                    .is_some_and(|text| text.contains("${SECRET:"));
            if is_secret_tool || is_secret_placeholder_send {
                return base.max(INTERACTIVE_SECRET_TIMEOUT);
            }
        }
        base
    }

    async fn request(&self, method: &str, params: Value) -> Result<Value, McpError> {
        let timeout = Self::request_timeout_for(self.timeout, method, &params);
        let result = match &self.transport {
            // stdio 自己算超时：排队不计时，宿主处理反向请求期间也不计时。
            Transport::Stdio(connection) => {
                connection
                    .request(&self.name, method, params, timeout)
                    .await
            }
            Transport::Http(connection) => match tokio::time::timeout(timeout, async {
                connection.lock().await.request(method, params).await
            })
            .await
            {
                Ok(result) => result,
                Err(_) => Err(McpError::Timeout(self.name.clone())),
            },
        };
        self.observation.record(&result);
        result
    }
    async fn notify(&self, method: &str, params: Value) -> Result<(), McpError> {
        tokio::time::timeout(self.timeout, async {
            match &self.transport {
                Transport::Stdio(connection) => connection.notify(method, params).await,
                Transport::Http(connection) => connection.lock().await.notify(method, params).await,
            }
        })
        .await
        .map_err(|_| McpError::Timeout(self.name.clone()))?
    }
}

pub(crate) fn sanitize(value: &str) -> String {
    value
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

#[derive(Debug, thiserror::Error)]
pub enum McpError {
    #[error("MCP server {server:?} ({transport}) failed during {stage}: {source}")]
    Startup {
        server: String,
        transport: &'static str,
        stage: &'static str,
        #[source]
        source: Box<McpError>,
    },
    #[error("invalid MCP configuration: {0}")]
    InvalidConfig(String),
    #[error("MCP process is missing a stdio pipe")]
    MissingPipe,
    #[error("MCP server exited: {0}")]
    Exited(String),
    #[error("MCP server timed out: {0}")]
    Timeout(String),
    #[error("MCP server returned an error: {0}")]
    Remote(String),
    #[error("unknown MCP tool: {0}")]
    UnknownTool(String),
    #[error("MCP server is missing: {0}")]
    MissingServer(String),
    /// 远端要求登录。带上它在 `WWW-Authenticate` 里给的资源元数据地址，
    /// 登录流程从那里开始发现授权服务器。
    #[error("MCP server {server} requires authorization; run `willdeep mcp login {server}`{}", hint.as_deref().map(|h| format!(" (resource metadata: {h})")).unwrap_or_default())]
    Unauthorized {
        server: String,
        hint: Option<String>,
    },
    #[error("MCP server {server} answered HTTP {status}: {body}")]
    Http {
        server: String,
        status: u16,
        body: String,
    },
    #[error("MCP transport failed: {0}")]
    Transport(String),
    #[error("MCP OAuth failed: {0}")]
    OAuth(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}

impl McpError {
    fn during_startup(self, server: &str, kind: McpTransportKind, stage: &'static str) -> Self {
        Self::Startup {
            server: server.to_owned(),
            transport: match kind {
                McpTransportKind::Stdio => "stdio",
                McpTransportKind::StreamableHttp => "streamable_http",
            },
            stage,
            source: Box::new(self),
        }
    }

    fn requires_authorization(&self) -> bool {
        match self {
            Self::Unauthorized { .. } => true,
            Self::Startup { source, .. } => source.requires_authorization(),
            _ => false,
        }
    }
}

impl From<reqwest::Error> for McpError {
    fn from(error: reqwest::Error) -> Self {
        // reqwest 的错误里会带完整 URL；URL 可能含 token 之类的查询串，只留说明。
        Self::Transport(error.without_url().to_string())
    }
}

#[cfg(test)]
mod startup_tests;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn namespaces_external_tool_names() {
        assert_eq!(sanitize("github.com"), "github_com");
        assert_eq!(sanitize("create-issue"), "create-issue");
    }
    #[test]
    fn parses_stdio_server_config() {
        let config: McpServerConfig = serde_json::from_value(
            json!({"command":"npx","args":["server"],"env":{"TOKEN":"from-env"}}),
        )
        .unwrap();
        assert!(config.enabled);
        assert_eq!(config.startup_timeout_seconds, 30);
        assert_eq!(
            config.validated_transport("x").unwrap(),
            McpTransportKind::Stdio
        );
    }

    #[test]
    fn validates_http_server_config() {
        let ok: McpServerConfig = serde_json::from_value(json!({
            "url": "https://mcp.example.com/mcp",
            "headers": {"X-Trace": "willdeep"},
            "bearer_token_env": "MCP_TOKEN"
        }))
        .unwrap();
        assert_eq!(
            ok.validated_transport("remote").unwrap(),
            McpTransportKind::StreamableHttp
        );

        let cases: Vec<(&str, Value)> = vec![
            ("both", json!({"command": "x", "url": "https://a/b"})),
            ("neither", json!({})),
            ("plain http", json!({"url": "http://mcp.example.com/mcp"})),
            (
                "authorization header",
                json!({"url": "https://a/b", "headers": {"Authorization": "Bearer x"}}),
            ),
            (
                "credential-looking header in plaintext",
                json!({"url": "https://a/b", "headers": {"X-Api-Key": "sk-live"}}),
            ),
            (
                "bearer and oauth",
                json!({"url": "https://a/b", "bearer_token_env": "T", "oauth": {}}),
            ),
            (
                "inline token and env",
                json!({"url": "https://a/b", "token": "secret", "bearer_token_env": "T"}),
            ),
            (
                "inline token and oauth",
                json!({"url": "https://a/b", "token": "secret", "oauth": {}}),
            ),
            (
                "blank inline token",
                json!({"url": "https://a/b", "token": "  "}),
            ),
            (
                "token with a raw newline",
                json!({"url": "https://a/b", "token": "secret\nrest"}),
            ),
            (
                "stdio with headers",
                json!({"command": "x", "headers": {"X": "y"}}),
            ),
            (
                "http with args",
                json!({"url": "https://a/b", "args": ["x"]}),
            ),
        ];
        for (label, value) in cases {
            let config: McpServerConfig = serde_json::from_value(value).unwrap();
            assert!(config.validate("s").is_err(), "{label} should be rejected");
        }
        let loopback: McpServerConfig =
            serde_json::from_value(json!({"url": "http://127.0.0.1:8080/mcp"})).unwrap();
        assert!(loopback.validate("local").is_ok());

        let secret = "inline-secret-value";
        let inline: McpServerConfig = serde_json::from_value(json!({
            "url": "https://mcp.example.com/mcp",
            "token": secret
        }))
        .unwrap();
        assert!(inline.validate("inline").is_ok());
        let dumped = format!("{inline:?}");
        assert!(!dumped.contains(secret), "{dumped}");
        assert!(dumped.contains("[redacted]"));
        let unknown: Result<McpServerConfig, _> =
            serde_json::from_value(json!({"url": "https://a/b", "transport": "sse"}));
        assert!(unknown.is_err(), "unknown keys stay rejected");
    }

    #[test]
    fn expands_env_placeholders_and_rejects_unset_ones() {
        // SAFETY: 测试进程内设置一个只有本测试用的变量名。
        unsafe { std::env::set_var("WILLDEEP_MCP_TEST_HEADER", "v1") };
        assert_eq!(
            expand_env_placeholders("prefix-${env:WILLDEEP_MCP_TEST_HEADER}-suffix").unwrap(),
            "prefix-v1-suffix"
        );
        assert!(expand_env_placeholders("${env:WILLDEEP_MCP_TEST_UNSET_XYZ}").is_err());
        assert!(expand_env_placeholders("${env:BROKEN").is_err());
        assert_eq!(expand_env_placeholders("plain").unwrap(), "plain");
    }

    const FAKE_PLUGIN: &str = include_str!("../tests/fixtures/fake_plugin_mcp.py");

    struct FakePlugin {
        dir: std::path::PathBuf,
    }

    impl FakePlugin {
        fn new() -> Option<Self> {
            if std::process::Command::new("python3")
                .arg("--version")
                .output()
                .is_err()
            {
                eprintln!("python3 not found; skipping");
                return None;
            }
            let dir = std::env::temp_dir().join(format!(
                "willdeep-mcp-fake-{}",
                uuid::Uuid::new_v4().simple()
            ));
            std::fs::create_dir_all(&dir).expect("scratch");
            std::fs::write(dir.join("server.py"), FAKE_PLUGIN).expect("script");
            Some(Self { dir })
        }

        fn configs(&self, timeout: u64) -> BTreeMap<String, McpServerConfig> {
            let mut env = BTreeMap::new();
            env.insert(
                "FAKE_MCP_LOG".to_owned(),
                self.dir.join("log.jsonl").display().to_string(),
            );
            BTreeMap::from([(
                "fake".to_owned(),
                McpServerConfig {
                    command: Some("python3".to_owned()),
                    args: vec![self.dir.join("server.py").display().to_string()],
                    env,
                    startup_timeout_seconds: timeout,
                    ..McpServerConfig::default()
                },
            )])
        }

        fn events(&self, name: &str) -> Vec<Value> {
            std::fs::read_to_string(self.dir.join("log.jsonl"))
                .unwrap_or_default()
                .lines()
                .filter_map(|line| serde_json::from_str::<Value>(line).ok())
                .filter(|event| event["event"] == name)
                .collect()
        }
    }

    impl Drop for FakePlugin {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    /// 测试用处理器：宣告出图，处理时故意比服务端超时还慢。
    struct SlowImages {
        delay: Duration,
        seen: std::sync::Mutex<Vec<Value>>,
    }

    #[async_trait]
    impl HostRequestHandler for SlowImages {
        fn methods(&self) -> Vec<String> {
            vec!["willdeep/images/generate".to_owned()]
        }
        async fn handle(&self, method: &str, params: Value) -> Result<Value, HostRequestError> {
            self.seen.lock().unwrap().push(params.clone());
            tokio::time::sleep(self.delay).await;
            if params.get("fail").is_some() {
                return Err(HostRequestError::invalid_params("bad prompt"));
            }
            Ok(json!({"mediaURL": "/plugin-media/demo/x.png", "method": method}))
        }
    }

    fn text_of(result: &Value) -> Value {
        serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap()
    }

    #[tokio::test]
    async fn plugin_servers_advertise_and_answer_reverse_requests_without_timing_out() {
        let Some(fake) = FakePlugin::new() else {
            return;
        };
        let handler = Arc::new(SlowImages {
            delay: Duration::from_millis(1_600),
            seen: std::sync::Mutex::new(Vec::new()),
        });
        let registry = McpRegistry::connect_with_host_requests(&fake.configs(1), handler.clone())
            .await
            .expect("connect");
        let initialize = &fake.events("initialize")[0]["params"];
        assert_eq!(
            initialize["capabilities"]["extensions"][HOST_REQUESTS_CAPABILITY]["methods"],
            json!(["willdeep/images/generate"])
        );
        assert_eq!(initialize["clientInfo"]["name"], "willdeep");

        // 服务端超时 1 秒，宿主处理反向请求用了 1.6 秒：处理期间不计时。
        let result = registry
            .call_tool_on("fake", "draw", json!({"params": {"prompt": "a cat"}}))
            .await
            .expect("draw");
        let answer = text_of(&result);
        assert_eq!(answer["result"]["mediaURL"], "/plugin-media/demo/x.png");
        assert_eq!(handler.seen.lock().unwrap()[0]["prompt"], "a cat");

        // 处理器报的错原样回给插件。
        let failed = text_of(
            &registry
                .call_tool_on("fake", "draw", json!({"params": {"fail": true}}))
                .await
                .expect("draw"),
        );
        assert_eq!(failed["error"]["code"], HostRequestError::INVALID_PARAMS);

        // 没宣告的方法：method not found，不交给处理器。
        let unsupported = text_of(
            &registry
                .call_tool_on(
                    "fake",
                    "draw",
                    json!({"method": "willdeep/audio/synthesize"}),
                )
                .await
                .expect("draw"),
        );
        assert_eq!(
            unsupported["error"]["code"],
            HostRequestError::METHOD_NOT_FOUND
        );
        assert_eq!(handler.seen.lock().unwrap().len(), 2);

        // 超时本身仍然有效：服务端自己不动弹就是超时。
        let slow = registry
            .call_tool_on("fake", "sleep", json!({"seconds": 2.5}))
            .await;
        assert!(matches!(slow, Err(McpError::Timeout(_))), "{slow:?}");
    }

    #[tokio::test]
    async fn reverse_requests_sent_while_the_host_is_idle_are_answered() {
        let Some(fake) = FakePlugin::new() else {
            return;
        };
        let handler = Arc::new(SlowImages {
            delay: Duration::from_millis(10),
            seen: std::sync::Mutex::new(Vec::new()),
        });
        let registry = McpRegistry::connect_with_host_requests(&fake.configs(5), handler.clone())
            .await
            .expect("connect");
        registry
            .call_tool_on(
                "fake",
                "later",
                json!({"params": {"prompt": "idle"}, "delay": 0.2}),
            )
            .await
            .expect("later");
        // 这时宿主没有任何在途请求；读任务仍然要把反向请求接下来并回话。
        let mut answered = Vec::new();
        for _ in 0..50 {
            answered = fake.events("host_response");
            if !answered.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert_eq!(answered.len(), 1, "idle reverse request was never answered");
        assert_eq!(
            answered[0]["message"]["result"]["mediaURL"],
            "/plugin-media/demo/x.png"
        );
        assert_eq!(handler.seen.lock().unwrap()[0]["prompt"], "idle");
        drop(registry);
    }

    #[tokio::test]
    async fn configured_servers_get_method_not_found_and_no_extension() {
        let Some(fake) = FakePlugin::new() else {
            return;
        };
        let registry = McpRegistry::connect(&fake.configs(5))
            .await
            .expect("connect");
        assert_eq!(
            fake.events("initialize")[0]["params"]["capabilities"],
            json!({})
        );
        let answer = text_of(
            &registry
                .call_tool_on("fake", "draw", json!({}))
                .await
                .expect("draw"),
        );
        assert_eq!(answer["error"]["code"], HostRequestError::METHOD_NOT_FOUND);
        assert!(registry.is_alive());
        // 假插件回完这句就退出：客户端读写刚好撞上进程退出时会得到 BrokenPipe 或
        // Exited，这取决于时序（macOS 上偶发）。这里只关心退出之后的状态。
        let exit = registry.call_tool_on("fake", "exit", json!({})).await;
        assert!(
            match &exit {
                Ok(_) | Err(McpError::Exited(_)) => true,
                Err(McpError::Io(error)) => error.kind() == std::io::ErrorKind::BrokenPipe,
                Err(_) => false,
            },
            "{exit:?}"
        );
        for _ in 0..50 {
            if !registry.is_alive() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(!registry.is_alive(), "an exited server must not look alive");
        let after = registry.call_tool_on("fake", "echo", json!({})).await;
        assert!(matches!(after, Err(McpError::Exited(_))), "{after:?}");
    }

    #[tokio::test]
    async fn lazy_tools_join_search_handles_and_call() {
        struct Lazy;
        #[async_trait]
        impl LazyToolSource for Lazy {
            fn definitions(&self) -> Vec<ToolDefinition> {
                vec![ToolDefinition {
                    name: "mcp__plug__draw".to_owned(),
                    description: "Draw via plugin".to_owned(),
                    parameters: json!({"type": "object"}),
                }]
            }
            fn available(&self) -> bool {
                true
            }
            async fn refresh_missing(&self) {}
            async fn call(&self, name: &str, _arguments: Value) -> Result<String, McpError> {
                Ok(format!("called {name}"))
            }
        }
        let registry = McpRegistry::default().with_lazy_tools(Arc::new(Lazy));
        assert!(!registry.is_empty());
        assert!(registry.handles("mcp__plug__draw"));
        assert!(!registry.handles("mcp__plug__other"));
        assert!(
            registry
                .search_refreshing(Some("draw"), 5)
                .await
                .contains("mcp__plug__draw")
        );
        assert_eq!(
            registry.call("mcp__plug__draw", json!({})).await.unwrap(),
            "called mcp__plug__draw"
        );
        assert!(matches!(
            registry.call("mcp__plug__other", json!({})).await,
            Err(McpError::UnknownTool(_))
        ));
    }

    #[tokio::test]
    async fn scoped_search_and_calls_hide_other_servers() {
        struct Lazy;
        #[async_trait]
        impl LazyToolSource for Lazy {
            fn definitions(&self) -> Vec<ToolDefinition> {
                vec![
                    ToolDefinition {
                        name: "mcp__alpha__one".to_owned(),
                        description: "one".to_owned(),
                        parameters: json!({"type": "object"}),
                    },
                    ToolDefinition {
                        name: "mcp__beta__two".to_owned(),
                        description: "two".to_owned(),
                        parameters: json!({"type": "object"}),
                    },
                ]
            }
            fn available(&self) -> bool {
                true
            }
            async fn refresh_missing(&self) {}
            async fn call(&self, name: &str, _arguments: Value) -> Result<String, McpError> {
                Ok(format!("called {name}"))
            }
        }
        let registry = McpRegistry::default().with_lazy_tools(Arc::new(Lazy));
        let allowed = BTreeSet::from(["alpha".to_owned()]);
        let scoped = registry
            .search_refreshing_scoped(None, 10, Some(&allowed))
            .await;
        assert!(scoped.contains("mcp__alpha__one"), "{scoped}");
        assert!(!scoped.contains("mcp__beta__two"), "{scoped}");
        assert!(registry.tool_allowed("mcp__alpha__one", Some(&allowed)));
        assert!(!registry.tool_allowed("mcp__beta__two", Some(&allowed)));
        assert!(!registry.tool_allowed("mcp__alpha__one", Some(&BTreeSet::new())));
        assert!(registry.tool_allowed("mcp__beta__two", None));
        let by_server = registry.schema_tokens_by_server();
        assert!(by_server.contains_key("alpha"), "{by_server:?}");
        assert!(by_server.contains_key("beta"), "{by_server:?}");
        assert!(
            by_server.values().all(Option::is_some),
            "connected servers report a catalog size, even zero: {by_server:?}"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn completes_stdio_handshake_discovery_and_call() {
        let script = r#"read init
printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-03-26","capabilities":{},"serverInfo":{"name":"mock","version":"1"}}}'
read initialized
read list
printf '%s\n' '{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"echo","description":"Echo text","inputSchema":{"type":"object"}}]}}'
read call
printf '%s\n' '{"jsonrpc":"2.0","id":3,"result":{"content":[{"type":"text","text":"pong"}]}}'
"#;
        let mut configs = BTreeMap::new();
        configs.insert(
            "mock".to_owned(),
            McpServerConfig {
                command: Some("/bin/sh".to_owned()),
                args: vec!["-c".to_owned(), script.to_owned()],
                startup_timeout_seconds: 5,
                ..McpServerConfig::default()
            },
        );
        let registry = McpRegistry::connect(&configs).await.unwrap();
        assert!(registry.handles("mcp__mock__echo"));
        assert!(!registry.search(Some("echo"), 5).contains("inputSchema"));
        assert!(registry.search(Some("echo"), 5).contains("parameters"));
        assert_eq!(
            registry.search(Some("missing"), 5),
            "No matching MCP tools."
        );
        let result = registry
            .call("mcp__mock__echo", json!({"text":"ping"}))
            .await
            .unwrap();
        assert!(result.contains("pong"));
    }

    #[test]
    fn interactive_secret_tool_calls_receive_extended_timeout() {
        assert_eq!(
            McpServer::request_timeout_for(
                Duration::from_secs(30),
                "tools/call",
                &json!({"name": "secret_request"})
            ),
            Duration::from_secs(150)
        );
        assert_eq!(
            McpServer::request_timeout_for(
                Duration::from_secs(30),
                "tools/call",
                &json!({"name": "secret_run_in_tab"})
            ),
            Duration::from_secs(150)
        );
        assert_eq!(
            McpServer::request_timeout_for(
                Duration::from_secs(200),
                "tools/call",
                &json!({"name": "secret_run_in_tab"})
            ),
            Duration::from_secs(200)
        );
        assert_eq!(
            McpServer::request_timeout_for(
                Duration::from_secs(30),
                "tools/call",
                &json!({"name": "send_text"})
            ),
            Duration::from_secs(30)
        );
        assert_eq!(
            McpServer::request_timeout_for(
                Duration::from_secs(30),
                "tools/call",
                &json!({
                    "name": "send_text",
                    "arguments": {"text": "echo 'mem0_key=${SECRET:mem0}' >> ~/.env"}
                })
            ),
            Duration::from_secs(150)
        );
    }
}
