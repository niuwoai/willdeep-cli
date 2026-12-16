//! 会话侧内置插件设置宿主：让 AI 聊天能读取已安装插件的设置项声明、当前非敏感值，
//! 并在通过审批与类型校验后修改或清空插件设置。
//!
//! 安全边界：
//! - 仅挂载给父会话（受限子代理与只读委派拿不到）；
//! - 任何 `secret` 类型的设置项在读取、审批摘要和写回回执中一律脱敏，不回显明文；
//! - 写入走 `PluginRegistry::set_setting`（文件锁 + 原子落盘），运行中的 `PluginHost`
//!   会自动检测到 `plugins.json` 中设置变更并重建对应插件 MCP 进程。

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Value, json};
use willdeep_core::plugin::{PluginHost, PluginPackage, PluginRegistry, SettingType};
use willdeep_core::tools::{PluginSettingsHost, ToolError};

use crate::i18n::Language;

pub(crate) struct ChatPluginSettingsHost {
    home: PathBuf,
    language: Language,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadParams {
    #[serde(default)]
    plugin_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SetParams {
    plugin_id: String,
    key: String,
    value: Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UnsetParams {
    plugin_id: String,
    key: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SetBatchParams {
    plugin_id: String,
    settings: BTreeMap<String, Value>,
}

struct ValidatedChange {
    key: String,
    value: Option<String>,
    secret: bool,
}

impl ChatPluginSettingsHost {
    pub(crate) fn new(home: PathBuf, language: Language) -> Self {
        Self { home, language }
    }

    fn locale(&self) -> &'static str {
        match self.language {
            Language::ZhCn => "zh-CN",
            Language::En => "en",
            Language::Ja => "ja",
        }
    }

    fn discover(&self) -> Result<(PluginHost, PluginRegistry), ToolError> {
        let host = PluginHost::discover_live(&self.home)
            .map_err(|error| unavailable(format!("plugin host unavailable: {error}")))?;
        let registry = host
            .registry_snapshot()
            .map_err(|error| unavailable(format!("plugin registry unavailable: {error}")))?;
        Ok((host, registry))
    }

    fn plugin_json(&self, package: &PluginPackage, registry: &PluginRegistry) -> Value {
        let locale = self.locale();
        let state = registry.state(&package.id);
        let enabled = state.is_some_and(|entry| entry.enabled);
        let settings: Vec<Value> = package
            .manifest
            .as_ref()
            .map(|manifest| {
                manifest
                    .settings
                    .iter()
                    .map(|setting| {
                        let stored = state.and_then(|entry| entry.settings.get(&setting.id));
                        let secret = registry.setting_is_secret(package, &setting.id);
                        let setting_type = if secret {
                            SettingType::Secret
                        } else {
                            setting.setting_type
                        };
                        let options: Vec<Value> = setting
                            .options
                            .iter()
                            .map(|option| {
                                json!({
                                    "value": option,
                                    "label": package.localized(option, locale),
                                })
                            })
                            .collect();
                        json!({
                            "id": setting.id,
                            "type": setting_type.as_str(),
                            "title": package.localized(&setting.title_key, locale),
                            "description": setting
                                .description_key
                                .as_ref()
                                .map(|key| package.localized(key, locale)),
                            "default_value": if secret { None } else { setting.default_value.clone() },
                            "options": options,
                            "configured": stored.is_some(),
                            "value": if secret { Value::Null } else { stored.cloned().map(Value::String).unwrap_or(Value::Null) },
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        json!({
            "plugin_id": package.id,
            "name": package.display_name(),
            "version": package.version,
            "enabled": enabled,
            "settings": settings,
        })
    }

    fn validate_mutation(
        &self,
        operation: &str,
        params: &Value,
    ) -> Result<(Arc<PluginPackage>, Vec<ValidatedChange>), ToolError> {
        let (host, registry) = self.discover()?;
        let (plugin_id, raw_changes): (String, Vec<(String, Option<Value>)>) = match operation {
            "set" => {
                let parsed: SetParams = serde_json::from_value(params.clone())
                    .map_err(|_| invalid("set requires {plugin_id, key, value}"))?;
                (parsed.plugin_id, vec![(parsed.key, Some(parsed.value))])
            }
            "unset" => {
                let parsed: UnsetParams = serde_json::from_value(params.clone())
                    .map_err(|_| invalid("unset requires {plugin_id, key}"))?;
                (parsed.plugin_id, vec![(parsed.key, None)])
            }
            "set_batch" => {
                let parsed: SetBatchParams = serde_json::from_value(params.clone())
                    .map_err(|_| invalid("set_batch requires {plugin_id, settings}"))?;
                if parsed.settings.is_empty() {
                    return Err(invalid("settings object must not be empty"));
                }
                let items = parsed
                    .settings
                    .into_iter()
                    .map(|(key, value)| {
                        if value.is_null() {
                            (key, None)
                        } else {
                            (key, Some(value))
                        }
                    })
                    .collect();
                (parsed.plugin_id, items)
            }
            _ => return Err(invalid("unsupported plugin settings write operation")),
        };

        let package = host
            .package(&plugin_id)
            .map_err(|_| invalid(&format!("unknown plugin `{plugin_id}`")))?;
        let manifest = package
            .manifest
            .as_ref()
            .ok_or_else(|| invalid(&format!("plugin `{plugin_id}` declares no settings")))?;

        let mut changes = Vec::with_capacity(raw_changes.len());
        for (key, raw_value) in raw_changes {
            let setting = manifest
                .settings
                .iter()
                .find(|item| item.id == key)
                .ok_or_else(|| {
                    invalid(&format!(
                        "plugin `{plugin_id}` does not declare setting `{key}`"
                    ))
                })?;
            let secret = registry.setting_is_secret(&package, &key);
            let normalized = match raw_value {
                None | Some(Value::Null) => None,
                Some(value) => normalize_setting_value(&plugin_id, setting, value)?,
            };
            changes.push(ValidatedChange {
                key,
                value: normalized,
                secret,
            });
        }
        Ok((package, changes))
    }
}

fn normalize_setting_value(
    plugin_id: &str,
    setting: &willdeep_core::plugin::PluginSetting,
    value: Value,
) -> Result<Option<String>, ToolError> {
    match setting.setting_type {
        SettingType::Boolean => match value {
            Value::Bool(flag) => Ok(Some(flag.to_string())),
            Value::String(text) => match text.trim().to_ascii_lowercase().as_str() {
                "" => Ok(None),
                "true" => Ok(Some("true".to_owned())),
                "false" => Ok(Some("false".to_owned())),
                _ => Err(invalid(&format!(
                    "setting `{}.{}` expects a boolean (`true` or `false`)",
                    plugin_id, setting.id
                ))),
            },
            _ => Err(invalid(&format!(
                "setting `{}.{}` expects a boolean (`true` or `false`)",
                plugin_id, setting.id
            ))),
        },
        SettingType::Enum => {
            let text = value.as_str().ok_or_else(|| {
                invalid(&format!(
                    "setting `{}.{}` expects a string enum value",
                    plugin_id, setting.id
                ))
            })?;
            if text.is_empty() {
                return Ok(None);
            }
            if !setting.options.is_empty() && !setting.options.iter().any(|opt| opt == text) {
                return Err(invalid(&format!(
                    "setting `{}.{}` must be one of: {}",
                    plugin_id,
                    setting.id,
                    setting.options.join(", ")
                )));
            }
            Ok(Some(text.to_owned()))
        }
        SettingType::Number => match value {
            Value::Number(num) => Ok(Some(num.to_string())),
            Value::String(text) => {
                let trimmed = text.trim();
                if trimmed.is_empty() {
                    Ok(None)
                } else if trimmed.parse::<f64>().is_ok_and(f64::is_finite) {
                    Ok(Some(trimmed.to_owned()))
                } else {
                    Err(invalid(&format!(
                        "setting `{}.{}` expects a finite number",
                        plugin_id, setting.id
                    )))
                }
            }
            _ => Err(invalid(&format!(
                "setting `{}.{}` expects a finite number",
                plugin_id, setting.id
            ))),
        },
        SettingType::String | SettingType::Secret => {
            let text = value.as_str().ok_or_else(|| {
                invalid(&format!(
                    "setting `{}.{}` expects a string value",
                    plugin_id, setting.id
                ))
            })?;
            if text.is_empty() {
                Ok(None)
            } else {
                Ok(Some(text.to_owned()))
            }
        }
    }
}

#[async_trait]
impl PluginSettingsHost for ChatPluginSettingsHost {
    fn approval_description(&self, operation: &str, params: &Value) -> Result<String, ToolError> {
        let (package, changes) = self.validate_mutation(operation, params)?;
        let summary = changes
            .iter()
            .map(|change| match (&change.value, change.secret) {
                (None, _) => format!("{} = <unset>", change.key),
                (Some(_), true) => format!("{} = <redacted secret>", change.key),
                (Some(value), false) => {
                    format!(
                        "{} = {}",
                        change.key,
                        serde_json::to_string(value).unwrap_or_default()
                    )
                }
            })
            .collect::<Vec<_>>()
            .join(", ");
        Ok(format!(
            "plugin_settings_write {} {}: {}",
            operation, package.id, summary
        ))
    }

    async fn execute(&self, operation: &str, params: Value) -> Result<Value, ToolError> {
        match operation {
            "list" => {
                let parsed: ReadParams = serde_json::from_value(params)
                    .map_err(|_| invalid("list accepts {} or {plugin_id}"))?;
                let (host, registry) = self.discover()?;
                let plugins: Vec<Value> = host
                    .packages()
                    .into_iter()
                    .filter(|package| {
                        let has_settings = package
                            .manifest
                            .as_ref()
                            .is_some_and(|manifest| !manifest.settings.is_empty());
                        match &parsed.plugin_id {
                            Some(id) => package.id == *id,
                            None => has_settings,
                        }
                    })
                    .map(|package| self.plugin_json(&package, &registry))
                    .collect();
                Ok(json!({ "plugins": plugins }))
            }
            "get" => {
                let parsed: ReadParams = serde_json::from_value(params)
                    .map_err(|_| invalid("get requires {plugin_id}"))?;
                let plugin_id = parsed
                    .plugin_id
                    .filter(|id| !id.trim().is_empty())
                    .ok_or_else(|| invalid("get requires non-empty plugin_id"))?;
                let (host, registry) = self.discover()?;
                let package = host
                    .package(&plugin_id)
                    .map_err(|_| invalid(&format!("unknown plugin `{plugin_id}`")))?;
                Ok(self.plugin_json(&package, &registry))
            }
            "set" | "unset" | "set_batch" => {
                let (package, changes) = self.validate_mutation(operation, &params)?;
                let home = self.home.clone();
                let package_for_write = package.clone();
                let writes: Vec<(String, Option<String>)> = changes
                    .iter()
                    .map(|change| (change.key.clone(), change.value.clone()))
                    .collect();
                tokio::task::spawn_blocking(move || -> Result<(), ToolError> {
                    let path = PluginRegistry::default_path(&home);
                    let mut registry = PluginRegistry::load(&path)
                        .map_err(|error| unavailable(format!("load plugin registry: {error}")))?;
                    for (key, value) in writes {
                        registry
                            .set_setting(&package_for_write, &key, value.as_deref())
                            .map_err(|error| {
                                unavailable(format!("save plugin setting `{key}`: {error}"))
                            })?;
                    }
                    Ok(())
                })
                .await
                .map_err(|error| unavailable(format!("plugin settings task failed: {error}")))??;

                let updated: Vec<Value> = changes
                    .into_iter()
                    .map(|change| {
                        json!({
                            "key": change.key,
                            "configured": change.value.is_some(),
                            "secret": change.secret,
                            "value": if change.secret {
                                Value::Null
                            } else {
                                change.value.map(Value::String).unwrap_or(Value::Null)
                            },
                        })
                    })
                    .collect();
                Ok(json!({
                    "ok": true,
                    "plugin_id": package.id,
                    "updated": updated,
                    "effective": "immediate",
                }))
            }
            _ => Err(invalid("unsupported plugin settings operation")),
        }
    }
}

fn invalid(message: &str) -> ToolError {
    ToolError::InvalidArguments {
        tool: "plugin_settings".into(),
        source: <serde_json::Error as serde::de::Error>::custom(message),
    }
}

fn unavailable(message: String) -> ToolError {
    ToolError::Io(std::io::Error::other(message))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch_home_with_plugin() -> PathBuf {
        let home = std::env::temp_dir().join(format!(
            "willdeep-plugin-settings-host-{}",
            uuid::Uuid::new_v4()
        ));
        let root = home.join("plugins/demo-studio/1.0.0");
        std::fs::create_dir_all(root.join(".codex-plugin")).unwrap();
        std::fs::create_dir_all(root.join(".willdeep-plugin/locales")).unwrap();
        std::fs::write(
            root.join(".codex-plugin/plugin.json"),
            r#"{"name":"demo-studio","version":"1.0.0","description":"Demo Studio"}"#,
        )
        .unwrap();
        std::fs::write(
            root.join(".willdeep-plugin/locales/en.json"),
            r#"{"provider.title":"Provider","tsingfly":"Tsingfly","custom":"Custom","apiUrl.title":"API URL","autoSync.title":"Auto Sync","apiKey.title":"API Key"}"#,
        )
        .unwrap();
        std::fs::write(
            root.join(".willdeep-plugin/plugin.json"),
            r#"{
  "schemaVersion": 1,
  "permissions": [],
  "contributes": {
    "settings": [
      {
        "id": "provider",
        "type": "enum",
        "titleKey": "provider.title",
        "defaultValue": "tsingfly",
        "options": ["tsingfly", "custom"]
      },
      {
        "id": "apiUrl",
        "type": "string",
        "titleKey": "apiUrl.title"
      },
      {
        "id": "autoSync",
        "type": "boolean",
        "titleKey": "autoSync.title",
        "defaultValue": "false"
      },
      {
        "id": "apiKey",
        "type": "secret",
        "titleKey": "apiKey.title"
      }
    ]
  }
}"#,
        )
        .unwrap();
        home
    }

    #[tokio::test]
    async fn lists_updates_validates_and_redacts_plugin_settings() {
        let home = scratch_home_with_plugin();
        let host = ChatPluginSettingsHost::new(home.clone(), Language::ZhCn);

        let listed = host.execute("list", json!({})).await.unwrap();
        assert_eq!(listed["plugins"].as_array().unwrap().len(), 1);
        assert_eq!(listed["plugins"][0]["plugin_id"], "demo-studio");

        // Secret value must be redacted in approval descriptions.
        let secret_desc = host
            .approval_description(
                "set",
                &json!({"plugin_id":"demo-studio","key":"apiKey","value":"sk-super-secret"}),
            )
            .unwrap();
        assert!(secret_desc.contains("<redacted secret>"), "{secret_desc}");
        assert!(!secret_desc.contains("sk-super-secret"), "{secret_desc}");

        // Reject invalid enum values before writing.
        assert!(
            host.approval_description(
                "set",
                &json!({"plugin_id":"demo-studio","key":"provider","value":"bogus"}),
            )
            .is_err()
        );

        // Batch update writes string, enum, boolean, and secret settings.
        let receipt = host
            .execute(
                "set_batch",
                json!({
                    "plugin_id": "demo-studio",
                    "settings": {
                        "provider": "custom",
                        "apiUrl": "https://api.example.com",
                        "autoSync": true,
                        "apiKey": "sk-super-secret"
                    }
                }),
            )
            .await
            .unwrap();
        assert_eq!(receipt["ok"], true);
        let receipt_text = receipt.to_string();
        assert!(!receipt_text.contains("sk-super-secret"), "{receipt_text}");

        // Reading back shows non-secret values and redacts secret values.
        let got = host
            .execute("get", json!({"plugin_id": "demo-studio"}))
            .await
            .unwrap();
        let settings = got["settings"].as_array().unwrap();
        let by_id = |id: &str| settings.iter().find(|item| item["id"] == id).unwrap();
        assert_eq!(by_id("provider")["value"], "custom");
        assert_eq!(by_id("apiUrl")["value"], "https://api.example.com");
        assert_eq!(by_id("autoSync")["value"], "true");
        assert_eq!(by_id("apiKey")["configured"], true);
        assert!(by_id("apiKey")["value"].is_null());

        // Unset removes the value.
        host.execute("unset", json!({"plugin_id":"demo-studio","key":"apiUrl"}))
            .await
            .unwrap();
        let after = host
            .execute("get", json!({"plugin_id": "demo-studio"}))
            .await
            .unwrap();
        let api_url = after["settings"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["id"] == "apiUrl")
            .unwrap();
        assert_eq!(api_url["configured"], false);
        assert!(api_url["value"].is_null());

        let _ = std::fs::remove_dir_all(&home);
    }
}
