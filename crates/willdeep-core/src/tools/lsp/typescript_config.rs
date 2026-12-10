//! Bounded, immutable TypeScript configuration graph. Discovery pruning is safe
//! only in combination with the restricted tsserver host; it is not an ignore
//! list passed to the stock server.
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};

use ignore::gitignore::{Gitignore, GitignoreBuilder};
use serde::Serialize;
use serde_json::Value;

use super::config::{MAX_DOCUMENT_BYTES, read_document, snapshot};

pub(super) const MAX_CONFIG_FILES: usize = 256;
pub(super) const MAX_SCANNED_ENTRIES: usize = 30_000;
pub(super) const MAX_GRAPH_DEPTH: usize = 32;
pub(super) const MAX_GRAPH_EDGES: usize = 1024;
pub(super) const MAX_CONFIG_BYTES: usize = 8 * 1024 * 1024;
// Separate discovery-rule budgets; none relax the configuration graph limits.
const MAX_IGNORE_FILE_BYTES: usize = 64 * 1024;
const MAX_IGNORE_BYTES: usize = 1024 * 1024;
const MAX_IGNORE_FILES: usize = 256;
const MAX_IGNORE_LINES: usize = 8192;
pub(super) const PRUNED: &[&str] = &[
    "node_modules",
    "target",
    "dist",
    "build",
    ".claude",
    ".willdeep",
    ".git",
];

#[derive(Clone, Debug, Serialize)]
pub(super) struct ConfigFile {
    pub(super) logical: PathBuf,
    pub(super) canonical: PathBuf,
    pub(super) text: String,
    edges: Vec<Edge>,
}

#[derive(Clone, Debug, Serialize)]
struct Edge {
    kind: &'static str,
    spelling: String,
    target: PathBuf,
}

#[derive(Debug, Serialize)]
pub(super) struct ConfigGraph {
    pub(super) root: PathBuf,
    pub(super) files: BTreeMap<PathBuf, ConfigFile>,
    // Include discovery roots, even if already reachable through an edge.
    discovered: BTreeSet<PathBuf>,
    // Rule-only edits must invalidate approval/runtime reuse, too.
    ignore_files: BTreeMap<PathBuf, String>,
}

impl ConfigGraph {
    pub(super) fn fingerprint(&self) -> Result<String, String> {
        serde_json::to_vec(self)
            .map(|bytes| snapshot(&bytes))
            .map_err(|e| format!("encode TypeScript configuration graph: {e}"))
    }
}

pub(super) fn check_query_path(root: &Path, path: &Path) -> Result<(), String> {
    let relative = path
        .strip_prefix(root)
        .map_err(|_| "TypeScript source left workspace")?;
    if relative
        .components()
        .any(|c| PRUNED.iter().any(|p| c.as_os_str() == *p))
    {
        return Err("TypeScript queries in node_modules, target, dist, build, .claude, .willdeep or .git are outside the inspected source boundary".into());
    }
    Ok(())
}

pub(super) fn config_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    (lower.starts_with("tsconfig") || lower.starts_with("jsconfig")) && lower.ends_with(".json")
}

pub(super) async fn inspect(root: &Path) -> Result<ConfigGraph, String> {
    let root = tokio::fs::canonicalize(root)
        .await
        .map_err(|e| format!("resolve TypeScript workspace: {e}"))?;
    if !root.is_dir() {
        return Err("TypeScript workspace must be a directory".into());
    }
    let (discovered, ignore_files) = discover(&root).await?;
    let mut graph = ConfigGraph {
        root,
        files: BTreeMap::new(),
        discovered,
        ignore_files,
    };
    let mut queue: Vec<_> = graph.discovered.iter().cloned().collect();
    let mut total_bytes = 0;
    let mut total_edges = 0;
    while let Some(logical) = queue.pop() {
        if graph.files.contains_key(&logical) {
            continue;
        }
        if graph.files.len() >= MAX_CONFIG_FILES {
            return Err("TypeScript configuration graph exceeds 256 files".into());
        }
        let canonical = regular_target(&graph.root, &logical).await?;
        let text = read_document(&canonical)
            .await
            .map_err(|e| format!("read TypeScript config {}: {e}", logical.display()))?;
        // Re-resolve after reading, so swaps cannot turn an unvalidated alias
        // into a published snapshot. The host also checks aliases before use.
        if regular_target(&graph.root, &logical).await? != canonical {
            return Err(format!(
                "TypeScript configuration path changed: {}",
                logical.display()
            ));
        }
        total_bytes += text.len();
        if total_bytes > MAX_CONFIG_BYTES {
            return Err("TypeScript configuration graph exceeds 8 MiB".into());
        }
        let value: Value = serde_json::from_str(&strip_jsonc(&text)?)
            .map_err(|e| format!("parse TypeScript config {}: {e}", logical.display()))?;
        let edges = config_edges(&graph.root, &logical, &value)
            .await
            .map_err(|e| format!("TypeScript config {}: {e}", logical.display()))?;
        total_edges += edges.len();
        if total_edges > MAX_GRAPH_EDGES {
            return Err("TypeScript configuration graph exceeds 1024 edges".into());
        }
        queue.extend(edges.iter().map(|edge| edge.target.clone()));
        // TypeScript may retain an alias or canonicalize its config name before
        // resolving relative edges. Validate both bases so neither interpretation
        // can discover an uninspected arbitrary-filename config.
        if canonical != logical {
            queue.push(canonical.clone());
        }
        graph.files.insert(
            logical.clone(),
            ConfigFile {
                logical,
                canonical,
                text,
                edges,
            },
        );
    }
    validate_topology(&graph)?;
    // Two aliases for the same immutable file must agree. A concurrent edit is
    // retried by the caller, never served as a mixed configuration generation.
    let mut canonical_texts = BTreeMap::new();
    for file in graph.files.values() {
        if canonical_texts
            .insert(&file.canonical, &file.text)
            .is_some_and(|old| old != &file.text)
        {
            return Err("TypeScript configuration changed while inspecting aliases".into());
        }
    }
    Ok(graph)
}

async fn discover(root: &Path) -> Result<(BTreeSet<PathBuf>, BTreeMap<PathBuf, String>), String> {
    let mut directories = vec![(root.to_path_buf(), None)];
    // Parent indices avoid cloning every inherited matcher for every directory.
    let mut layers: Vec<(Gitignore, Option<usize>)> = Vec::new();
    let mut ignore_files = BTreeMap::new();
    let mut budget = IgnoreBudget::default();
    let mut configs = BTreeSet::new();
    let mut entries = 0;
    while let Some((directory, mut layer)) = directories.pop() {
        // Do not follow a directory replaced by a symlink during discovery.
        if tokio::fs::canonicalize(&directory)
            .await
            .map_err(|e| format!("resolve config directory: {e}"))?
            != directory
        {
            return Err(format!(
                "TypeScript configuration directory changed: {}",
                directory.display()
            ));
        }
        let ignore_directory = directory.clone();
        let (rules, next_budget) =
            tokio::task::spawn_blocking(move || read_ignore(&ignore_directory, budget))
                .await
                .map_err(|e| format!("TypeScript discovery ignore task failed: {e}"))??;
        budget = next_budget;
        if let Some(rules) = rules {
            ignore_files.insert(directory.join(".gitignore"), rules.digest);
            layers.push((rules.matcher, layer));
            layer = Some(layers.len() - 1);
        }
        let mut reader = tokio::fs::read_dir(&directory)
            .await
            .map_err(|e| format!("inspect TypeScript configuration directory: {e}"))?;
        while let Some(entry) = reader
            .next_entry()
            .await
            .map_err(|e| format!("inspect configuration entry: {e}"))?
        {
            entries += 1;
            if entries > MAX_SCANNED_ENTRIES {
                return Err(
                    "TypeScript config inspection exceeded 30000 entries; use a smaller workspace"
                        .into(),
                );
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            if PRUNED.contains(&name.as_str()) {
                continue;
            }
            let kind = entry
                .file_type()
                .await
                .map_err(|e| format!("inspect config entry type: {e}"))?;
            let mut inherited = layer;
            let mut ignored = false;
            while let Some(index) = inherited {
                let (matcher, parent) = &layers[index];
                let matched = matcher.matched(entry.path(), kind.is_dir());
                if !matched.is_none() {
                    ignored = matched.is_ignore();
                    break;
                }
                inherited = *parent;
            }
            if ignored {
                // Like Git, never visit an excluded parent to search for a
                // descendant negation. Explicit graph edges bypass this filter.
                continue;
            }
            if kind.is_dir() {
                directories.push((entry.path(), layer));
            } else if config_name(&name) {
                // Explicit config aliases are checked by regular_target. Other
                // symlinks (including native libraries) are not traversed.
                configs.insert(entry.path());
                if configs.len() > MAX_CONFIG_FILES {
                    return Err("TypeScript configuration discovery exceeds 256 files".into());
                }
            }
        }
    }
    Ok((configs, ignore_files))
}

#[derive(Clone, Copy, Default)]
struct IgnoreBudget {
    files: usize,
    bytes: usize,
    lines: usize,
}

struct IgnoreFile {
    matcher: Gitignore,
    digest: String,
}

// Only called on Tokio's blocking pool. Never use GitignoreBuilder::add,
// build_global or a walker: those can read unbounded/global ignore files.
fn read_ignore(
    directory: &Path,
    mut budget: IgnoreBudget,
) -> Result<(Option<IgnoreFile>, IgnoreBudget), String> {
    use std::io::Read;
    let path = directory.join(".gitignore");
    let mut read = || -> Result<Option<IgnoreFile>, String> {
        let Some(file) = open_ignore_file(&path).map_err(|e| e.to_string())? else {
            return Ok(None);
        };
        let metadata = file.metadata().map_err(|e| e.to_string())?;
        if !metadata.is_file() {
            return Err("ignore must be a regular file".into());
        }
        budget.files += 1;
        if budget.files > MAX_IGNORE_FILES {
            return Err(format!("ignore discovery exceeds {MAX_IGNORE_FILES} files"));
        }
        if metadata.len() > MAX_IGNORE_FILE_BYTES as u64 {
            return Err(format!("ignore exceeds {MAX_IGNORE_FILE_BYTES} bytes"));
        }
        let mut bytes = Vec::new();
        file.take(MAX_IGNORE_FILE_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| e.to_string())?;
        if bytes.len() > MAX_IGNORE_FILE_BYTES {
            return Err(format!("ignore exceeds {MAX_IGNORE_FILE_BYTES} bytes"));
        }
        budget.bytes += bytes.len();
        if budget.bytes > MAX_IGNORE_BYTES {
            return Err(format!("ignore discovery exceeds {MAX_IGNORE_BYTES} bytes"));
        }
        let text = std::str::from_utf8(&bytes).map_err(|e| format!("ignore is not UTF-8: {e}"))?;
        let mut builder = GitignoreBuilder::new(directory);
        for (index, line) in text.lines().enumerate() {
            budget.lines += 1;
            if budget.lines > MAX_IGNORE_LINES {
                return Err(format!("ignore discovery exceeds {MAX_IGNORE_LINES} lines"));
            }
            let line = if index == 0 {
                line.trim_start_matches('\u{feff}')
            } else {
                line
            };
            builder
                .add_line(Some(path.clone()), line)
                .map_err(|e| format!("line {}: {e}", index + 1))?;
        }
        Ok(Some(IgnoreFile {
            matcher: builder
                .build()
                .map_err(|e| format!("compile ignore: {e}"))?,
            digest: snapshot(&bytes),
        }))
    };
    let rules =
        read().map_err(|e| format!("TypeScript discovery ignore {}: {e}", path.display()))?;
    Ok((rules, budget))
}

// Open every parent without following symlinks, not just the leaf. A pre-open
// canonicalize/lstat followed by File::open would still read an external ignore
// if an ancestor or the leaf were replaced between those operations.
fn open_ignore_file(path: &Path) -> std::io::Result<Option<std::fs::File>> {
    if !path.is_absolute() {
        return Err(std::io::Error::other("ignore path must be absolute"));
    }
    #[cfg(unix)]
    {
        let parent = path
            .parent()
            .ok_or_else(|| std::io::Error::other("ignore has no parent"))?;
        let mut directory = std::fs::File::open("/")?;
        for part in parent.components() {
            match part {
                Component::RootDir => {}
                Component::Normal(name) => {
                    directory = open_ignore_child(&directory, name, true)?;
                }
                _ => {
                    return Err(std::io::Error::other(
                        "ignore path must be canonical and absolute",
                    ));
                }
            }
        }
        match open_ignore_child(&directory, std::ffi::OsStr::new(".gitignore"), false) {
            Ok(file) => Ok(Some(file)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            // Git does not follow .gitignore symlinks, even workspace-local ones.
            Err(e) if e.raw_os_error() == Some(libc::ELOOP) => Ok(None),
            Err(e) => Err(e),
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
            FILE_SHARE_READ,
        };
        let mut current = PathBuf::new();
        let mut guards = Vec::new();
        for part in path.components() {
            current.push(part.as_os_str());
            if !matches!(part, Component::Normal(_)) {
                continue;
            }
            let leaf = current == path;
            // Deny write/delete sharing on ancestors: neither renames nor
            // converting a held directory to a reparse point may redirect us.
            let opened = std::fs::OpenOptions::new()
                .read(true)
                .share_mode(FILE_SHARE_READ)
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
                .open(&current);
            let file = match opened {
                Ok(file) => file,
                Err(e) if leaf && e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                Err(e) => return Err(e),
            };
            let metadata = file.metadata()?;
            if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                return if leaf {
                    Ok(None)
                } else {
                    Err(std::io::Error::other("ignore parent is a reparse point"))
                };
            }
            if leaf {
                return Ok(Some(file));
            }
            if !metadata.is_dir() {
                return Err(std::io::Error::other("ignore parent is not a directory"));
            }
            guards.push(file);
        }
        Err(std::io::Error::other("ignore path must be absolute"))
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = path;
        Err(std::io::Error::other(
            "safe discovery ignore reads are unavailable on this platform",
        ))
    }
}

#[cfg(unix)]
fn open_ignore_child(
    parent: &std::fs::File,
    name: &std::ffi::OsStr,
    directory: bool,
) -> std::io::Result<std::fs::File> {
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::ffi::OsStrExt;
    let name = std::ffi::CString::new(name.as_bytes()).map_err(std::io::Error::other)?;
    let mut flags = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK;
    if directory {
        flags |= libc::O_DIRECTORY;
    }
    // SAFETY: parent owns a live fd; name is a NUL-terminated single component.
    // Each successful descriptor is transferred exactly once to File.
    let fd = unsafe { libc::openat(parent.as_raw_fd(), name.as_ptr(), flags) };
    if fd < 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(unsafe { std::fs::File::from_raw_fd(fd) })
    }
}

fn normalized(root: &Path, base: &Path, spelling: &str) -> Result<PathBuf, String> {
    let spelling = spelling.replace('\\', "/");
    if spelling.is_empty() || spelling.contains([':', '\0', '?', '#']) || spelling.starts_with('/')
    {
        return Err("configuration edge must be a relative workspace-local path".into());
    }
    let mut target = base.to_path_buf();
    for component in Path::new(&spelling).components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                target.pop();
            }
            Component::Normal(part) => target.push(part),
            _ => return Err("absolute configuration edges are unsupported".into()),
        }
        if !target.starts_with(root) {
            return Err("configuration edge escapes workspace".into());
        }
    }
    if !target.starts_with(root) {
        return Err("configuration edge escapes workspace".into());
    }
    Ok(target)
}

async fn regular_target(root: &Path, logical: &Path) -> Result<PathBuf, String> {
    if !logical.starts_with(root) {
        return Err("configuration target is outside workspace".into());
    }
    let canonical = tokio::fs::canonicalize(logical)
        .await
        .map_err(|e| format!("resolve configuration target {}: {e}", logical.display()))?;
    if !canonical.starts_with(root) {
        return Err(format!(
            "configuration symlink escapes workspace: {}",
            logical.display()
        ));
    }
    let metadata = tokio::fs::metadata(&canonical)
        .await
        .map_err(|e| format!("inspect configuration target: {e}"))?;
    if !metadata.is_file() {
        return Err(format!(
            "configuration target must be a regular file: {}",
            logical.display()
        ));
    }
    if metadata.len() > MAX_DOCUMENT_BYTES as u64 {
        return Err("TypeScript configuration exceeds 512 KiB".into());
    }
    Ok(canonical)
}

async fn config_edges(root: &Path, path: &Path, config: &Value) -> Result<Vec<Edge>, String> {
    let object = config
        .as_object()
        .ok_or("configuration must be an object")?;
    if let Some(options) = object.get("compilerOptions") {
        let options = options
            .as_object()
            .ok_or("compilerOptions must be an object")?;
        if options
            .get("plugins")
            .is_some_and(|v| v.as_array().is_none_or(|v| !v.is_empty()))
        {
            return Err(
                "compilerOptions.plugins must be an empty array; plugins are disabled".into(),
            );
        }
    }
    let base = path.parent().ok_or("config has no parent directory")?;
    let mut edges = Vec::new();
    if let Some(extends) = object.get("extends") {
        let values: Vec<&str> = match extends {
            Value::String(s) => vec![s],
            Value::Array(items) => items
                .iter()
                .map(|v| v.as_str().ok_or("extends array entries must be strings"))
                .collect::<Result<_, _>>()?,
            _ => return Err("extends must be a local relative string or array of strings".into()),
        };
        if values.len() > MAX_GRAPH_EDGES {
            return Err("TypeScript configuration graph exceeds 1024 edges".into());
        }
        for value in values {
            let slashes = value.replace('\\', "/");
            if !slashes.starts_with("./") && !slashes.starts_with("../") {
                return Err("extends supports only ./ or ../ local paths; packages, URLs and absolute paths are disabled".into());
            }
            let mut target = normalized(root, base, value)?;
            // Match TypeScript's fileExists check: an exact regular filename
            // wins; a directory does not prevent the optional .json fallback.
            let exact_file = match tokio::fs::metadata(&target).await {
                Ok(metadata) => metadata.is_file(),
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                    ) =>
                {
                    false
                }
                Err(e) => return Err(format!("resolve extends target {}: {e}", target.display())),
            };
            if !exact_file && !slashes.ends_with(".json") {
                target = PathBuf::from(format!("{}.json", target.to_string_lossy()));
            }
            regular_target(root, &target).await?;
            edges.push(Edge {
                kind: "extends",
                spelling: value.into(),
                target,
            });
        }
    }
    if let Some(references) = object.get("references") {
        let references = references.as_array().ok_or("references must be an array")?;
        if edges.len() + references.len() > MAX_GRAPH_EDGES {
            return Err("TypeScript configuration graph exceeds 1024 edges".into());
        }
        for reference in references {
            let reference = reference.as_object().ok_or("reference must be an object")?;
            let value = reference
                .get("path")
                .and_then(Value::as_str)
                .ok_or("reference.path must be a relative local string")?;
            for flag in ["prepend", "circular"] {
                if reference.get(flag).is_some_and(|v| !v.is_boolean()) {
                    return Err(format!("reference.{flag} must be boolean"));
                }
            }
            let mut target = normalized(root, base, value)?;
            // resolveConfigFileProjectName treats every non-.json path as a
            // directory, including paths such as `project.config`.
            if !value.replace('\\', "/").ends_with(".json") {
                target.push("tsconfig.json");
            }
            regular_target(root, &target).await?;
            edges.push(Edge {
                kind: "reference",
                spelling: value.into(),
                target,
            });
        }
    }
    Ok(edges)
}

fn validate_topology(graph: &ConfigGraph) -> Result<(), String> {
    // Key by canonical path as well as logical alias: a directory alias must
    // not disguise a cycle. Heights on exit catch deep diamonds irrespective
    // of discovery/traversal order.
    let mut heights = BTreeMap::<PathBuf, usize>::new();
    let mut visiting = BTreeSet::new();
    for root in graph.files.keys() {
        let mut stack = vec![(root.clone(), false)];
        while let Some((path, exit)) = stack.pop() {
            let file = &graph.files[&path];
            if exit {
                let height = 1 + file
                    .edges
                    .iter()
                    .map(|e| heights[&e.target])
                    .max()
                    .unwrap_or(0);
                if height > MAX_GRAPH_DEPTH {
                    return Err("TypeScript configuration graph exceeds depth 32".into());
                }
                heights.insert(file.logical.clone(), height);
                visiting.remove(&file.canonical);
            } else {
                if visiting.contains(&file.canonical) {
                    return Err("TypeScript configuration graph contains a cycle".into());
                }
                if heights.contains_key(&file.logical) {
                    continue;
                }
                visiting.insert(file.canonical.clone());
                stack.push((path, true));
                stack.extend(file.edges.iter().rev().map(|e| (e.target.clone(), false)));
            }
        }
    }
    Ok(())
}

/// JSONC comments and trailing commas, preserving strings and line structure.
fn strip_jsonc(text: &str) -> Result<String, String> {
    let mut bytes = text
        .strip_prefix('\u{feff}')
        .unwrap_or(text)
        .as_bytes()
        .to_vec();
    let mut index = 0;
    let mut quoted = false;
    while index < bytes.len() {
        if quoted {
            if bytes[index] == b'\\' {
                index += 2;
                continue;
            }
            if bytes[index] == b'"' {
                quoted = false;
            }
            index += 1;
        } else if bytes[index] == b'"' {
            quoted = true;
            index += 1;
        } else if bytes.get(index..index + 2) == Some(b"//") {
            while index < bytes.len() && !matches!(bytes[index], b'\n' | b'\r') {
                bytes[index] = b' ';
                index += 1;
            }
        } else if bytes.get(index..index + 2) == Some(b"/*") {
            bytes[index..index + 2].fill(b' ');
            index += 2;
            loop {
                if index + 1 >= bytes.len() {
                    return Err("unterminated TypeScript config comment".into());
                }
                if bytes[index..index + 2] == *b"*/" {
                    bytes[index..index + 2].fill(b' ');
                    index += 2;
                    break;
                }
                if !matches!(bytes[index], b'\n' | b'\r') {
                    bytes[index] = b' ';
                }
                index += 1;
            }
        } else {
            index += 1;
        }
    }
    quoted = false;
    index = 0;
    while index < bytes.len() {
        if quoted {
            if bytes[index] == b'\\' {
                index += 2;
                continue;
            }
            if bytes[index] == b'"' {
                quoted = false;
            }
        } else if bytes[index] == b'"' {
            quoted = true;
        } else if bytes[index] == b',' {
            let mut next = index + 1;
            while bytes.get(next).is_some_and(u8::is_ascii_whitespace) {
                next += 1;
            }
            if matches!(bytes.get(next), Some(b'}' | b']')) {
                bytes[index] = b' ';
            }
        }
        index += 1;
    }
    String::from_utf8(bytes).map_err(|_| "invalid TypeScript config encoding".into())
}

#[cfg(test)]
#[path = "typescript_config_tests.rs"]
mod tests;
