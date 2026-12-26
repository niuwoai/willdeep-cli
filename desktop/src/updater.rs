//! WillDeep Desktop 自动更新：基于 Tauri 2 `tauri-plugin-updater`，默认指向
//! `some.im` 托管的 `willdeep-desktop` 频道，下载并完成 Ed25519 验签后再停掉
//! 内嵌 Web 服务并原子替换重启。

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde::Serialize;
use tauri::{AppHandle, Manager, Url};
use tauri_plugin_dialog::{DialogExt, MessageDialogKind};
use tauri_plugin_updater::{Update, UpdaterExt};

use super::{APP_NAME, MAIN, dispatch, stop_web_service};

pub(super) const CHECK_UPDATE_ROUTE: &str = "/__willdeep_native/check-update";
pub(super) const INSTALL_UPDATE_ROUTE: &str = "/__willdeep_native/install-update";
pub(super) const UPDATE_EVENT: &str = "willdeep-desktop-update";

pub(super) const DEFAULT_UPDATE_ENDPOINT: &str = "https://some.im/api/v1/public/app-updates/tauri.json?app_id=willdeep-desktop&platform={{target}}-{{arch}}&channel=stable&current_version={{current_version}}";

const STARTUP_CHECK_DELAY: Duration = Duration::from_secs(10);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const PROGRESS_EMIT_INTERVAL: Duration = Duration::from_millis(120);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum UpdateStatus {
    Checking,
    Available,
    UpToDate,
    Downloading,
    Installing,
    Error,
    Unconfigured,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct UpdateSnapshot {
    pub(super) status: UpdateStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) notes: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) progress: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) message: Option<String>,
    pub(super) interactive: bool,
}

impl UpdateSnapshot {
    fn simple(status: UpdateStatus, interactive: bool, message: Option<String>) -> Self {
        Self {
            status,
            version: None,
            notes: None,
            progress: None,
            message,
            interactive,
        }
    }
}

#[derive(Default)]
pub(super) struct UpdateManager {
    busy: AtomicBool,
    startup_scheduled: AtomicBool,
    latest: Mutex<Option<UpdateSnapshot>>,
    pending: Mutex<Option<Update>>,
}

struct BusyGuard<'a>(&'a AtomicBool);

impl Drop for BusyGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

pub(super) fn schedule_startup_check(handle: AppHandle) {
    let manager = handle.state::<UpdateManager>();
    if manager.startup_scheduled.swap(true, Ordering::AcqRel) {
        return;
    }
    std::thread::spawn(move || {
        std::thread::sleep(STARTUP_CHECK_DELAY);
        tauri::async_runtime::spawn(async move {
            run_check(handle, false).await;
        });
    });
}

pub(super) fn check_for_updates(handle: AppHandle, interactive: bool) {
    tauri::async_runtime::spawn(async move {
        run_check(handle, interactive).await;
    });
}

pub(super) fn install_pending_update(handle: AppHandle) {
    tauri::async_runtime::spawn(async move {
        run_install(handle).await;
    });
}

pub(super) fn replay_latest(handle: &AppHandle) {
    let snapshot = handle
        .state::<UpdateManager>()
        .latest
        .lock()
        .ok()
        .and_then(|slot| slot.clone());
    if let Some(snapshot) = snapshot {
        emit_to_windows(handle, &snapshot);
    }
}

fn resolve_pubkey(handle: &AppHandle) -> Option<String> {
    if let Some(env_key) = option_env!("WILLDEEP_UPDATER_PUBKEY") {
        let trimmed = env_key.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_owned());
        }
    }
    handle
        .config()
        .plugins
        .0
        .get("updater")
        .and_then(|value| value.get("pubkey"))
        .and_then(|value| value.as_str())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
}

fn resolve_endpoints(handle: &AppHandle) -> Result<Vec<Url>, String> {
    if let Ok(raw) = std::env::var("WILLDEEP_UPDATER_ENDPOINT") {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return parse_validated_endpoints(&[trimmed.to_owned()]);
        }
    }
    let configured: Vec<String> = handle
        .config()
        .plugins
        .0
        .get("updater")
        .and_then(|value| value.get("endpoints"))
        .and_then(|value| value.as_array())
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::trim))
                .filter(|item| !item.is_empty())
                .map(ToOwned::to_owned)
                .collect()
        })
        .unwrap_or_default();
    if !configured.is_empty() {
        return parse_validated_endpoints(&configured);
    }
    parse_validated_endpoints(&[DEFAULT_UPDATE_ENDPOINT.to_owned()])
}

fn parse_validated_endpoints(raw: &[String]) -> Result<Vec<Url>, String> {
    let mut urls = Vec::with_capacity(raw.len());
    for entry in raw {
        let url =
            Url::parse(entry).map_err(|error| format!("invalid updater endpoint: {error}"))?;
        let allowed_local_http = cfg!(debug_assertions)
            && url.scheme() == "http"
            && matches!(url.host_str(), Some("127.0.0.1" | "localhost"));
        if url.scheme() != "https" && !allowed_local_http {
            return Err(format!("updater endpoint must use HTTPS: {entry}"));
        }
        urls.push(url);
    }
    if urls.is_empty() {
        return Err("no updater endpoints configured".to_owned());
    }
    Ok(urls)
}

fn build_updater(handle: &AppHandle) -> Result<Option<tauri_plugin_updater::Updater>, String> {
    let Some(pubkey) = resolve_pubkey(handle) else {
        return Ok(None);
    };
    let endpoints = resolve_endpoints(handle)?;
    let updater = handle
        .updater_builder()
        .endpoints(endpoints)
        .map_err(|error| error.to_string())?
        .pubkey(pubkey)
        .timeout(REQUEST_TIMEOUT)
        .build()
        .map_err(|error| error.to_string())?;
    Ok(Some(updater))
}

async fn run_check(handle: AppHandle, interactive: bool) {
    let manager = handle.state::<UpdateManager>();
    if manager.busy.swap(true, Ordering::AcqRel) {
        if interactive {
            replay_latest(&handle);
        }
        return;
    }
    let _guard = BusyGuard(&manager.busy);

    let updater = match build_updater(&handle) {
        Ok(Some(updater)) => updater,
        Ok(None) => {
            if interactive {
                let message =
                    "This build does not include an updater signing public key yet.".to_owned();
                publish(
                    &handle,
                    UpdateSnapshot::simple(UpdateStatus::Unconfigured, true, Some(message.clone())),
                );
                notify_dialog(
                    &handle,
                    MessageDialogKind::Info,
                    "Updates Unavailable",
                    &message,
                );
            }
            return;
        }
        Err(error) => {
            if interactive {
                publish(
                    &handle,
                    UpdateSnapshot::simple(UpdateStatus::Error, true, Some(error.clone())),
                );
                notify_dialog(
                    &handle,
                    MessageDialogKind::Error,
                    "Update Check Failed",
                    &error,
                );
            }
            return;
        }
    };

    if interactive {
        publish(
            &handle,
            UpdateSnapshot::simple(UpdateStatus::Checking, true, None),
        );
    }

    match updater.check().await {
        Ok(Some(update)) => {
            let snapshot = UpdateSnapshot {
                status: UpdateStatus::Available,
                version: Some(update.version.clone()),
                notes: update.body.clone().filter(|body| !body.trim().is_empty()),
                progress: None,
                message: None,
                interactive,
            };
            if let Ok(mut slot) = manager.pending.lock() {
                *slot = Some(update);
            }
            publish(&handle, snapshot);
        }
        Ok(None) => {
            if let Ok(mut slot) = manager.pending.lock() {
                *slot = None;
            }
            if interactive {
                publish(
                    &handle,
                    UpdateSnapshot::simple(
                        UpdateStatus::UpToDate,
                        true,
                        Some(env!("CARGO_PKG_VERSION").to_owned()),
                    ),
                );
            }
        }
        Err(error) => {
            let text = error.to_string();
            eprintln!("Could not check for {APP_NAME} updates: {text}");
            if interactive {
                publish(
                    &handle,
                    UpdateSnapshot::simple(UpdateStatus::Error, true, Some(text)),
                );
            }
        }
    }
}

async fn run_install(handle: AppHandle) {
    let manager = handle.state::<UpdateManager>();
    if manager.busy.swap(true, Ordering::AcqRel) {
        return;
    }
    let _guard = BusyGuard(&manager.busy);

    let pending = manager.pending.lock().ok().and_then(|mut slot| slot.take());
    let update = match pending {
        Some(update) => update,
        None => match build_updater(&handle) {
            Ok(Some(updater)) => match updater.check().await {
                Ok(Some(update)) => update,
                Ok(None) => {
                    publish(
                        &handle,
                        UpdateSnapshot::simple(
                            UpdateStatus::UpToDate,
                            true,
                            Some(env!("CARGO_PKG_VERSION").to_owned()),
                        ),
                    );
                    return;
                }
                Err(error) => {
                    publish(
                        &handle,
                        UpdateSnapshot::simple(UpdateStatus::Error, true, Some(error.to_string())),
                    );
                    return;
                }
            },
            Ok(None) => {
                publish(
                    &handle,
                    UpdateSnapshot::simple(
                        UpdateStatus::Unconfigured,
                        true,
                        Some(
                            "This build does not include an updater signing public key yet."
                                .to_owned(),
                        ),
                    ),
                );
                return;
            }
            Err(error) => {
                publish(
                    &handle,
                    UpdateSnapshot::simple(UpdateStatus::Error, true, Some(error)),
                );
                return;
            }
        },
    };

    let version = update.version.clone();
    let notes = update.body.clone().filter(|body| !body.trim().is_empty());
    publish(
        &handle,
        UpdateSnapshot {
            status: UpdateStatus::Downloading,
            version: Some(version.clone()),
            notes: notes.clone(),
            progress: Some(0),
            message: None,
            interactive: true,
        },
    );

    let progress_handle = handle.clone();
    let progress_version = version.clone();
    let progress_notes = notes.clone();
    let mut downloaded: u64 = 0;
    let mut last_percent: u8 = 0;
    let mut last_emit = Instant::now();

    let downloaded_bytes = match update
        .download(
            move |chunk_len, total| {
                downloaded = downloaded.saturating_add(chunk_len as u64);
                let percent = total
                    .filter(|total| *total > 0)
                    .map(|total| ((downloaded.saturating_mul(100)) / total).min(100) as u8);
                let should_emit = match percent {
                    Some(pct)
                        if pct != last_percent && last_emit.elapsed() >= PROGRESS_EMIT_INTERVAL =>
                    {
                        last_percent = pct;
                        true
                    }
                    None if last_emit.elapsed() >= PROGRESS_EMIT_INTERVAL => true,
                    _ => false,
                };
                if should_emit {
                    last_emit = Instant::now();
                    publish(
                        &progress_handle,
                        UpdateSnapshot {
                            status: UpdateStatus::Downloading,
                            version: Some(progress_version.clone()),
                            notes: progress_notes.clone(),
                            progress: percent,
                            message: None,
                            interactive: true,
                        },
                    );
                }
            },
            || {},
        )
        .await
    {
        Ok(bytes) => bytes,
        Err(error) => {
            if let Ok(mut slot) = manager.pending.lock() {
                *slot = Some(update);
            }
            publish(
                &handle,
                UpdateSnapshot::simple(UpdateStatus::Error, true, Some(error.to_string())),
            );
            return;
        }
    };

    // 在停掉内嵌 willdeep Web 服务之前先完成 Ed25519 验签，验签失败不会中断当前会话。
    if let Err(error) = update.verify(&downloaded_bytes) {
        if let Ok(mut slot) = manager.pending.lock() {
            *slot = Some(update);
        }
        publish(
            &handle,
            UpdateSnapshot::simple(UpdateStatus::Error, true, Some(error.to_string())),
        );
        return;
    }

    publish(
        &handle,
        UpdateSnapshot {
            status: UpdateStatus::Installing,
            version: Some(version),
            notes,
            progress: Some(100),
            message: None,
            interactive: true,
        },
    );

    stop_web_service(&handle);
    if let Err(error) = update.install(downloaded_bytes) {
        let message = format!("Failed to install update: {error}");
        eprintln!("{message}");
        notify_dialog(&handle, MessageDialogKind::Error, "Update Failed", &message);
        return;
    }

    handle.restart();
}

fn publish(handle: &AppHandle, snapshot: UpdateSnapshot) {
    if let Ok(mut slot) = handle.state::<UpdateManager>().latest.lock() {
        *slot = Some(snapshot.clone());
    }
    emit_to_windows(handle, &snapshot);
}

fn emit_to_windows(handle: &AppHandle, snapshot: &UpdateSnapshot) {
    let payload = match serde_json::to_value(snapshot) {
        Ok(value) => value,
        Err(error) => {
            eprintln!("Could not serialize desktop update status: {error}");
            return;
        }
    };
    let windows = handle.webview_windows();
    if let Some(window) = windows.get(MAIN) {
        dispatch(window, UPDATE_EVENT, payload);
    }
}

fn notify_dialog(handle: &AppHandle, kind: MessageDialogKind, title: &str, message: &str) {
    let title = format!("{APP_NAME} — {title}");
    let message = message.to_owned();
    let dialog_handle = handle.clone();
    let _ = handle.run_on_main_thread(move || {
        dialog_handle
            .dialog()
            .message(message)
            .kind(kind)
            .title(title)
            .show(|_| {});
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_endpoint_targets_some_im_willdeep_desktop_channel() {
        let urls = parse_validated_endpoints(&[DEFAULT_UPDATE_ENDPOINT.to_owned()]).unwrap();
        assert_eq!(urls.len(), 1);
        assert_eq!(urls[0].scheme(), "https");
        assert_eq!(urls[0].host_str(), Some("some.im"));
        assert_eq!(urls[0].path(), "/api/v1/public/app-updates/tauri.json");
        let query = urls[0].query().unwrap();
        assert!(query.contains("app_id=willdeep-desktop"));
        assert!(query.contains("platform={{target}}-{{arch}}"));
        assert!(query.contains("channel=stable"));
        assert!(query.contains("current_version={{current_version}}"));
    }

    #[test]
    fn rejects_non_https_remote_and_empty_endpoints() {
        assert!(parse_validated_endpoints(&[]).is_err());
        assert!(parse_validated_endpoints(&["http://some.im/tauri.json".to_owned()]).is_err());
        assert!(parse_validated_endpoints(&["ftp://some.im/tauri.json".to_owned()]).is_err());
        assert!(parse_validated_endpoints(&["not a url".to_owned()]).is_err());
    }

    #[test]
    fn update_snapshot_serializes_clean_camel_case_payload() {
        let snapshot = UpdateSnapshot {
            status: UpdateStatus::Available,
            version: Some("0.200.0".to_owned()),
            notes: Some("Highlights".to_owned()),
            progress: None,
            message: None,
            interactive: false,
        };
        let value = serde_json::to_value(&snapshot).unwrap();
        assert_eq!(value["status"], "available");
        assert_eq!(value["version"], "0.200.0");
        assert_eq!(value["notes"], "Highlights");
        assert_eq!(value["interactive"], false);
        assert!(value.get("progress").is_none());
        assert!(value.get("message").is_none());
    }
}
