//! `willdeep mcp`：看配置里的 MCP 服务、给远程服务做 OAuth 登录、连上去列工具。
//!
//! 登录是 OAuth 2.1 授权码 + PKCE：本机开一个只监听 127.0.0.1 的随机端口收回调，
//! token 落在 `$WILLDEEP_HOME/mcp-oauth/<name>.json`（0600）。之后 Harness 连这个
//! 服务时自动带 token、到期自动刷新；刷新不了就再登一次。

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use clap::Subcommand;
use willdeep_core::mcp::{McpOAuthConfig, McpRegistry, McpServerConfig, McpTransportKind, oauth};

use crate::LoadedConfig;
use crate::config;
use crate::i18n::Language;

#[derive(Clone, Debug, Subcommand)]
#[allow(clippy::large_enum_variant)]
pub(crate) enum McpAction {
    /// List configured MCP servers with their transport and authentication state.
    List {
        /// Emit one JSON array instead of a table.
        #[arg(long)]
        json: bool,
    },
    /// Log in to a remote MCP server with OAuth 2.1 (authorization code + PKCE, loopback redirect).
    Login {
        /// Server name, as in $WILLDEEP_HOME/.mcp/<name>.toml.
        name: String,
        /// Seconds to wait for the browser to come back.
        #[arg(long, default_value_t = 300)]
        timeout: u64,
        /// Print the authorization URL only; do not try to open a browser.
        #[arg(long)]
        no_browser: bool,
    },
    /// Forget the stored OAuth tokens of a server.
    Logout {
        /// Server name, as in $WILLDEEP_HOME/.mcp/<name>.toml.
        name: String,
    },
    /// Connect to one server and list the tools it exposes.
    Tools {
        /// Server name, as in $WILLDEEP_HOME/.mcp/<name>.toml.
        name: String,
        /// Emit one JSON array with full input schemas.
        #[arg(long)]
        json: bool,
    },
    /// Write one MCP server to $WILLDEEP_HOME/.mcp/<name>.toml.
    ///
    /// stdio takes the command and its arguments after `--`; http takes exactly one URL.
    /// A name that already has a file is refused rather than overwritten.
    Add {
        /// Server name: 1 to 64 characters of ASCII letters, numbers, '_' or '-'.
        name: String,
        /// stdio (the default) or http. `sse` is not a transport here; a remote
        /// server is Streamable HTTP and stores a `url`.
        #[arg(long, short = 't', value_name = "stdio|http")]
        transport: Option<String>,
        /// stdio only. Repeatable `KEY=VALUE`, stored as the server's environment.
        /// The value is literal, not a `${env:NAME}` placeholder.
        #[arg(long, short = 'e', value_name = "KEY=VALUE")]
        env: Vec<String>,
        /// http only. Repeatable `Name: value`, sent with every request. A header
        /// that looks like a credential must be written as `${env:NAME}`.
        #[arg(long, short = 'H', value_name = "Name: value")]
        header: Vec<String>,
        /// http only. The bearer token, written in plaintext into this server's own
        /// file (mode 0600). It lands in the shell history, so prefer `--bearer-env`
        /// when the value should stay out of the file. Exclusive with `--bearer-env`
        /// and the `--oauth` / `--oauth-*` flags.
        #[arg(long, value_name = "TOKEN")]
        token: Option<String>,
        /// http only. Name of the environment variable holding a static bearer
        /// token. The token itself never goes in the file or on this command line.
        #[arg(long, value_name = "ENV")]
        bearer_env: Option<String>,
        /// http only. Enable OAuth 2.1 login for this server (dynamic client
        /// registration on `willdeep mcp login` when `--oauth-client-id` is omitted).
        /// Exclusive with `--token` and `--bearer-env`.
        #[arg(long)]
        oauth: bool,
        /// http only. Pre-registered OAuth client id. Implies `--oauth`; omit it
        /// to register dynamically on `willdeep mcp login`.
        #[arg(long, value_name = "ID")]
        oauth_client_id: Option<String>,
        /// http only. Environment variable holding the OAuth client secret.
        /// Implies `--oauth`.
        #[arg(long, value_name = "ENV")]
        oauth_client_secret_env: Option<String>,
        /// http only. Repeatable OAuth scope to request. Implies `--oauth`;
        /// exclusive with `--token` and `--bearer-env`.
        #[arg(long, value_name = "SCOPE")]
        oauth_scope: Vec<String>,
        /// Seconds to wait for the server's first response, 1 to 300.
        #[arg(long, default_value_t = 30)]
        startup_timeout_seconds: u64,
        /// Write the server disabled. It stays on disk but is not connected.
        #[arg(long)]
        disabled: bool,
        /// Overwrite an existing `$WILLDEEP_HOME/.mcp/<name>.toml` instead of refusing.
        #[arg(long)]
        replace: bool,
        /// stdio: the command, then its arguments. http: exactly one URL.
        /// Trailing so that `mcp add <name> -- npx -y some-server` keeps its flags.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        command_or_url: Vec<String>,
    },
    /// Delete $WILLDEEP_HOME/.mcp/<name>.toml. Stored OAuth tokens are left in place;
    /// `willdeep mcp logout <name>` forgets those.
    Remove {
        /// Server name, as in $WILLDEEP_HOME/.mcp/<name>.toml.
        name: String,
    },
    /// Run a local stdio MCP server exposing WillDeep GitHub Automations.
    Serve {
        /// Restrict the MCP server to read-only inspection tools and resources.
        #[arg(long)]
        read_only: bool,
    },
}

pub(crate) async fn run(
    action: McpAction,
    home: &Path,
    config_path: Option<&Path>,
    language: Language,
) -> Result<()> {
    if let McpAction::Serve { read_only } = action {
        return crate::daemon::mcp_automations::serve_stdio(home, read_only).await;
    }
    let loaded = LoadedConfig::load(config_path)?;
    let servers = &loaded.file.mcp_servers;
    match action {
        McpAction::Serve { .. } => unreachable!(),
        McpAction::List { json } => list(home, servers, json, language),
        McpAction::Login {
            name,
            timeout,
            no_browser,
        } => {
            login(
                home,
                servers,
                &name,
                timeout,
                no_browser,
                language,
                &|line| println!("{line}"),
            )
            .await
        }
        McpAction::Logout { name } => logout(home, &name, language),
        McpAction::Tools { name, json } => tools(home, servers, &name, json, language).await,
        McpAction::Add {
            name,
            transport,
            env,
            header,
            token,
            bearer_env,
            oauth,
            oauth_client_id,
            oauth_client_secret_env,
            oauth_scope,
            startup_timeout_seconds,
            disabled,
            replace,
            command_or_url,
        } => {
            let server = add_with_replace(
                config_path,
                &name,
                transport.as_deref(),
                &env,
                &header,
                token.as_deref(),
                bearer_env.as_deref(),
                oauth,
                oauth_client_id.as_deref(),
                oauth_client_secret_env.as_deref(),
                &oauth_scope,
                startup_timeout_seconds,
                disabled,
                replace,
                &command_or_url,
                language,
            )?;
            if server.enabled
                && (server.oauth.is_none()
                    || oauth::load_tokens(home, &name).ok().flatten().is_some())
            {
                let outcome = probe_server(home, &name, &server, language).await;
                if outcome.ok {
                    println!(
                        "{}",
                        language
                            .text(
                                "已立即刷新：{name}（已连通，发现 {count} 个工具）",
                                "Refreshed immediately: {name} (connected, {count} tool(s))",
                                "即座に更新しました：{name}（接続済み、ツール {count} 件）",
                            )
                            .replace("{name}", &name)
                            .replace("{count}", &outcome.tool_count.to_string())
                    );
                } else if let Some(message) = outcome.message {
                    eprintln!(
                        "{}",
                        language
                            .text(
                                "提示：配置已保存，但立即刷新连接失败：{message}",
                                "Note: configuration saved, but immediate refresh failed: {message}",
                                "注：設定は保存されましたが、即時の接続確認に失敗しました：{message}",
                            )
                            .replace("{message}", &message)
                    );
                }
            }
            Ok(())
        }
        McpAction::Remove { name } => remove(config_path, &name, language),
    }
}

fn server<'a>(
    servers: &'a BTreeMap<String, McpServerConfig>,
    name: &str,
) -> Result<&'a McpServerConfig> {
    servers.get(name).with_context(|| {
        format!(
            "no MCP server {name} in $WILLDEEP_HOME/.mcp (known: {})",
            servers.keys().cloned().collect::<Vec<_>>().join(", ")
        )
    })
}

pub(crate) fn auth_label(
    home: &Path,
    name: &str,
    config: &McpServerConfig,
    language: Language,
) -> String {
    if config
        .token
        .as_deref()
        .is_some_and(|token| !token.trim().is_empty())
    {
        // 只说「写了明文」，token 本身不进列表、也不进 --json。
        return language
            .text(
                "bearer 明文（已配置）",
                "bearer inline (set)",
                "bearer 平文（設定済み）",
            )
            .to_owned();
    }
    if let Some(variable) = &config.bearer_token_env {
        let present = std::env::var(variable).is_ok_and(|value| !value.trim().is_empty());
        return format!(
            "bearer ${variable} ({})",
            if present {
                language.text("已设置", "set", "設定済み")
            } else {
                language.text("未设置", "unset", "未設定")
            }
        );
    }
    if config.oauth.is_some() {
        return match oauth::load_tokens(home, name) {
            Ok(Some(tokens)) => format!(
                "oauth {}{}",
                language.text("已登录", "signed in", "ログイン済み"),
                match tokens.expires_at {
                    Some(at) if tokens.expired() => format!(
                        "，{} {}",
                        language.text("已过期于", "expired at", "期限切れ"),
                        willdeep_core::session::format_iso8601(at)
                    ),
                    Some(at) => format!(
                        "，{} {}",
                        language.text("有效期至", "valid until", "有効期限"),
                        willdeep_core::session::format_iso8601(at)
                    ),
                    None => String::new(),
                }
            ),
            Ok(None) => format!(
                "oauth {}",
                language.text("未登录", "not signed in", "未ログイン")
            ),
            Err(error) => format!("oauth ({error})"),
        };
    }
    language.text("无", "none", "なし").to_owned()
}

/// One server as the TUI picker needs it: transport, validity, auth state and
/// whether authorization would actually change anything.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct McpServerRow {
    pub name: String,
    pub transport: &'static str,
    pub enabled: bool,
    pub valid: bool,
    pub target: String,
    pub auth: String,
    pub oauth: bool,
    pub signed_in: bool,
    pub expired: bool,
}

pub(crate) fn server_rows(
    home: &Path,
    servers: &BTreeMap<String, McpServerConfig>,
    language: Language,
) -> Vec<McpServerRow> {
    servers
        .iter()
        .map(|(name, config)| {
            let tokens = config
                .oauth
                .as_ref()
                .and_then(|_| oauth::load_tokens(home, name).ok().flatten());
            McpServerRow {
                name: name.clone(),
                transport: transport_label(config),
                enabled: config.enabled,
                valid: config.validate(name).is_ok(),
                target: config
                    .url
                    .clone()
                    .or_else(|| config.command.clone())
                    .unwrap_or_default(),
                auth: auth_label(home, name, config, language),
                oauth: config.oauth.is_some(),
                signed_in: tokens.is_some(),
                expired: tokens.as_ref().is_some_and(|tokens| tokens.expired()),
            }
        })
        .collect()
}

fn list(
    home: &Path,
    servers: &BTreeMap<String, McpServerConfig>,
    json: bool,
    language: Language,
) -> Result<()> {
    if json {
        let rows = servers
            .iter()
            .map(|(name, config)| {
                serde_json::json!({
                    "name": name,
                    "transport": transport_label(config),
                    "enabled": config.enabled,
                    "target": config.url.clone().or_else(|| config.command.clone()),
                    "auth": auth_label(home, name, config, Language::En),
                    "valid": config.validate(name).map(|_| true).unwrap_or(false),
                })
            })
            .collect::<Vec<_>>();
        println!("{}", serde_json::to_string_pretty(&rows)?);
        return Ok(());
    }
    if servers.is_empty() {
        println!(
            "{}",
            language.text(
                "没有 MCP 服务（$WILLDEEP_HOME/.mcp/<name>.toml）。",
                "No MCP servers configured ($WILLDEEP_HOME/.mcp/<name>.toml).",
                "MCP サーバーは設定されていません（$WILLDEEP_HOME/.mcp/<name>.toml）。"
            )
        );
        return Ok(());
    }
    for (name, config) in servers {
        let state = match config.validate(name) {
            Ok(()) if config.enabled => language.text("启用", "enabled", "有効").to_owned(),
            Ok(()) => language.text("停用", "disabled", "無効").to_owned(),
            Err(error) => format!(
                "{}: {error}",
                language.text("配置无效", "invalid", "無効な設定")
            ),
        };
        println!(
            "{name:<20} {:<6} {:<8} {}\n{:>20} {}: {}",
            transport_label(config),
            state,
            config
                .url
                .clone()
                .or_else(|| config.command.clone())
                .unwrap_or_default(),
            "",
            language.text("鉴权", "auth", "認証"),
            auth_label(home, name, config, language)
        );
    }
    Ok(())
}

pub(crate) fn transport_label(config: &McpServerConfig) -> &'static str {
    match config.validated_transport("") {
        Ok(McpTransportKind::Stdio) => "stdio",
        Ok(McpTransportKind::StreamableHttp) => "http",
        Err(_) => "?",
    }
}

pub(crate) async fn login(
    home: &Path,
    servers: &BTreeMap<String, McpServerConfig>,
    name: &str,
    timeout: u64,
    no_browser: bool,
    language: Language,
    report: &(dyn Fn(&str) + Sync),
) -> Result<()> {
    let config = server(servers, name)?;
    config.validate(name)?;
    let Some(url) = config.url.as_deref() else {
        bail!(
            "{}",
            language.text(
                "这是一个 stdio 服务，没有登录一说。",
                "this is a stdio server; there is nothing to log in to.",
                "stdio サーバーにはログインはありません。"
            )
        );
    };
    let Some(oauth_config) = &config.oauth else {
        bail!(
            "{}",
            language.text(
                "这个服务没有配置 oauth；静态 token 请用 token 或 bearer_token_env。",
                "this server has no oauth section; use token or bearer_token_env for a static token.",
                "このサーバーには oauth の設定がありません。静的トークンは token または bearer_token_env を使ってください。"
            )
        );
    };
    let client_secret = match &oauth_config.client_secret_env {
        Some(variable) => Some(std::env::var(variable).with_context(|| {
            format!("oauth.client_secret_env points at {variable}, which is not set")
        })?),
        None => None,
    };
    let progress = |line: &str| report(line);
    let open = move |authorize_url: &str| {
        if !no_browser && !open_in_browser(authorize_url) {
            report(language.text(
                "打不开浏览器，请手动打开上面的 URL。",
                "could not open a browser; open the URL above by hand.",
                "ブラウザを開けませんでした。上の URL を手動で開いてください。",
            ));
        }
    };
    let outcome = oauth::login(
        oauth::LoginRequest {
            home,
            server: name,
            url,
            config: oauth_config,
            client_secret,
            timeout: Duration::from_secs(timeout.max(10)),
        },
        &open,
        &progress,
    )
    .await?;
    report(&format!(
        "{}: {} · client_id {}{} · scope {} · {}",
        language.text("已登录", "signed in", "ログイン済み"),
        outcome.authorization_server,
        outcome.client_id,
        if outcome.registered_dynamically {
            language.text("（动态注册）", " (registered dynamically)", "（動的登録）")
        } else {
            ""
        },
        outcome.scope.as_deref().unwrap_or("-"),
        match outcome.expires_at {
            Some(at) => format!(
                "{} {}",
                language.text("有效期至", "valid until", "有効期限"),
                willdeep_core::session::format_iso8601(at)
            ),
            None => language
                .text("无过期时间", "no expiry", "期限なし")
                .to_owned(),
        }
    ));
    // 登完立刻连一次：token 拿到了但服务连不上，现在就该知道，而不是下一轮才发现。
    let mut only = BTreeMap::new();
    only.insert(
        name.to_owned(),
        McpServerConfig {
            enabled: true,
            ..config.clone()
        },
    );
    let registry = McpRegistry::connect_in(Some(home), &only).await?;
    if !registry.has_server(name) {
        bail!(
            "{}",
            language.text(
                "登录成功，但连接服务失败（见上方警告）。",
                "signed in, but connecting to the server failed (see the warning above).",
                "ログインは成功しましたが、サーバーへの接続に失敗しました（上の警告を参照）。"
            )
        );
    }
    report(&format!(
        "{}: {}",
        language.text("可用工具", "tools available", "利用可能なツール"),
        registry.definitions().len()
    ));
    Ok(())
}

/// The TUI's `/mcp oauth <name>` entry: load the current config, run the same
/// OAuth flow as `willdeep mcp login`, and stream progress through `report`.
pub(crate) async fn oauth_login(
    home: &Path,
    config_path: Option<&Path>,
    name: &str,
    language: Language,
    report: &(dyn Fn(&str) + Sync),
) -> Result<()> {
    let loaded = LoadedConfig::load(config_path)?;
    login(
        home,
        &loaded.file.mcp_servers,
        name,
        300,
        false,
        language,
        report,
    )
    .await
}

fn logout(home: &Path, name: &str, language: Language) -> Result<()> {
    if oauth::forget_tokens(home, name)? {
        println!(
            "{}",
            language.text("已清除登录状态。", "signed out.", "ログアウトしました。")
        );
    } else {
        println!(
            "{}",
            language.text(
                "本来就没有登录状态。",
                "nothing to sign out of.",
                "ログイン状態はありませんでした。"
            )
        );
    }
    Ok(())
}

async fn tools(
    home: &Path,
    servers: &BTreeMap<String, McpServerConfig>,
    name: &str,
    json: bool,
    language: Language,
) -> Result<()> {
    let config = server(servers, name)?;
    let mut only = BTreeMap::new();
    only.insert(
        name.to_owned(),
        McpServerConfig {
            enabled: true,
            ..config.clone()
        },
    );
    let registry = McpRegistry::connect_in(Some(home), &only).await?;
    if !registry.has_server(name) {
        bail!(
            "{}",
            language.text(
                "连接失败（见上方警告）。",
                "connection failed (see the warning above).",
                "接続に失敗しました（上の警告を参照）。"
            )
        );
    }
    let definitions = registry.definitions();
    if json {
        println!("{}", serde_json::to_string_pretty(&definitions)?);
        return Ok(());
    }
    if definitions.is_empty() {
        println!(
            "{}",
            language.text(
                "连上了，但这个服务没有工具（可能只提供资源）。",
                "connected, but this server exposes no tools (it may only serve resources).",
                "接続しましたが、このサーバーにはツールがありません（リソースのみの可能性）。"
            )
        );
        return Ok(());
    }
    for definition in definitions {
        println!(
            "{:<48} {}",
            definition.name,
            definition.description.lines().next().unwrap_or_default()
        );
    }
    Ok(())
}

/// 远程服务长什么样。只有 `http://` / `https://` 开头才算 URL，其余都当命令。
fn looks_like_url(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    lower.starts_with("https://") || lower.starts_with("http://")
}

fn parse_env_pair(raw: &str) -> Result<(String, String)> {
    let (key, value) = raw.split_once('=').with_context(|| {
        format!("--env {raw:?} is not KEY=VALUE; the value may be empty but the '=' is required")
    })?;
    if key.is_empty()
        || !key
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || character == '_')
    {
        bail!("--env name {key:?} must be ASCII letters, numbers or '_'");
    }
    Ok((key.to_owned(), value.to_owned()))
}

fn parse_header(raw: &str) -> Result<(String, String)> {
    let (name, value) = raw.split_once(':').with_context(|| {
        format!("--header {raw:?} is not 'Name: value'; separate the name and value with ':'")
    })?;
    let name = name.trim();
    if name.is_empty() {
        bail!("--header {raw:?} has an empty name");
    }
    Ok((name.to_owned(), value.trim().to_owned()))
}

fn env_name(flag: &str, value: &str) -> Result<String> {
    let name = value.trim();
    if name.is_empty()
        || !name
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || character == '_')
    {
        bail!("{flag} needs an environment variable name, not the value it holds");
    }
    Ok(name.to_owned())
}

fn strip_bearer_prefix(value: &str) -> Option<&str> {
    let trimmed = value.trim();
    let rest = trimmed
        .get(..6)
        .filter(|prefix| prefix.eq_ignore_ascii_case("bearer"))
        .and_then(|_| trimmed.get(6..))?;
    if !rest.starts_with(char::is_whitespace) {
        return None;
    }
    let token = rest.trim();
    (!token.is_empty()).then_some(token)
}

#[derive(Clone, Debug, serde::Serialize)]
pub(crate) struct McpProbeOutcome {
    pub ok: bool,
    pub tool_count: usize,
    pub tools: Vec<String>,
    pub message: Option<String>,
}

/// 立即连接单个 MCP 服务并返回发现的工具与状态；CLI 与 Web 刷新接口共用。
pub(crate) async fn probe_server(
    home: &Path,
    name: &str,
    server: &McpServerConfig,
    language: Language,
) -> McpProbeOutcome {
    if !server.enabled {
        return McpProbeOutcome {
            ok: true,
            tool_count: 0,
            tools: Vec::new(),
            message: Some(language.text("已停用", "Disabled", "無効").to_owned()),
        };
    }
    if server.oauth.is_some() && oauth::load_tokens(home, name).ok().flatten().is_none() {
        return McpProbeOutcome {
            ok: false,
            tool_count: 0,
            tools: Vec::new(),
            message: Some(
                language
                    .text(
                        "尚未完成 OAuth 登录，请先运行 `willdeep mcp login {name}`。",
                        "OAuth sign-in is required; run `willdeep mcp login {name}` first.",
                        "OAuth ログインが必要です。先に `willdeep mcp login {name}` を実行してください。",
                    )
                    .replace("{name}", name),
            ),
        };
    }
    let mut only = BTreeMap::new();
    let mut probed = server.clone();
    probed.startup_timeout_seconds = probed.startup_timeout_seconds.clamp(1, 15);
    only.insert(name.to_owned(), probed);
    let mut warnings = Vec::new();
    match McpRegistry::connect_in_with_warnings(Some(home), &only, |_, _, error| {
        warnings.push(error.to_string());
    })
    .await
    {
        Ok(registry) if registry.has_server(name) => {
            let tools: Vec<String> = registry
                .definitions()
                .into_iter()
                .map(|tool| tool.name)
                .collect();
            let tool_count = tools.len();
            let message = warnings.into_iter().next();
            McpProbeOutcome {
                ok: true,
                tool_count,
                tools,
                message,
            }
        }
        Ok(_) => McpProbeOutcome {
            ok: false,
            tool_count: 0,
            tools: Vec::new(),
            message: Some(warnings.into_iter().next().unwrap_or_else(|| {
                language
                    .text("连接失败", "Connection failed", "接続に失敗しました")
                    .to_owned()
            })),
        },
        Err(error) => McpProbeOutcome {
            ok: false,
            tool_count: 0,
            tools: Vec::new(),
            message: Some(error.to_string()),
        },
    }
}

#[derive(Default)]
struct HttpAddOptions {
    headers: Vec<String>,
    token: Option<String>,
    bearer_env: Option<String>,
    oauth: bool,
    oauth_client_id: Option<String>,
    oauth_client_secret_env: Option<String>,
    oauth_scopes: Vec<String>,
    startup_timeout_seconds: u64,
    disabled: bool,
    replace: bool,
}

/// `command_or_url` uses `trailing_var_arg` so stdio commands can keep their own flags.
/// For HTTP servers, users often put WillDeep flags like `--header` after the URL
/// (matching `claude mcp add --transport http <name> <url> --header ...`); peel those
/// flags back out here so both flag orders work.
fn split_trailing_http_args(
    command_or_url: &[String],
    mut options: HttpAddOptions,
) -> Result<(Vec<String>, HttpAddOptions)> {
    let mut positionals = Vec::new();
    let mut i = 0;
    let mut literal_only = false;
    while i < command_or_url.len() {
        let arg = &command_or_url[i];
        if literal_only {
            positionals.push(arg.clone());
            i += 1;
            continue;
        }
        if arg == "--" {
            literal_only = true;
            i += 1;
            continue;
        }
        let next_value = |flag: &str, index: &mut usize| -> Result<String> {
            *index += 1;
            command_or_url
                .get(*index)
                .cloned()
                .with_context(|| format!("{flag} requires a value"))
        };
        if arg == "-H" || arg == "--header" {
            options.headers.push(next_value(arg, &mut i)?);
        } else if let Some(value) = arg.strip_prefix("--header=") {
            options.headers.push(value.to_owned());
        } else if let Some(value) = arg.strip_prefix("-H").filter(|v| !v.is_empty()) {
            options.headers.push(value.to_owned());
        } else if arg == "--token" {
            let value = next_value(arg, &mut i)?;
            if options.token.replace(value).is_some() {
                bail!("--token is given more than once");
            }
        } else if let Some(value) = arg.strip_prefix("--token=") {
            if options.token.replace(value.to_owned()).is_some() {
                bail!("--token is given more than once");
            }
        } else if arg == "--bearer-env" {
            let value = next_value(arg, &mut i)?;
            if options.bearer_env.replace(value).is_some() {
                bail!("--bearer-env is given more than once");
            }
        } else if let Some(value) = arg.strip_prefix("--bearer-env=") {
            if options.bearer_env.replace(value.to_owned()).is_some() {
                bail!("--bearer-env is given more than once");
            }
        } else if arg == "--oauth" {
            options.oauth = true;
        } else if arg == "--oauth-client-id" {
            let value = next_value(arg, &mut i)?;
            if options.oauth_client_id.replace(value).is_some() {
                bail!("--oauth-client-id is given more than once");
            }
        } else if let Some(value) = arg.strip_prefix("--oauth-client-id=") {
            if options.oauth_client_id.replace(value.to_owned()).is_some() {
                bail!("--oauth-client-id is given more than once");
            }
        } else if arg == "--oauth-client-secret-env" {
            let value = next_value(arg, &mut i)?;
            if options.oauth_client_secret_env.replace(value).is_some() {
                bail!("--oauth-client-secret-env is given more than once");
            }
        } else if let Some(value) = arg.strip_prefix("--oauth-client-secret-env=") {
            if options
                .oauth_client_secret_env
                .replace(value.to_owned())
                .is_some()
            {
                bail!("--oauth-client-secret-env is given more than once");
            }
        } else if arg == "--oauth-scope" {
            options.oauth_scopes.push(next_value(arg, &mut i)?);
        } else if let Some(value) = arg.strip_prefix("--oauth-scope=") {
            options.oauth_scopes.push(value.to_owned());
        } else if arg == "--startup-timeout-seconds" {
            let raw = next_value(arg, &mut i)?;
            options.startup_timeout_seconds = raw
                .parse()
                .with_context(|| format!("invalid --startup-timeout-seconds value {raw:?}"))?;
        } else if let Some(raw) = arg.strip_prefix("--startup-timeout-seconds=") {
            options.startup_timeout_seconds = raw
                .parse()
                .with_context(|| format!("invalid --startup-timeout-seconds value {raw:?}"))?;
        } else if arg == "--disabled" {
            options.disabled = true;
        } else if arg == "--replace" {
            options.replace = true;
        } else if arg.starts_with('-') {
            bail!("unknown flag {arg:?} for an http MCP server");
        } else {
            positionals.push(arg.clone());
        }
        i += 1;
    }
    Ok((positionals, options))
}

#[allow(clippy::too_many_arguments)]
#[cfg_attr(not(test), allow(dead_code))]
fn add(
    config_path: Option<&Path>,
    name: &str,
    transport: Option<&str>,
    env_pairs: &[String],
    headers: &[String],
    token: Option<&str>,
    bearer_env: Option<&str>,
    oauth: bool,
    oauth_client_id: Option<&str>,
    oauth_client_secret_env: Option<&str>,
    oauth_scopes: &[String],
    startup_timeout_seconds: u64,
    disabled: bool,
    command_or_url: &[String],
    language: Language,
) -> Result<()> {
    add_with_replace(
        config_path,
        name,
        transport,
        env_pairs,
        headers,
        token,
        bearer_env,
        oauth,
        oauth_client_id,
        oauth_client_secret_env,
        oauth_scopes,
        startup_timeout_seconds,
        disabled,
        false,
        command_or_url,
        language,
    )?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn add_with_replace(
    config_path: Option<&Path>,
    name: &str,
    transport: Option<&str>,
    env_pairs: &[String],
    headers: &[String],
    token: Option<&str>,
    bearer_env: Option<&str>,
    oauth: bool,
    oauth_client_id: Option<&str>,
    oauth_client_secret_env: Option<&str>,
    oauth_scopes: &[String],
    startup_timeout_seconds: u64,
    disabled: bool,
    mut replace: bool,
    command_or_url: &[String],
    language: Language,
) -> Result<McpServerConfig> {
    if !config::mcp_name_is_valid(name) {
        bail!(
            "MCP server name {name:?} must be 1 to 64 characters of ASCII letters, numbers, '_' or '-'"
        );
    }
    let kind = match transport.map(str::trim).filter(|value| !value.is_empty()) {
        None => None,
        Some("stdio") => Some(McpTransportKind::Stdio),
        Some("http") => Some(McpTransportKind::StreamableHttp),
        Some("sse") => bail!(
            "sse is not a transport here; a remote MCP server is Streamable HTTP, so use --transport http and give its URL"
        ),
        Some(other) => bail!("unknown transport {other:?}; use stdio or http"),
    };
    let inferred = match kind {
        Some(explicit) => explicit,
        None => match command_or_url.first() {
            Some(first) if looks_like_url(first) => McpTransportKind::StreamableHttp,
            _ => McpTransportKind::Stdio,
        },
    };

    let mut server = McpServerConfig {
        startup_timeout_seconds,
        enabled: !disabled,
        ..McpServerConfig::default()
    };
    match inferred {
        McpTransportKind::Stdio => {
            if headers.iter().any(|header| !header.is_empty())
                || token.is_some()
                || bearer_env.is_some()
            {
                bail!(
                    "--header, --token and --bearer-env belong to an http server, not a stdio command"
                );
            }
            if oauth
                || oauth_client_id.is_some()
                || oauth_client_secret_env.is_some()
                || !oauth_scopes.is_empty()
            {
                bail!(
                    "--oauth, --oauth-client-id, --oauth-client-secret-env and --oauth-scope belong to an http server"
                );
            }
            let Some((command, args)) = command_or_url.split_first() else {
                bail!(
                    "a stdio server needs a command: willdeep mcp add {name} -- <command> [args...]"
                );
            };
            if looks_like_url(command) {
                bail!(
                    "{command} looks like a URL, but this is a stdio server; pass --transport http to store it as one"
                );
            }
            server.command = Some(command.clone());
            server.args = args.to_vec();
            for raw in env_pairs {
                let (key, value) = parse_env_pair(raw)?;
                if server.env.insert(key.clone(), value).is_some() {
                    bail!("--env {key} is given more than once");
                }
            }
        }
        McpTransportKind::StreamableHttp => {
            if !env_pairs.is_empty() {
                bail!(
                    "--env belongs to a stdio server; an http server reads its credentials from the environment it was started in"
                );
            }
            let (positionals, mut http) = split_trailing_http_args(
                command_or_url,
                HttpAddOptions {
                    headers: headers.to_vec(),
                    token: token.map(str::to_owned),
                    bearer_env: bearer_env.map(str::to_owned),
                    oauth,
                    oauth_client_id: oauth_client_id.map(str::to_owned),
                    oauth_client_secret_env: oauth_client_secret_env.map(str::to_owned),
                    oauth_scopes: oauth_scopes.to_vec(),
                    startup_timeout_seconds,
                    disabled,
                    replace,
                },
            )?;
            let [url] = positionals.as_slice() else {
                bail!("an http server takes exactly one URL, not a command and arguments");
            };
            server.startup_timeout_seconds = http.startup_timeout_seconds;
            server.enabled = !http.disabled;
            replace = http.replace;
            server.url = Some(url.clone());
            for raw in &http.headers {
                let (key, value) = parse_header(raw)?;
                if key.eq_ignore_ascii_case("authorization")
                    && let Some(bearer) = strip_bearer_prefix(&value)
                {
                    if let Some(var) = bearer
                        .strip_prefix("${env:")
                        .and_then(|rest| rest.strip_suffix('}'))
                    {
                        let env_var = env_name("--header Authorization", var)?;
                        if http.bearer_env.replace(env_var).is_some() {
                            bail!(
                                "--bearer-env / Authorization Bearer env is given more than once"
                            );
                        }
                    } else if http.token.replace(bearer.to_owned()).is_some() {
                        bail!("--token / Authorization Bearer token is given more than once");
                    }
                    continue;
                }
                if server.headers.insert(key.clone(), value).is_some() {
                    bail!("--header {key} is given more than once");
                }
            }
            server.token = http
                .token
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_owned);
            server.bearer_token_env = http
                .bearer_env
                .as_deref()
                .map(|value| env_name("--bearer-env", value))
                .transpose()?;
            let wants_oauth = http.oauth
                || http.oauth_client_id.is_some()
                || http.oauth_client_secret_env.is_some()
                || !http.oauth_scopes.is_empty();
            if wants_oauth {
                server.oauth = Some(McpOAuthConfig {
                    client_id: http.oauth_client_id,
                    client_secret_env: http
                        .oauth_client_secret_env
                        .as_deref()
                        .map(|value| env_name("--oauth-client-secret-env", value))
                        .transpose()?,
                    scopes: http.oauth_scopes,
                });
            }
        }
    }

    let path = config::upsert_mcp_server(config_path, name, &server, replace)?;
    println!(
        "{}: {} ({})",
        if replace {
            language.text("已更新", "updated", "更新しました")
        } else {
            language.text("已添加", "added", "追加しました")
        },
        name,
        path.display()
    );
    if server.oauth.is_some() {
        println!(
            "{}",
            language
                .text(
                    "运行 `willdeep mcp login {name}` 完成 OAuth 登录。",
                    "Run `willdeep mcp login {name}` to complete OAuth sign-in.",
                    "`willdeep mcp login {name}` を実行して OAuth ログインを完了してください。",
                )
                .replace("{name}", name)
        );
    }
    if config::mcp_server_uses_env_credentials(&server) {
        println!(
            "{}",
            language.text(
                "配置已刷新，下一轮对话自动生效；若凭据引用的环境变量是启动 runtime 之后才设置的，需要重启 runtime 以继承该变量。",
                "Configuration refreshed and active on the next turn; if a credential environment variable was exported after the runtime started, restart the runtime so it inherits the variable.",
                "設定は更新され次のターンから有効です。資格情報に使う環境変数を runtime 起動後に設定した場合は、変数を引き継ぐため runtime を再起動してください。",
            )
        );
    } else {
        println!(
            "{}",
            language.text(
                "配置已刷新，下一轮对话自动生效，无需重启 runtime；在已打开的 TUI 里可执行 /mcp reload 立刻刷新。",
                "Configuration refreshed and active on the next turn without restarting the runtime; in an open TUI, run /mcp reload to refresh immediately.",
                "設定は更新され、runtime を再起動せずに次のターンから有効になります。開いている TUI では /mcp reload で即座に反映できます。",
            )
        );
    }
    Ok(server)
}

fn remove(config_path: Option<&Path>, name: &str, language: Language) -> Result<()> {
    if config::remove_mcp_server(config_path, name)? {
        println!(
            "{}: {name}",
            language.text("已删除", "removed", "削除しました")
        );
        println!(
            "{}",
            language.text(
                "配置已刷新，下一轮对话不再加载该服务，无需重启 runtime；在已打开的 TUI 里可执行 /mcp reload 立刻刷新。",
                "Configuration refreshed; the server will not be loaded on the next turn without restarting the runtime (in an open TUI, run /mcp reload).",
                "設定を更新しました。runtime を再起動せずに次のターンから除外されます（開いている TUI では /mcp reload を実行）。",
            )
        );
    } else {
        println!(
            "{}: {name}",
            language.text("本来就没有", "nothing to remove", "元からありませんでした")
        );
    }
    Ok(())
}

/// 尽力打开系统浏览器；打不开也不是错——URL 已经打印出来了。
fn open_in_browser(url: &str) -> bool {
    #[cfg(target_os = "macos")]
    let mut command = {
        let mut command = std::process::Command::new("open");
        command.arg(url);
        command
    };
    #[cfg(target_os = "windows")]
    let mut command = {
        let mut command = std::process::Command::new("cmd");
        command.args(["/C", "start", "", url]);
        command
    };
    #[cfg(all(unix, not(target_os = "macos")))]
    let mut command = {
        let mut command = std::process::Command::new("xdg-open");
        command.arg(url);
        command
    };
    command
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch() -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!("willdeep-mcp-add-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&path).unwrap();
        // 加载按配置文件是否存在决定家目录；空文件即可，MCP 不写进它。
        std::fs::write(path.join("config.toml"), b"").unwrap();
        path
    }

    fn add_ok(home: &Path, name: &str, transport: Option<&str>, extra: &[&str]) -> McpServerConfig {
        let mut command_or_url = Vec::new();
        let mut env = Vec::new();
        let mut header = Vec::new();
        let mut token = None;
        let mut bearer_env = None;
        let mut oauth = false;
        let mut rest = extra;
        while let Some((flag, tail)) = rest.split_first() {
            match *flag {
                "--" => {
                    command_or_url.extend(tail.iter().map(|value| (*value).to_owned()));
                    break;
                }
                "-e" => {
                    env.push(tail[0].to_owned());
                    rest = &tail[1..];
                }
                "-H" => {
                    header.push(tail[0].to_owned());
                    rest = &tail[1..];
                }
                "--token" => {
                    token = Some(tail[0]);
                    rest = &tail[1..];
                }
                "--bearer-env" => {
                    bearer_env = Some(tail[0]);
                    rest = &tail[1..];
                }
                "--oauth" => {
                    oauth = true;
                    rest = tail;
                }
                other => panic!("test flag {other} is not wired"),
            }
        }
        add(
            Some(&home.join("config.toml")),
            name,
            transport,
            &env,
            &header,
            token,
            bearer_env,
            oauth,
            None,
            None,
            &[],
            30,
            false,
            &command_or_url,
            Language::En,
        )
        .unwrap();
        let loaded = LoadedConfig::load(Some(&home.join("config.toml"))).unwrap();
        loaded.file.mcp_servers.get(name).unwrap().clone()
    }

    #[test]
    fn stdio_server_round_trips_with_args_and_env() {
        let home = scratch();
        let server = add_ok(
            &home,
            "filesystem",
            None,
            &["-e", "NODE_NO_WARNINGS=1", "--", "npx", "-y", "some-server"],
        );
        assert_eq!(server.command.as_deref(), Some("npx"));
        assert_eq!(server.args, ["-y", "some-server"]);
        assert_eq!(
            server.env.get("NODE_NO_WARNINGS").map(String::as_str),
            Some("1")
        );
        assert!(server.url.is_none());
        assert!(server.enabled);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn http_server_keeps_the_variable_name_not_the_token() {
        let home = scratch();
        let server = add_ok(
            &home,
            "issues",
            Some("http"),
            &[
                "--bearer-env",
                "ISSUES_TOKEN",
                "-H",
                "X-Trace: willdeep",
                "--",
                "https://mcp.example.com/mcp",
            ],
        );
        assert_eq!(server.url.as_deref(), Some("https://mcp.example.com/mcp"));
        assert_eq!(server.bearer_token_env.as_deref(), Some("ISSUES_TOKEN"));
        assert_eq!(
            server.headers.get("X-Trace").map(String::as_str),
            Some("willdeep")
        );
        let written = std::fs::read_to_string(home.join(".mcp/issues.toml")).unwrap();
        assert!(!written.contains("secret-token"), "{written}");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn token_is_written_into_the_server_file_and_excludes_bearer_env() {
        let home = scratch();
        let server = add_ok(
            &home,
            "panel",
            Some("http"),
            &["--token", "paste-me", "--", "https://panel.example.com/mcp"],
        );
        assert_eq!(server.token.as_deref(), Some("paste-me"));
        assert!(server.bearer_token_env.is_none());
        let written = std::fs::read_to_string(home.join(".mcp/panel.toml")).unwrap();
        assert!(written.contains("paste-me"), "{written}");

        let both = add(
            Some(&home.join("config.toml")),
            "panel-both",
            Some("http"),
            &[],
            &[],
            Some("paste-me"),
            Some("PANEL_TOKEN"),
            false,
            None,
            None,
            &[],
            30,
            false,
            &["https://panel.example.com/mcp".to_owned()],
            Language::En,
        )
        .unwrap_err();
        assert!(both.to_string().contains("mutually exclusive"), "{both}");
        assert!(!home.join(".mcp/panel-both.toml").exists());
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn oauth_flag_writes_empty_oauth_table_for_dynamic_registration() {
        let home = scratch();
        let server = add_ok(
            &home,
            "bytebase",
            Some("http"),
            &["--oauth", "--", "http://127.0.0.1:18082/mcp"],
        );
        assert_eq!(server.url.as_deref(), Some("http://127.0.0.1:18082/mcp"));
        let oauth = server.oauth.expect("oauth section should be persisted");
        assert!(oauth.client_id.is_none());
        assert!(oauth.client_secret_env.is_none());
        assert!(oauth.scopes.is_empty());
        let written = std::fs::read_to_string(home.join(".mcp/bytebase.toml")).unwrap();
        assert!(written.contains("[oauth]"), "{written}");

        let stdio_err = add(
            Some(&home.join("config.toml")),
            "local",
            Some("stdio"),
            &[],
            &[],
            None,
            None,
            true,
            None,
            None,
            &[],
            30,
            false,
            &["npx".to_owned()],
            Language::En,
        )
        .unwrap_err();
        assert!(stdio_err.to_string().contains("--oauth"), "{stdio_err}");

        let token_err = add(
            Some(&home.join("config.toml")),
            "conflict",
            Some("http"),
            &[],
            &[],
            Some("paste-me"),
            None,
            true,
            None,
            None,
            &[],
            30,
            false,
            &["http://127.0.0.1:18082/mcp".to_owned()],
            Language::En,
        )
        .unwrap_err();
        assert!(
            token_err.to_string().contains("mutually exclusive"),
            "{token_err}"
        );
        assert!(!home.join(".mcp/conflict.toml").exists());
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn a_bare_url_is_stored_as_http_without_a_transport_flag() {
        let home = scratch();
        let server = add_ok(
            &home,
            "remote",
            None,
            &["--", "https://mcp.example.com/mcp"],
        );
        assert_eq!(server.url.as_deref(), Some("https://mcp.example.com/mcp"));
        assert!(server.command.is_none());
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn an_existing_server_is_refused_instead_of_overwritten() {
        let home = scratch();
        let config = Some(home.join("config.toml"));
        add(
            config.as_deref(),
            "filesystem",
            None,
            &[],
            &[],
            None,
            None,
            false,
            None,
            None,
            &[],
            30,
            false,
            &["npx".to_owned()],
            Language::En,
        )
        .unwrap();
        let error = add(
            config.as_deref(),
            "filesystem",
            None,
            &[],
            &[],
            None,
            None,
            false,
            None,
            None,
            &[],
            30,
            false,
            &["other".to_owned()],
            Language::En,
        )
        .unwrap_err();
        assert!(error.to_string().contains("already exists"), "{error}");
        let loaded = LoadedConfig::load(config.as_deref()).unwrap();
        assert_eq!(
            loaded.file.mcp_servers["filesystem"].command.as_deref(),
            Some("npx")
        );
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn a_plaintext_credential_header_never_reaches_disk() {
        let home = scratch();
        let error = add(
            Some(&home.join("config.toml")),
            "issues",
            Some("http"),
            &[],
            &["X-Api-Key: literal-secret".to_owned()],
            None,
            None,
            false,
            None,
            None,
            &[],
            30,
            false,
            &["https://mcp.example.com/mcp".to_owned()],
            Language::En,
        )
        .unwrap_err();
        assert!(
            error.to_string().contains("looks like a credential"),
            "{error}"
        );
        assert!(!home.join(".mcp/issues.toml").exists());
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn sse_is_rejected_and_points_at_streamable_http() {
        let home = scratch();
        let error = add(
            Some(&home.join("config.toml")),
            "legacy",
            Some("sse"),
            &[],
            &[],
            None,
            None,
            false,
            None,
            None,
            &[],
            30,
            false,
            &["https://mcp.example.com/sse".to_owned()],
            Language::En,
        )
        .unwrap_err();
        assert!(error.to_string().contains("Streamable HTTP"), "{error}");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn remove_deletes_the_file_and_is_quiet_when_absent() {
        let home = scratch();
        let config = home.join("config.toml");
        add(
            Some(&config),
            "filesystem",
            None,
            &[],
            &[],
            None,
            None,
            false,
            None,
            None,
            &[],
            30,
            false,
            &["npx".to_owned()],
            Language::En,
        )
        .unwrap();
        remove(Some(&config), "filesystem", Language::En).unwrap();
        let loaded = LoadedConfig::load(Some(&config)).unwrap();
        assert!(!loaded.file.mcp_servers.contains_key("filesystem"));
        remove(Some(&config), "filesystem", Language::En).unwrap();
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn server_rows_expose_oauth_sign_in_state() {
        let home = scratch();
        let mut servers = BTreeMap::new();
        servers.insert(
            "bytebase".to_owned(),
            McpServerConfig {
                url: Some("http://127.0.0.1:18082/mcp".to_owned()),
                oauth: Some(McpOAuthConfig::default()),
                ..McpServerConfig::default()
            },
        );
        let rows = server_rows(&home, &servers, Language::En);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].name, "bytebase");
        assert!(rows[0].oauth);
        assert!(!rows[0].signed_in);
        assert!(rows[0].auth.contains("oauth"), "{}", rows[0].auth);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn enabling_oauth_preserves_existing_server_fields() {
        let home = scratch();
        let config = home.join("config.toml");
        std::fs::write(&config, "").unwrap();
        let server = McpServerConfig {
            enabled: false,
            startup_timeout_seconds: 42,
            url: Some("https://example.test/mcp".to_owned()),
            headers: BTreeMap::from([("X-Test".to_owned(), "v".to_owned())]),
            ..McpServerConfig::default()
        };
        crate::config::add_mcp_server(Some(&config), "bytebase", &server).unwrap();
        crate::config::enable_mcp_oauth(Some(&config), "bytebase").unwrap();
        let loaded = LoadedConfig::load(Some(&config)).unwrap();
        let updated = &loaded.file.mcp_servers["bytebase"];
        assert!(updated.oauth.is_some());
        assert!(!updated.enabled);
        assert_eq!(updated.startup_timeout_seconds, 42);
        assert_eq!(updated.headers.get("X-Test").map(String::as_str), Some("v"));
        assert_eq!(updated.url.as_deref(), Some("https://example.test/mcp"));
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn http_add_accepts_flags_after_url_and_maps_bearer_authorization_header() {
        use clap::Parser;

        #[derive(Parser)]
        struct Wrapper {
            #[command(subcommand)]
            action: McpAction,
        }

        let home = scratch();
        let config = home.join("config.toml");
        let parsed = Wrapper::try_parse_from([
            "mcp",
            "add",
            "--transport",
            "http",
            "tokenhub",
            "https://hub.example.test/api/v1/mcp",
            "--header",
            "Authorization: Bearer test-token-123",
            "--header",
            "X-Region: cn",
        ])
        .unwrap();
        let McpAction::Add {
            name,
            transport,
            env,
            header,
            token,
            bearer_env,
            oauth,
            oauth_client_id,
            oauth_client_secret_env,
            oauth_scope,
            startup_timeout_seconds,
            disabled,
            replace: _,
            command_or_url,
        } = parsed.action
        else {
            panic!("expected Add");
        };
        add(
            Some(&config),
            &name,
            transport.as_deref(),
            &env,
            &header,
            token.as_deref(),
            bearer_env.as_deref(),
            oauth,
            oauth_client_id.as_deref(),
            oauth_client_secret_env.as_deref(),
            &oauth_scope,
            startup_timeout_seconds,
            disabled,
            &command_or_url,
            Language::En,
        )
        .unwrap();
        let loaded = LoadedConfig::load(Some(&config)).unwrap();
        let server = &loaded.file.mcp_servers["tokenhub"];
        assert_eq!(
            server.url.as_deref(),
            Some("https://hub.example.test/api/v1/mcp")
        );
        assert_eq!(server.token.as_deref(), Some("test-token-123"));
        assert_eq!(
            server.headers.get("X-Region").map(String::as_str),
            Some("cn")
        );
        assert!(!server.headers.contains_key("Authorization"));

        // Also map `${env:VAR}` bearer Authorization headers to `bearer_token_env`.
        add(
            Some(&config),
            "envhub",
            None,
            &[],
            &[],
            None,
            None,
            false,
            None,
            None,
            &[],
            30,
            false,
            &[
                "https://hub.example.test/api/v1/mcp".to_owned(),
                "-H".to_owned(),
                "Authorization: Bearer ${env:TOKENHUB_KEY}".to_owned(),
            ],
            Language::En,
        )
        .unwrap();
        let loaded = LoadedConfig::load(Some(&config)).unwrap();
        let env_server = &loaded.file.mcp_servers["envhub"];
        assert_eq!(env_server.bearer_token_env.as_deref(), Some("TOKENHUB_KEY"));
        assert!(env_server.token.is_none());
        assert!(config::mcp_server_uses_env_credentials(env_server));
        assert!(!config::mcp_server_uses_env_credentials(server));

        // `--replace` updates an existing server in place.
        add_with_replace(
            Some(&config),
            "tokenhub",
            Some("http"),
            &[],
            &[],
            None,
            None,
            false,
            None,
            None,
            &[],
            30,
            false,
            true,
            &[
                "https://hub.example.test/api/v2/mcp".to_owned(),
                "--header".to_owned(),
                "Authorization: Bearer updated-token".to_owned(),
            ],
            Language::En,
        )
        .unwrap();
        let reloaded = LoadedConfig::load(Some(&config)).unwrap();
        let updated = &reloaded.file.mcp_servers["tokenhub"];
        assert_eq!(
            updated.url.as_deref(),
            Some("https://hub.example.test/api/v2/mcp")
        );
        assert_eq!(updated.token.as_deref(), Some("updated-token"));
        let _ = std::fs::remove_dir_all(&home);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn probe_server_discovers_tools_immediately() {
        let home = scratch();
        let script = r#"while IFS= read -r line; do
  case "$line" in
    *'"method":"initialize"'*)
      printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-06-18","capabilities":{},"serverInfo":{"name":"demo","version":"1"}}}'
      ;;
    *'"method":"tools/list"'*)
      printf '%s\n' '{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"echo","description":"Echo","inputSchema":{"type":"object"}}]}}'
      ;;
  esac
done"#;
        let server = McpServerConfig {
            command: Some("/bin/sh".to_owned()),
            args: vec!["-c".to_owned(), script.to_owned()],
            startup_timeout_seconds: 5,
            ..McpServerConfig::default()
        };
        let outcome = probe_server(&home, "demo", &server, Language::En).await;
        assert!(outcome.ok, "{outcome:?}");
        assert_eq!(outcome.tool_count, 1);
        assert_eq!(outcome.tools, vec!["mcp__demo__echo".to_owned()]);
        let _ = std::fs::remove_dir_all(&home);
    }
}
