//! Private immutable snapshots from the parent task's save_artifacts call.
//! Neither a model response nor a browser-supplied path can register a file.
use super::*;
use std::io;
use willdeep_core::{ToolRegistry, tools::read_workspace_artifact};

const MAX_FILE: usize = 32 * 1024 * 1024;
const MAX_BATCH: usize = 64 * 1024 * 1024;
const MAX_TASK: usize = 128 * 1024 * 1024;
const MAX_SESSION: usize = 256 * 1024 * 1024;
const MAX_ENTRIES: usize = 256;
const INDEX: &str = "files.index";

#[derive(Serialize, Deserialize)]
struct Index {
    session: Uuid,
    workspace: PathBuf,
    files: Vec<Record>,
}

#[derive(Serialize, Deserialize)]
struct Record {
    id: Uuid,
    task: Uuid,
    created: u64,
    name: String,
    intermediate: bool,
    size: usize,
    sha256: String,
    // Relative paths are never persisted. Versions follow the same output path
    // even if two directories in a project use the same base name.
    source: String,
    version: usize,
}

fn preview(name: &str) -> Option<&'static str> {
    let extension = name.rsplit_once('.')?.1.to_ascii_lowercase();
    Some(match extension.as_str() {
        "md" | "txt" | "html" | "htm" | "csv" | "tsv" | "json" | "srt" | "vtt" | "ass" => "text",
        "pdf" => "pdf",
        "png" | "jpeg" | "jpg" | "webp" => "image",
        "mp3" | "wav" | "m4a" | "ogg" => "audio",
        "zip" | "docx" | "xlsx" | "pptx" | "odt" | "ods" | "odp" => "download",
        _ => return None,
    })
}

fn valid_name(name: &str) -> bool {
    !name.starts_with('.')
        && name.len() <= 220
        && name.trim() == name
        && !name.contains(['/', '\\', ':', '"', '<', '>', '|', '*', '?'])
        && !name.chars().any(|c| {
            c.is_control() || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
        && !crate::daemon::diff_review::sensitive_path(&name.to_ascii_lowercase())
        && preview(name).is_some()
}

fn invalid() -> io::Error {
    io::Error::other("session artifact index unavailable")
}

fn index(home: &Path, session: Uuid, workspace: &Path) -> io::Result<Index> {
    let path = directory(home, session).join(INDEX);
    if !path.try_exists()? {
        return Ok(Index {
            session,
            workspace: workspace.to_owned(),
            files: vec![],
        });
    }
    let bytes = bounded_file(home, &path, 512 * 1024).ok_or_else(invalid)?;
    let index: Index = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
    if index.session != session
        || index.workspace != workspace
        || index.files.len() > MAX_ENTRIES
        || index.files.iter().any(|r| {
            !valid_name(&r.name) || r.size > MAX_FILE || !(1..=MAX_ENTRIES).contains(&r.version)
        })
    {
        return Err(invalid());
    }
    Ok(index)
}

pub(crate) fn bind_artifacts(
    tools: ToolRegistry,
    home: &Path,
    workspace: &Path,
    session: Uuid,
    task: Uuid,
) -> ToolRegistry {
    let home = home.to_owned();
    let workspace = workspace.to_owned();
    tools.with_artifact_sink(move |files, intermediate| {
        save(&home, session, &workspace, task, files, intermediate)
    })
}

fn save(
    home: &Path,
    session: Uuid,
    workspace: &Path,
    task: Uuid,
    paths: Vec<String>,
    intermediate: bool,
) -> io::Result<()> {
    let mut pending = Vec::new();
    let mut remaining = MAX_BATCH;
    for path in paths {
        let name = path
            .rsplit('/')
            .next()
            .filter(|s| valid_name(s))
            .ok_or_else(|| io::Error::other("unsupported or sensitive artifact name"))?
            .to_owned();
        let data = read_workspace_artifact(workspace, Path::new(&path), remaining.min(MAX_FILE))
            .map_err(|_| {
                io::Error::other(
                    "cannot snapshot file: check workspace path, links and size limits",
                )
            })?;
        if preview(&name) == Some("text") {
            let text = std::str::from_utf8(&data)
                .map_err(|_| io::Error::other("text artifacts must be UTF-8"))?;
            if text.contains('\0') || crate::daemon::diff_review::sensitive_content(text) {
                return Err(io::Error::other(
                    "binary or sensitive content in text artifact",
                ));
            }
        }
        if preview(&name) == Some("image") {
            let dims = image_format(&data).and_then(|(format, _, _)| {
                ImageReader::with_format(Cursor::new(&data), format)
                    .into_dimensions()
                    .ok()
            });
            if !dims.is_some_and(|(w, h)| w > 0 && h > 0 && w.max(h) <= MAX_DIMENSION) {
                return Err(io::Error::other(
                    "invalid or excessively large image artifact",
                ));
            }
        }
        remaining -= data.len();
        pending.push((name, format!("{:x}", Sha256::digest(path.as_bytes())), data));
    }

    let root = ensure_directory(home, session)?;
    let mut options = File::options();
    options.create(true).truncate(false).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let lock = options.open(root.join("files.lock"))?;
    if !lock.metadata()?.is_file() {
        return Err(invalid());
    }
    fs2::FileExt::lock_exclusive(&lock)?;
    let mut index = index(home, session, workspace)?;
    let created = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    let mut blobs = Vec::new();
    for (name, source, data) in pending {
        let sha256 = format!("{:x}", Sha256::digest(&data));
        let last = index.files.iter().rev().find(|f| f.source == source);
        if let Some(previous) = last
            && previous.task == task
            && previous.sha256 == sha256
            && previous.intermediate == intermediate
        {
            // A repeated delivery is idempotent only while the original is intact.
            if read(home, session, previous).is_none() {
                return Err(io::Error::other(
                    "previous artifact snapshot is unavailable",
                ));
            }
            continue;
        }
        let version = last.map_or(1, |f| f.version + 1);
        let id = Uuid::new_v4();
        index.files.push(Record {
            id,
            task,
            created,
            name,
            intermediate,
            size: data.len(),
            sha256,
            source,
            version,
        });
        blobs.push((root.join(format!("{id}.blob")), data));
    }
    if index.files.len() > MAX_ENTRIES
        || index.files.iter().map(|r| r.size).sum::<usize>() > MAX_SESSION
        || index
            .files
            .iter()
            .filter(|r| r.task == task)
            .map(|r| r.size)
            .sum::<usize>()
            > MAX_TASK
    {
        return Err(io::Error::other(
            "artifact quota exceeded: 128 MiB per task, 256 files / 256 MiB per session",
        ));
    }
    // Publish the complete batch with a single atomic index swap.
    let bytes = serde_json::to_vec(&index)?;
    let mut written = Vec::new();
    let result = (|| {
        for (path, data) in blobs {
            write_private(&path, &data)?;
            written.push(path);
        }
        crate::model_routing::write_private_atomic(&root.join(INDEX), &bytes).map_err(|_| invalid())
    })();
    if result.is_err() {
        for path in written {
            let _ = fs::remove_file(path);
        }
    }
    result
}

pub(super) fn list(home: &Path, session: Uuid, workspace: &Path) -> io::Result<Vec<Value>> {
    let files = index(home, session, workspace)?.files;
    Ok(files
        .into_iter()
        .map(|file| {
            json!({
                "kind":"file", "id":file.id, "task":file.task, "name":file.name, "size":file.size,
                "created":file.created, "intermediate":file.intermediate, "version":file.version,
                "preview":preview(&file.name),
            })
        })
        .collect())
}

fn read(home: &Path, session: Uuid, file: &Record) -> Option<Vec<u8>> {
    let path = directory(home, session).join(format!("{}.blob", file.id));
    let bytes = bounded_file(home, &path, file.size as u64)?;
    (bytes.len() == file.size && format!("{:x}", Sha256::digest(&bytes)) == file.sha256)
        .then_some(bytes)
}

fn attachment(name: &str, data: Vec<u8>) -> Response {
    // Always deliver opaque bytes, even for HTML and PDF. The UI only renders
    // extracted text or explicitly supported media using inert browser elements.
    let encoded = name
        .bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-_.".contains(&b) {
                char::from(b).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect::<String>();
    (
        [
            (header::CONTENT_TYPE, "application/octet-stream".to_owned()),
            (
                header::CONTENT_DISPOSITION,
                format!("attachment; filename*=UTF-8''{encoded}"),
            ),
            (
                header::CONTENT_SECURITY_POLICY,
                "default-src 'none'; sandbox".to_owned(),
            ),
            (header::CACHE_CONTROL, "no-store".to_owned()),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_owned()),
        ],
        data,
    )
        .into_response()
}

pub(super) async fn download(
    State(state): State<Arc<WebState>>,
    RoutePath((session, id)): RoutePath<(Uuid, Uuid)>,
) -> Result<Response, WebError> {
    static READS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
    let permit = READS.acquire().await.map_err(|_| unavailable())?;
    let workspace = workspace(&state, session).await?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let index = index(&state.home, session, &workspace).ok()?;
        let file = index.files.iter().find(|r| r.id == id)?;
        Some(attachment(&file.name, read(&state.home, session, file)?))
    })
    .await
    .map_err(|_| unavailable())?
    .ok_or_else(unavailable)
}

fn bundle(home: &Path, session: Uuid, workspace: &Path, task: Uuid) -> Option<Vec<u8>> {
    let index = index(home, session, workspace).ok()?;
    let mut files = vec![];
    let mut remaining = MAX_TASK;
    for file in index.files.iter().filter(|file| file.task == task) {
        remaining = remaining.checked_sub(file.size)?;
        let folder = if file.intermediate {
            "materials"
        } else {
            "deliverables"
        };
        // File numbers keep identical base names distinct even on case-insensitive systems.
        let name = format!(
            "{folder}/{:03}-v{}-{}",
            files.len() + 1,
            file.version,
            file.name
        );
        files.push((name, read(home, session, file)?));
    }
    if files.is_empty() {
        return None;
    }
    let entries = files
        .iter()
        .map(|(name, data)| (name.as_str(), data.as_slice()))
        .collect::<Vec<_>>();
    crate::doctor::stored_zip(&entries).ok()
}

pub(super) async fn archive(
    State(state): State<Arc<WebState>>,
    RoutePath((session, task)): RoutePath<(Uuid, Uuid)>,
) -> Result<Response, WebError> {
    static ARCHIVES: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
    let permit = ARCHIVES.acquire().await.map_err(|_| unavailable())?;
    let workspace = workspace(&state, session).await?;
    let bytes = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        bundle(&state.home, session, &workspace, task)
    })
    .await
    .map_err(|_| unavailable())?
    .ok_or_else(unavailable)?;
    Ok(attachment(&format!("artifacts-{task}.zip"), bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self {
            let folder = std::env::temp_dir().join(format!("wd-delivery-{}", Uuid::new_v4()));
            fs::create_dir_all(folder.join("private-dir")).unwrap();
            Self(folder.canonicalize().unwrap())
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[tokio::test]
    async fn explicit_delivery_only_with_verified_bytes_version_and_task_archive() {
        let f = Fixture::new();
        let root = &f.0;
        let session = Uuid::new_v4();
        let task = Uuid::new_v4();
        let other = Uuid::new_v4();
        let path = "private-dir/报告.html";
        let html = b"<script>alert(1)</script>";
        fs::write(root.join(path), html).unwrap();
        fs::write(root.join("other.txt"), b"not included").unwrap();
        assert!(list(root, session, root).unwrap().is_empty());
        let tools = bind_artifacts(
            ToolRegistry::new(root, willdeep_core::ApprovalMode::FullAccess).unwrap(),
            root,
            root,
            session,
            task,
        );
        let call = willdeep_core::ToolCall {
            id: "deliver".into(),
            name: "save_artifacts".into(),
            arguments: json!({"files":[path]}).to_string(),
        };
        for _ in 0..2 {
            assert!(!tools.execute(&call).await.unwrap().contains("alert"));
        }
        fs::write(root.join(path), b"changed").unwrap();
        tools.execute(&call).await.unwrap();
        fs::write(root.join("captions.srt"), b"subtitle").unwrap();
        save(root, session, root, task, vec!["captions.srt".into()], true).unwrap();
        save(root, session, root, other, vec!["other.txt".into()], false).unwrap();
        let items = list(root, session, root).unwrap();
        assert_eq!(items.len(), 4);
        assert_eq!(items[0]["name"], "报告.html");
        assert_eq!(items[0]["preview"], "text");
        assert_eq!(items[0]["version"], 1);
        assert_eq!(items[1]["version"], 2);
        assert_eq!(items[2]["intermediate"], true);
        assert_eq!(items[2]["task"], json!(task));
        assert!(!json!(items).to_string().contains("private-dir"));
        assert!(list(root, other, root).unwrap().is_empty());
        assert!(list(root, session, Path::new("/wrong")).is_err());
        let record = index(root, session, root).unwrap().files.remove(0);
        assert_eq!(read(root, session, &record).unwrap(), html);
        let response = attachment(&record.name, html.to_vec());
        assert_eq!(
            response.headers()[header::CONTENT_TYPE],
            "application/octet-stream"
        );
        assert!(
            response.headers()[header::CONTENT_DISPOSITION]
                .to_str()
                .unwrap()
                .starts_with("attachment; filename*=UTF-8''%")
        );
        assert!(
            response.headers()[header::CONTENT_SECURITY_POLICY]
                .to_str()
                .unwrap()
                .contains("sandbox")
        );
        let zip = bundle(root, session, root, task).unwrap();
        assert!(zip.starts_with(b"PK\x03\x04"));
        let body = String::from_utf8_lossy(&zip);
        assert!(body.contains("deliverables/001-v1-报告.html"));
        assert!(body.contains("deliverables/002-v2-报告.html"));
        assert!(body.contains("materials/003-v1-captions.srt"));
        assert!(!body.contains("other.txt"));
        assert!(bundle(root, session, root, Uuid::new_v4()).is_none());
        fs::write(
            directory(root, session).join(format!("{}.blob", record.id)),
            vec![0u8; html.len()],
        )
        .unwrap();
        assert!(read(root, session, &record).is_none());
        assert!(bundle(root, session, root, task).is_none());
        assert!(bundle(root, session, root, other).is_some());
    }

    #[test]
    fn rejects_unsafe_paths_and_preserves_all_or_nothing_batches() {
        let f = Fixture::new();
        let root = &f.0;
        let session = Uuid::new_v4();
        let task = Uuid::new_v4();
        fs::write(root.join("report.txt"), "safe").unwrap();
        fs::write(root.join("credentials.json"), "sensitive").unwrap();
        fs::write(root.join(".env.txt"), "sensitive").unwrap();
        fs::write(root.join("script.js"), "sensitive").unwrap();
        fs::write(root.join("plaintext.txt"), "PASSWORD=private").unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(root.join("report.txt"), root.join("alias.txt")).unwrap();
            std::os::unix::fs::symlink(root, root.join("redirect")).unwrap();
            fs::hard_link(root.join("credentials.json"), root.join("link.txt")).unwrap();
        }
        for blocked in [
            "credentials.json",
            ".env.txt",
            "script.js",
            "plaintext.txt",
            "../report.txt",
            "private-dir/../report.txt",
            "alias.txt",
            "redirect/report.txt",
            "link.txt",
        ] {
            assert!(
                save(
                    root,
                    session,
                    root,
                    task,
                    vec!["report.txt".into(), blocked.into()],
                    false
                )
                .is_err(),
                "accepted {blocked}"
            );
        }
        assert!(list(root, session, root).unwrap().is_empty());
    }
}
