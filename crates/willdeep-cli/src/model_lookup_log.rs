//! 模型列表请求失败时的脱敏诊断记录。
//!
//! TUI 只显示有限行；失败原因同时追加到 `$WILLDEEP_HOME/logs/model-lookup.jsonl`，
//! 方便事后定位。记录只包含错误链、Provider 名与脱敏后的地址，不写入密钥。

use std::io::Write;
use std::path::{Path, PathBuf};

use willdeep_core::provider::safe_error_detail;

const LOG_DIRECTORY: &str = "logs";
const LOG_FILE: &str = "model-lookup.jsonl";
const MAX_LOG_BYTES: u64 = 1 << 20;

/// 把错误链汇总成一条脱敏、去重、限长的诊断文本，根因在前。
pub(crate) fn detail(error: &(dyn std::error::Error + 'static)) -> String {
    if has_source::<toml::de::Error>(error) {
        return "Cannot parse model configuration; check the configuration file".to_owned();
    }
    chain_detail(error, safe_error_detail)
}

fn has_source<T: std::error::Error + 'static>(error: &(dyn std::error::Error + 'static)) -> bool {
    let mut current = Some(error);
    while let Some(cause) = current {
        if cause.is::<T>() {
            return true;
        }
        current = cause.source();
    }
    false
}

fn chain_detail(error: &(dyn std::error::Error + 'static), sanitize: fn(&str) -> String) -> String {
    let mut chain = vec![error];
    while let Some(source) = chain.last().and_then(|cause| cause.source()) {
        chain.push(source);
    }
    let mut details = Vec::new();
    for cause in chain.into_iter().rev() {
        let detail = sanitize(&cause.to_string());
        // Provider wrappers often include the source in their own Display text.
        let source = cause.source().map(|source| sanitize(&source.to_string()));
        let context = source
            .as_ref()
            .and_then(|source| detail.strip_suffix(&format!(": {source}")))
            .unwrap_or(&detail)
            .trim();
        if !context.is_empty() && !details.iter().any(|previous| previous == context) {
            details.push(context.to_owned());
        }
    }
    // Bound the combined projection as well; truncation keeps the root cause first.
    sanitize(&details.join(": "))
}

/// 追加一条失败记录。日志写入失败不影响模型选择器本身。
pub(crate) fn record_failure(
    config_path: Option<&Path>,
    profile: Option<&str>,
    api_base: &str,
    model: &str,
    detail: &str,
) {
    let Some(home) = home_for(config_path) else {
        return;
    };
    let _ = record_failure_at(&home, profile, api_base, model, detail);
}

fn home_for(config_path: Option<&Path>) -> Option<PathBuf> {
    if let Some(path) = config_path {
        return path.parent().map(Path::to_path_buf);
    }
    crate::config::default_config_path()
        .ok()
        .and_then(|path| path.parent().map(Path::to_path_buf))
}

fn record_failure_at(
    home: &Path,
    profile: Option<&str>,
    api_base: &str,
    model: &str,
    detail: &str,
) -> std::io::Result<()> {
    let directory = home.join(LOG_DIRECTORY);
    std::fs::create_dir_all(&directory)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700))?;
    }
    let path = directory.join(LOG_FILE);
    rotate(&path)?;
    let elapsed = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis())
        .unwrap_or_default();
    let record = serde_json::json!({
        "time_unix_ms": elapsed,
        "event": "model_lookup_failed",
        "profile": profile,
        "api_base": safe_error_detail(api_base),
        "model": model,
        "detail": safe_error_detail(detail),
    });
    let mut options = std::fs::OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&path)?;
    writeln!(file, "{record}")
}

fn rotate(path: &Path) -> std::io::Result<()> {
    let too_large = std::fs::metadata(path).is_ok_and(|metadata| metadata.len() >= MAX_LOG_BYTES);
    if too_large {
        let rotated = path.with_extension("jsonl.1");
        // Windows rename does not replace an existing destination.
        let _ = std::fs::remove_file(&rotated);
        std::fs::rename(path, rotated)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_home() -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "willdeep-model-lookup-log-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    #[test]
    fn failure_record_keeps_root_cause_and_hides_the_address() {
        let home = temp_home();
        record_failure_at(
            &home,
            Some("q4"),
            "https://private.example/v1",
            "qwen3.8-27b",
            "Connection refused (os error 61): lookup failed",
        )
        .unwrap();
        let path = home.join(LOG_DIRECTORY).join(LOG_FILE);
        let line = std::fs::read_to_string(&path).unwrap();
        let record: serde_json::Value = serde_json::from_str(line.trim()).unwrap();
        assert_eq!(record["event"], "model_lookup_failed");
        assert_eq!(record["profile"], "q4");
        assert_eq!(record["model"], "qwen3.8-27b");
        assert_eq!(record["api_base"], "[address]");
        assert!(
            record["detail"]
                .as_str()
                .unwrap()
                .starts_with("Connection refused (os error 61)")
        );
        assert!(!line.contains("private.example"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }

    #[test]
    fn log_rotates_before_it_grows_without_bound() {
        let home = temp_home();
        let path = home.join(LOG_DIRECTORY).join(LOG_FILE);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, vec![b'x'; MAX_LOG_BYTES as usize]).unwrap();
        record_failure_at(&home, Some("alpha"), "", "model", "failed").unwrap();
        assert!(path.with_extension("jsonl.1").is_file());
        assert!(std::fs::metadata(&path).unwrap().len() < MAX_LOG_BYTES);
    }

    #[test]
    fn chain_prioritizes_deduplicates_and_keeps_one_copy_of_the_root_cause() {
        let error = anyhow::anyhow!("Connection refused (os error 61)")
            .context("Connection refused (os error 61)")
            .context("lookup failed with private detail");
        let whitespace = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
        let text = chain_detail(error.as_ref(), whitespace);
        assert!(text.starts_with("Connection refused (os error 61)"));
        assert_eq!(text.matches("Connection refused").count(), 1);
        assert_eq!(
            text,
            "Connection refused (os error 61): lookup failed with private detail"
        );
    }

    #[tokio::test]
    async fn real_connection_refusal_stays_visible_under_retry_context() {
        use std::error::Error;
        use willdeep_core::provider::ProviderError;

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        drop(listener);
        let url = reqwest::Url::parse(&format!("http://{address}/v1/models")).unwrap();
        let error = reqwest::Client::builder()
            .no_proxy()
            .timeout(std::time::Duration::from_secs(2))
            .build()
            .unwrap()
            .get(url)
            .send()
            .await
            .unwrap_err();
        let mut cause: &(dyn Error + 'static) = &error;
        while let Some(source) = cause.source() {
            cause = source;
        }
        let root = cause.downcast_ref::<std::io::Error>().unwrap();
        assert_eq!(root.kind(), std::io::ErrorKind::ConnectionRefused);
        let root = root.to_string();
        let error = ProviderError::RetryDeferred {
            retry_after_secs: 2,
            attempts: 1,
            elapsed_secs: 0.1,
            remaining_secs: 0.1,
            source: Box::new(ProviderError::Request(error)),
        };
        let text = detail(&error);
        assert!(text.starts_with(&root), "{text}");
        assert!(text.contains("tcp connect error"), "{text}");
        assert!(text.contains("provider request stopped after 1 attempt(s)"));
        assert_eq!(text.matches("error sending request").count(), 1);
        assert!(text.contains("[address]"));
        for private in ["127.0.0.1", "/v1/models", "http://"] {
            assert!(!text.contains(private), "private fixture data leaked");
        }
    }

    #[test]
    fn toml_errors_do_not_expand_configuration_source_lines() {
        let error = anyhow::anyhow!(
            "TOML parse error at line 7, column 12\n  |\n7 | api_key = \"\"\"synthetic-only\"\"\" extra\n  |            ^"
        )
        .context("failed to load configuration");
        let text = detail(error.as_ref());
        assert_eq!(
            text,
            "Cannot parse model configuration; check the configuration file"
        );
        assert!(!text.contains("synthetic-only"));
    }
}
