//! 插件宿主的 Web 面：快照 API、命令派发、页面与资源服务。
//!
//! 与 macOS 宿主的分工完全一致，只是渲染面换成了浏览器：
//!
//! - 页面跑在 `sandbox="allow-scripts"` 的 iframe 里（opaque origin），
//!   拿不到父页面的 DOM / cookie / localStorage。
//! - 页面到宿主只有 postMessage 一条路，父页面再代理到这里的 API。
//! - CSP 的 `connect-src 'none'` 挡掉 fetch / XHR / WebSocket，
//!   所以插件页面自己**够不着**这些接口——它只能请父窗口代劳。
//!
//! CSP 里不用 `'self'`：sandbox 出来的文档是 opaque origin，`'self'` 在那里
//! 不匹配任何东西，脚本会连自己的 js 都加载不了。改用请求 Host 推出来的
//! 显式 origin，效果一样而且真的生效。

use std::collections::BTreeMap;
use std::path::{Path as FsPath, PathBuf};
use std::sync::Arc;

use axum::Json;
use axum::Router;
use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::{Mutex, OnceCell};
use willdeep_core::plugin::{
    ApprovalGap, CommandOutcome, HostError, PluginHost, PluginPermission, qualified_destination,
    registry::PluginApprovalReview,
};
use willdeep_core::{Message, build_provider};

/// 插件自己的浏览器存储上限。游戏最高分、界面偏好这类东西，
/// 256 KiB 绰绰有余；再大就该走插件自己的 MCP 服务落盘。
const MAX_STORAGE_BYTES: usize = 256 * 1024;
/// `ai.complete` 的硬上限，与 macOS 宿主同值。页面报什么都夹到这里面。
const MAX_AI_MESSAGES: usize = 24;
const MAX_AI_CHARS: usize = 32_000;
/// Long-form production has a separate grant, byte limit and cumulative meter.
const MAX_PRODUCTION_AI_CHARS: usize = 64_000;
const MAX_AI_OUTPUT_TOKENS: u32 = 4_096;

const BRIDGE_SCRIPT: &str = include_str!("plugin_bridge.js");

pub(crate) mod desktop_assets;
mod installer;
mod magpie_catalog;

pub(crate) struct PluginWebState {
    desktop_assets: Option<desktop_assets::DesktopAssets>,
    /// 惰性插件宿主。Web 启动时不再抢在 `TcpListener::bind` 之前安装内置插件、
    /// 扫描插件包或启动网关；这些工作在首个真正用到插件的请求里由
    /// [`Self::host`] 一次性完成，`/health` 因此可以先随服务可达。
    host: OnceCell<Arc<PluginHost>>,
    pub config_path: PathBuf,
    pub home: PathBuf,
    /// 与聊天端**同一份**工作区白名单（同一个 Arc，不是副本）。
    /// `window.willdeep.fs.*` 与 `process.run` 的边界就是它。
    pub workspaces: Arc<std::sync::RwLock<Vec<PathBuf>>>,
    storage_lock: Mutex<()>,
    local_management: bool,
    package_change: Mutex<()>,
    /// 在跑的 `ai.complete`，按页面给的 streamID 索引。没传 streamID 的
    /// 请求停不了——页面手上没有别的把手，这一点与 macOS 宿主一致。
    ai_streams: Mutex<BTreeMap<String, tokio::sync::oneshot::Sender<()>>>,
    /// 插件 MCP 网关。启用、停用、卸载后重写它的发现文件。
    ///
    /// 与宿主在同一次惰性初始化里填充：`Some` 是起来的网关，`None` 是本进程
    /// 没有网关（起不来不影响 Web 本身）。外层的 `OnceCell` 用来区分「还没
    /// 试过」和「试过但起不来」，避免每次请求都重试一个注定失败的服务。
    gateway: OnceCell<Option<Arc<crate::plugin_gateway::PluginGateway>>>,
}

impl PluginWebState {
    /// 已经拿到宿主的调用方（单元测试、旧入口）使用。宿主直接放进 OnceCell，
    /// [`Self::host`] 不会再触发发现、安装或网关启动。
    #[cfg(test)]
    pub fn new(
        host: Arc<PluginHost>,
        config_path: PathBuf,
        home: PathBuf,
        workspaces: Arc<std::sync::RwLock<Vec<PathBuf>>>,
    ) -> Self {
        let cell = OnceCell::new();
        let _ = cell.set(host);
        Self::with_host_cell(cell, config_path, home, workspaces, false, true)
    }

    #[cfg(test)]
    pub(crate) fn with_desktop_assets(mut self) -> Self {
        self.desktop_assets = Some(desktop_assets::DesktopAssets::default());
        self
    }

    /// Web 启动路径：构造时**不做**任何插件工作。端口可以先绑、`/health`
    /// 可以先答；内置插件安装、包发现与网关启动都推迟到首个插件请求。
    pub(crate) fn lazy(
        config_path: PathBuf,
        home: PathBuf,
        workspaces: Arc<std::sync::RwLock<Vec<PathBuf>>>,
        desktop_mode: bool,
        local_management: bool,
    ) -> Self {
        Self::with_host_cell(
            OnceCell::new(),
            config_path,
            home,
            workspaces,
            desktop_mode,
            local_management,
        )
    }

    fn with_host_cell(
        host: OnceCell<Arc<PluginHost>>,
        config_path: PathBuf,
        home: PathBuf,
        workspaces: Arc<std::sync::RwLock<Vec<PathBuf>>>,
        desktop_mode: bool,
        local_management: bool,
    ) -> Self {
        Self {
            desktop_assets: desktop_mode.then(desktop_assets::DesktopAssets::default),
            host,
            config_path,
            home,
            workspaces,
            storage_lock: Mutex::new(()),
            local_management,
            package_change: Mutex::new(()),
            ai_streams: Mutex::new(BTreeMap::new()),
            gateway: OnceCell::new(),
        }
    }

    /// 插件宿主的惰性访问器。第一次调用依次完成：
    /// 1. 安装随包分发的 favorites、video-studio 和用量统计插件；
    /// 2. `PluginHost::discover_live` 扫描共享、草案与 Codex 缓存；
    /// 3. 启动插件 MCP 网关。
    ///
    /// `OnceCell::get_or_try_init` 保证同一时刻只有一个任务执行初始化，其余
    /// 请求等待同一个结果；**初始化失败不会缓存**，下一次请求会重试——这既
    /// 保留了原先「插件不可用不至于拖垮整个 Web」的可恢复性，又把失败从
    /// 静默缺失路由改成明确的 500 错误。
    pub(crate) async fn host(&self) -> Result<Arc<PluginHost>, PluginWebError> {
        self.host
            .get_or_try_init(|| async {
                crate::favorites_plugin::ensure_installed(&self.home)
                    .await
                    .map_err(|error| {
                        PluginWebError::Internal(format!(
                            "favorites plugin installation failed: {error}"
                        ))
                    })?;
                crate::video_studio_plugin::ensure_installed(&self.home)
                    .await
                    .map_err(|error| {
                        PluginWebError::Internal(format!(
                            "video studio plugin installation failed: {error}"
                        ))
                    })?;
                crate::builtin_plugins::ensure_web_packages_installed(&self.home);
                let host = PluginHost::discover_live(&self.home).map_err(|error| {
                    PluginWebError::Internal(format!("plugin host unavailable: {error}"))
                })?;
                let host = Arc::new(host);
                host.set_config_path(self.config_path.clone());
                // 插件 MCP 进程可以反向请求出图、问模型；凭据留在宿主。
                host.set_host_requests(Arc::new(crate::plugin_host_requests::HostRequests::new(
                    self.home.clone(),
                    self.config_path.clone(),
                    self.workspaces.clone(),
                )));
                // 插件 MCP 网关：只绑 127.0.0.1，端口与 token 持久化在发现文件里。
                // 起不来不影响 Web 本身。
                let gateway =
                    match crate::plugin_gateway::PluginGateway::start(&self.home, host.clone())
                        .await
                    {
                        Ok(gateway) => {
                            println!(
                                "Plugin MCP gateway: {} ({})",
                                gateway.url(),
                                willdeep_core::plugin::gateway::discovery_path(&self.home)
                                    .display()
                            );
                            Some(Arc::new(gateway))
                        }
                        Err(error) => {
                            eprintln!("warning: plugin MCP gateway unavailable: {error}");
                            None
                        }
                    };
                let _ = self.gateway.set(gateway);
                Ok(host)
            })
            .await
            .cloned()
    }

    /// 惰性网关访问器：先确保宿主已完成初始化（网关就在那一步里启动），
    /// 再取句柄。`Ok(None)` 表示本进程没有可用的网关，与原先
    /// `with_gateway(None)` 的语义一致。
    pub(crate) async fn gateway(
        &self,
    ) -> Result<Option<Arc<crate::plugin_gateway::PluginGateway>>, PluginWebError> {
        self.host().await?;
        Ok(self.gateway.get().cloned().flatten())
    }

    /// 插件集合变了：重写网关发现文件里的 `servers`。失败只记一行，不影响本次操作。
    async fn publish_gateway(&self) {
        let gateway = match self.gateway().await {
            Ok(gateway) => gateway,
            Err(error) => {
                eprintln!("warning: plugin_gateway_publish_failed error={error}");
                return;
            }
        };
        if let Some(gateway) = gateway
            && let Err(error) = gateway.publish().await
        {
            eprintln!("warning: plugin_gateway_publish_failed error={error}");
        }
    }
}

pub(crate) fn router(state: Arc<PluginWebState>) -> Router {
    Router::new()
        .route("/api/plugins", get(list_plugins))
        .route("/api/plugins/install/zip", post(installer::zip_upload))
        .route(
            "/api/plugins/install/github",
            post(installer::github_install),
        )
        .route("/api/plugins/{plugin}/approve", post(approve_plugin))
        .route("/api/plugins/{plugin}/enabled", post(set_plugin_enabled))
        .route("/api/plugins/{plugin}/pin", post(pin_plugin))
        .route("/api/plugins/{plugin}/rail", post(set_plugin_rail))
        .route("/api/plugins/{plugin}", delete(uninstall_plugin))
        .route(
            "/api/plugins/{plugin}/settings/{key}",
            post(update_plugin_setting),
        )
        .route(
            "/api/plugins/{plugin}/sidebars/{sidebar}",
            get(sidebar_document),
        )
        .route(
            "/api/plugins/{plugin}/commands/{command}",
            post(execute_command),
        )
        .route("/api/plugins/{plugin}/mcp/call", post(call_plugin_tool))
        .route(
            "/api/plugins/{plugin}/mcp/refresh-tools",
            post(refresh_plugin_tools),
        )
        .route(
            "/api/plugins/{plugin}/mcp/resource",
            post(read_plugin_resource),
        )
        .route("/api/plugins/{plugin}/ai/providers", get(ai_providers))
        .route("/api/plugins/{plugin}/ai/complete", post(ai_complete))
        .route("/api/plugins/{plugin}/ai/cancel", post(ai_cancel))
        .route(
            "/api/plugins/{plugin}/ai/image",
            post(crate::plugin_capabilities::ai_generate_image),
        )
        .route(
            "/api/plugins/{plugin}/skills",
            get(crate::plugin_capabilities::skills_list),
        )
        .route(
            "/api/plugins/{plugin}/fs/{action}",
            post(crate::plugin_capabilities::fs_endpoint),
        )
        .route(
            "/api/plugins/{plugin}/process/run",
            post(crate::plugin_capabilities::process_run),
        )
        .route(
            "/api/plugins/{plugin}/net/fetch",
            post(crate::plugin_capabilities::net_fetch),
        )
        .route(
            "/api/plugins/{plugin}/host/{action}",
            post(crate::plugin_capabilities::host_action),
        )
        .route(
            "/api/plugins/{plugin}/storage",
            get(read_plugin_storage)
                .post(write_plugin_storage)
                .delete(clear_plugin_storage),
        )
        .route("/api/plugins/{plugin}/files", post(upload_plugin_file))
        .route("/plugin-media/{plugin}/{file}", get(serve_plugin_media))
        .route(
            "/plugin-production/{workflow}/{selector}",
            get(production_delivery::serve),
        )
        .route("/plugin-page/{plugin}/{page}", get(serve_plugin_page))
        .route("/plugin-host/{plugin}/{*path}", get(serve_plugin_asset))
        .with_state(state)
}

// ---------------------------------------------------------------- 快照

#[derive(Serialize)]
struct PluginDestinationView {
    id: String,
    qualified_id: String,
    title: String,
    icon: Option<String>,
    main_page: String,
    page_runtime: String,
    /// localWeb 页面的 iframe 地址；mcpApp / declarative 页面为 None。
    page_url: Option<String>,
    /// mcpApp 页面所属的 MCP 服务。页面的 `tools/call` 与 `resources/read`
    /// 只能落到这一个服务上，不接受页面自报的服务名。
    page_server: Option<String>,
    sidebar: Option<PluginSidebarView>,
    toolbar_commands: Vec<PluginCommandView>,
    default_pinned: bool,
    pinned_order: Option<u32>,
    /// 用户是否要它出现在左栏。`None` 是没表过态，前端按 `default_pinned` 处理。
    show_in_rail: Option<bool>,
}

#[derive(Serialize)]
struct PluginSidebarView {
    id: String,
    mode: String,
}

#[derive(Serialize)]
struct PluginCommandView {
    id: String,
    title: String,
    icon: Option<String>,
    handler: String,
}

#[derive(Serialize)]
struct PluginSettingView {
    id: String,
    #[serde(rename = "type")]
    setting_type: String,
    title: String,
    description: Option<String>,
    default_value: Option<String>,
    options: Vec<String>,
    /// Localized labels are for display only. The MCP server expects manifest keys.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    option_values: Vec<String>,
    /// secret 类型永远不回显当前值，只说有没有设过。
    value: Option<String>,
    configured: bool,
}

#[derive(Serialize)]
struct PluginView {
    builtin: bool,
    overrides_builtin: bool,
    id: String,
    name: String,
    version: String,
    description: Option<String>,
    source: String,
    enabled: bool,
    approval_gap: Option<ApprovalGapView>,
    permissions: Vec<String>,
    /// 没有 WillDeep 清单的 Codex 兼容包：按 mcp.json 推断出来的权限。
    inferred_permissions: Vec<String>,
    mcp_servers: Vec<String>,
    destinations: Vec<PluginDestinationView>,
    commands: Vec<PluginCommandView>,
    menus: BTreeMap<String, Vec<String>>,
    settings: Vec<PluginSettingView>,
    /// 本宿主还不认识的清单词汇（`permission:x` / `hostAction:y` / `menu:z`）。
    /// 与 macOS 宿主同形：包照装，界面标明这几条本宿主不支持。
    unsupported: Vec<String>,
    /// 要由浏览器弹文件框、而不是让 MCP 服务弹原生框的命令。
    file_pickers: Vec<FilePickerView>,
    /// 内容指纹。从没批准过的包这里是空的——算它要读遍包内容，而那一步
    /// 属于「点批准」的时候，不属于「列个清单」的时候。
    #[serde(skip_serializing_if = "Option::is_none")]
    digest: Option<String>,
}

/// 一条由浏览器选文件的命令。`accept` 直接给 `<input type=file>` 用，
/// `max_bytes` 让页面在上传前就拦下超大文件——服务端照样逐字节核。
#[derive(Serialize)]
struct FilePickerView {
    command: String,
    accept: String,
    max_bytes: u64,
}

impl FilePickerView {
    fn new(command: &str, picker: &FilePickerTool) -> Self {
        Self {
            command: command.to_owned(),
            accept: picker
                .extensions
                .iter()
                .map(|extension| format!(".{extension}"))
                .collect::<Vec<_>>()
                .join(","),
            max_bytes: picker.max_bytes,
        }
    }
}

#[derive(Serialize)]
struct ApprovalGapView {
    reason: &'static str,
    detail: Option<String>,
}

#[derive(Serialize)]
struct PluginFailureView {
    path: String,
    reason: String,
}

#[derive(Serialize)]
struct PluginsResponse {
    install_available: bool,
    plugins: Vec<PluginView>,
    failures: Vec<PluginFailureView>,
}

#[derive(Deserialize)]
struct LocaleQuery {
    #[serde(default)]
    locale: Option<String>,
    #[serde(default)]
    review: bool,
}

fn gap_view(gap: ApprovalGap) -> ApprovalGapView {
    let detail = match &gap {
        ApprovalGap::VersionChanged { approved } => Some(approved.clone()),
        ApprovalGap::SourceChanged { approved } => Some(approved.clone()),
        ApprovalGap::NewPermissions(added) => Some(added.join(", ")),
        _ => None,
    };
    ApprovalGapView {
        reason: gap.as_str(),
        detail,
    }
}

async fn list_plugins(
    State(state): State<Arc<PluginWebState>>,
    Query(query): Query<LocaleQuery>,
    headers: HeaderMap,
) -> Result<Json<PluginsResponse>, PluginWebError> {
    let host = state.host().await?;
    let install_available =
        state.local_management && crate::credential_api::same_origin_loopback(&headers, false);
    tokio::task::spawn_blocking(move || plugin_views(&host, query))
        .await
        .map_err(|error| PluginWebError::Internal(format!("plugin listing failed: {error}")))?
        .map(|mut response| {
            response.install_available = install_available;
            Json(response)
        })
}

fn plugin_views(host: &PluginHost, query: LocaleQuery) -> Result<PluginsResponse, PluginWebError> {
    let locale = query.locale.as_deref().unwrap_or("en");
    let registry = host.registry_snapshot().map_err(HostError::from)?;
    let (packages, failures) = if query.review {
        host.packages_for_review()
    } else {
        (host.packages(), host.failures())
    };
    let mut plugins = Vec::new();
    for package in packages {
        let plugin_state = registry.state(&package.id);
        let (gap, digest) = if query.review {
            match package.digest_with_contents(|_, _| {}) {
                Ok(digest) => (
                    registry.reviewed_approval_gap(&package, &digest),
                    Some(digest),
                ),
                Err(error) => {
                    eprintln!(
                        "warning: plugin_review_unavailable plugin={} error={error}",
                        package.id
                    );
                    (Ok(Some(ApprovalGap::DigestChanged)), None)
                }
            }
        } else {
            let gap = registry.approval_gap_preview(&package);
            let digest = if matches!(&gap, Ok(None)) {
                package.cached_digest().ok()
            } else {
                None
            };
            (gap, digest)
        };
        let gap = gap.map_err(HostError::from)?;
        let enabled = plugin_state.is_some_and(|state| state.enabled);
        let manifest = package.manifest.as_ref();

        let commands: Vec<PluginCommandView> = manifest
            .map(|manifest| {
                manifest
                    .commands
                    .iter()
                    .map(|command| PluginCommandView {
                        id: command.id.clone(),
                        title: package.localized(&command.title_key, locale),
                        icon: command.icon.clone(),
                        handler: match &command.handler {
                            willdeep_core::plugin::CommandHandler::Host { .. } => "host".into(),
                            willdeep_core::plugin::CommandHandler::McpTool { .. } => {
                                "mcpTool".into()
                            }
                            willdeep_core::plugin::CommandHandler::Navigate { .. } => {
                                "navigate".into()
                            }
                            // 另一侧宿主才有的处理方式：命令照列，前端据此
                            // 置灰，而不是让用户点一个永远没反应的菜单项。
                            willdeep_core::plugin::CommandHandler::Unsupported { .. } => {
                                "unsupported".into()
                            }
                        },
                    })
                    .collect()
            })
            .unwrap_or_default();

        let mut destinations = Vec::new();
        for destination in manifest
            .map(|item| item.destinations.as_slice())
            .unwrap_or(&[])
        {
            let page = manifest.and_then(|manifest| manifest.page(&destination.main_page));
            let runtime = page
                .map(|page| page.runtime.as_str().to_owned())
                .unwrap_or_else(|| "unknown".to_owned());
            let page_url = page.and_then(|page| {
                let entry = package_url_path(page.entry_path.as_deref()?)?;
                let entry = entry
                    .split('/')
                    .map(urlencoding)
                    .collect::<Vec<_>>()
                    .join("/");
                Some(format!("/plugin-host/{}/{entry}", urlencoding(&package.id)))
            });
            let sidebar = destination
                .companion_sidebar
                .as_ref()
                .and_then(|id| manifest.and_then(|manifest| manifest.sidebar(id)))
                .map(|sidebar| PluginSidebarView {
                    id: sidebar.id.clone(),
                    mode: sidebar.mode.as_str().to_owned(),
                });
            destinations.push(PluginDestinationView {
                id: destination.id.clone(),
                qualified_id: qualified_destination(&package.id, &destination.id),
                title: package.localized(&destination.title_key, locale),
                icon: destination.icon.clone(),
                main_page: destination.main_page.clone(),
                page_runtime: runtime,
                page_url,
                page_server: page.and_then(|page| page.server.clone()),
                sidebar,
                toolbar_commands: destination
                    .toolbar_command_ids
                    .iter()
                    .filter_map(|id| commands.iter().find(|command| &command.id == id))
                    .map(|command| PluginCommandView {
                        id: command.id.clone(),
                        title: command.title.clone(),
                        icon: command.icon.clone(),
                        handler: command.handler.clone(),
                    })
                    .collect(),
                default_pinned: destination.default_pinned,
                pinned_order: plugin_state.and_then(|state| state.pinned_order),
                show_in_rail: plugin_state.and_then(|state| state.show_in_rail),
            });
        }

        let settings = manifest
            .map(|manifest| {
                manifest
                    .settings
                    .iter()
                    .map(|setting| {
                        let stored = plugin_state
                            .and_then(|state| state.settings.get(&setting.id))
                            .cloned();
                        let is_secret = registry.setting_is_secret(&package, &setting.id);
                        PluginSettingView {
                            id: setting.id.clone(),
                            setting_type: if is_secret {
                                willdeep_core::plugin::SettingType::Secret
                            } else {
                                setting.setting_type
                            }
                            .as_str()
                            .to_owned(),
                            title: package.localized(&setting.title_key, locale),
                            description: setting
                                .description_key
                                .as_ref()
                                .map(|key| package.localized(key, locale)),
                            default_value: setting.default_value.clone(),
                            options: setting
                                .options
                                .iter()
                                .map(|key| package.localized(key, locale))
                                .collect(),
                            option_values: setting.options.clone(),
                            configured: stored.is_some(),
                            // secret 不回显：一个能被 GET 回来的密钥等于没存过。
                            value: if is_secret { None } else { stored },
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();

        let builtin = installer::builtin_version(&package.id).is_some();
        plugins.push(PluginView {
            builtin,
            overrides_builtin: builtin && installer::is_override(&package),
            id: package.id.clone(),
            name: package.display_name(),
            version: package.version.clone(),
            description: package
                .codex
                .short_description
                .clone()
                .or_else(|| package.codex.description.clone()),
            source: package.source.as_str().to_owned(),
            enabled,
            approval_gap: gap.map(gap_view),
            permissions: manifest
                .map(|manifest| {
                    manifest
                        .permissions
                        .iter()
                        .map(|item| item.as_str().to_owned())
                        .collect()
                })
                .unwrap_or_default(),
            inferred_permissions: willdeep_core::plugin::registry::inferred_permissions(&package)
                .into_iter()
                .map(|item| item.as_str().to_owned())
                .collect(),
            mcp_servers: package.mcp_servers.keys().cloned().collect(),
            destinations,
            commands,
            menus: manifest
                .map(|manifest| {
                    manifest
                        .menus
                        .iter()
                        .map(|(location, ids)| (location.as_str().to_owned(), ids.clone()))
                        .collect()
                })
                .unwrap_or_default(),
            settings,
            unsupported: manifest
                .map(|manifest| {
                    manifest
                        .unsupported
                        .iter()
                        .map(str::to_owned)
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default(),
            file_pickers: manifest
                .map(|manifest| {
                    manifest
                        .commands
                        .iter()
                        .filter_map(|command| match &command.handler {
                            willdeep_core::plugin::CommandHandler::McpTool { server, tool } => {
                                file_picker(&package.id, server, tool)
                                    .map(|picker| FilePickerView::new(&command.id, picker))
                            }
                            _ => None,
                        })
                        .collect()
                })
                .unwrap_or_default(),
            digest,
        });
    }
    Ok(PluginsResponse {
        install_available: false,
        plugins,
        failures: failures
            .into_iter()
            .map(|failure| PluginFailureView {
                path: failure.path.display().to_string(),
                reason: failure.reason,
            })
            .collect(),
    })
}

// ---------------------------------------------------------------- 生命周期

#[derive(Deserialize)]
struct EnabledRequest {
    enabled: bool,
}

#[derive(Serialize)]
struct EnabledResponse {
    enabled: bool,
    approval_gap: Option<ApprovalGapView>,
}

async fn approve_plugin(
    State(state): State<Arc<PluginWebState>>,
    Path(plugin): Path<String>,
    Json(review): Json<PluginApprovalReview>,
) -> Result<Json<Value>, PluginWebError> {
    let host = state.host().await?;
    host.approve_reviewed(&plugin, review, now_seconds())
        .await?;
    state.publish_gateway().await;
    Ok(Json(json!({"approved": true})))
}

async fn set_plugin_enabled(
    State(state): State<Arc<PluginWebState>>,
    Path(plugin): Path<String>,
    Json(request): Json<EnabledRequest>,
) -> Result<Json<EnabledResponse>, PluginWebError> {
    let host = state.host().await?;
    match host.set_enabled(&plugin, request.enabled).await? {
        Ok(()) => {
            state.publish_gateway().await;
            Ok(Json(EnabledResponse {
                enabled: request.enabled,
                approval_gap: None,
            }))
        }
        Err(gap) => Ok(Json(EnabledResponse {
            enabled: false,
            approval_gap: Some(gap_view(gap)),
        })),
    }
}

#[derive(Deserialize)]
struct PinRequest {
    order: Option<u32>,
}

#[derive(Deserialize)]
struct RailRequest {
    /// `true` 放进左栏，`false` 收回，缺省（JSON null）回到清单的默认值。
    visible: Option<bool>,
}

async fn set_plugin_rail(
    State(state): State<Arc<PluginWebState>>,
    Path(plugin): Path<String>,
    Json(request): Json<RailRequest>,
) -> Result<Json<Value>, PluginWebError> {
    let host = state.host().await?;
    host.set_show_in_rail(&plugin, request.visible).await?;
    Ok(Json(json!({"visible": request.visible})))
}

async fn pin_plugin(
    State(state): State<Arc<PluginWebState>>,
    Path(plugin): Path<String>,
    Json(request): Json<PinRequest>,
) -> Result<Json<Value>, PluginWebError> {
    let host = state.host().await?;
    host.set_pinned_order(&plugin, request.order).await?;
    Ok(Json(json!({"order": request.order})))
}

#[derive(Deserialize)]
struct SettingRequest {
    value: Option<String>,
}

async fn update_plugin_setting(
    State(state): State<Arc<PluginWebState>>,
    Path((plugin, key)): Path<(String, String)>,
    Json(request): Json<SettingRequest>,
) -> Result<Json<Value>, PluginWebError> {
    let host = state.host().await?;
    let package = host.package(&plugin)?;
    let declared = package
        .manifest
        .as_ref()
        .is_some_and(|manifest| manifest.settings.iter().any(|item| item.id == key));
    if !declared {
        return Err(PluginWebError::BadRequest(format!(
            "plugin `{plugin}` does not declare a setting named `{key}`"
        )));
    }
    host.set_setting(&plugin, &key, request.value.as_deref())
        .await?;
    Ok(Json(json!({"saved": true})))
}

/// Remove a user package, or reveal the original application bundle.
async fn uninstall_plugin(
    State(state): State<Arc<PluginWebState>>,
    Path(plugin): Path<String>,
    headers: HeaderMap,
) -> Result<Json<Value>, installer::InstallError> {
    installer::remove(state, plugin, headers).await
}

/// 「刷新工具」：对插件每个能运行的 MCP 服务发一次 `tools/list`（没在跑就拉起），
/// 结果写进聊天用的插件工具目录。对应 macOS 设置页的同名按钮。
async fn refresh_plugin_tools(
    State(state): State<Arc<PluginWebState>>,
    Path(plugin): Path<String>,
) -> Result<Json<Value>, PluginWebError> {
    let host = state.host().await?;
    host.package(&plugin)?;
    let mut servers = Vec::new();
    for server in host.runnable_servers(&plugin) {
        servers.push(match host.refresh_tools(&plugin, &server).await {
            Ok(listed) => json!({
                "server": server,
                "tools": listed.get("tools").and_then(Value::as_array).map_or(0, Vec::len),
            }),
            Err(error @ HostError::NotEnabled(_)) => return Err(error.into()),
            Err(error) => json!({"server": server, "error": error.to_string()}),
        });
    }
    Ok(Json(json!({"servers": servers})))
}

// ---------------------------------------------------------------- 侧栏与命令

#[derive(Serialize)]
struct SidebarResponse {
    document: Value,
    /// 动态 Resource 读失败并回落到包内 Schema 时，把原因带给界面：
    /// 侧栏该显示"数据是旧的"，而不是假装一切正常。
    degraded: Option<String>,
    strings: BTreeMap<String, String>,
}

async fn sidebar_document(
    State(state): State<Arc<PluginWebState>>,
    Path((plugin, sidebar)): Path<(String, String)>,
    Query(query): Query<LocaleQuery>,
) -> Result<Json<SidebarResponse>, PluginWebError> {
    let host = state.host().await?;
    let package = host.package(&plugin)?;
    let (document, degraded) = host
        .sidebar_document_for_package(&package, &sidebar)
        .await?;
    let locale = query.locale.as_deref().unwrap_or("en");
    Ok(Json(SidebarResponse {
        strings: collect_strings(&document.to_value(), &package, locale),
        document: document.to_value(),
        degraded,
    }))
}

/// 把文档里出现的所有 `*Key` 一次性翻译好交给前端，省得前端为每个键往回问。
fn collect_strings(
    document: &Value,
    package: &willdeep_core::plugin::PluginPackage,
    locale: &str,
) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    fn walk(
        value: &Value,
        package: &willdeep_core::plugin::PluginPackage,
        locale: &str,
        out: &mut BTreeMap<String, String>,
    ) {
        match value {
            Value::Object(object) => {
                for (key, item) in object {
                    if key.ends_with("Key")
                        && let Some(name) = item.as_str()
                    {
                        out.insert(name.to_owned(), package.localized(name, locale));
                    }
                    walk(item, package, locale, out);
                }
            }
            Value::Array(items) => {
                for item in items {
                    walk(item, package, locale, out);
                }
            }
            _ => {}
        }
    }
    walk(document, package, locale, &mut out);
    out
}

#[derive(Deserialize)]
struct CommandRequest {
    #[serde(default)]
    arguments: Value,
}

#[derive(Serialize)]
struct CommandResponse {
    kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    action: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    destination: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    result: Option<Value>,
}

async fn execute_command(
    State(state): State<Arc<PluginWebState>>,
    Path((plugin, command)): Path<(String, String)>,
    Json(request): Json<CommandRequest>,
) -> Result<Json<CommandResponse>, PluginWebError> {
    let arguments = if request.arguments.is_null() {
        json!({})
    } else {
        request.arguments
    };
    // 「选文件」类命令在这里改道，**不让** MCP 服务去选：那边只会去弹一个
    // 没人看得见的原生框（界面在浏览器里，服务可能在另一台机器上），
    // 然后一直等到超时。浏览器选好、上传落地之后，宿主要么直接合成那个
    // 工具本该返回的结果，要么带着 `path` 把调用转给它（见 `PickerDelivery`）。
    let host = state.host().await?;
    let package = host.approved_package(&plugin)?;
    let picker = command_file_picker(&package, &plugin, &command);
    let outcome = match picker {
        Some(picker) if picker.delivery == PickerDelivery::Synthesize => {
            return Ok(Json(file_picker_response(&state, &plugin, &arguments)?));
        }
        Some(picker) => {
            forward_picked_file(&state, &host, package, &command, arguments, picker).await?
        }
        None => {
            host.execute_command_for_package(package, &command, arguments)
                .await?
        }
    };
    Ok(Json(match outcome {
        CommandOutcome::Host(action) => CommandResponse {
            kind: "host",
            action: Some(action.as_str().to_owned()),
            destination: None,
            result: None,
        },
        CommandOutcome::Navigate { destination } => CommandResponse {
            kind: "navigate",
            action: None,
            destination: Some(destination),
            result: None,
        },
        CommandOutcome::Tool(result) => CommandResponse {
            kind: "tool",
            action: None,
            destination: None,
            result: Some(result),
        },
    }))
}

// ------------------------------------------------- MCP App 的工具与资源

#[derive(Deserialize)]
struct ToolCallRequest {
    server: String,
    tool: String,
    #[serde(default)]
    arguments: Value,
}

/// MCP App 页面的 `tools/call`。只允许**本插件包定义过的服务**——
/// 页面报上来的 server 名要在 mcp.json 里对得上，否则一个页面就能借宿主
/// 的手去敲别的插件的服务。
async fn call_plugin_tool(
    State(state): State<Arc<PluginWebState>>,
    Path(plugin): Path<String>,
    Json(request): Json<ToolCallRequest>,
) -> Result<Json<Value>, PluginWebError> {
    let host = state.host().await?;
    let package = host.package(&plugin)?;
    if !package.mcp_servers.contains_key(&request.server) {
        return Err(PluginWebError::Host(HostError::UnknownServer {
            plugin: plugin.clone(),
            server: request.server.clone(),
        }));
    }
    let mcp = host.mcp_for_package(package).await?;
    let arguments = if request.arguments.is_null() {
        json!({})
    } else {
        request.arguments
    };
    Ok(Json(
        mcp.call_tool_on(&request.server, &request.tool, arguments)
            .await
            .map_err(|error| PluginWebError::Internal(error.to_string()))?,
    ))
}

#[derive(Deserialize)]
struct ResourceRequest {
    server: String,
    uri: String,
}

async fn read_plugin_resource(
    State(state): State<Arc<PluginWebState>>,
    Path(plugin): Path<String>,
    Json(request): Json<ResourceRequest>,
) -> Result<Json<Value>, PluginWebError> {
    let host = state.host().await?;
    let package = host.package(&plugin)?;
    if !package.mcp_servers.contains_key(&request.server) {
        return Err(PluginWebError::Host(HostError::UnknownServer {
            plugin: plugin.clone(),
            server: request.server.clone(),
        }));
    }
    let mcp = host.mcp_for_package(package).await?;
    Ok(Json(
        mcp.read_resource(&request.server, &request.uri)
            .await
            .map_err(|error| PluginWebError::Internal(error.to_string()))?,
    ))
}

// ---------------------------------------------------------------- 问模型

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ProviderView {
    #[serde(rename = "providerID")]
    provider_id: String,
    display_name: String,
    is_active: bool,
    is_local: bool,
    models: Vec<String>,
    flash_model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    magpie_catalog_loaded: Option<bool>,
}

async fn ai_providers(
    State(state): State<Arc<PluginWebState>>,
    Path(plugin): Path<String>,
) -> Result<Json<Value>, PluginWebError> {
    // ai.chat 隐含这项能力；只想展示模型选择器的插件单独声明 providers.read。
    let host = state.host().await?;
    let package = host
        .permitted_package(&plugin, PluginPermission::ProvidersRead)
        .or_else(|_| host.permitted_package(&plugin, PluginPermission::AiChat))?;
    let can_discover = package
        .manifest
        .as_ref()
        .is_some_and(|manifest| manifest.permissions.contains(&PluginPermission::AiMagpie));
    let config = crate::config::LoadedConfig::load(Some(&state.config_path))
        .map_err(|error| PluginWebError::Internal(error.to_string()))?;
    let file = &config.file;
    let directory = crate::magpie_integration::EffectiveProviders::load(file).await;
    let mut providers: Vec<ProviderView> = directory
        .providers
        .iter()
        .map(|(name, profile)| {
            let base = crate::provider_settings::ProviderEnvironment::read()
                .profile_base(profile)
                .unwrap_or_default();
            let mut models: Vec<String> = profile.model.iter().cloned().collect();
            if let Some(vision) = &profile.vision_model
                && !models.contains(vision)
            {
                models.push(vision.clone());
            }
            ProviderView {
                provider_id: name.clone(),
                display_name: name.clone(),
                is_active: directory.default_provider.as_deref() == Some(name.as_str()),
                is_local: !name.eq_ignore_ascii_case("magpie")
                    && !willdeep_core::provider::is_magpie_gateway(
                        &base,
                        profile.api_key.as_deref().unwrap_or_default(),
                    )
                    && reqwest::Url::parse(&base)
                        .is_ok_and(|url| willdeep_core::provider::is_loopback_base_url(&url)),
                flash_model: profile.model.clone(),
                magpie_catalog_loaded: None,
                models,
                // baseURL 与 api_key 一个都不给：插件拿得到的只有能标识和展示的字段。
            }
        })
        .collect();
    if can_discover {
        let roots = state
            .workspaces
            .read()
            .unwrap_or_else(|err| err.into_inner())
            .clone();
        for view in providers
            .iter_mut()
            .filter(|p| magpie_catalog::profile(&p.provider_id))
        {
            view.magpie_catalog_loaded = Some(false);
            let Ok(mut config) = magpie_catalog::resolve(&directory, &view.provider_id) else {
                continue;
            };
            let Ok(policy) =
                willdeep_core::provider::ModelPolicyContext::unambiguous_workspace(None, &roots)
            else {
                continue;
            };
            config.policy_context = policy;
            if let Some(models) = magpie_catalog::lookup(&view.provider_id, &config).await {
                view.magpie_catalog_loaded = Some(true);
                magpie_catalog::merge(&mut view.models, models);
            }
        }
    }
    Ok(Json(json!({"providers": providers})))
}

#[derive(Deserialize)]
pub(crate) struct AiMessage {
    role: String,
    content: String,
    /// 插件媒体目录里的本地图片路径，只认 user 消息。见 `plugin_ai_media`。
    #[serde(default, rename = "imagePaths")]
    image_paths: Vec<String>,
    /// 本宿主不支持视频（没有解码器抽帧），带了就拒，不静默丢。
    #[serde(default, rename = "videoPaths")]
    video_paths: Vec<String>,
}

/// 附件在起模型之前全部校验完：视频不支持、数量上限、只认 user 消息。
/// 路径钳制与解码放在拼消息那一步，同样在请求发出之前。返回图片总数。
fn media_attachment_count(messages: &[AiMessage]) -> Result<usize, &'static str> {
    if messages
        .iter()
        .any(|message| !crate::plugin_ai_media::clean_paths(&message.video_paths).is_empty())
    {
        return Err("videosUnsupported");
    }
    let count: usize = messages
        .iter()
        .map(|message| crate::plugin_ai_media::clean_paths(&message.image_paths).len())
        .sum();
    if count > crate::plugin_ai_media::MAX_IMAGES {
        return Err("tooManyImages");
    }
    // 与拼消息时的角色判定一致：只有 system / assistant 算非 user。
    if messages.iter().any(|message| {
        matches!(message.role.as_str(), "system" | "assistant")
            && !crate::plugin_ai_media::clean_paths(&message.image_paths).is_empty()
    }) {
        return Err("mediaOnNonUserMessage");
    }
    Ok(count)
}

#[derive(Deserialize)]
struct AiCancelRequest {
    #[serde(default, rename = "streamID")]
    stream_id: String,
}

/// `window.willdeep.ai.cancel`。按 `complete()` 里传的 streamID 找那一条。
///
/// 没传 streamID 的请求停不了，如实回 `{"cancelled": false}`——报成成功
/// 只会让页面以为停住了，然后继续等一个还在跑的回答。
async fn ai_cancel(
    State(state): State<Arc<PluginWebState>>,
    Path(plugin): Path<String>,
    Json(request): Json<AiCancelRequest>,
) -> Result<Json<Value>, PluginWebError> {
    let host = state.host().await?;
    host.permits(&plugin, PluginPermission::AiChat)?;
    let key = stream_key(&plugin, request.stream_id.trim());
    let sender = state.ai_streams.lock().await.remove(&key);
    let cancelled = sender.is_some_and(|sender| sender.send(()).is_ok());
    Ok(Json(json!({"cancelled": cancelled})))
}

fn stream_key(plugin: &str, stream_id: &str) -> String {
    format!("{plugin}\u{0}{stream_id}")
}

#[derive(Deserialize)]
pub(crate) struct AiCompleteRequest {
    #[serde(default)]
    system: Option<String>,
    #[serde(default)]
    messages: Vec<AiMessage>,
    #[serde(default)]
    provider: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    max_output_tokens: Option<u32>,
    /// 页面给这一轮起的名字，`ai.cancel` 按它停。不传就停不了。
    #[serde(default, rename = "streamID")]
    stream_id: Option<String>,
    /// 技能 identifier。正文由**宿主**读出来注入，页面既拿不到正文也拿不到
    /// 磁盘路径。需要 skills.read。
    #[serde(default)]
    skills: Vec<String>,
    /// 页面声明的工具。宿主只负责把声明递给模型、把模型的调用请求交回页面，
    /// **不替页面执行**任何一个——执行发生在插件自己的代码里。
    #[serde(default)]
    tools: Vec<AiToolDefinition>,
}

/// 与 macOS 宿主同值：一轮最多 3 个技能、4 个工具。放宽等于让插件把整个
/// 上下文预算吃掉，而这两项都是它自己声明的。
const MAX_AI_SKILLS: usize = 3;
const MAX_AI_TOOLS: usize = 4;

#[derive(Deserialize)]
pub(crate) struct AiToolDefinition {
    name: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    parameters: Option<Value>,
}

/// `window.willdeep.ai.complete`：让插件借宿主的手问一次模型。
///
/// 三条不变量：密钥永不出宿主（页面拿到的只有 provider id 与模型名）、
/// 能力必须在清单里声明过、条数字数与输出上限由宿主收口。页面递上来的
/// baseURL 一律不认——否则插件就能把用户的对话发去任意端点。
async fn ai_complete(
    State(state): State<Arc<PluginWebState>>,
    Path(plugin): Path<String>,
    Json(request): Json<AiCompleteRequest>,
) -> Result<Json<Value>, PluginWebError> {
    let plugin_host = state.host().await?;
    let package = plugin_host.permitted_package(&plugin, PluginPermission::AiChat)?;
    let host = crate::plugin_capabilities::PluginAiHost {
        home: &state.home,
        config_path: &state.config_path,
        usage_context: None,
        origin_session: None,
        production_session: None,
        production_prompt: false,
        workspaces: state
            .workspaces
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .clone(),
    };
    let permits = |permission: PluginPermission| -> Result<(), PluginWebError> {
        if package
            .manifest
            .as_ref()
            .is_some_and(|manifest| manifest.permissions.contains(&permission))
        {
            Ok(())
        } else {
            Err(HostError::PermissionDenied {
                plugin: plugin.clone(),
                permission: permission.as_str().to_owned(),
            }
            .into())
        }
    };
    complete(&host, &plugin, request, &permits, Some(&state.ai_streams))
        .await
        .map(Json)
}

fn validate_prompt_length(
    request: &AiCompleteRequest,
    production: bool,
) -> Result<(), PluginWebError> {
    let total = request
        .messages
        .iter()
        .map(|message| message.content.chars().count())
        .sum::<usize>()
        + request
            .system
            .as_deref()
            .map_or(0, |system| system.chars().count());
    let limit = if production {
        MAX_PRODUCTION_AI_CHARS
    } else {
        MAX_AI_CHARS
    };
    if total > limit {
        return Err(PluginWebError::BadRequest("tooLong".to_owned()));
    }
    Ok(())
}

/// 问一次模型的本体：页面桥与插件 MCP 反向请求（`willdeep/ai/complete`）共用。
/// `ai.chat` 由调用方核过；`permits` 用来核附带的 `skills.read`。`streams` 给了
/// 才能按 streamID 取消——反向请求没有页面，传 None。
pub(crate) async fn complete(
    host: &crate::plugin_capabilities::PluginAiHost<'_>,
    plugin: &str,
    request: AiCompleteRequest,
    permits: &(dyn Fn(PluginPermission) -> Result<(), PluginWebError> + Send + Sync),
    streams: Option<&Mutex<BTreeMap<String, tokio::sync::oneshot::Sender<()>>>>,
) -> Result<Value, PluginWebError> {
    if request.messages.is_empty() {
        return Err(PluginWebError::BadRequest("emptyRequest".to_owned()));
    }
    if request.messages.len() > MAX_AI_MESSAGES {
        return Err(PluginWebError::BadRequest("tooManyMessages".to_owned()));
    }
    validate_prompt_length(&request, host.production_prompt)?;
    let image_count = media_attachment_count(&request.messages)
        .map_err(|code| PluginWebError::BadRequest(code.to_owned()))?;

    let config = crate::config::LoadedConfig::load(Some(host.config_path))
        .map_err(|error| PluginWebError::Internal(error.to_string()))?;
    let file = &config.file;
    let directory = crate::magpie_integration::EffectiveProviders::load(file).await;
    let profile_name = match &request.provider {
        Some(name) => {
            if directory.profile(name).is_err() {
                return Err(PluginWebError::BadRequest("unknownProvider".to_owned()));
            }
            name.clone()
        }
        None => directory
            .default_name(true)
            .map_err(|error| PluginWebError::BadRequest(error.to_string()))?
            .or_else(|| directory.providers.keys().next().cloned())
            .ok_or_else(|| PluginWebError::BadRequest("unavailable".to_owned()))?,
    };
    let mut provider_config = magpie_catalog::resolve(&directory, &profile_name)
        .map_err(|_| PluginWebError::BadRequest("unavailable".to_owned()))?;
    provider_config.policy_context = host.model_policy_context()?;
    if let Some(model) = &request.model {
        // 预设以外的 ID 必须经过独立授权，并由相同网关再次确认。
        let profile = directory.providers.get(&profile_name);
        let is_preset = profile.is_some_and(|profile| {
            profile.model.as_deref() == Some(model.as_str())
                || profile.vision_model.as_deref() == Some(model.as_str())
        });
        let allowed = is_preset
            || (magpie_catalog::profile(&profile_name)
                && permits(PluginPermission::AiMagpie).is_ok()
                && magpie_catalog::lookup(&profile_name, &provider_config)
                    .await
                    .is_some_and(|models| models.contains(model)));
        if !allowed {
            return Err(PluginWebError::BadRequest("unknownModel".to_owned()));
        }
        provider_config.model = model.clone();
    }
    provider_config.max_output_tokens = request
        .max_output_tokens
        .unwrap_or(1_024)
        .clamp(1, MAX_AI_OUTPUT_TOKENS);
    configure_metered_request(&mut provider_config, host.usage_context.is_some());
    let model_name = provider_config.model.clone();

    if request.skills.len() > MAX_AI_SKILLS {
        return Err(PluginWebError::BadRequest("tooManySkills".to_owned()));
    }
    if request.tools.len() > MAX_AI_TOOLS {
        return Err(PluginWebError::BadRequest("tooManyTools".to_owned()));
    }
    // 技能正文在宿主这一侧读出来拼进 system，页面全程接触不到文件。
    let mut skill_text = String::new();
    if !request.skills.is_empty() {
        permits(PluginPermission::SkillsRead)?;
        let root = host
            .workspaces
            .first()
            .cloned()
            .ok_or_else(|| PluginWebError::BadRequest("noWorkspace".to_owned()))?;
        let catalog = willdeep_core::SkillCatalog::discover(&root, &[]);
        for identifier in &request.skills {
            let body = catalog
                .read(identifier, None)
                .map_err(|_| PluginWebError::BadRequest(format!("unknownSkill: {identifier}")))?;
            skill_text.push_str(&body);
            skill_text.push('\n');
        }
    }
    let tools: Vec<willdeep_core::types::ToolDefinition> = request
        .tools
        .iter()
        .map(|tool| willdeep_core::types::ToolDefinition {
            name: tool.name.clone(),
            description: tool.description.clone(),
            parameters: tool
                .parameters
                .clone()
                .unwrap_or_else(|| json!({"type": "object", "properties": {}})),
        })
        .collect();

    let mut messages = Vec::new();
    if let Some(system) = request.system.filter(|item| !item.trim().is_empty()) {
        messages.push(Message::system(system));
    }
    if !skill_text.trim().is_empty() {
        messages.push(Message::system(skill_text));
    }
    let media_root = if image_count > 0 {
        Some(crate::plugin_capabilities::plugin_media_directory(
            host.home, plugin,
        )?)
    } else {
        None
    };
    for message in request.messages {
        let image_paths = crate::plugin_ai_media::clean_paths(&message.image_paths);
        messages.push(match message.role.as_str() {
            "system" => Message::system(message.content),
            "assistant" => Message::assistant(message.content, Vec::new()),
            _ => match (&media_root, image_paths.is_empty()) {
                (Some(root), false) => {
                    let mut attachments = Vec::with_capacity(image_paths.len());
                    for raw in &image_paths {
                        let path = crate::plugin_ai_media::clamp(raw, root)
                            .map_err(|error| PluginWebError::BadRequest(error.code()))?;
                        attachments.push(
                            crate::plugin_ai_media::image_attachment(&path)
                                .map_err(|error| PluginWebError::BadRequest(error.code()))?,
                        );
                    }
                    Message::user_with_attachments(message.content, attachments)
                }
                _ => Message::user(message.content),
            },
        });
    }
    let managed = if provider_config.api_key.is_empty() {
        let key = crate::credential_api::adapter_key(
            host,
            &profile_name,
            &provider_config.base_url,
            &format!("{plugin} · AI"),
        )
        .await?;
        provider_config.api_key = key.expose().to_owned();
        Some(key)
    } else {
        None
    };
    let provider = build_provider(provider_config)
        .map_err(|_| PluginWebError::BadRequest("unavailable".to_owned()))?;
    // 插件页的 AI 请求同样进本机用量账本（辅助请求）。
    let provider = crate::harness::standalone_usage_ledger(
        host.home,
        host.usage_context.as_ref().map(|(id, _)| *id),
        host.usage_context
            .as_ref()
            .map(|(_, workspace)| workspace.as_path()),
    )
    .auxiliary(provider);

    // 注册可取消句柄。页面不传 streamID 就没有把手，这一轮跑到底为止。
    let cancel_key = request
        .stream_id
        .as_deref()
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(|item| stream_key(plugin, item));
    let cancel_key = cancel_key.filter(|_| streams.is_some());
    let mut cancel_rx = match (&cancel_key, streams) {
        (Some(key), Some(streams)) => {
            let (tx, rx) = tokio::sync::oneshot::channel();
            streams.lock().await.insert(key.clone(), tx);
            Some(rx)
        }
        _ => None,
    };
    let completion = {
        let call = provider.complete(&messages, &tools);
        let outcome = match cancel_rx.as_mut() {
            Some(rx) => tokio::select! {
                result = call => Some(result),
                _ = rx => None,
            },
            None => Some(call.await),
        };
        if let (Some(key), Some(streams)) = (&cancel_key, streams) {
            streams.lock().await.remove(key);
        }
        match outcome {
            Some(Err(_)) if managed.is_some() => {
                return Err(PluginWebError::BadRequest("unavailable".to_owned()));
            }
            Some(result) => result
                .map_err(|error| PluginWebError::BadRequest(format!("unavailable: {error}")))?,
            None => return Err(PluginWebError::BadRequest("cancelled".to_owned())),
        }
    };
    let text = completion.content.trim().to_owned();
    // 只发了工具调用、正文为空是**正常**的一轮，不是空响应：按空响应报错
    // 会把整条工具链在第一步掐断。
    if text.is_empty() && completion.tool_calls.is_empty() {
        return Err(PluginWebError::BadRequest("emptyResponse".to_owned()));
    }
    let tool_calls: Vec<Value> = completion
        .tool_calls
        .iter()
        .map(|call| {
            json!({
                "id": call.id,
                "name": call.name,
                "arguments": call.parsed_arguments().unwrap_or_else(|_| json!({})),
            })
        })
        .collect();
    let result = json!({
        "text": text,
        "model": model_name,
        "providerID": profile_name,
        "toolCalls": tool_calls,
        "usage": completion.usage,
    });
    if let Some(key) = managed {
        crate::credential_api::reject_echo(&result, key.expose())?;
    }
    Ok(result)
}

// ---------------------------------------------------------------- 页面存储

fn storage_path(home: &FsPath, plugin: &str) -> PathBuf {
    // 插件 ID 已经过 `is_valid_id` 校验（无 `/`、无 `..`），这里再套一层
    // 文件名净化，免得日后校验放宽时这里成为一个目录穿越点。
    let safe: String = plugin
        .chars()
        .map(|item| {
            if item.is_ascii_alphanumeric() || matches!(item, '_' | '-' | '.') {
                item
            } else {
                '_'
            }
        })
        .collect();
    home.join("plugin-web-storage").join(format!("{safe}.json"))
}

fn read_storage(home: &FsPath, plugin: &str) -> BTreeMap<String, String> {
    std::fs::read_to_string(storage_path(home, plugin))
        .ok()
        .and_then(|source| serde_json::from_str(&source).ok())
        .unwrap_or_default()
}

fn write_storage(
    home: &FsPath,
    plugin: &str,
    data: &BTreeMap<String, String>,
) -> Result<(), PluginWebError> {
    let path = storage_path(home, plugin);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| PluginWebError::Internal(error.to_string()))?;
    }
    let source =
        serde_json::to_string(data).map_err(|error| PluginWebError::Internal(error.to_string()))?;
    if source.len() > MAX_STORAGE_BYTES {
        return Err(PluginWebError::BadRequest(
            "storage quota exceeded".to_owned(),
        ));
    }
    std::fs::write(&path, source).map_err(|error| PluginWebError::Internal(error.to_string()))
}

/// 结构化存储（`window.willdeep.storage.*`）在同一份文件里的键前缀。
///
/// localStorage 垫片写的是裸键，两套 API 共用一个文件；不分开的话，一个
/// 插件同时用两套 API 就会互相覆盖，而且垫片会把 JSON 当字符串吐回去。
/// 前缀里的控制字符是故意的：合法的 localStorage 键不会长这样。
const STORE_PREFIX: &str = "\u{1}store:";

#[derive(Deserialize)]
struct StorageWrite {
    key: String,
    value: Option<String>,
    /// `"store"` 是结构化 API，缺省是 localStorage 垫片。
    #[serde(default)]
    scope: Option<String>,
    /// 结构化 API 的值：任意 JSON。垫片走上面的 `value`。
    #[serde(default)]
    json: Option<Value>,
}

#[derive(Deserialize)]
struct StorageQuery {
    #[serde(default)]
    key: Option<String>,
}

/// `window.willdeep.storage.get` / `.keys`。带 key 回一条，不带回键名清单。
async fn read_plugin_storage(
    State(state): State<Arc<PluginWebState>>,
    Path(plugin): Path<String>,
    Query(query): Query<StorageQuery>,
) -> Result<Json<Value>, PluginWebError> {
    let host = state.host().await?;
    host.approved_package(&plugin)?;
    let data = read_storage(&state.home, &plugin);
    match query.key {
        Some(key) => {
            let stored = data
                .get(&format!("{STORE_PREFIX}{key}"))
                .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
                .unwrap_or(Value::Null);
            Ok(Json(json!({"value": stored})))
        }
        None => {
            let keys: Vec<&str> = data
                .keys()
                .filter_map(|key| key.strip_prefix(STORE_PREFIX))
                .collect();
            Ok(Json(json!({"keys": keys})))
        }
    }
}

async fn write_plugin_storage(
    State(state): State<Arc<PluginWebState>>,
    Path(plugin): Path<String>,
    Json(request): Json<StorageWrite>,
) -> Result<Json<Value>, PluginWebError> {
    let host = state.host().await?;
    let _guard = state.storage_lock.lock().await;
    host.approved_package(&plugin)?;
    let mut data = read_storage(&state.home, &plugin);
    let structured = request.scope.as_deref() == Some("store");
    let key = if structured {
        format!("{STORE_PREFIX}{}", request.key)
    } else {
        request.key.clone()
    };
    let value = if structured {
        request
            .json
            .map(|item| serde_json::to_string(&item).unwrap_or_else(|_| "null".to_owned()))
    } else {
        request.value
    };
    match value {
        Some(value) => {
            if value.len() > MAX_STORAGE_BYTES {
                return Err(PluginWebError::BadRequest("value too large".to_owned()));
            }
            data.insert(key, value);
        }
        None => {
            data.remove(&key);
        }
    }
    write_storage(&state.home, &plugin, &data)?;
    Ok(Json(json!({"saved": true})))
}

async fn clear_plugin_storage(
    State(state): State<Arc<PluginWebState>>,
    Path(plugin): Path<String>,
) -> Result<Json<Value>, PluginWebError> {
    let host = state.host().await?;
    let _guard = state.storage_lock.lock().await;
    host.approved_package(&plugin)?;
    write_storage(&state.home, &plugin, &BTreeMap::new())?;
    Ok(Json(json!({"cleared": true})))
}

// ---------------------------------------------------------------- 远程选文件

const MIB: u64 = 1024 * 1024;

/// 选好的文件宿主怎么交给插件。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PickerDelivery {
    /// 工具本身只回「选中的路径」：宿主直接合成那个结果，**不进** MCP 服务。
    /// 上传件就是选择结果，后续工具还要读它，留着。
    Synthesize,
    /// 工具选完还要干活（拷进自己的媒体根、写进设置），合成不出来：宿主把
    /// 上传件的服务端路径作为 `path` 参数转给原工具，工具跑完（不论成败）
    /// 就删掉上传件——插件已经拷走了自己的一份，留着只是占盘。
    Forward,
}

/// 一条被接管的「选文件」工具。
struct FilePickerTool {
    plugin: &'static str,
    server: &'static str,
    tool: &'static str,
    /// 允许的扩展名（小写、不带点）。浏览器文件框的 `accept` 与上传校验
    /// 用的是同一份，两边不会各说各话。
    extensions: &'static [&'static str],
    /// 与插件自己的上限同值：宿主放进来的，插件不该再拒。
    max_bytes: u64,
    delivery: PickerDelivery,
}

/// **本宿主要接管的「选文件」工具。**
///
/// macOS 宿主上，这些工具在 MCP 服务里 `osascript` 弹一个原生选择框。
/// rs 的界面在浏览器里、服务可能跑在另一台机器上，那条路根本不成立：
/// 弹出来的框（如果有）在服务器的屏幕上，用户看不见。
///
/// 所以这里把这类调用拦下来，改成「浏览器选文件 → 上传到本插件隔离的
/// 媒体目录 → 按 `delivery` 把落地的**服务端绝对路径**交回去」。
///
/// 做成表而不是 if-else，是因为下一个要选文件的插件只该加一行，不该
/// 再写一遍这段逻辑。
const FILE_PICKER_TOOLS: [FilePickerTool; 2] = [
    // 参照图：插件包一行不用改，拿到的仍是一个能给后续工具用的路径。
    FilePickerTool {
        plugin: "willdeep-video-studio",
        server: "video-studio",
        tool: "video.pick_reference",
        extensions: &["png", "jpg", "jpeg", "webp"],
        max_bytes: 20 * MIB,
        delivery: PickerDelivery::Synthesize,
    },
    // 分集背景音乐：插件要把文件拷成 `music-<hex>.<ext>` 并记进成片设置，
    // 所以转交给原工具，由它读 `path` 参数（没带才弹 osascript）。
    FilePickerTool {
        plugin: "willdeep-video-studio",
        server: "video-studio",
        tool: "episode.import_music",
        extensions: &["mp3", "wav", "m4a", "aac", "flac", "aiff", "aif"],
        max_bytes: 200 * MIB,
        delivery: PickerDelivery::Forward,
    },
];

fn file_picker(plugin: &str, server: &str, tool: &str) -> Option<&'static FilePickerTool> {
    FILE_PICKER_TOOLS
        .iter()
        .find(|entry| entry.plugin == plugin && entry.server == server && entry.tool == tool)
}

/// 命令 ID 走的是同一张表：命令的 handler 指向某个 MCP 工具，
/// 拦截要发生在「派发之前」，否则请求已经进了 MCP 服务，那边只会去弹
/// 一个没人看得见的框，然后超时。
fn command_file_picker(
    package: &willdeep_core::plugin::PluginPackage,
    plugin: &str,
    command_id: &str,
) -> Option<&'static FilePickerTool> {
    let command = package.manifest.as_ref()?.command(command_id)?;
    match &command.handler {
        willdeep_core::plugin::CommandHandler::McpTool { server, tool } => {
            file_picker(plugin, server, tool)
        }
        _ => None,
    }
}

/// 页面交回来的选择：必须是本插件媒体目录里实实在在的一个文件。页面自报
/// 一个 `/etc/passwd` 就能把任意文件喂给后续工具——这道门关在这里。
fn uploaded_selection(
    state: &PluginWebState,
    plugin: &str,
    arguments: &Value,
) -> Result<PathBuf, PluginWebError> {
    let raw = arguments
        .get("path")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        // 没带路径说明调用方没走「浏览器选文件」那一步。如实报错，
        // 不要退回去调那个在本宿主上必然失败的工具。
        .ok_or_else(|| PluginWebError::BadRequest("filePickerRequired".to_owned()))?;
    let directory = crate::plugin_capabilities::plugin_media_directory(&state.home, plugin)?;
    let canonical = FsPath::new(raw)
        .canonicalize()
        .map_err(|_| PluginWebError::BadRequest("invalidSelection".to_owned()))?;
    let root = directory
        .canonicalize()
        .map_err(|error| PluginWebError::Internal(error.to_string()))?;
    if !canonical.starts_with(&root) || !canonical.is_file() {
        return Err(PluginWebError::BadRequest("invalidSelection".to_owned()));
    }
    Ok(canonical)
}

/// 合成被拦截的那个工具本该返回的结果。
///
/// 外面再包一层 MCP 的 `content[0].text`：插件解析的是那一层，直接给业务
/// 对象的话，`payload.ok` 永远是 undefined，每条命令都会被当成失败。
fn file_picker_response(
    state: &PluginWebState,
    plugin: &str,
    arguments: &Value,
) -> Result<CommandResponse, PluginWebError> {
    let selection = uploaded_selection(state, plugin, arguments)?;
    let payload = json!({"ok": true, "path": selection.display().to_string()});
    Ok(CommandResponse {
        kind: "tool",
        action: None,
        destination: None,
        result: Some(json!({
            "content": [{"type": "text", "text": payload.to_string()}],
        })),
    })
}

/// 转交型选文件只收**上传落下的**文件。宿主用完要删它，媒体目录里插件
/// 自己的成品（生成图、已导入的 `music-*.mp3`）哪怕路径合法也不能当作
/// 选择交进来——否则页面报一个旧曲目的路径，宿主转交完就把它删了。
fn is_forwardable_upload(path: &FsPath, picker: &FilePickerTool) -> bool {
    let Some(name) = path.file_name().and_then(|value| value.to_str()) else {
        return false;
    };
    name.starts_with(UPLOAD_PREFIX) && upload_extension(name, picker).is_some()
}

/// 转交型选文件：把上传件的服务端路径作为 `path` 参数交给原工具。
async fn forward_picked_file(
    state: &PluginWebState,
    host: &PluginHost,
    package: Arc<willdeep_core::plugin::PluginPackage>,
    command: &str,
    mut arguments: Value,
    picker: &FilePickerTool,
) -> Result<CommandOutcome, PluginWebError> {
    let plugin = package.id.clone();
    let upload = uploaded_selection(state, &plugin, &arguments)?;
    if !is_forwardable_upload(&upload, picker) {
        return Err(PluginWebError::BadRequest("invalidSelection".to_owned()));
    }
    arguments
        .as_object_mut()
        .ok_or_else(|| PluginWebError::BadRequest("invalidArguments".to_owned()))?
        .insert("path".to_owned(), json!(upload.display().to_string()));
    let outcome = host
        .execute_command_for_package(package, command, arguments)
        .await;
    if let Err(error) = tokio::fs::remove_file(&upload).await {
        eprintln!(
            "warning: plugin_upload_cleanup_failed plugin={plugin} command={command} path={} error={error}",
            upload.display()
        );
    }
    Ok(outcome?)
}

const UPLOAD_PREFIX: &str = "upload-";
const PARTIAL_SUFFIX: &str = ".part";

/// 文件名由浏览器给，只取扩展名，而且必须在这条命令的白名单里：名字里的
/// 路径分隔符和 `..` 一个都不许活到落盘那一刻，白名单之外的类型也不收。
fn upload_extension(name: &str, picker: &FilePickerTool) -> Option<String> {
    let extension = FsPath::new(name)
        .extension()
        .and_then(|value| value.to_str())?
        .to_ascii_lowercase();
    picker
        .extensions
        .contains(&extension.as_str())
        .then_some(extension)
}

#[derive(Deserialize)]
struct UploadQuery {
    /// 哪条选文件命令的上传：决定扩展名白名单与大小上限。
    #[serde(default)]
    command: String,
    /// 浏览器里的原文件名，只用来取扩展名。
    #[serde(default)]
    name: String,
}

/// 浏览器选好的文件落到服务端。回的是**服务端绝对路径**——这正是被拦截的
/// 那个工具要的东西，插件因此不用知道文件从哪来。
///
/// 请求体就是文件本身（`application/octet-stream`），边收边写盘：导入的
/// 音乐能到 200 MiB，攒成 base64 JSON 既撑内存，也过不了全站 1 MiB 的
/// 请求体上限（`web.rs` 的 `DefaultBodyLimit`）。流式读 `Body` 不受那个
/// 上限管，上限在这里按命令逐字节核。
async fn upload_plugin_file(
    State(state): State<Arc<PluginWebState>>,
    Path(plugin): Path<String>,
    Query(query): Query<UploadQuery>,
    headers: HeaderMap,
    body: Body,
) -> Result<Json<Value>, PluginWebError> {
    let host = state.host().await?;
    let package = host.approved_package(&plugin)?;
    let picker = command_file_picker(&package, &plugin, &query.command)
        .ok_or_else(|| PluginWebError::BadRequest("notFilePicker".to_owned()))?;
    let extension = upload_extension(&query.name, picker)
        .ok_or_else(|| PluginWebError::BadRequest("unsupportedFileType".to_owned()))?;
    if declared_length_rejected(&headers, picker.max_bytes) {
        return Err(PluginWebError::BadRequest("invalidSize".to_owned()));
    }
    let directory = crate::plugin_capabilities::plugin_media_directory(&state.home, &plugin)?;
    let filename = format!(
        "{UPLOAD_PREFIX}{}.{extension}",
        uuid::Uuid::new_v4().simple()
    );
    let file = directory.join(&filename);
    let byte_size = receive_upload(body, &file, picker.max_bytes).await?;
    Ok(Json(json!({
        "path": file.display().to_string(),
        "mediaURL": format!("/plugin-media/{plugin}/{filename}"),
        "byteSize": byte_size,
    })))
}

/// 声明的长度已经是空的或超了就不必收；没声明（或写得不像数字）的照收，
/// 按实际字节数核。
fn declared_length_rejected(headers: &HeaderMap, max_bytes: u64) -> bool {
    headers
        .get(header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok())
        .is_some_and(|length| length == 0 || length > max_bytes)
}

/// 把请求体写到 `destination`，超过 `max_bytes` 立刻停。先写 `.part`，收全了
/// 才改名：半截文件永远不会以能被当作选择结果的名字出现，失败也不留残件。
async fn receive_upload(
    body: Body,
    destination: &FsPath,
    max_bytes: u64,
) -> Result<u64, PluginWebError> {
    use futures_util::StreamExt as _;
    use tokio::io::AsyncWriteExt as _;

    let mut partial_name = destination
        .file_name()
        .map(std::ffi::OsStr::to_os_string)
        .unwrap_or_default();
    partial_name.push(PARTIAL_SUFFIX);
    let partial = destination.with_file_name(partial_name);
    let internal = |error: std::io::Error| PluginWebError::Internal(error.to_string());
    let result = async {
        let mut output = tokio::fs::File::create(&partial).await.map_err(internal)?;
        let mut stream = body.into_data_stream();
        let mut total: u64 = 0;
        while let Some(chunk) = stream.next().await {
            let chunk =
                chunk.map_err(|_| PluginWebError::BadRequest("uploadInterrupted".to_owned()))?;
            total += chunk.len() as u64;
            if total > max_bytes {
                return Err(PluginWebError::BadRequest("invalidSize".to_owned()));
            }
            output.write_all(&chunk).await.map_err(internal)?;
        }
        if total == 0 {
            return Err(PluginWebError::BadRequest("invalidSize".to_owned()));
        }
        output.flush().await.map_err(internal)?;
        drop(output);
        tokio::fs::rename(&partial, destination)
            .await
            .map_err(internal)?;
        Ok(total)
    }
    .await;
    if result.is_err() {
        let _ = tokio::fs::remove_file(&partial).await;
    }
    result
}

#[derive(Deserialize)]
struct MediaOptions {
    #[serde(default)]
    download: bool,
}

/// 单文件媒体出口。视频按需读取，支持播放器拖动进度条。
async fn serve_plugin_media(
    State(state): State<Arc<PluginWebState>>,
    Path((plugin, file)): Path<(String, String)>,
    Query(options): Query<MediaOptions>,
    headers: HeaderMap,
) -> Result<Response, PluginWebError> {
    let host = state.host().await?;
    host.package(&plugin)?;
    if file.contains(['/', '\\', ':']) || file.contains("..") {
        return Err(PluginWebError::BadRequest("invalidPath".to_owned()));
    }
    let directory = crate::plugin_capabilities::plugin_media_directory(&state.home, &plugin)?;
    let path = directory.join(&file);
    let missing = || {
        PluginWebError::Host(HostError::UnknownContribution {
            plugin: plugin.clone(),
            kind: "media",
            id: file.clone(),
        })
    };
    if !tokio::fs::symlink_metadata(&path)
        .await
        .is_ok_and(|meta| meta.is_file())
    {
        return Err(missing());
    }
    let mut open = tokio::fs::OpenOptions::new();
    open.read(true);
    #[cfg(unix)]
    open.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    let handle = open.open(&path).await.map_err(|_| missing())?;
    let metadata = handle.metadata().await.map_err(|_| missing())?;
    if !metadata.is_file() {
        return Err(missing());
    }
    let mut response = Response::builder()
        .header(header::CONTENT_TYPE, mime_for(&file))
        .header(header::CACHE_CONTROL, "private, max-age=0, must-revalidate");
    if options.download {
        // The sandboxed frame is cross-origin. Browsers require attachment
        // disposition even when the link has a download attribute.
        response = response.header(
            header::CONTENT_DISPOSITION,
            format!("attachment; filename*=UTF-8''{}", urlencoding(&file)),
        );
    }
    file_stream::stream(handle.into_std().await, metadata.len(), &headers, response)
}

// ---------------------------------------------------------------- 页面服务

/// 页面用的 CSP。
///
/// `'self'` 在 opaque origin（sandbox 无 allow-same-origin）里不匹配任何东西，
/// 所以这里用请求 Host 推出来的显式 origin。`connect-src 'none'` 是关键的一条：
/// 页面因此够不着任何网络端点，包括宿主自己的 API——想让宿主做事只能走 bridge。
fn content_security_policy(origin: &str) -> String {
    content_security_policy_for(origin, origin, "'none'", "")
}

fn content_security_policy_for(assets: &str, media: &str, base: &str, extra: &str) -> String {
    format!(
        "default-src 'none'; \
         script-src {assets} 'unsafe-inline' blob: data:; \
         style-src {assets} 'unsafe-inline' blob: data:; \
         img-src {media} data: blob:; \
         font-src {assets} data: blob:; \
         media-src {media} data: blob:; \
         connect-src 'none'; frame-src 'none'; child-src 'none'; \
         object-src 'none'; base-uri {base}; form-action 'none'{extra}"
    )
}

/// 沙箱 iframe 是 opaque origin，它发出的请求带 `Origin: null`。
///
/// 这件事会咬人是因为 Vite 的产物默认写 `<script type="module" crossorigin>`
/// 和 `<link rel="stylesheet" crossorigin>`——带 crossorigin 的请求走 CORS，
/// 没有 `Access-Control-Allow-Origin` 就整个被拒，页面白屏，而且 CSP 面板上
/// 什么违规都看不到。macOS 宿主碰不到这一条：那边是自定义 scheme 加载，不是
/// 沙箱 iframe。
///
/// 只放行 `null`，不写 `*`：普通网页有真实 origin，拿不到本机插件包的内容。
fn sandbox_cors(headers: &HeaderMap) -> Option<(header::HeaderName, String)> {
    let origin = headers
        .get(header::ORIGIN)
        .and_then(|value| value.to_str().ok())?;
    (origin == "null").then(|| (header::ACCESS_CONTROL_ALLOW_ORIGIN, "null".to_owned()))
}

fn request_origin(headers: &HeaderMap) -> String {
    let host = headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("127.0.0.1");
    // 本地宿主一律 http；反代到 https 的部署里浏览器会把 http: 源视作
    // 混合内容并拦下，所以两种 scheme 都列上，由浏览器挑匹配的那个。
    format!("http://{host} https://{host}")
}

fn html_response(body: String, headers: &HeaderMap) -> Response {
    html_response_with_policy(
        body,
        headers,
        content_security_policy(&request_origin(headers)),
    )
}

fn html_response_with_policy(body: String, headers: &HeaderMap, policy: String) -> Response {
    let mut response = (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8".to_owned()),
            (header::CONTENT_SECURITY_POLICY, policy),
            (header::CACHE_CONTROL, "no-store".to_owned()),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_owned()),
        ],
        body,
    )
        .into_response();
    apply_sandbox_cors(&mut response, headers);
    response
}

fn apply_sandbox_cors(response: &mut Response, headers: &HeaderMap) {
    if let Some((name, value)) = sandbox_cors(headers)
        && let Ok(value) = value.parse()
    {
        response.headers_mut().insert(name, value);
    }
}

/// 把宿主桥注入页面的 `<head>`。找不到 `<head>` 就自己包一层——
/// 插件页面不一定是完整文档，MCP App 资源尤其常是个片段。
/// 插件页面的默认主题，与 macOS 宿主 `AgentPluginPageHost.composedHTML` 注入的
/// 同一组变量、同一组字面色值。首帧按 `prefers-color-scheme` 取，不闪白；宿主
/// 父页面随后推 `theme` 消息（`plugin_bridge.js` 的 `applyTheme`），把变量换成
/// Web 界面自己的 token，写在根元素内联样式上盖过这里。
///
/// 放在页面自己的样式之前：插件写了同名规则就是插件说了算。CSP 的 style-src
/// 带 `'unsafe-inline'`，内联 `<style>` 不需要 nonce。
const DEFAULT_THEME_STYLE: &str = "<style>\n\
:root { --willdeep-bg: #ffffff; --willdeep-fg: #1a1a1c; --willdeep-secondary: #6c6c70; --willdeep-accent: #111111; --willdeep-body-font-size: 14px; color-scheme: light; }\n\
@media (prefers-color-scheme: dark) { :root { --willdeep-bg: #1c1c1e; --willdeep-fg: #f2f2f4; --willdeep-secondary: #a1a1a6; --willdeep-accent: #f2f2f4; color-scheme: dark; } }\n\
html, body { margin: 0; min-height: 100%; background: var(--willdeep-bg); color: var(--willdeep-fg); font-family: -apple-system, BlinkMacSystemFont, \"Segoe UI\", sans-serif; font-size: var(--willdeep-body-font-size); }\n\
input, button, select, textarea { accent-color: var(--willdeep-accent); }\n\
a { color: var(--willdeep-accent); }\n\
</style>";

fn compose_page(source: &str, storage: &BTreeMap<String, String>) -> String {
    compose_page_with_base(source, storage, None, "")
}

fn compose_page_with_base(
    source: &str,
    storage: &BTreeMap<String, String>,
    base: Option<&str>,
    plugin: &str,
) -> String {
    // 只把垫片自己的键注进快照：结构化存储走异步 API，塞进 localStorage
    // 快照只会让同名的两份数据互相打架。
    let shim: BTreeMap<&str, &str> = storage
        .iter()
        .filter(|(key, _)| !key.starts_with(STORE_PREFIX))
        .map(|(key, value)| (key.as_str(), value.as_str()))
        .collect();
    let storage_json = serde_json::to_string(&shim).unwrap_or_else(|_| "{}".to_owned());
    let base_tag = base.map_or_else(String::new, |base| {
        format!("<base href=\"{base}\"><script>window.__WILLDEEP_ASSET_BASE__ = true;</script>")
    });
    let controls = match plugin {
        "willdeep-video-studio" | "willdeep-token-stats" | "willdeep-config" => {
            crate::SELECT_ASSETS
        }
        _ => "",
    };
    let bootstrap = format!(
        "{base_tag}{DEFAULT_THEME_STYLE}{controls}\n<script>window.__WILLDEEP_STORAGE__ = {storage_json};</script>\n<script>{BRIDGE_SCRIPT}</script>"
    );
    let lowered = source.to_ascii_lowercase();
    if let Some(start) = lowered.find("<head")
        && let Some(offset) = source[start..].find('>')
    {
        let split = start + offset + 1;
        return format!("{}{bootstrap}{}", &source[..split], &source[split..]);
    }
    format!("<!doctype html><html><head>{bootstrap}</head><body>{source}</body></html>")
}

/// mcpApp / declarative 页面：文档不在包里，从 MCP 资源读。
async fn serve_plugin_page(
    State(state): State<Arc<PluginWebState>>,
    Path((plugin, page)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Response, PluginWebError> {
    let source = state
        .host()
        .await?
        .read_page_resource(&plugin, &page)
        .await?;
    let storage = read_storage(&state.home, &plugin);
    Ok(html_response(compose_page(&source, &storage), &headers))
}

/// localWeb 页面与它的包内资源。
async fn serve_plugin_asset(
    State(state): State<Arc<PluginWebState>>,
    Path((plugin, path)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Response, PluginWebError> {
    let host = state.host().await?;
    if let Some(assets) = &state.desktop_assets {
        let package = host.package(&plugin)?;
        if mime_for(&path).starts_with("image/") {
            return desktop_assets::navigation_icon(&host, package, &path).await;
        }
        return desktop_assets::page(&state, assets, &host, package, &path, &headers).await;
    }
    let package = host.approved_package(&plugin)?;
    let bytes = package
        .read_resource(&path, willdeep_core::plugin::package::MAX_PAGE_BYTES)
        .map_err(|error| PluginWebError::Host(HostError::Package(error)))?;
    let mime = mime_for(&path);
    if mime == "text/html" {
        let source = String::from_utf8(bytes)
            .map_err(|_| PluginWebError::BadRequest("page is not valid UTF-8".to_owned()))?;
        let storage = read_storage(&state.home, &plugin);
        let page = compose_page_with_base(&source, &storage, None, &plugin);
        return Ok(html_response(page, &headers));
    }
    let mut response = (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, mime.to_owned()),
            (
                header::CONTENT_SECURITY_POLICY,
                content_security_policy(&request_origin(&headers)),
            ),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_owned()),
            (header::CACHE_CONTROL, "no-store".to_owned()),
        ],
        Body::from(bytes),
    )
        .into_response();
    apply_sandbox_cors(&mut response, &headers);
    Ok(response)
}

fn mime_for(path: &str) -> &'static str {
    match path
        .rsplit('.')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase()
        .as_str()
    {
        "html" | "htm" => "text/html",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" | "map" => "application/json; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "ico" => "image/x-icon",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        "wasm" => "application/wasm",
        "mp3" => "audio/mpeg",
        "m4a" => "audio/mp4",
        "mp4" => "video/mp4",
        "zip" => "application/zip",
        "mov" => "video/quicktime",
        "webm" => "video/webm",
        "ogg" => "audio/ogg",
        "wav" => "audio/wav",
        "txt" | "md" => "text/plain; charset=utf-8",
        // 认不出来的东西一律当字节流下发，绝不让浏览器自己去嗅。
        _ => "application/octet-stream",
    }
}

fn package_url_path(path: &str) -> Option<String> {
    if path.contains(['\\', ':']) || path.starts_with('/') {
        return None;
    }
    let parts: Vec<_> = path.split('/').filter(|part| *part != ".").collect();
    if parts.is_empty()
        || parts
            .iter()
            .any(|part| part.is_empty() || part.starts_with('.'))
    {
        return None;
    }
    Some(parts.join("/"))
}

fn urlencoding(value: &str) -> String {
    value
        .bytes()
        .map(|item| {
            if item.is_ascii_alphanumeric() || matches!(item, b'-' | b'_' | b'.' | b'~') {
                char::from(item).to_string()
            } else {
                format!("%{item:02X}")
            }
        })
        .collect()
}

fn now_seconds() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|value| value.as_secs())
        .unwrap_or_default()
}

// ---------------------------------------------------------------- 错误

pub(crate) enum PluginWebError {
    Host(HostError),
    BadRequest(String),
    Internal(String),
}

impl From<HostError> for PluginWebError {
    fn from(error: HostError) -> Self {
        Self::Host(error)
    }
}

/// 与 [`IntoResponse`] 回给页面的 `error` 文字保持一致，供日志使用。
impl std::fmt::Display for PluginWebError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Host(HostError::UnknownPlugin(id)) => write!(formatter, "unknown plugin: {id}"),
            Self::Host(HostError::UnknownContribution { .. }) => {
                formatter.write_str("unknown contribution")
            }
            Self::Host(error) => write!(formatter, "{error}"),
            Self::BadRequest(message) | Self::Internal(message) => formatter.write_str(message),
        }
    }
}

impl IntoResponse for PluginWebError {
    fn into_response(self) -> Response {
        let (status, message) = match self {
            Self::Host(HostError::UnknownPlugin(id)) => {
                (StatusCode::NOT_FOUND, format!("unknown plugin: {id}"))
            }
            Self::Host(HostError::UnknownContribution { .. }) => {
                (StatusCode::NOT_FOUND, "unknown contribution".to_owned())
            }
            Self::Host(error @ (HostError::NotEnabled(_) | HostError::PluginChanged(_))) => {
                (StatusCode::CONFLICT, error.to_string())
            }
            Self::Host(error @ HostError::PermissionDenied { .. }) => {
                (StatusCode::FORBIDDEN, error.to_string())
            }
            Self::Host(error) => (StatusCode::BAD_GATEWAY, error.to_string()),
            Self::BadRequest(message) => (StatusCode::BAD_REQUEST, message),
            Self::Internal(message) => (StatusCode::INTERNAL_SERVER_ERROR, message),
        };
        (status, Json(json!({"error": message}))).into_response()
    }
}

fn configure_metered_request(config: &mut willdeep_core::provider::ProviderConfig, metered: bool) {
    // Replays before successful headers can still duplicate paid generations.
    // Only the workflow may authorize and reserve the next attempt.
    config.allow_request_replay = !metered;
    config.non_thinking = metered && config.model.to_ascii_lowercase().starts_with("deepseek");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn approval_accepts_only_the_reviewed_package() {
        const ID: &str = "approval-fixture";
        const MANIFEST: &str = ".codex-plugin/plugin.json";
        let home = std::env::temp_dir().join(format!("plugin-review-{}", uuid::Uuid::new_v4()));
        let package = PluginHost::shared_root(&home).join(ID).join("1.0.0");
        std::fs::create_dir_all(package.join(".codex-plugin")).unwrap();
        std::fs::write(
            package.join(MANIFEST),
            r#"{"name":"approval-fixture","version":"1.0.0"}"#,
        )
        .unwrap();
        let content = package.join("readme.txt");
        std::fs::write(&content, "initial content").unwrap();
        let host = Arc::new(PluginHost::discover(&home).unwrap());
        let state = Arc::new(PluginWebState::new(
            host.clone(),
            home.join("config.toml"),
            home.clone(),
            Arc::new(std::sync::RwLock::new(Vec::new())),
        ));
        let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let server =
            tokio::spawn(async move { axum::serve(listener, router(state)).await.unwrap() });
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let review = || async {
            let response: Value = client
                .get(format!("{origin}/api/plugins?locale=en&review=true"))
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap()
                .json()
                .await
                .unwrap();
            let plugin = &response["plugins"][0];
            assert_eq!(plugin["id"], ID);
            json!({"version": plugin["version"], "source": plugin["source"], "digest": plugin["digest"]})
        };
        let approve = |body: Value| {
            let request = client
                .post(format!("{origin}/api/plugins/{ID}/approve"))
                .json(&body);
            async move { request.send().await.unwrap().status() }
        };
        let saved = || {
            host.registry_snapshot()
                .unwrap()
                .state(ID)
                .and_then(|state| state.approval.clone())
        };

        let initial = review().await;
        for field in ["version", "source", "digest"] {
            let mut incomplete = initial.clone();
            incomplete.as_object_mut().unwrap().remove(field);
            assert_eq!(approve(incomplete).await, StatusCode::UNPROCESSABLE_ENTITY);
            assert_eq!(saved(), None);
        }
        assert_eq!(approve(initial.clone()).await, StatusCode::OK);
        let approved = saved().unwrap();
        assert_eq!(approved.digest, initial["digest"].as_str().unwrap());

        std::fs::write(&content, "changed content").unwrap();
        assert_eq!(approve(initial.clone()).await, StatusCode::CONFLICT);
        assert_eq!(saved().as_ref(), Some(&approved));
        let changed = review().await;
        assert_ne!(changed["digest"], initial["digest"]);

        let draft = PluginHost::draft_root(&home).join(ID);
        std::fs::create_dir_all(draft.parent().unwrap()).unwrap();
        std::fs::rename(&package, &draft).unwrap();
        assert_eq!(approve(changed.clone()).await, StatusCode::CONFLICT);
        assert_eq!(saved().as_ref(), Some(&approved));
        let moved = review().await;
        assert_eq!(moved["source"], "draft");
        assert_eq!(moved["digest"], changed["digest"]);

        std::fs::write(
            draft.join(MANIFEST),
            r#"{"name":"approval-fixture","version":"2.0.0"}"#,
        )
        .unwrap();
        assert_eq!(approve(moved).await, StatusCode::CONFLICT);
        assert_eq!(saved().as_ref(), Some(&approved));
        let upgraded = review().await;
        assert_eq!(upgraded["version"], "2.0.0");
        assert_eq!(approve(upgraded.clone()).await, StatusCode::OK);
        let approved = saved().unwrap();
        assert_eq!(approved.version, "2.0.0");
        assert_eq!(approved.source, "draft");
        assert_eq!(approved.digest, upgraded["digest"].as_str().unwrap());

        std::fs::rename(draft, home.join("removed-plugin")).unwrap();
        assert_eq!(approve(upgraded).await, StatusCode::CONFLICT);
        assert_eq!(saved(), Some(approved));
        server.abort();
        assert!(server.await.unwrap_err().is_cancelled());
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn only_bundled_forms_receive_shared_selects() {
        for plugin in [
            "willdeep-config",
            "willdeep-token-stats",
            "willdeep-video-studio",
            "other",
        ] {
            let page = compose_page_with_base("<select></select>", &BTreeMap::new(), None, plugin);
            assert_eq!(page.contains("<script data-wd-selects>"), plugin != "other");
        }
    }

    #[test]
    fn metered_requests_disable_transport_replay_without_changing_normal_requests() {
        use willdeep_core::provider::{ApiDialect, ProviderConfig, ProviderKind};
        let mut config = ProviderConfig::new(
            ProviderKind::OpenAiCompatible,
            ApiDialect::ChatCompletions,
            "https://example.invalid",
            "fixture",
            "deepseek-test",
        );
        configure_metered_request(&mut config, true);
        assert!(!config.allow_request_replay);
        assert!(config.non_thinking);
        config.model = "vision-test".into();
        configure_metered_request(&mut config, true);
        assert!(!config.allow_request_replay);
        assert!(!config.non_thinking);
        configure_metered_request(&mut config, false);
        assert!(config.allow_request_replay);
        assert!(!config.non_thinking);
    }

    #[test]
    fn provider_directory_uses_the_plugin_bridge_contract() {
        let provider = ProviderView {
            provider_id: "fixture".into(),
            display_name: "Fixture".into(),
            is_active: true,
            is_local: false,
            models: vec!["text".into(), "vision".into()],
            flash_model: Some("text".into()),
            magpie_catalog_loaded: None,
        };
        assert_eq!(
            serde_json::to_value(provider).unwrap(),
            json!({
                "providerID":"fixture", "displayName":"Fixture", "isActive":true,
                "isLocal":false, "models":["text", "vision"], "flashModel":"text"
            })
        );
    }

    #[test]
    fn production_prompt_limit_preserves_page_limits_and_counts_system_and_unicode() {
        let request: AiCompleteRequest =
            serde_json::from_value(json!({"system":"系".repeat(4_000),
            "messages":[{"role":"user","content":"剧".repeat(30_000)}],"production_prompt":true}))
            .unwrap();
        assert!(validate_prompt_length(&request, false).is_err());
        assert!(validate_prompt_length(&request, true).is_ok());
        let at_limit: AiCompleteRequest =
            serde_json::from_value(json!({"system":"系".repeat(4_000),
            "messages":[{"role":"user","content":"剧".repeat(60_000)}]}))
            .unwrap();
        assert!(validate_prompt_length(&at_limit, true).is_ok());
        let too_long: AiCompleteRequest =
            serde_json::from_value(json!({"system":"系".repeat(4_001),
            "messages":[{"role":"user","content":"剧".repeat(60_000)}]}))
            .unwrap();
        assert!(validate_prompt_length(&too_long, true).is_err());
    }

    #[test]
    fn bootstrap_lands_inside_an_existing_head() {
        let page = "<!doctype html><html><head><title>x</title></head><body>hi</body></html>";
        let composed = compose_page(page, &BTreeMap::new());
        let head = composed.find("<head>").expect("head");
        let title = composed.find("<title>").expect("title");
        let bridge = composed.find("window.willdeep").expect("bridge");
        assert!(
            head < bridge && bridge < title,
            "bridge must run before page scripts"
        );
    }

    #[test]
    fn default_theme_style_precedes_the_page_and_follows_the_system_scheme() {
        let page = "<html><head><style>body{background:red}</style></head><body></body></html>";
        let composed = compose_page(page, &BTreeMap::new());
        let defaults = composed
            .find("--willdeep-bg: #ffffff")
            .expect("light defaults");
        let dark = composed
            .find("@media (prefers-color-scheme: dark)")
            .expect("dark defaults");
        let page_style = composed.find("background:red").expect("page style");
        assert!(defaults < dark && dark < page_style, "page styles must win");
        for variable in [
            "--willdeep-fg",
            "--willdeep-secondary",
            "--willdeep-accent",
            "--willdeep-body-font-size",
        ] {
            assert!(composed.contains(variable), "{variable} default missing");
        }
        assert!(composed.contains("accent-color: var(--willdeep-accent)"));
        // 内联 <style> 靠 style-src 'unsafe-inline' 放行，没有 nonce 可漏。
        assert!(
            content_security_policy("http://127.0.0.1:9847")
                .contains("style-src http://127.0.0.1:9847 'unsafe-inline'")
        );
    }

    #[test]
    fn the_bridge_has_one_version_and_capability_list() {
        assert!(!BRIDGE_SCRIPT.contains("'1.0.0'"));
        assert_eq!(
            BRIDGE_SCRIPT.matches("window.willdeep.version =").count(),
            1
        );
        assert_eq!(
            BRIDGE_SCRIPT
                .matches("window.willdeep.capabilities =")
                .count(),
            1
        );
    }

    /// 在 node 里跑一遍桥，模拟父页面推 `theme` 消息。没有 node 的环境跳过。
    #[test]
    fn the_bridge_applies_theme_messages_to_the_root_element() {
        let harness = r#"
const style = { values: {}, colorScheme: '', setProperty(name, value) { this.values[name] = value; } };
const listeners = {};
const parent = { postMessage() {} };
global.CustomEvent = class { constructor(type, init) { this.type = type; this.detail = (init || {}).detail; } };
global.MessageEvent = class { constructor(type, init) { this.type = type; Object.assign(this, init); } };
global.window = {
  parent,
  localStorage: { getItem() { return null; }, setItem() {}, removeItem() {}, clear() {} },
  addEventListener(type, fn) { (listeners[type] = listeners[type] || []).push(fn); },
  dispatchEvent(event) { (listeners[event.type] || []).forEach((fn) => fn(event)); },
};
global.document = { documentElement: { style } };
eval(require('fs').readFileSync(process.argv[2], 'utf8'));
const send = (data, source) => (listeners.message || []).forEach((fn) => fn({ data, source }));
send({ __willdeep: 1, type: 'theme', theme: { colorScheme: 'dark', variables: {
  '--willdeep-bg': '#0b1118', '--willdeep-fg': '#eeeeee', '--willdeep-body-font-size': '14px',
  'color': 'red', '--willdeep-accent': 42 } } }, parent);
send({ __willdeep: 1, type: 'theme', theme: { colorScheme: 'purple', variables: { '--willdeep-fg': '#hijack' } } }, {});
console.log(JSON.stringify({ values: style.values, colorScheme: style.colorScheme }));
"#;
        let Ok(output) = std::process::Command::new("node").arg("--version").output() else {
            eprintln!("node not found; skipping bridge behaviour test");
            return;
        };
        assert!(output.status.success());
        let directory = std::env::temp_dir().join(format!(
            "willdeep-bridge-theme-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&directory).expect("scratch");
        let bridge = directory.join("bridge.js");
        let script = directory.join("harness.js");
        std::fs::write(&bridge, BRIDGE_SCRIPT).expect("bridge");
        std::fs::write(&script, harness).expect("harness");
        let output = std::process::Command::new("node")
            .arg(&script)
            .arg(&bridge)
            .output()
            .expect("run node");
        let _ = std::fs::remove_dir_all(&directory);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let result: Value = serde_json::from_slice(&output.stdout).expect("json");
        assert_eq!(result["colorScheme"], "dark");
        assert_eq!(result["values"]["--willdeep-bg"], "#0b1118");
        assert_eq!(
            result["values"]["--willdeep-fg"], "#eeeeee",
            "messages from anyone but the parent are ignored"
        );
        assert!(
            result["values"].get("color").is_none(),
            "only --willdeep-* names"
        );
        assert!(
            result["values"].get("--willdeep-accent").is_none(),
            "only string values"
        );
    }

    #[test]
    fn fragments_without_a_head_are_wrapped() {
        let composed = compose_page("<div>fragment</div>", &BTreeMap::new());
        assert!(composed.starts_with("<!doctype html>"));
        assert!(composed.contains("window.willdeep"));
        assert!(composed.contains("<div>fragment</div>"));
    }

    #[test]
    fn storage_snapshot_is_injected_for_the_shim() {
        let mut storage = BTreeMap::new();
        storage.insert("arcade.best.tetris".to_owned(), "4200".to_owned());
        let composed = compose_page("<html><head></head><body></body></html>", &storage);
        assert!(composed.contains("__WILLDEEP_STORAGE__"));
        assert!(composed.contains("arcade.best.tetris"));
    }

    #[test]
    fn the_policy_blocks_every_network_egress_the_page_could_attempt() {
        let policy = content_security_policy("http://127.0.0.1:8787");
        // connect-src 是这份策略的重点：页面因此够不着任何端点，
        // 包括宿主自己的 API——要宿主做事只能走 bridge。
        assert!(policy.contains("connect-src 'none'"));
        assert!(policy.contains("form-action 'none'"));
        assert!(policy.contains("frame-src 'none'"));
        assert!(policy.contains("object-src 'none'"));
        // 'self' 在 opaque origin 里不匹配任何东西，用了等于页面加载不了自己的脚本。
        assert!(!policy.contains("'self'"));
    }

    #[test]
    fn unknown_extensions_are_never_sniffed() {
        assert_eq!(mime_for("ui/dist/index.html"), "text/html");
        assert_eq!(mime_for("a/b/c.js"), "text/javascript; charset=utf-8");
        assert_eq!(mime_for("icons/tag.svg"), "image/svg+xml");
        assert_eq!(mime_for("voice.M4A"), "audio/mp4");
        assert_eq!(mime_for("recording.MOV"), "video/quicktime");
        assert_eq!(mime_for("clip.mp4"), "video/mp4");
        assert_eq!(mime_for("clip.webm"), "video/webm");
        assert_eq!(mime_for("weird.xyz"), "application/octet-stream");
        assert_eq!(mime_for("noextension"), "application/octet-stream");
    }

    #[test]
    fn only_opaque_origins_get_a_cors_header() {
        // 沙箱 iframe 报 `Origin: null`，Vite 产物的 crossorigin 脚本非它不可；
        // 而任何带真实 origin 的网页都不该能读到本机插件包的内容。
        let mut sandboxed = HeaderMap::new();
        sandboxed.insert(header::ORIGIN, "null".parse().expect("header"));
        assert_eq!(
            sandbox_cors(&sandboxed).map(|(_, value)| value),
            Some("null".to_owned())
        );

        let mut foreign = HeaderMap::new();
        foreign.insert(
            header::ORIGIN,
            "https://evil.example".parse().expect("header"),
        );
        assert!(sandbox_cors(&foreign).is_none());

        // 同源请求根本不带 Origin，也就不需要放行头。
        assert!(sandbox_cors(&HeaderMap::new()).is_none());
    }

    fn ai_message(role: &str, images: &[&str], videos: &[&str]) -> AiMessage {
        AiMessage {
            role: role.to_owned(),
            content: "check".to_owned(),
            image_paths: images.iter().map(|item| (*item).to_owned()).collect(),
            video_paths: videos.iter().map(|item| (*item).to_owned()).collect(),
        }
    }

    #[test]
    fn media_attachments_are_counted_and_policed_before_any_model_call() {
        assert_eq!(
            media_attachment_count(&[ai_message("user", &[], &[])]),
            Ok(0)
        );
        assert_eq!(
            media_attachment_count(&[ai_message("user", &["/a.png", " /a.png ", ""], &[])]),
            Ok(1),
            "duplicates and blanks do not count"
        );
        // 本宿主没有视频解码器：带视频要拒，不能假装审过。
        assert_eq!(
            media_attachment_count(&[ai_message("user", &[], &["/clip.mp4"])]),
            Err("videosUnsupported")
        );
        let many: Vec<String> = (0..=crate::plugin_ai_media::MAX_IMAGES)
            .map(|index| format!("/{index}.png"))
            .collect();
        let many: Vec<&str> = many.iter().map(String::as_str).collect();
        assert_eq!(
            media_attachment_count(&[ai_message("user", &many, &[])]),
            Err("tooManyImages")
        );
        assert_eq!(
            media_attachment_count(&[ai_message("assistant", &["/a.png"], &[])]),
            Err("mediaOnNonUserMessage")
        );
        // 认不出的角色按 user 处理，和拼消息时一致。
        assert_eq!(
            media_attachment_count(&[ai_message("reviewer", &["/a.png"], &[])]),
            Ok(1)
        );
    }

    #[test]
    fn ai_messages_accept_camel_case_attachment_fields() {
        let message: AiMessage = serde_json::from_value(json!({
            "role": "user", "content": "x", "imagePaths": ["/a.png"], "videoPaths": ["/b.mp4"]
        }))
        .unwrap();
        assert_eq!(message.image_paths, vec!["/a.png".to_owned()]);
        assert_eq!(message.video_paths, vec!["/b.mp4".to_owned()]);
        let plain: AiMessage =
            serde_json::from_value(json!({"role": "user", "content": "x"})).unwrap();
        assert!(plain.image_paths.is_empty() && plain.video_paths.is_empty());
    }

    #[test]
    fn storage_paths_stay_inside_the_storage_directory() {
        let home = FsPath::new("/home/.willdeep");
        let path = storage_path(home, "../../etc/passwd");
        assert!(path.starts_with("/home/.willdeep/plugin-web-storage"));
        // 分隔符与 `..` 段都被净化掉了，结果只能是目录下的一个文件名。
        assert_eq!(path.components().count(), 5);
        assert!(
            !path
                .components()
                .any(|part| part == std::path::Component::ParentDir)
        );
        assert_eq!(
            path.file_name().and_then(|name| name.to_str()),
            Some(".._.._etc_passwd.json")
        );
    }
}

#[cfg(test)]
mod file_picker_tests;

mod file_stream;
mod production_delivery;
