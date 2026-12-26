use std::io::{self, IsTerminal, Write};
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde_json::Value;
use uuid::Uuid;

use crate::{config, credentials};
use zeroize::Zeroizing;

const SOME_IM_ORIGIN: &str = "https://some.im";
const CLIENT_ID: &str = "willdeep";
const DEVICE_CODE_ALPHABET: &[u8; 32] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
const DEVICE_CODE_GROUP_LEN: usize = 4;

fn format_browser_device_code(random: &[u8]) -> String {
    let symbols: String = random
        .iter()
        .map(|byte| DEVICE_CODE_ALPHABET[usize::from(*byte) % DEVICE_CODE_ALPHABET.len()] as char)
        .collect();
    format!(
        "WD-{}-{}",
        &symbols[..DEVICE_CODE_GROUP_LEN],
        &symbols[DEVICE_CODE_GROUP_LEN..]
    )
}

fn browser_device_code() -> String {
    let random = Uuid::new_v4();
    // UUID variant bits are above the five random bits used for each symbol.
    format_browser_device_code(&random.as_bytes()[8..])
}

fn check_browser_status(status: reqwest::StatusCode) -> Result<()> {
    if status.is_client_error() && status != reqwest::StatusCode::TOO_MANY_REQUESTS {
        bail!(
            "some.im 浏览器配对状态请求被拒绝 (HTTP {})",
            status.as_u16()
        );
    }
    Ok(())
}

/// Returns true when the user chose the browser configuration flow.
pub async fn run(explicit_path: Option<&Path>) -> Result<bool> {
    if !io::stdin().is_terminal() {
        bail!("first-use setup needs an interactive terminal; pass --config or provider flags");
    }
    println!("WillDeep 首次设置");
    println!(
        "1) 打开 WebApp，在内置配置页添加 Provider 和模型（推荐）\n2) some.im 浏览器登录\n3) 在终端填写 API Base / API Key"
    );
    let choice = prompt("选择 [1]: ")?;
    if choice.trim().is_empty() || choice.trim() == "1" {
        println!("将在本机启动 WebApp，终端会给出配置地址；保存配置后自动继续启动命令行。");
        return Ok(true);
    }
    let home = crate::willdeep_home()?;
    let (provider, base, auth, model) = if choice.trim() == "2" {
        anyhow::ensure!(
            credentials::CAN_REMEMBER,
            "本机无法保存登录密钥，请选择 3 并使用环境变量"
        );
        let (provider, base, key, model) = some_im_login(&home).await?;
        (
            provider,
            base,
            Authorization::Managed(credentials::Secret::new(key)?),
            model,
        )
    } else if choice.trim() == "3" {
        let base = validate_api_base(&required("API Base（例如 https://example.com/v3/）: ")?)?;
        let model = validate_model(&required("模型名: ")?)?;
        let auth = match crate::credential_api::origin(&base) {
            Ok(origin) if credentials::CAN_REMEMBER => {
                println!("default · {origin} · API Key 将加密存入本地密钥库");
                Authorization::Managed(hidden_key()?)
            }
            _ => {
                println!(
                    "当前地址不使用本地加密密钥库（仅 HTTPS 地址支持本地加密存储），将改用环境变量。"
                );
                let name = required("请输入已设置密钥的环境变量名，请勿输入密钥本身: ")?;
                crate::provider_cmd::ensure_env_name(&name).context("环境变量名无效")?;
                anyhow::ensure!(
                    std::env::var(&name).is_ok_and(|value| !value.trim().is_empty()),
                    "环境变量 `{name}` 未设置或为空，请先 export {name}=<你的密钥> 后重试"
                );
                Authorization::Environment(name)
            }
        };
        ("openai-compatible".to_owned(), base, auth, model)
    } else {
        bail!("请选择 1、2 或 3");
    };
    let path = explicit_path
        .map(Path::to_path_buf)
        .unwrap_or(config::default_config_path()?);
    write_config(&home, &path, &provider, &base, auth, &model).await?;
    println!("配置已保存到 {}（权限仅当前用户可读写）", path.display());
    Ok(false)
}

pub(crate) async fn needs_web_setup(cli: &crate::Cli) -> bool {
    if crate::magpie_integration::claims_configuration(cli) {
        return false;
    }
    let path = cli
        .config
        .clone()
        .or_else(|| config::default_config_path().ok());
    let Some(path) = path else {
        return false;
    };
    !crate::zero_config_ready(cli)
        && !crate::web::setup_ready(&path, cli, crate::willdeep_home().ok().as_deref()).await
}

/// An existing HTTPS profile with a missing key need not open a browser.
/// This runs before the TUI owns the terminal. Never prompt scripts or use
/// an origin chosen by an override, an integration, or an unset env binding.
pub(crate) async fn offer_missing_key(cli: &crate::Cli) -> Result<bool> {
    if !credentials::CAN_REMEMBER
        || cli.no_tui
        || cli.web_input_json
        || !cli.prompt.is_empty()
        || !io::stdin().is_terminal()
        || !io::stdout().is_terminal()
    {
        return Ok(false);
    }
    let Ok(loaded) = config::LoadedConfig::load(cli.config.as_deref()) else {
        return Ok(false);
    };
    let Ok(route) = crate::magpie_integration::resolve_route(cli, &loaded, None).await else {
        return Ok(false);
    };
    let (Some(service), Some(profile)) = (route.name, route.profile) else {
        return Ok(false);
    };
    if !route.config.api_key.is_empty()
        || profile.api_key_env.is_some()
        || profile.api_base_env.is_some()
        || !crate::web::safe_provider_id(&service)
        || service == crate::magpie_integration::PROFILE_ID
    {
        return Ok(false);
    }
    let Ok(target) = crate::credential_api::provider_origin(&service, &route.config.base_url)
    else {
        return Ok(false);
    };
    let home = crate::willdeep_home()?;
    if credentials::configured(&home, &service, &target).await? {
        return Ok(true);
    }
    println!("{service} · {target} 尚未配置 API Key。");
    if !prompt("按 Enter 输入并存入本地密钥库，或输入 w 打开 Web 设置: ")?
        .trim()
        .is_empty()
    {
        return Ok(false);
    }
    credentials::install_new(&home, &service, &target, hidden_key()?).await?;
    Ok(true)
}

/// Keep the local configuration WebApp alive only for this CLI process.
pub(crate) struct SetupServer(tokio::task::JoinHandle<Result<()>>);

impl Drop for SetupServer {
    fn drop(&mut self) {
        self.0.abort();
    }
}

pub(crate) async fn configure_in_browser(cli: &crate::Cli) -> Result<SetupServer> {
    if !io::stdin().is_terminal() {
        bail!("first-use setup needs an interactive terminal; pass --config or provider flags");
    }
    let config_path =
        std::path::absolute(cli.config.clone().unwrap_or(config::default_config_path()?))?;
    let loaded = config::LoadedConfig::load(cli.config.as_deref())?;
    // Setup only needs a loopback IP; the port is forced ephemeral below.
    let mut listen = config::resolve_web_listen(cli.listen, None, &loaded.file.web.listen)?;
    if !listen.ip().is_loopback() {
        bail!("Provider setup requires a loopback listen address");
    }
    let workspace = cli
        .workspace
        .clone()
        .unwrap_or(std::env::current_dir()?)
        .canonicalize()?;
    // A dedicated ephemeral port avoids taking over an existing user's WebApp.
    listen.set_port(0);
    let (started, ready) = tokio::sync::oneshot::channel();
    let home = crate::willdeep_home()?;
    let server = SetupServer(tokio::spawn(crate::web::serve(crate::web::WebConfig {
        listen,
        config_path: config_path.clone(),
        integration_default: cli.config.is_none(),
        profile: cli.profile.clone(),
        workspaces: vec![workspace],
        home: home.clone(),
        language: crate::i18n::Language::parse(cli.language.as_deref())?,
        open_setup: true,
        setup_started: Some(started),
        intake: None,
    })));
    let address = tokio::time::timeout(Duration::from_secs(30), ready)
        .await
        .context("等待配置 WebApp 启动超时")?
        .context("配置 WebApp 启动失败，请使用 --web 查看错误")?;
    println!(
        "尚未配置 Provider。WebApp 已提供内置快速设置。\n请打开配置地址：http://{address}/?setup=1#configuration\n添加 Provider、模型并设置默认模型后，终端会自动继续。\n配置文件：{}\n终端正在等待保存配置，完成后自动继续；按 Ctrl+C 取消。",
        config_path.display()
    );
    println!(
        "完整配置工作台的校验、备份和模型列表服务需要 Ruby；快速模型设置不依赖 Ruby。缺少 Ruby 或无法使用浏览器时，可取消后运行 willdeep --onboarding，选择 3 在终端配置。"
    );
    loop {
        if crate::web::setup_ready(&config_path, cli, Some(&home)).await {
            println!("Provider 配置已就绪，继续启动命令行。");
            return Ok(server);
        }
        if server.0.is_finished() {
            bail!("配置 WebApp 已停止，请重新运行 willdeep");
        }
        tokio::select! {
            result = tokio::signal::ctrl_c() => {
                result?;
                bail!("已取消首次配置");
            }
            _ = tokio::time::sleep(Duration::from_millis(500)) => {}
        }
    }
}

pub(crate) fn open_browser(url: &str) -> bool {
    #[cfg(target_os = "macos")]
    let result = std::process::Command::new("open").arg(url).status();
    #[cfg(target_os = "windows")]
    let result = std::process::Command::new("rundll32.exe")
        .args(["url.dll,FileProtocolHandler", url])
        .status();
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let result = std::process::Command::new("xdg-open").arg(url).status();
    result.is_ok_and(|status| status.success())
}

pub(crate) async fn agent_customer_login(home: &Path) -> Result<()> {
    some_im_login(home).await?;
    crate::agent_registry::service::CustomerSession::load(home)?;
    Ok(())
}

async fn some_im_login(home: &Path) -> Result<(String, String, String, String)> {
    let secret = std::env::var("WILLDEEP_CLIENT_LOGIN_SECRET").unwrap_or_default();
    if secret.trim().is_empty() {
        bail!(
            "浏览器登录需要 WILLDEEP_CLIENT_LOGIN_SECRET；它是客户端凭据，不能写进仓库。也可重跑 --onboarding 选择手动 API Key"
        )
    }
    let code = browser_device_code();
    let pair_token = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let mut url = reqwest::Url::parse(&format!("{SOME_IM_ORIGIN}/customer/login"))?;
    let next = format!(
        "/customer?willdeep_return=1&code={code}&device_code={code}&willdeep_device_code={code}&pair_token={pair_token}&willdeep_pair_token={pair_token}"
    );
    url.query_pairs_mut()
        .append_pair("client_id", CLIENT_ID)
        .append_pair("code", &code)
        .append_pair("device_code", &code)
        .append_pair("willdeep_device_code", &code)
        .append_pair("pair_token", &pair_token)
        .append_pair("willdeep_pair_token", &pair_token)
        .append_pair("return_to", "willdeep")
        .append_pair("next", &next);
    if !open_browser(url.as_str()) {
        bail!("无法自动打开登录浏览器，请检查本机默认浏览器后重试；登录配对凭据不会写入终端日志");
    }
    println!("已打开 some.im 登录浏览器。\n设备码：{code}\nWillDeep 正在等待授权……");
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(15))
        .build()?;
    for _ in 0..180 {
        let mut status = reqwest::Url::parse(&format!(
            "{SOME_IM_ORIGIN}/api/v1/public/client-login/browser-status"
        ))?;
        status
            .query_pairs_mut()
            .append_pair("client_id", CLIENT_ID)
            .append_pair("code", &code)
            .append_pair("device_code", &code)
            .append_pair("willdeep_device_code", &code);
        let response = client
            .get(status)
            .bearer_auth(&pair_token)
            .header("X-WillDeep-Client-Secret", secret.trim())
            .send()
            .await?;
        check_browser_status(response.status())?;
        if response.status().is_success() {
            let body: Value = response.json().await?;
            let data = body.get("data").unwrap_or(&body);
            let state = string(data, &["status", "state", "login_status"])
                .unwrap_or_default()
                .to_ascii_lowercase();
            if matches!(
                state.as_str(),
                "connected" | "success" | "completed" | "authenticated"
            ) {
                let token = string(data, &["token", "customer_token"])
                    .context("some.im login did not return a customer session; log in again")?;
                crate::agent_registry::service::Service::new(SOME_IM_ORIGIN)?
                    .identify(&token)
                    .await?
                    .save(home)?;
                let key = string(
                    data,
                    &[
                        "api_key",
                        "apiKey",
                        "app_api_key",
                        "willdeep_api_key",
                        "api_token",
                    ],
                )
                .context("some.im 已确认登录，但未返回 API Key")?;
                // Browser login establishes credentials, not the routing
                // policy. Start new installations on the private-deployable
                // standard tier; `deep` remains an explicit escalation
                // profile instead of silently becoming every session's root.
                let model = string(data, &["standard_model", "standardModel"])
                    .unwrap_or_else(|| crate::model_defaults::SOMEIM_DEFAULT_MODEL.to_owned());
                return Ok((
                    "some-im".to_owned(),
                    "https://some.im/v1".to_owned(),
                    key,
                    model,
                ));
            }
            if matches!(state.as_str(), "expired" | "cancelled" | "timeout") {
                bail!("浏览器登录已过期，请重新运行 --onboarding");
            }
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
    bail!("等待浏览器登录超时，请重新运行 --onboarding")
}

fn string(value: &Value, names: &[&str]) -> Option<String> {
    for name in names {
        if let Some(value) = value
            .get(name)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|v| !v.is_empty())
        {
            return Some(value.to_owned());
        }
    }
    for wrapper in ["credentials", "credential"] {
        if let Some(nested) = value.get(wrapper)
            && let Some(value) = string(nested, names)
        {
            return Some(value);
        }
    }
    None
}

enum Authorization {
    Managed(credentials::Secret),
    Environment(String),
}

fn validate_api_base(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    let url = reqwest::Url::parse(trimmed).map_err(|_| {
        anyhow::anyhow!(
            "API Base 无效：请输入完整的 HTTP(S) 地址（如 https://example.com/v3/），不要包含账号、查询参数或 # 片段"
        )
    })?;
    anyhow::ensure!(
        matches!(url.scheme(), "http" | "https")
            && url.host_str().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none(),
        "API Base 无效：请输入完整的 HTTP(S) 地址（如 https://example.com/v3/），不要包含账号、查询参数或 # 片段"
    );
    Ok(trimmed.to_owned())
}

fn validate_model(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    anyhow::ensure!(
        !trimmed.is_empty() && trimmed.len() <= 256 && !trimmed.chars().any(char::is_control),
        "模型名无效：请输入 1–256 字节的模型 ID，不能包含控制字符"
    );
    Ok(trimmed.to_owned())
}

fn validate_secret_input(raw: String) -> Result<credentials::Secret> {
    let raw = Zeroizing::new(raw);
    if raw.is_empty() {
        bail!("API Key 不能为空");
    }
    if raw
        .get(..7)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("bearer "))
        || raw.eq_ignore_ascii_case("bearer")
    {
        bail!("API Key 无效：请只输入密钥本身，不要包含 Bearer 前缀");
    }
    credentials::Secret::new(raw.to_string()).map_err(|_| {
        anyhow::anyhow!("API Key 无效：请只粘贴密钥本身，不要包含空格、换行或非 ASCII 字符")
    })
}

// Read events only while raw mode is active. In particular, never fall back
// to read_line (which echoes) if the terminal cannot disable echo.
fn hidden_key() -> Result<credentials::Secret> {
    use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
    struct Restore;
    impl Drop for Restore {
        fn drop(&mut self) {
            let _ = crossterm::execute!(io::stdout(), event::DisableBracketedPaste);
            let _ = crossterm::terminal::disable_raw_mode();
            println!();
        }
    }
    anyhow::ensure!(
        io::stdin().is_terminal() && io::stdout().is_terminal(),
        "需要交互式终端"
    );
    crossterm::terminal::enable_raw_mode()?;
    let _restore = Restore;
    crossterm::execute!(io::stdout(), event::EnableBracketedPaste)?;
    print!("API Key（输入不回显，Esc 取消）: ");
    io::stdout().flush()?;
    let mut value = Zeroizing::new(String::with_capacity(credentials::MAX_SECRET_BYTES));
    loop {
        match event::read()? {
            Event::Key(key) if key.kind != KeyEventKind::Release => match key.code {
                KeyCode::Esc => bail!("已取消密钥输入"),
                KeyCode::Enter => return validate_secret_input(std::mem::take(&mut *value)),
                KeyCode::Backspace => {
                    value.pop();
                }
                KeyCode::Char(c) if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    if matches!(c, 'c' | 'C' | 'd' | 'D') {
                        bail!("已取消密钥输入");
                    }
                }
                KeyCode::Char(c) => {
                    anyhow::ensure!(
                        c.is_ascii_graphic() && value.len() < credentials::MAX_SECRET_BYTES,
                        "API Key 无效：仅支持不含空格的可见 ASCII 字符"
                    );
                    value.push(c);
                }
                _ => {}
            },
            Event::Paste(text) => {
                let text = Zeroizing::new(text);
                anyhow::ensure!(
                    text.len() <= credentials::MAX_SECRET_BYTES - value.len()
                        && text.bytes().all(|b| b.is_ascii_graphic()),
                    "API Key 无效：请只粘贴密钥本身，不要包含空格、换行或非 ASCII 字符"
                );
                value.push_str(&text);
            }
            _ => {}
        }
    }
}

async fn write_config(
    home: &Path,
    path: &Path,
    provider: &str,
    base: &str,
    auth: Authorization,
    model: &str,
) -> Result<()> {
    use crate::model_routing::{patch_key, toml_string};
    let url = reqwest::Url::parse(base)?;
    anyhow::ensure!(
        matches!(url.scheme(), "http" | "https")
            && url.host_str().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none(),
        "API Base 需为不含密钥的 HTTP(S) 地址"
    );
    let previous = match std::fs::read_to_string(path) {
        Ok(contents) => contents,
        Err(error) if error.kind() == io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(error.into()),
    };
    let old = crate::config::parse_config_text(&previous).context("读取已有配置失败")?;
    anyhow::ensure!(
        !old.providers.contains_key("default"),
        "default 已存在，请在设置中更新服务"
    );
    let mut patched = patch_key(
        &previous,
        None,
        "default_provider",
        Some(toml_string("default")),
    );
    if old.version.is_none() {
        patched = patch_key(&patched, None, "version", Some("1".to_owned()));
    }
    let section = Some("providers.default");
    for (name, value) in [
        ("provider", provider),
        ("api", "chat-completions"),
        ("api_base", base),
        ("model", model),
    ] {
        patched = patch_key(&patched, section, name, Some(toml_string(value)));
    }
    match auth {
        Authorization::Managed(secret) => {
            let target = crate::credential_api::origin(base)?;
            crate::credential_api::provider::install(
                home, path, &previous, &patched, "default", &target, secret,
            )
            .await
        }
        Authorization::Environment(name) => {
            crate::provider_cmd::ensure_env_name(&name)?;
            let patched = patch_key(&patched, section, "api_key_env", Some(toml_string(&name)));
            crate::config::validate(&crate::config::parse_config_text(&patched)?, path)?;
            std::fs::create_dir_all(path.parent().context("configuration path has no parent")?)?;
            crate::model_routing::write_private_atomic(path, patched.as_bytes())
        }
    }
}

fn required(label: &str) -> Result<String> {
    let value = prompt(label)?;
    if value.trim().is_empty() {
        bail!("该项不能为空")
    }
    Ok(value.trim().to_owned())
}
fn prompt(label: &str) -> Result<String> {
    print!("{label}");
    io::stdout().flush()?;
    let mut value = String::new();
    io::stdin().read_line(&mut value)?;
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn browser_codes_match_the_some_im_contract_for_all_random_byte_values() {
        let accepted = regex::Regex::new(r"^WD-[A-HJ-NP-Z2-9]{4}-[A-HJ-NP-Z2-9]{4}$").unwrap();
        for byte in u8::MIN..=u8::MAX {
            assert!(accepted.is_match(&format_browser_device_code(&[byte; 8])));
        }
        assert_eq!(format_browser_device_code(&[0; 8]), "WD-AAAA-AAAA");
        assert_eq!(format_browser_device_code(&[1; 8]), "WD-BBBB-BBBB");
        for _ in 0..128 {
            assert!(accepted.is_match(&browser_device_code()));
        }
    }

    #[test]
    fn invalid_pairing_requests_fail_immediately_without_retrying_until_timeout() {
        for status in [
            reqwest::StatusCode::BAD_REQUEST,
            reqwest::StatusCode::UNAUTHORIZED,
            reqwest::StatusCode::FORBIDDEN,
        ] {
            assert!(check_browser_status(status).is_err());
        }
        assert!(check_browser_status(reqwest::StatusCode::OK).is_ok());
        assert!(check_browser_status(reqwest::StatusCode::TOO_MANY_REQUESTS).is_ok());
        assert!(check_browser_status(reqwest::StatusCode::SERVICE_UNAVAILABLE).is_ok());
    }

    #[tokio::test]
    async fn incomplete_existing_configuration_still_requires_setup() {
        use clap::Parser;
        let root = std::env::temp_dir().join(format!("onboarding-detection-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("config.toml");
        let mut cli = crate::Cli::parse_from(["willdeep"]);
        cli.config = Some(path.clone());
        if !crate::zero_config_ready(&cli) {
            assert!(needs_web_setup(&cli).await);
            std::fs::write(&path, "version = 1\n").unwrap();
            assert!(needs_web_setup(&cli).await);
            write_config(
                &root,
                &path,
                "openai-compatible",
                "https://example.invalid/v1",
                Authorization::Managed(credentials::Secret::new("placeholder".into()).unwrap()),
                "model",
            )
            .await
            .unwrap();
            assert!(
                credentials::configured(&root, "default", "https://example.invalid")
                    .await
                    .unwrap()
            );
            assert!(
                !std::fs::read_to_string(&path)
                    .unwrap()
                    .contains("placeholder")
            );
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn extracts_credentials_from_supported_wrappers() {
        let value = serde_json::json!({"credentials": {"apiKey": "secret"}});
        assert_eq!(
            string(&value, &["api_key", "apiKey"]).as_deref(),
            Some("secret")
        );
    }

    #[tokio::test]
    async fn writes_valid_private_config() {
        let root = std::env::temp_dir().join(format!("willdeep-onboarding-{}", Uuid::new_v4()));
        let path = root.join("config.toml");
        write_config(
            &root,
            &path,
            "some-im",
            "https://some.im/v1",
            Authorization::Managed(credentials::Secret::new("placeholder".into()).unwrap()),
            "model",
        )
        .await
        .unwrap();
        let parsed: toml::Value = toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(parsed["default_provider"].as_str(), Some("default"));
        assert!(parsed["providers"]["default"].get("api_key").is_none());
        assert_eq!(
            credentials::lookup(&root, "default", "https://some.im")
                .await
                .unwrap()
                .unwrap()
                .expose(),
            "placeholder"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn manual_onboarding_validators_preserve_custom_prefixes_and_report_field_errors() {
        assert_eq!(
            validate_api_base(" https://ark.cn-beijing.volces.com/api/v3/ ").unwrap(),
            "https://ark.cn-beijing.volces.com/api/v3/"
        );
        assert_eq!(
            validate_api_base("https://open.bigmodel.cn/api/paas/v4").unwrap(),
            "https://open.bigmodel.cn/api/paas/v4"
        );
        for bad in [
            "ark.cn-beijing.volces.com/api/v3",
            "https://example.invalid/v3/?a=1",
            "https://user:pass@example.invalid/v3",
        ] {
            let err = validate_api_base(bad).unwrap_err().to_string();
            assert!(err.contains("API Base"), "{bad}: {err}");
        }

        assert_eq!(validate_model(" glm-4.5 ").unwrap(), "glm-4.5");
        assert!(
            validate_model("   ")
                .unwrap_err()
                .to_string()
                .contains("模型名")
        );
        assert!(
            validate_model("bad\nmodel")
                .unwrap_err()
                .to_string()
                .contains("模型名")
        );

        assert_eq!(
            validate_secret_input("sk-valid-key".into())
                .unwrap()
                .expose(),
            "sk-valid-key"
        );
        for bad in [
            "",
            "Bearer sk-canary-do-not-echo",
            "sk-with space-canary",
            "sk-中文-canary",
        ] {
            let err = validate_secret_input(bad.into()).unwrap_err().to_string();
            assert!(err.contains("API Key"), "{bad}: {err}");
            assert!(!err.contains("canary"), "secret leaked: {err}");
        }
    }
}
