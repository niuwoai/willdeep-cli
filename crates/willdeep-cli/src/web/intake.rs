//! 公网入口（站点、表单、webhook）的管理面。
//!
//! 配置本体仍写在 `config.toml` 的 `[intake]` 段里——入口服务按文件启动，页面上
//! 改完要立刻按新配置重开监听，所以这里保存完会叫 Runtime 里的入口服务重新 apply
//! 一次。独立跑 `willdeep web` 时拿不到那个句柄，只保存并如实提示要重启。
//!
//! 提交记录分两头：成功的提交落成会话，绑定关系在 `intake-sessions.json`；
//! 失败的那部分由入口服务写进 `intake-pending.json`。两边都只读展示。

use super::*;
use crate::config::{IntakeField, IntakeForm, IntakeSettings, IntakeSite, IntakeWebhook};

pub(super) fn routes() -> Router<Arc<WebState>> {
    Router::new()
        .route("/api/intake", get(read).put(write))
        .route("/api/intake/browse", get(browse))
}

/// 表单字段。请求与响应共用一份：页面上编辑的就是入口服务读的那套拼写。
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct FieldView {
    name: String,
    label: String,
    /// `text`、`textarea`、`email`、`tel`、`url`、`date`、`number`、`choice`。
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    required: bool,
    /// 只对 `choice` 有意义。
    #[serde(default)]
    options: Vec<String>,
    /// 只对 `number` 有意义：是否接受小数。
    #[serde(default)]
    allow_decimal: bool,
    /// 只对 `number` 有意义：允许的范围，含端点。
    #[serde(default)]
    min: Option<f64>,
    #[serde(default)]
    max: Option<f64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SiteView {
    slug: String,
    root: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct FormView {
    slug: String,
    title: String,
    workspace: String,
    /// `continue` 续在同一个会话，`new` 每条提交新开一个。
    session: String,
    prompt: String,
    #[serde(default)]
    fields: Vec<FieldView>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct WebhookView {
    slug: String,
    workspace: String,
    session: String,
    prompt: String,
    /// 密钥从哪个环境变量读；密钥本身不进配置文件，也不经这个页面。
    secret_env: String,
}

#[derive(Serialize)]
struct IntakeView {
    enabled: bool,
    listen: String,
    /// 访客最终访问的地址（含协议）；空串表示按监听地址拼。
    public_url: String,
    cloudflare_tunnel: bool,
    tunnel_token_configured: bool,
    tunnel_status: crate::daemon::TunnelStatus,
    /// 配置里开着，但监听起没起来要问 Runtime——端口被占、配置非法都会让它不在跑。
    running: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    running_listen: Option<String>,
    /// 由 Runtime 托管时才能立刻生效；否则保存后要重启。
    runtime_managed: bool,
    /// 这个页面能不能改（只有本机回环可以）。
    writable: bool,
    sites: Vec<SiteView>,
    forms: Vec<FormView>,
    webhooks: Vec<WebhookView>,
    /// 失败投递：谁、什么时候、为什么。
    pending: Vec<PendingRecord>,
    /// 表单与 webhook 现在绑到哪个会话。
    bindings: Vec<BindingView>,
}

#[derive(Serialize, Deserialize)]
struct PendingRecord {
    at: u64,
    slug: String,
    kind: String,
    reason: String,
}

#[derive(Serialize)]
struct BindingView {
    slug: String,
    session_id: String,
}

#[derive(Serialize)]
struct BrowseView {
    path: String,
    directories: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct IntakeRequest {
    enabled: bool,
    listen: String,
    #[serde(default)]
    public_url: Option<String>,
    /// 旧客户端没有这个字段，保留已有开关。
    #[serde(default)]
    cloudflare_tunnel: Option<bool>,
    /// Omit to keep the stored token. An empty string removes it.
    #[serde(default)]
    cloudflare_tunnel_token: Option<String>,
    #[serde(default)]
    sites: Vec<SiteView>,
    #[serde(default)]
    forms: Vec<FormView>,
    #[serde(default)]
    webhooks: Vec<WebhookView>,
}

#[derive(Deserialize)]
struct BrowseQuery {
    #[serde(default)]
    path: Option<String>,
}

impl IntakeRequest {
    /// 页面上填的东西是给人看的，交给入口服务之前转成配置里那套类型。
    fn settings(&self, previous: &IntakeSettings) -> IntakeSettings {
        let cloudflare_tunnel = self.cloudflare_tunnel.unwrap_or(previous.cloudflare_tunnel);
        let default_url = if cloudflare_tunnel {
            &previous.public_url
        } else {
            ""
        };
        IntakeSettings {
            enabled: self.enabled,
            listen: self.listen.trim().to_owned(),
            public_url: self
                .public_url
                .as_deref()
                .unwrap_or(default_url)
                .trim()
                .to_owned(),
            cloudflare_tunnel,
            cloudflare_tunnel_token: match self.cloudflare_tunnel_token.as_deref().map(str::trim) {
                None => previous.cloudflare_tunnel_token.clone(),
                Some("") => None,
                Some(token) => Some(crate::config::IntakeTunnelToken(token.to_owned())),
            },
            sites: self
                .sites
                .iter()
                .map(|site| IntakeSite {
                    slug: site.slug.trim().to_owned(),
                    root: PathBuf::from(site.root.trim()),
                })
                .collect(),
            forms: self
                .forms
                .iter()
                .map(|form| IntakeForm {
                    slug: form.slug.trim().to_owned(),
                    title: form.title.trim().to_owned(),
                    workspace: PathBuf::from(form.workspace.trim()),
                    session: form.session.trim().to_owned(),
                    prompt: form.prompt.trim().to_owned(),
                    fields: form
                        .fields
                        .iter()
                        .map(|field| IntakeField {
                            name: field.name.trim().to_owned(),
                            label: field.label.trim().to_owned(),
                            kind: field.kind.trim().to_owned(),
                            required: field.required,
                            options: field
                                .options
                                .iter()
                                .map(|option| option.trim().to_owned())
                                .filter(|option| !option.is_empty())
                                .collect(),
                            allow_decimal: field.allow_decimal,
                            min: field.min,
                            max: field.max,
                        })
                        .collect(),
                })
                .collect(),
            webhooks: self
                .webhooks
                .iter()
                .map(|hook| IntakeWebhook {
                    slug: hook.slug.trim().to_owned(),
                    workspace: PathBuf::from(hook.workspace.trim()),
                    session: hook.session.trim().to_owned(),
                    prompt: hook.prompt.trim().to_owned(),
                    secret_env: hook.secret_env.trim().to_owned(),
                })
                .collect(),
        }
    }
}

fn site_views(settings: &IntakeSettings) -> Vec<SiteView> {
    settings
        .sites
        .iter()
        .map(|site| SiteView {
            slug: site.slug.clone(),
            root: site.root.display().to_string(),
        })
        .collect()
}

fn form_views(settings: &IntakeSettings) -> Vec<FormView> {
    settings
        .forms
        .iter()
        .map(|form| FormView {
            slug: form.slug.clone(),
            title: form.title.clone(),
            workspace: form.workspace.display().to_string(),
            session: form.session.clone(),
            prompt: form.prompt.clone(),
            fields: form
                .fields
                .iter()
                .map(|field| FieldView {
                    name: field.name.clone(),
                    label: field.label.clone(),
                    kind: field.kind.clone(),
                    required: field.required,
                    options: field.options.clone(),
                    allow_decimal: field.allow_decimal,
                    min: field.min,
                    max: field.max,
                })
                .collect(),
        })
        .collect()
}

fn webhook_views(settings: &IntakeSettings) -> Vec<WebhookView> {
    settings
        .webhooks
        .iter()
        .map(|hook| WebhookView {
            slug: hook.slug.clone(),
            workspace: hook.workspace.display().to_string(),
            session: hook.session.clone(),
            prompt: hook.prompt.clone(),
            secret_env: hook.secret_env.clone(),
        })
        .collect()
}

/// 站点发布只需要一个目录，所以这里只列目录，不列文件。
async fn browse(
    State(state): State<Arc<WebState>>,
    Query(query): Query<BrowseQuery>,
) -> Result<Json<BrowseView>, WebError> {
    if !state.settings_writable {
        return Err(WebError::forbidden(
            "browsing directories is available only from a loopback Web server",
        ));
    }
    let path = match query
        .path
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        Some(value) => PathBuf::from(value),
        None => state.home.clone(),
    };
    let path = std::path::absolute(&path)
        .map_err(|error| WebError::bad_request(format!("invalid path: {error}")))?;
    let entries = std::fs::read_dir(&path).map_err(|error| {
        WebError::bad_request(format!("cannot read {}: {error}", path.display()))
    })?;
    let mut directories = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        // 隐藏目录没有浏览价值，一屏塞满 .git / .cargo 反而更难找。
        if name.starts_with('.') {
            continue;
        }
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            directories.push(name);
        }
    }
    directories.sort();
    directories.truncate(200);
    Ok(Json(BrowseView {
        path: path.display().to_string(),
        directories,
    }))
}

async fn read(State(state): State<Arc<WebState>>) -> Result<Json<IntakeView>, WebError> {
    if !state.settings_writable {
        return Err(WebError::forbidden(
            "reading public intake settings is available only from a loopback Web server",
        ));
    }
    let settings = load_settings(&state.config_path)?;
    let (running_listen, tunnel_status) = match state.intake.as_ref() {
        Some(intake) => intake.runtime_status().await,
        None => (None, crate::daemon::TunnelStatus::Stopped),
    };
    let running_listen = running_listen.map(|address| address.to_string());
    Ok(Json(IntakeView {
        enabled: settings.enabled,
        listen: settings.listen.clone(),
        public_url: settings.public_url.clone(),
        cloudflare_tunnel: settings.cloudflare_tunnel,
        tunnel_token_configured: settings
            .cloudflare_tunnel_token
            .as_ref()
            .is_some_and(|token| !token.0.trim().is_empty()),
        tunnel_status,
        running: running_listen.is_some(),
        running_listen,
        runtime_managed: state.intake.is_some(),
        writable: state.settings_writable,
        sites: site_views(&settings),
        forms: form_views(&settings),
        webhooks: webhook_views(&settings),
        pending: load_pending(&state.home),
        bindings: load_bindings(&state.home),
    }))
}

async fn write(
    State(state): State<Arc<WebState>>,
    Json(request): Json<IntakeRequest>,
) -> Result<Json<IntakeView>, WebError> {
    if !state.settings_writable {
        return Err(WebError::forbidden(
            "public intake settings are available only from a loopback Web server",
        ));
    }
    let guard = state.settings_write_lock.lock().await;
    let needs_previous = request.cloudflare_tunnel.is_none()
        || request.public_url.is_none()
        || request.cloudflare_tunnel_token.is_none();
    let previous = if needs_previous && state.config_path.exists() {
        load_settings(&state.config_path)?
    } else {
        IntakeSettings::default()
    };
    let settings = request.settings(&previous);
    crate::config::validate_intake(&settings)
        .map_err(|error| WebError::bad_request(error.to_string()))?;
    // 站点目录必须是真实目录：配一个打不开的路径，入口服务会一直 404 而没有解释。
    for site in &settings.sites {
        if !site.root.is_dir() {
            return Err(WebError::bad_request(format!(
                "site {} root is not a directory: {}",
                site.slug,
                site.root.display()
            )));
        }
    }
    save_settings(&state.config_path, &state.home, &settings).map_err(WebError::from_anyhow)?;
    if let Some(intake) = state.intake.as_ref() {
        // 配置已经生效了；重开监听失败时入口服务会自己打日志，页面状态照实反映。
        intake.apply(&state.config_path).await;
    }
    drop(guard);
    read(State(state)).await
}

/// 读 `[intake]`。配置文件里没有这一段时按默认值（关闭、回环地址）。
fn load_settings(path: &std::path::Path) -> Result<IntakeSettings, WebError> {
    if matches!(path.try_exists(), Ok(false)) {
        return Ok(IntakeSettings::default());
    }
    match crate::config::LoadedConfig::load(Some(path)) {
        Ok(loaded) => Ok(loaded.file.intake),
        Err(error) => Err(WebError::from_anyhow(anyhow::anyhow!(
            "cannot read configuration: {error:#}"
        ))),
    }
}

fn load_pending(home: &std::path::Path) -> Vec<PendingRecord> {
    let Ok(bytes) = std::fs::read(home.join("intake-pending.json")) else {
        return Vec::new();
    };
    serde_json::from_slice::<Vec<PendingRecord>>(&bytes).unwrap_or_default()
}

fn load_bindings(home: &std::path::Path) -> Vec<BindingView> {
    #[derive(Deserialize)]
    struct Binding {
        session_id: uuid::Uuid,
    }
    let Ok(bytes) = std::fs::read(home.join("intake-sessions.json")) else {
        return Vec::new();
    };
    let Ok(stored) = serde_json::from_slice::<HashMap<String, Binding>>(&bytes) else {
        return Vec::new();
    };
    let mut bindings: Vec<BindingView> = stored
        .into_iter()
        .map(|(key, binding)| BindingView {
            slug: key,
            session_id: binding.session_id.to_string(),
        })
        .collect();
    bindings.sort_by(|a, b| a.slug.cmp(&b.slug));
    bindings
}

/// 把 `[intake]` 段整体换掉，其余内容和注释原样保留。
///
/// 只做行级手术：凡是 `[intake]`、`[intake.*]`、`[[intake.*]]` 开头的段落连同
/// 段内内容一起摘掉，再把新序列化的块追加到文件末尾。段内的注释会一起消失
/// ——页面上会提示这一点。调用方先用 [`merge_unknown_intake_keys`] 把旧文件里
/// 本版本不认识的键合并进新块，避免编辑时静默丢掉新客户端写入的字段。
fn splice_intake(original: &str, block: &str) -> String {
    let mut kept = String::with_capacity(original.len() + block.len());
    let mut dropping = false;
    for line in original.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with('[') {
            let header = trimmed
                .trim_start_matches("[[")
                .trim_start_matches('[')
                .trim_end_matches(']')
                .trim()
                .split('.')
                .map(str::trim)
                .collect::<Vec<_>>();
            dropping = header.first() == Some(&"intake");
        }
        if !dropping {
            kept.push_str(line);
            kept.push('\n');
        }
    }
    let kept = kept.trim_end();
    if kept.is_empty() {
        block.to_owned()
    } else {
        format!("{kept}\n\n{block}")
    }
}

/// 数字边界写回 TOML：整数值用整数，别把 `min = 1` 改写成 `min = 1.0`。
fn toml_number(value: f64) -> toml::Value {
    if value.fract() == 0.0 && value.abs() < 9_007_199_254_740_992.0 {
        toml::Value::Integer(value as i64)
    } else {
        toml::Value::Float(value)
    }
}

fn settings_block(settings: &IntakeSettings) -> anyhow::Result<String> {
    let sites: Vec<toml::Value> = settings
        .sites
        .iter()
        .map(|site| {
            let mut table = toml::Table::new();
            table.insert("slug".to_owned(), toml::Value::String(site.slug.clone()));
            table.insert(
                "root".to_owned(),
                toml::Value::String(site.root.display().to_string()),
            );
            toml::Value::Table(table)
        })
        .collect();
    let forms: Vec<toml::Value> = settings
        .forms
        .iter()
        .map(|form| {
            let fields: Vec<toml::Value> = form
                .fields
                .iter()
                .map(|field| {
                    let mut table = toml::Table::new();
                    table.insert("name".to_owned(), toml::Value::String(field.name.clone()));
                    table.insert("label".to_owned(), toml::Value::String(field.label.clone()));
                    table.insert("type".to_owned(), toml::Value::String(field.kind.clone()));
                    table.insert("required".to_owned(), toml::Value::Boolean(field.required));
                    if !field.options.is_empty() {
                        table.insert(
                            "options".to_owned(),
                            toml::Value::Array(
                                field
                                    .options
                                    .iter()
                                    .map(|option| toml::Value::String(option.clone()))
                                    .collect(),
                            ),
                        );
                    }
                    // 数字的附加项只写给数字字段：写到别的类型上会被配置校验拒绝。
                    if field.kind == "number" {
                        if field.allow_decimal {
                            table.insert("allow_decimal".to_owned(), toml::Value::Boolean(true));
                        }
                        if let Some(min) = field.min {
                            table.insert("min".to_owned(), toml_number(min));
                        }
                        if let Some(max) = field.max {
                            table.insert("max".to_owned(), toml_number(max));
                        }
                    }
                    toml::Value::Table(table)
                })
                .collect();
            let mut table = toml::Table::new();
            table.insert("slug".to_owned(), toml::Value::String(form.slug.clone()));
            table.insert("title".to_owned(), toml::Value::String(form.title.clone()));
            table.insert(
                "workspace".to_owned(),
                toml::Value::String(form.workspace.display().to_string()),
            );
            table.insert(
                "session".to_owned(),
                toml::Value::String(form.session.clone()),
            );
            table.insert(
                "prompt".to_owned(),
                toml::Value::String(form.prompt.clone()),
            );
            table.insert("fields".to_owned(), toml::Value::Array(fields));
            toml::Value::Table(table)
        })
        .collect();
    let webhooks: Vec<toml::Value> = settings
        .webhooks
        .iter()
        .map(|hook| {
            let mut table = toml::Table::new();
            table.insert("slug".to_owned(), toml::Value::String(hook.slug.clone()));
            table.insert(
                "workspace".to_owned(),
                toml::Value::String(hook.workspace.display().to_string()),
            );
            table.insert(
                "session".to_owned(),
                toml::Value::String(hook.session.clone()),
            );
            table.insert(
                "prompt".to_owned(),
                toml::Value::String(hook.prompt.clone()),
            );
            table.insert(
                "secret_env".to_owned(),
                toml::Value::String(hook.secret_env.clone()),
            );
            toml::Value::Table(table)
        })
        .collect();
    let mut intake = toml::Table::new();
    intake.insert("enabled".to_owned(), toml::Value::Boolean(settings.enabled));
    intake.insert(
        "listen".to_owned(),
        toml::Value::String(settings.listen.clone()),
    );
    let public_url = settings.public_url.trim();
    if !public_url.is_empty() {
        intake.insert(
            "public_url".to_owned(),
            toml::Value::String(public_url.to_owned()),
        );
    }
    if settings.cloudflare_tunnel {
        intake.insert("cloudflare_tunnel".to_owned(), toml::Value::Boolean(true));
    }
    if let Some(token) = &settings.cloudflare_tunnel_token {
        intake.insert(
            "cloudflare_tunnel_token".to_owned(),
            toml::Value::String(token.0.clone()),
        );
    }
    if !sites.is_empty() {
        intake.insert("sites".to_owned(), toml::Value::Array(sites));
    }
    if !forms.is_empty() {
        intake.insert("forms".to_owned(), toml::Value::Array(forms));
    }
    if !webhooks.is_empty() {
        intake.insert("webhooks".to_owned(), toml::Value::Array(webhooks));
    }
    let mut root = toml::Table::new();
    root.insert("intake".to_owned(), toml::Value::Table(intake));
    Ok(toml::to_string_pretty(&toml::Value::Table(root))?
        .trim_end()
        .to_owned())
}

/// `[intake]` 段是整段重建的：把原文里本版本不认识的键合并回来，避免用
/// 旧客户端编辑公网入口时静默删掉新客户端写入的字段。数组按 `slug` / `name`
/// 身份键对齐后递归合并；文档里已删掉的元素不会复活。
fn merge_unknown_intake_keys(original: &str, block: &str) -> anyhow::Result<String> {
    if original.trim().is_empty() {
        return Ok(block.to_owned());
    }
    let old: toml::Value = toml::from_str(original)
        .map_err(|error| anyhow::anyhow!("cannot parse the existing configuration: {error}"))?;
    let Some(old_intake) = old.get("intake") else {
        return Ok(block.to_owned());
    };
    let mut new: toml::Value = toml::from_str(block)?;
    let Some(new_intake) = new.get_mut("intake") else {
        return Ok(block.to_owned());
    };
    merge_keep_unknown(old_intake, new_intake, IntakeNode::Root);
    Ok(toml::to_string_pretty(&new)?.trim_end().to_owned())
}

/// 合并时要知道当前表里哪些键是本版本认识的。认识的键以新块为准（用户可能
/// 刚把它清空），不认识的键才从旧块搬回来。这张表必须和 [`settings_block`]
/// 同步；漏掉的键会被当成未知键保留，不会丢数据。
#[derive(Clone, Copy)]
enum IntakeNode {
    Root,
    Site,
    Form,
    Field,
    Webhook,
}

impl IntakeNode {
    fn known(self) -> &'static [&'static str] {
        match self {
            Self::Root => &[
                "enabled",
                "listen",
                "public_url",
                "cloudflare_tunnel",
                "cloudflare_tunnel_token",
                "sites",
                "forms",
                "webhooks",
            ],
            Self::Site => &["slug", "root"],
            Self::Form => &["slug", "title", "workspace", "session", "prompt", "fields"],
            Self::Field => &[
                "name",
                "label",
                "type",
                "required",
                "options",
                "allow_decimal",
                "min",
                "max",
            ],
            Self::Webhook => &["slug", "workspace", "session", "prompt", "secret_env"],
        }
    }

    fn child(self, key: &str) -> Option<Self> {
        match (self, key) {
            (Self::Root, "sites") => Some(Self::Site),
            (Self::Root, "forms") => Some(Self::Form),
            (Self::Form, "fields") => Some(Self::Field),
            (Self::Root, "webhooks") => Some(Self::Webhook),
            _ => None,
        }
    }
}

fn merge_keep_unknown(old: &toml::Value, new: &mut toml::Value, node: IntakeNode) {
    match (old, new) {
        (toml::Value::Table(old_table), toml::Value::Table(new_table)) => {
            for (key, value) in old_table {
                if node.known().contains(&key.as_str()) {
                    if let Some(new_value) = new_table.get_mut(key)
                        && let Some(child) = node.child(key)
                    {
                        merge_keep_unknown(value, new_value, child);
                    }
                    // 已知键在新块里缺席表示用户清空了它，不能从旧块复活。
                } else if !new_table.contains_key(key) {
                    new_table.insert(key.clone(), value.clone());
                }
            }
        }
        (toml::Value::Array(old_items), toml::Value::Array(new_items)) => {
            for new_item in new_items {
                let Some(identity) = table_identity(new_item) else {
                    continue;
                };
                let Some(old_item) = old_items
                    .iter()
                    .find(|old_item| table_identity(old_item).as_ref() == Some(&identity))
                else {
                    continue;
                };
                merge_keep_unknown(old_item, new_item, node);
            }
        }
        _ => {}
    }
}

fn table_identity(value: &toml::Value) -> Option<(String, String)> {
    let table = value.as_table()?;
    ["slug", "name"].iter().find_map(|key| {
        table
            .get(*key)
            .and_then(toml::Value::as_str)
            .map(|value| ((*key).to_owned(), value.to_owned()))
    })
}

fn save_settings(
    config_path: &std::path::Path,
    home: &std::path::Path,
    settings: &IntakeSettings,
) -> anyhow::Result<()> {
    // 读不出来 ≠ 文件是空的。只有「文件不存在」才按空配置处理；编码或权限错误
    // 原样上抛，否则 splice_intake 会把整份配置换成只剩 [intake] 的一小段。
    let original = match std::fs::read_to_string(config_path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(error) => {
            return Err(
                anyhow::Error::new(error).context(format!("cannot read {}", config_path.display()))
            );
        }
    };
    let next = splice_intake(
        &original,
        &merge_unknown_intake_keys(&original, &settings_block(settings)?)?,
    );
    // 整个文件重新解析一遍：段外的内容一个字都没动，出错只可能是我们拼错了。
    crate::config::parse_config_text(&next)
        .map_err(|error| anyhow::anyhow!("the edited configuration would not parse: {error}"))?;
    backup_config(config_path, home, &original)?;
    write_atomic(config_path, &next)
}

/// 先写临时文件再 rename，中途失败不会留下半个配置文件。
fn write_atomic(path: &std::path::Path, text: &str) -> anyhow::Result<()> {
    let directory = path
        .parent()
        .ok_or_else(|| anyhow::anyhow!("configuration path has no parent"))?;
    let temporary = directory.join(format!(".config-{}.tmp", uuid::Uuid::new_v4()));
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&temporary)?;
    let written = file.write_all(text.as_bytes());
    drop(file);
    if let Err(error) = written.and_then(|()| std::fs::rename(&temporary, path)) {
        if let Err(cleanup) = std::fs::remove_file(&temporary) {
            eprintln!("Intake: cannot clean up temporary configuration: {cleanup}");
        }
        return Err(error.into());
    }
    Ok(())
}

fn backup_config(
    config_path: &std::path::Path,
    home: &std::path::Path,
    original: &str,
) -> anyhow::Result<()> {
    if !config_path.is_file() {
        return Ok(());
    }
    let directory = home.join("plugin-data/willdeep-config/backups");
    std::fs::create_dir_all(&directory)?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|value| value.as_secs())
        .unwrap_or_default();
    let name = config_path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "config.toml".to_owned());
    let target = directory.join(format!("{name}-{stamp}.bak"));
    if !target.exists() {
        write_atomic(&target, original)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 测试里的「绝对路径」按平台取：Windows 上 `/srv/blog` 既不是绝对路径
    /// 也没有盘符，配置校验会拒绝它。
    fn absolute(name: &str) -> PathBuf {
        std::env::temp_dir().join(name)
    }

    #[test]
    fn fresh_intake_is_disabled_without_creating_configuration() {
        let path = std::env::temp_dir().join(format!("absent-{}.toml", uuid::Uuid::new_v4()));
        assert!(!load_settings(&path).unwrap().enabled);
        assert!(!path.exists());
    }

    fn settings() -> IntakeSettings {
        IntakeSettings {
            enabled: true,
            listen: "127.0.0.1:9857".to_owned(),
            public_url: "https://intake.example.com".to_owned(),
            cloudflare_tunnel: false,
            cloudflare_tunnel_token: None,
            sites: vec![IntakeSite {
                slug: "blog".to_owned(),
                root: absolute("willdeep-intake-site"),
            }],
            forms: vec![IntakeForm {
                slug: "apply".to_owned(),
                title: "申请".to_owned(),
                workspace: absolute("willdeep-intake-workspace"),
                session: "continue".to_owned(),
                prompt: "收到一份新申请".to_owned(),
                fields: vec![IntakeField {
                    name: "email".to_owned(),
                    label: "邮箱".to_owned(),
                    kind: "email".to_owned(),
                    required: true,
                    options: Vec::new(),
                    allow_decimal: false,
                    min: None,
                    max: None,
                }],
            }],
            webhooks: Vec::new(),
        }
    }

    #[test]
    fn splice_replaces_only_the_intake_sections() {
        let original = "# 顶部注释\n[agent]\napproval = \"smart\"\n\n[intake]\nenabled = false\n\n[[intake.sites]]\nslug = \"old\"\nroot = \"/old\"\n\n[ui]\nmode = \"full\"\n";
        let next = splice_intake(original, &settings_block(&settings()).unwrap());
        assert!(next.contains("# 顶部注释"));
        assert!(next.contains("[agent]"));
        assert!(next.contains("[ui]"));
        assert!(!next.contains("slug = \"old\""));
        assert!(next.contains("[[intake.sites]]") || next.contains("[intake.sites]"));
        let parsed: toml::Value = toml::from_str(&next).expect("edited configuration parses");
        assert_eq!(
            parsed
                .get("intake")
                .and_then(|intake| intake.get("enabled")),
            Some(&toml::Value::Boolean(true))
        );
        assert_eq!(
            parsed
                .get("intake")
                .and_then(|intake| intake.get("public_url"))
                .and_then(toml::Value::as_str),
            Some("https://intake.example.com")
        );
        assert_eq!(
            parsed
                .get("agent")
                .and_then(|agent| agent.get("approval"))
                .and_then(toml::Value::as_str),
            Some("smart")
        );
    }

    #[test]
    fn empty_file_gets_just_the_intake_block() {
        let block = "[intake]\nenabled = false\nlisten = \"127.0.0.1:9857\"";
        assert_eq!(splice_intake("", block), block);
    }

    #[test]
    fn saving_intake_preserves_unknown_fields_from_newer_clients() {
        let original = r#"version = 1
[intake]
enabled = true
listen = "127.0.0.1:9857"
future_field = "keep"

[[intake.sites]]
slug = "blog"
root = "/tmp/blog"
future_site_key = 42

[[intake.forms]]
slug = "apply"
title = "申请"
workspace = "/tmp/apply"
future_form_key = true

[[intake.forms.fields]]
name = "email"
label = "邮箱"
type = "email"
required = true
future_field_key = "keep"
"#;
        let merged =
            merge_unknown_intake_keys(original, &settings_block(&settings()).unwrap()).unwrap();
        let parsed: toml::Value = toml::from_str(&merged).unwrap();
        let intake = parsed.get("intake").expect("intake table");
        assert_eq!(
            intake.get("future_field").and_then(toml::Value::as_str),
            Some("keep")
        );
        let site = intake
            .get("sites")
            .and_then(toml::Value::as_array)
            .and_then(|sites| {
                sites
                    .iter()
                    .find(|site| site.get("slug").and_then(toml::Value::as_str) == Some("blog"))
            })
            .expect("blog site");
        assert_eq!(
            site.get("future_site_key")
                .and_then(toml::Value::as_integer),
            Some(42)
        );
        let form = intake
            .get("forms")
            .and_then(toml::Value::as_array)
            .and_then(|forms| {
                forms
                    .iter()
                    .find(|form| form.get("slug").and_then(toml::Value::as_str) == Some("apply"))
            })
            .expect("apply form");
        assert_eq!(
            form.get("future_form_key").and_then(toml::Value::as_bool),
            Some(true)
        );
        let field = form
            .get("fields")
            .and_then(toml::Value::as_array)
            .and_then(|fields| {
                fields
                    .iter()
                    .find(|field| field.get("name").and_then(toml::Value::as_str) == Some("email"))
            })
            .expect("email field");
        assert_eq!(
            field.get("future_field_key").and_then(toml::Value::as_str),
            Some("keep")
        );
    }

    #[test]
    fn saving_intake_does_not_resurrect_cleared_known_fields() {
        let original = "version = 1\n[intake]\nenabled = false\nlisten = \"127.0.0.1:9857\"\npublic_url = \"https://old.example\"\ncloudflare_tunnel = true\n";
        let mut settings = settings();
        settings.enabled = false;
        settings.public_url.clear();
        settings.cloudflare_tunnel = false;
        let merged =
            merge_unknown_intake_keys(original, &settings_block(&settings).unwrap()).unwrap();
        let parsed: toml::Value = toml::from_str(&merged).unwrap();
        let intake = parsed.get("intake").expect("intake table");
        assert_eq!(
            intake.get("enabled").and_then(toml::Value::as_bool),
            Some(false)
        );
        assert!(intake.get("public_url").is_none(), "{merged}");
        assert!(intake.get("cloudflare_tunnel").is_none(), "{merged}");
    }

    #[test]
    fn intake_tunnel_round_trips_and_legacy_requests_preserve_it() {
        let mut previous = settings();
        let legacy: IntakeRequest =
            serde_json::from_str(r#"{"enabled":true,"listen":"127.0.0.1:9857"}"#).unwrap();
        assert!(legacy.settings(&previous).public_url.is_empty());

        previous.cloudflare_tunnel = true;
        let updated = legacy.settings(&previous);
        assert!(updated.cloudflare_tunnel);
        assert_eq!(updated.public_url, previous.public_url);
        let block = settings_block(&updated).unwrap();
        let round_trip = crate::config::parse_config_text(&block).unwrap();
        assert!(round_trip.intake.cloudflare_tunnel);
        assert!(!block.contains("TUNNEL_TOKEN"));

        let disable: IntakeRequest = serde_json::from_str(
            r#"{"enabled":true,"listen":"127.0.0.1:9857","cloudflare_tunnel":false}"#,
        )
        .unwrap();
        let block = settings_block(&disable.settings(&previous)).unwrap();
        assert!(!block.contains("cloudflare_tunnel"));
    }

    #[test]
    fn intake_tunnel_token_is_preserved_replaced_and_removed() {
        let mut previous = settings();
        let fake = uuid::Uuid::new_v4().to_string();
        let replace: IntakeRequest = serde_json::from_value(serde_json::json!({
            "enabled": true, "listen": previous.listen, "cloudflare_tunnel_token": fake,
        }))
        .unwrap();
        previous = replace.settings(&previous);
        assert!(!format!("{previous:?}").contains(&fake));
        let omitted: IntakeRequest =
            serde_json::from_str(r#"{"enabled":true,"listen":"127.0.0.1:9857"}"#).unwrap();
        let block = settings_block(&omitted.settings(&previous)).unwrap();
        let parsed = crate::config::parse_config_text(&block).unwrap().intake;
        assert!(
            parsed
                .cloudflare_tunnel_token
                .as_ref()
                .is_some_and(|token| token.0 == fake)
        );
        let remove: IntakeRequest = serde_json::from_str(
            r#"{"enabled":true,"listen":"127.0.0.1:9857","cloudflare_tunnel_token":""}"#,
        )
        .unwrap();
        assert!(remove.settings(&parsed).cloudflare_tunnel_token.is_none());
    }

    #[test]
    fn an_empty_public_url_is_not_written_back() {
        let mut settings = settings();
        settings.public_url = "  ".to_owned();
        let block = settings_block(&settings).unwrap();
        assert!(!block.contains("public_url"));
    }

    #[test]
    fn number_bounds_round_trip_as_toml_numbers() {
        let mut settings = settings();
        settings.forms[0].fields.push(IntakeField {
            name: "age".to_owned(),
            label: "年龄".to_owned(),
            kind: "number".to_owned(),
            required: true,
            options: Vec::new(),
            allow_decimal: true,
            min: Some(18.0),
            max: Some(99.5),
        });
        let block = settings_block(&settings).unwrap();
        assert!(block.contains("min = 18\n"), "{block}");
        assert!(block.contains("max = 99.5"), "{block}");
        assert!(block.contains("allow_decimal = true"), "{block}");
        let parsed: crate::config::ConfigFile = toml::from_str(&block).expect("block parses");
        let field = &parsed.intake.forms[0].fields[1];
        assert_eq!(field.min, Some(18.0));
        assert_eq!(field.max, Some(99.5));
        assert!(field.allow_decimal);
        crate::config::validate_intake(&parsed.intake).expect("written block validates");
    }

    #[test]
    fn an_unreadable_config_is_never_replaced_with_only_the_intake_block() {
        let root = std::env::temp_dir().join(format!("willdeep-intake-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let config = root.join("config.toml");
        let broken = [0xff, 0xfe, 0x00, 0x41];
        std::fs::write(&config, broken).unwrap();

        let error = save_settings(&config, &root, &settings())
            .expect_err("an unreadable configuration must fail instead of being replaced");
        assert!(error.to_string().contains("config.toml"), "{error}");
        assert_eq!(std::fs::read(&config).unwrap(), broken);
        std::fs::remove_dir_all(root).unwrap();
    }
}
