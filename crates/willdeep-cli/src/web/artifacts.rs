//! Session artifacts are registered by the host, never discovered by interpreting
//! chat text or by walking the user's project. No file paths cross the API.
mod files;
pub(crate) use files::bind_artifacts;
use std::fs::{self, File};
use std::io::{Cursor, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::extract::{Path as RoutePath, Query, State};
use axum::http::header;
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::get};
use image::{ImageFormat, ImageReader};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;
use willdeep_core::SessionStore;

use super::{WebError, WebState, session_workspace_allowed};
use crate::plugin_capabilities::PluginAiHost;

const MAX_IMAGE: u64 = 32 * 1024 * 1024;
const MAX_DIMENSION: u32 = 8192;
const PAGE_SIZE: usize = 60;

pub(super) fn routes() -> Router<Arc<WebState>> {
    Router::new()
        .route("/api/sessions/{id}/artifacts", get(list))
        .route("/api/sessions/{id}/artifacts/{image}", get(image_file))
        .route(
            "/api/sessions/{id}/artifacts/files/{file}",
            get(files::download),
        )
        .route(
            "/api/sessions/{id}/artifacts/tasks/{task}/archive",
            get(files::archive),
        )
}

#[derive(Serialize, Deserialize)]
struct ImageRecord {
    id: Uuid,
    session: Uuid,
    workspace: PathBuf,
    plugin: String,
    created: u64,
    size: u64,
    width: u32,
    height: u32,
    sha256: String,
}

fn directory(home: &Path, session: Uuid) -> PathBuf {
    home.join("runtime/session-artifacts")
        .join(session.to_string())
}

fn valid_plugin(plugin: &str) -> bool {
    !matches!(plugin, "" | "." | "..")
        && plugin.len() <= 128
        && plugin
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}

fn image_format(bytes: &[u8]) -> Option<(ImageFormat, &'static str, &'static str)> {
    match image::guess_format(bytes).ok()? {
        ImageFormat::Png => Some((ImageFormat::Png, "image/png", "png")),
        ImageFormat::Jpeg => Some((ImageFormat::Jpeg, "image/jpeg", "jpg")),
        ImageFormat::WebP => Some((ImageFormat::WebP, "image/webp", "webp")),
        _ => None,
    }
}

/// Page-only calls and accounting IDs (such as screenplay jobs) are not
/// sessions. Production jobs can separately carry their verified origin.
pub(crate) fn record_image(host: &PluginAiHost<'_>, plugin: &str, id: Uuid, bytes: &[u8]) {
    let Some((account, workspace)) = &host.usage_context else {
        return;
    };
    let owner = if host.production_prompt {
        host.production_session.filter(|owner| owner != account)
    } else {
        host.origin_session.filter(|owner| owner == account)
    };
    let Some(session) = owner else { return };
    if !valid_plugin(plugin) || bytes.len() as u64 > MAX_IMAGE {
        return;
    }
    let Some((format, _, _)) = image_format(bytes) else {
        return;
    };
    let Ok((width, height)) =
        ImageReader::with_format(Cursor::new(bytes), format).into_dimensions()
    else {
        return;
    };
    if width == 0 || height == 0 || width.max(height) > MAX_DIMENSION {
        return;
    }
    let Ok(workspace) = workspace.canonicalize() else {
        return;
    };
    let entry = ImageRecord {
        id,
        session,
        workspace,
        plugin: plugin.into(),
        created: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64,
        size: bytes.len() as u64,
        width,
        height,
        sha256: format!("{:x}", Sha256::digest(bytes)),
    };
    // Each generation has an immutable UUID, so concurrent completions never
    // read-modify-write a shared list. Ignore incomplete entries when listing.
    let write = || -> std::io::Result<()> {
        let current = ensure_directory(host.home, session)?;
        write_private(
            &current.join(format!("{id}.json")),
            &serde_json::to_vec(&entry)?,
        )
    };
    if write().is_err() {
        eprintln!("Could not register the generated image in the session gallery.");
    }
}

fn ensure_directory(home: &Path, session: Uuid) -> std::io::Result<PathBuf> {
    let mut current = home.canonicalize()?;
    // Do not let a symlink under the runtime redirect private metadata.
    for component in ["runtime", "session-artifacts", &session.to_string()] {
        current.push(component);
        if let Err(error) = fs::create_dir(&current)
            && error.kind() != std::io::ErrorKind::AlreadyExists
        {
            return Err(error);
        }
        if !current.symlink_metadata()?.is_dir() {
            return Err(std::io::Error::other("invalid gallery directory"));
        }
    }
    Ok(current)
}

fn write_private(path: &Path, data: &[u8]) -> std::io::Result<()> {
    let mut options = File::options();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    if let Err(error) = file.write_all(data) {
        let _ = fs::remove_file(path);
        return Err(error);
    }
    Ok(())
}

fn unavailable() -> WebError {
    WebError::not_found("session artifact unavailable")
}

async fn workspace(state: &WebState, id: Uuid) -> Result<PathBuf, WebError> {
    // A busy gallery may request dozens of thumbnails. Reuse the session
    // fingerprint already maintained for event polling, but always recheck
    // the workspace allowlist. Delegated worktrees still need their ancestry.
    let home = state.home.clone();
    let path = SessionStore::new(&home).path(id);
    let stamp = super::FileStamp::of(&path.metadata().map_err(|_| unavailable())?);
    if let Some(path) =
        super::session_access::cached_session_workspace(&state.session_workspaces, id, stamp)
        && super::workspace_allowed(state, &path).await?
    {
        return path.canonicalize().map_err(|_| unavailable());
    }
    let session = tokio::task::spawn_blocking(move || SessionStore::new(&home).load(id))
        .await
        .map_err(|_| unavailable())?
        .map_err(|_| unavailable())?;
    if session.id != id || !session_workspace_allowed(state, &session).await? {
        return Err(unavailable());
    }
    let _ = super::session_access::remember_session_workspace(
        &state.session_workspaces,
        id,
        stamp,
        || Some(session.workspace.clone()),
    );
    session.workspace.canonicalize().map_err(|_| unavailable())
}

fn bounded_file(root: &Path, path: &Path, max_bytes: u64) -> Option<Vec<u8>> {
    let metadata = path.symlink_metadata().ok()?;
    if !metadata.is_file()
        || metadata.len() > max_bytes
        || path.canonicalize().ok()?
            != root
                .canonicalize()
                .ok()?
                .join(path.strip_prefix(root).ok()?)
    {
        return None;
    }
    let mut options = File::options();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path).ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut data = Vec::new();
    file.take(max_bytes + 1).read_to_end(&mut data).ok()?;
    (data.len() as u64 <= max_bytes).then_some(data)
}

fn lookup(home: &Path, session: Uuid, workspace: &Path, id: Uuid) -> Option<ImageRecord> {
    let path = directory(home, session).join(format!("{id}.json"));
    let record: ImageRecord =
        serde_json::from_slice(&bounded_file(home, &path, 16 * 1024)?).ok()?;
    (record.session == session
        && record.id == id
        && record.workspace == workspace
        && valid_plugin(&record.plugin)
        && record.size <= MAX_IMAGE)
        .then_some(record)
}

fn images(home: &Path, session: Uuid, workspace: &Path) -> std::io::Result<Vec<Value>> {
    let folder = directory(home, session);
    let entries = match fs::read_dir(folder) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
        Err(error) => return Err(error),
    };
    Ok(entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name();
            let id = name.to_str()?.strip_suffix(".json")?.parse().ok()?;
            let record = lookup(home, session, workspace, id)?;
            Some(
                json!({"id":id, "kind":"image","size":record.size,"width":record.width,
            "height":record.height,"created":record.created}),
            )
        })
        .collect())
}

fn add_delivery(items: &mut Vec<Value>, workflow: Uuid, updated: u64, delivery: &Value) {
    let created = updated.saturating_mul(1_000);
    // Selectors and human-readable labels are derived locally, never URLs or
    // names supplied by the plugin. Production delivery verifies every read.
    if let Some(episodes) = delivery["episodes"].as_array() {
        for episode in episodes {
            if let (Some(order @ 1..=80), Some(size)) =
                (episode["episodeOrder"].as_u64(), episode["bytes"].as_u64())
            {
                items.push(
                    json!({"kind":"video","id":format!("{workflow}/episode-{order}"),
                    "order":order,"size":size,"created":created}),
                );
            }
        }
    }
    for (kind, size) in [
        ("manifest", &delivery["manifestBytes"]),
        ("records", &delivery["records"]["bytes"]),
    ] {
        if let Some(size) = size.as_u64() {
            items.push(json!({"kind":kind,"id":format!("{workflow}/{kind}"),"size":size,"created":created}));
        }
    }
}

#[derive(Deserialize, Default)]
struct Page {
    #[serde(default)]
    offset: usize,
}

async fn list(
    State(state): State<Arc<WebState>>,
    RoutePath(session): RoutePath<Uuid>,
    Query(page): Query<Page>,
) -> Result<Response, WebError> {
    let workspace = workspace(&state, session).await?;
    let result = tokio::task::spawn_blocking(move || {
        let mut items = images(&state.home, session, &workspace)
            .map_err(|_| WebError::internal("failed to read session gallery"))?;
        items.extend(
            files::list(&state.home, session, &workspace)
                .map_err(|_| WebError::internal("failed to read session artifacts"))?,
        );
        let films = crate::daemon::production::session_deliveries(&state.home, session, &workspace);
        let partial = films.is_err();
        for (workflow, updated, delivery) in films.unwrap_or_default() {
            add_delivery(&mut items, workflow, updated, &delivery);
        }
        items.sort_by(|a, b| {
            b["created"]
                .as_u64()
                .cmp(&a["created"].as_u64())
                .then_with(|| a["id"].as_str().cmp(&b["id"].as_str()))
        });
        let total = items.len();
        let items: Vec<_> = items
            .into_iter()
            .skip(page.offset)
            .take(PAGE_SIZE)
            .collect();
        Ok::<_, WebError>(json!({ "items": items, "total":total, "partial": partial }))
    })
    .await
    .map_err(|_| unavailable())??;
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(result)).into_response())
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct View {
    thumbnail: bool,
    download: bool,
}

fn load_image(
    home: &Path,
    session: Uuid,
    workspace: &Path,
    id: Uuid,
    thumbnail: bool,
) -> Option<(Vec<u8>, &'static str, &'static str)> {
    let record = lookup(home, session, workspace, id)?;
    let file = home
        .join("plugin-media")
        .join(record.plugin)
        .join(format!("image-{id}.png"));
    let bytes = bounded_file(home, &file, record.size)?;
    if bytes.len() as u64 != record.size || format!("{:x}", Sha256::digest(&bytes)) != record.sha256
    {
        return None;
    }
    let (format, mime, extension) = image_format(&bytes)?;
    if !thumbnail {
        return Some((bytes, mime, extension));
    }
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_DIMENSION);
    limits.max_image_height = Some(MAX_DIMENSION);
    limits.max_alloc = Some(128 * 1024 * 1024);
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    reader.limits(limits);
    let mut out = Cursor::new(Vec::new());
    reader
        .decode()
        .ok()?
        .thumbnail(360, 360)
        .write_to(&mut out, ImageFormat::Png)
        .ok()?;
    Some((out.into_inner(), "image/png", "png"))
}

async fn image_file(
    State(state): State<Arc<WebState>>,
    RoutePath((session, id)): RoutePath<(Uuid, Uuid)>,
    Query(view): Query<View>,
) -> Result<Response, WebError> {
    static READS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
    let permit = READS.acquire().await.map_err(|_| unavailable())?;
    let workspace = workspace(&state, session).await?;
    let (bytes, mime, extension) = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        load_image(
            &state.home,
            session,
            &workspace,
            id,
            view.thumbnail && !view.download,
        )
    })
    .await
    .map_err(|_| unavailable())?
    .ok_or_else(unavailable)?;
    let mode = if view.download {
        "attachment"
    } else {
        "inline"
    };
    Ok((
        [
            (header::CONTENT_TYPE, mime.to_owned()),
            (
                header::CONTENT_DISPOSITION,
                format!("{mode}; filename=\"image-{id}.{extension}\""),
            ),
            (header::CACHE_CONTROL, "no-store".to_owned()),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_owned()),
        ],
        bytes,
    )
        .into_response())
}

#[cfg(test)]
mod tests;
