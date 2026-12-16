//! `/mcp`、`/mcp reload` 与 `/mcp oauth <name>`：列出、热刷新 MCP 服务并在后台完成 OAuth 授权。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use tokio::sync::mpsc;

use super::{App, UiMessage};
use crate::i18n::Language;
use crate::mcp_cmd::{oauth_login, server_rows};

pub(super) enum McpCommand {
    Open,
    Reload,
    Oauth(String),
}

/// Parse `/mcp [reload|refresh|oauth <name>]`. `None` means the prompt is not an `/mcp`
/// command at all; `Some(Err(usage))` means it is, but the arguments are wrong.
pub(super) fn parse(prompt: &str) -> Option<Result<McpCommand, String>> {
    let value = prompt.trim();
    if value != "/mcp" && !value.starts_with("/mcp ") {
        return None;
    }
    let argument = value.strip_prefix("/mcp").unwrap_or_default().trim();
    if argument.is_empty() {
        return Some(Ok(McpCommand::Open));
    }
    let mut parts = argument.split_whitespace();
    match parts.next() {
        Some("reload" | "refresh") if parts.next().is_none() => Some(Ok(McpCommand::Reload)),
        Some("reload" | "refresh") => Some(Err("usage: /mcp reload".to_owned())),
        Some("oauth") => match parts.next() {
            Some(name) if parts.next().is_none() => Some(Ok(McpCommand::Oauth(name.to_owned()))),
            _ => Some(Err("usage: /mcp oauth <name>".to_owned())),
        },
        Some(other) => Some(Err(format!(
            "usage: /mcp [reload|oauth <name>] (got `{other}`)"
        ))),
        None => Some(Ok(McpCommand::Open)),
    }
}

pub(super) fn open(app: &mut App, home: &Path, config_path: Option<&Path>, language: Language) {
    match crate::LoadedConfig::load(config_path) {
        Ok(loaded) => {
            let rows = server_rows(home, &loaded.file.mcp_servers, language);
            if rows.is_empty() {
                app.append_transcript(format!(
                    "System: {}",
                    language.text(
                        "没有 MCP 服务（$WILLDEEP_HOME/.mcp/<name>.toml）。",
                        "No MCP servers configured ($WILLDEEP_HOME/.mcp/<name>.toml).",
                        "MCP サーバーは設定されていません（$WILLDEEP_HOME/.mcp/<name>.toml）。"
                    )
                ));
            } else {
                app.open_mcp_picker(rows);
            }
        }
        Err(error) => app.append_transcript(format!(
            "Error: {}: {error}",
            language.text(
                "读取 MCP 配置失败",
                "could not read the MCP configuration",
                "MCP 設定を読み込めませんでした"
            )
        )),
    }
}

/// 在后台热刷新当前 TUI 持有的 `McpRegistry`（含本地工具表与上下文统计）。
pub(super) fn reload(
    app: &mut App,
    mcp: Arc<willdeep_core::McpRegistry>,
    home: PathBuf,
    config_path: Option<PathBuf>,
    language: Language,
    ui: mpsc::UnboundedSender<UiMessage>,
    session_id: uuid::Uuid,
) {
    app.append_transcript(format!(
        "System: {}",
        language.text(
            "正在刷新 MCP 服务…",
            "Refreshing MCP servers…",
            "MCP サーバーを更新しています…",
        )
    ));
    tokio::spawn(async move {
        let message = reload_registry(
            &mcp,
            &home,
            config_path.as_deref(),
            language,
            &ui,
            session_id,
        )
        .await;
        let _ = ui.send(UiMessage::ExtensionCommandResult {
            session_id,
            message,
        });
    });
}

async fn reload_registry(
    mcp: &willdeep_core::McpRegistry,
    home: &Path,
    config_path: Option<&Path>,
    language: Language,
    ui: &mpsc::UnboundedSender<UiMessage>,
    session_id: uuid::Uuid,
) -> String {
    let loaded = match crate::LoadedConfig::load(config_path) {
        Ok(loaded) => {
            crate::config::refresh_runtime_config_cache(config_path);
            loaded
        }
        Err(error) => {
            return format!(
                "Error: {}: {error}",
                language.text(
                    "读取 MCP 配置失败",
                    "could not read the MCP configuration",
                    "MCP 設定を読み込めませんでした"
                )
            );
        }
    };
    let mut warnings = Vec::new();
    mcp.reload_in(Some(home), &loaded.file.mcp_servers, |kind, name, error| {
        warnings.push(super::mcp_startup_notice(language, kind, name, error));
    })
    .await;
    for warning in warnings {
        let _ = ui.send(UiMessage::ExtensionCommandResult {
            session_id,
            message: format!("System: {warning}"),
        });
    }
    let connected = mcp.server_names().len();
    let tools = mcp.definitions().len();
    format!(
        "System: {}",
        language
            .text(
                "✔ MCP 已刷新：已连接 {servers} 个服务，共 {tools} 个可用工具。",
                "✔ MCP refreshed: {servers} server(s) connected, {tools} tool(s) available.",
                "✔ MCP を更新しました：{servers} 件のサーバーに接続、利用可能なツール {tools} 件。",
            )
            .replace("{servers}", &connected.to_string())
            .replace("{tools}", &tools.to_string())
    )
}

/// Start OAuth in the background; progress and the final result flow back
/// through the same Runtime-result channel as `/daemon`.
#[allow(clippy::too_many_arguments)]
pub(super) fn authorize(
    app: &mut App,
    mcp: Arc<willdeep_core::McpRegistry>,
    name: String,
    home: PathBuf,
    config_path: Option<PathBuf>,
    language: Language,
    ui: mpsc::UnboundedSender<UiMessage>,
    session_id: uuid::Uuid,
) {
    app.append_transcript(format!(
        "System: {}",
        language.pick(
            format!("正在为 {name} 打开 OAuth 授权…"),
            format!("Opening OAuth authorization for {name}…"),
            format!("{name} の OAuth 認証を開いています…"),
        )
    ));
    tokio::spawn(async move {
        let progress_ui = ui.clone();
        let report = move |line: &str| {
            let _ = progress_ui.send(UiMessage::ExtensionCommandResult {
                session_id,
                message: format!("System: {line}"),
            });
        };
        let result = oauth_login(&home, config_path.as_deref(), &name, language, &report).await;
        let message = match result {
            Ok(()) => {
                let refreshed = reload_registry(
                    &mcp,
                    &home,
                    config_path.as_deref(),
                    language,
                    &ui,
                    session_id,
                )
                .await;
                let _ = ui.send(UiMessage::ExtensionCommandResult {
                    session_id,
                    message: refreshed,
                });
                format!(
                    "System: {}",
                    language.pick(
                        format!("✔ {name} 授权完成，已自动刷新 MCP，可以继续使用。"),
                        format!("✔ {name} is authorized and MCP refreshed; you can continue."),
                        format!("✔ {name} の認証が完了し、MCP を更新しました。"),
                    )
                )
            }
            Err(error) => format!(
                "Error: {}: {name}: {error}",
                language.text(
                    "MCP 授权失败",
                    "MCP authorization failed",
                    "MCP 認証に失敗しました"
                )
            ),
        };
        let _ = ui.send(UiMessage::ExtensionCommandResult {
            session_id,
            message,
        });
    });
}

/// Ctrl+O in the picker: add `[oauth]` to a remote HTTP server that did not
/// declare it, then run the same authorization flow as Enter.
#[allow(clippy::too_many_arguments)]
pub(super) fn enable_oauth_and_authorize(
    app: &mut App,
    mcp: Arc<willdeep_core::McpRegistry>,
    name: String,
    home: PathBuf,
    config_path: Option<PathBuf>,
    language: Language,
    ui: mpsc::UnboundedSender<UiMessage>,
    session_id: uuid::Uuid,
) {
    match crate::config::enable_mcp_oauth(config_path.as_deref(), &name) {
        Ok(_) => {
            app.append_transcript(format!(
                "System: {}",
                language.pick(
                    format!("已为 {name} 启用 OAuth，开始授权…"),
                    format!("Enabled OAuth for {name}; starting authorization…"),
                    format!("{name} の OAuth を有効化しました。認証を開始します…"),
                )
            ));
            authorize(app, mcp, name, home, config_path, language, ui, session_id);
        }
        Err(error) => app.append_transcript(format!(
            "Error: {}: {name}: {error}",
            language.text(
                "启用 MCP OAuth 失败",
                "Could not enable OAuth for the MCP server",
                "MCP の OAuth を有効化できませんでした"
            )
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_open_reload_and_oauth_forms() {
        assert!(matches!(parse("/mcp"), Some(Ok(McpCommand::Open))));
        assert!(matches!(parse("/mcp reload"), Some(Ok(McpCommand::Reload))));
        assert!(matches!(
            parse("/mcp refresh"),
            Some(Ok(McpCommand::Reload))
        ));
        assert!(matches!(parse("/mcp reload extra"), Some(Err(_))));
        match parse("/mcp oauth bytebase") {
            Some(Ok(McpCommand::Oauth(name))) => assert_eq!(name, "bytebase"),
            _ => panic!("expected /mcp oauth"),
        }
        assert!(matches!(parse("/mcp oauth"), Some(Err(_))));
        assert!(matches!(parse("/mcp oauth a b"), Some(Err(_))));
        assert!(matches!(parse("/mcp other"), Some(Err(_))));
        assert!(parse("/model").is_none());
        assert!(parse("/mcpx").is_none());
    }

    #[test]
    fn mcp_is_recognized_as_a_slash_command() {
        assert!(super::super::command_catalog::is_command("/mcp"));
        assert!(super::super::command_catalog::is_command("/mcp oauth docs"));
    }
}
