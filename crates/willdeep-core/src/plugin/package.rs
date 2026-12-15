//! 插件包：发现、路径安全、本地化与内容 digest。
//!
//! 安装版本位于 `~/.willdeep/plugins/<plugin-id>/<version>/`，这个目录与 macOS 版
//! WillDeep（Xedit）共享——Xedit 装过的插件这里直接看得见。共享的只有**包内容**：
//! 启用状态与权限审批各端各存各的（见 `registry.rs`），因为 Web 宿主的沙箱边界
//! 和原生宿主不是一回事，跨宿主复用审批等于偷改另一侧的安全策略。

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::hash::{Hash, Hasher};
use std::path::{Component, Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::UNIX_EPOCH;

use sha2::{Digest, Sha256};

use super::manifest::{CodexManifest, ManifestError, PluginManifest};

/// 包体积上限，与 Swift 侧逐项对齐。超限不是"截断后继续"，是拒装：
/// 一个 300 MiB 的插件包多半不是插件，是有人把 node_modules 打了进来。
pub const MAX_PACKAGE_FILES: usize = 20_000;
pub const MAX_PACKAGE_BYTES: u64 = 256 * 1024 * 1024;
pub const MAX_FILE_BYTES: u64 = 32 * 1024 * 1024;
/// 清单与动态声明式 UI 文档。
pub const MAX_MANIFEST_BYTES: u64 = 1024 * 1024;
/// Web / MCP App 页面资源。
pub const MAX_PAGE_BYTES: u64 = 8 * 1024 * 1024;

#[derive(Clone, Debug, thiserror::Error)]
pub enum PackageError {
    #[error("plugin package `{0}` has no .codex-plugin/plugin.json")]
    MissingCodexManifest(String),
    #[error("cannot read `{path}`: {reason}")]
    Unreadable { path: String, reason: String },
    #[error("plugin manifest error: {0}")]
    Manifest(#[from] ManifestError),
    #[error("resource path `{0}` escapes the plugin package")]
    PathEscape(String),
    #[error("resource `{path}` is {size} bytes, over the {limit} byte limit")]
    TooLarge { path: String, size: u64, limit: u64 },
    #[error("plugin package has {0} files, over the {MAX_PACKAGE_FILES} file limit")]
    TooManyFiles(usize),
    #[error("plugin package is {0} bytes, over the {MAX_PACKAGE_BYTES} byte limit")]
    PackageTooLarge(u64),
    #[error("plugin `{id}` requires WillDeep {required}, this build is {current}")]
    VersionTooOld {
        id: String,
        required: String,
        current: String,
    },
    #[error("plugin `{server}` declares a plaintext credential in mcp.json under `{key}`")]
    PlaintextCredential { server: String, key: String },
    #[error("plugin package `{0}` changed after discovery")]
    StaleMetadata(String),
}

/// 插件包的来源。审批记录绑定来源：来源变了就要重新确认，
/// 因为"同一个 ID 同一个版本"从别处来的时候，它不是同一个东西。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PluginSource {
    /// `~/.willdeep/plugins/`：与 Xedit 共享的安装目录。
    Shared,
    /// `~/.codex/plugins/cache`：只读发现。
    CodexCache,
    /// `~/.willdeep/plugin-drafts`：AI 草案，永远需要人工批准。
    Draft,
}

impl PluginSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Shared => "shared",
            Self::CodexCache => "codex-cache",
            Self::Draft => "draft",
        }
    }
}

/// 一个已解析的插件包：身份、贡献点、本地化与内容 digest。
#[derive(Clone, Debug)]
pub struct PluginPackage {
    pub id: String,
    pub version: String,
    pub root: PathBuf,
    pub source: PluginSource,
    pub codex: CodexManifest,
    /// 只有 Codex 清单的包仍可提供 Skill/MCP，但不贡献一级入口。
    pub manifest: Option<PluginManifest>,
    pub locales: BTreeMap<String, BTreeMap<String, String>>,
    pub mcp_servers: BTreeMap<String, McpServerSpec>,
    metadata_hashes: BTreeMap<String, [u8; 32]>,
}

/// 插件自带的 MCP 服务定义（包内 `mcp.json`）。
#[derive(Clone, Debug)]
pub struct McpServerSpec {
    pub command: String,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub startup_timeout_seconds: u64,
}

impl PluginPackage {
    /// 按 locale 取一条文案，回落顺序：请求的语言 → 语言主标签 → 英文 → 键本身。
    /// 回落到键本身而不是空串，是为了让缺失在界面上肉眼可见而不是静默消失。
    pub fn localized(&self, key: &str, locale: &str) -> String {
        let base = locale.split(['-', '_']).next().unwrap_or(locale);
        let lookup = |name: &str| {
            self.locales
                .get(name)
                .and_then(|table| table.get(key))
                .filter(|value| !value.trim().is_empty())
                .cloned()
        };
        if let Some(value) = lookup(locale).or_else(|| lookup(base)) {
            return value;
        }
        // 插件的中文文件叫 `zh-Hans`（Xedit 的写法），浏览器报的却常是 `zh` 或
        // `zh-CN`。前缀匹配必须排在英文回落**之前**，否则中文界面会整片说英文。
        for (name, table) in &self.locales {
            if name.split(['-', '_']).next() == Some(base)
                && let Some(value) = table.get(key).filter(|value| !value.trim().is_empty())
            {
                return value.clone();
            }
        }
        lookup("en").unwrap_or_else(|| key.to_owned())
    }

    pub fn display_name(&self) -> String {
        self.codex
            .display_name
            .clone()
            .unwrap_or_else(|| self.id.clone())
    }

    /// 当前包字节的内容指纹。每次枚举并读取包内容，不以 metadata 缓存放行。
    /// 安装、审批与实际使用前的校验必须走这个入口；不提供目录的原子快照。
    pub fn digest(&self) -> Result<String, PackageError> {
        package_digest(&self.root)
    }

    /// Observe the exact bytes used by the authoritative digest, for callers that
    /// need to pin a subset of files to the approval without hashing the package twice.
    pub fn digest_with_contents(
        &self,
        mut observe: impl FnMut(&str, &[u8]),
    ) -> Result<String, PackageError> {
        let files = digest_files(&self.root)?;
        let mut current = BTreeMap::new();
        let digest = hash_package_files(
            &self.root,
            &files,
            |path| fs::read(path),
            |path, bytes| {
                if is_package_metadata(path) {
                    current.insert(path.to_owned(), Sha256::digest(bytes).into());
                }
                observe(path, bytes);
            },
        )?;
        if current != self.metadata_hashes {
            return Err(PackageError::StaleMetadata(self.id.clone()));
        }
        Ok(digest)
    }

    /// 仅供展示或能力提示的摘要预览，按路径、大小与 mtime 复用进程内缓存。
    /// 等长改写并恢复 mtime 时可能过期，不能据此批准、启用或使用插件。
    pub fn cached_digest(&self) -> Result<String, PackageError> {
        cached_package_digest(&self.root, |path| fs::read(path))
    }

    pub(super) fn same_snapshot(&self, other: &Self) -> bool {
        self.root == other.root
            && self.source == other.source
            && self.metadata_hashes == other.metadata_hashes
    }

    /// 包内相对路径 → 绝对路径，逐项做规范化、符号链接解析与包根前缀校验。
    pub fn resource_path(&self, relative: &str) -> Result<PathBuf, PackageError> {
        safe_resource_path(&self.root, relative)
    }

    pub fn read_resource(&self, relative: &str, limit: u64) -> Result<Vec<u8>, PackageError> {
        let path = self.resource_path(relative)?;
        let metadata = fs::metadata(&path).map_err(|error| PackageError::Unreadable {
            path: relative.to_owned(),
            reason: error.to_string(),
        })?;
        if metadata.len() > limit {
            return Err(PackageError::TooLarge {
                path: relative.to_owned(),
                size: metadata.len(),
                limit,
            });
        }
        fs::read(&path).map_err(|error| PackageError::Unreadable {
            path: relative.to_owned(),
            reason: error.to_string(),
        })
    }

    pub fn read_resource_text(&self, relative: &str, limit: u64) -> Result<String, PackageError> {
        let bytes = self.read_resource(relative, limit)?;
        String::from_utf8(bytes).map_err(|_| PackageError::Unreadable {
            path: relative.to_owned(),
            reason: "resource is not valid UTF-8".to_owned(),
        })
    }

    /// 最低宿主版本校验。语义与 Swift 侧一致：只比较正式版本三段，
    /// rc 后缀不参与——插件作者写 `1.300.0-rc5` 时想表达的是"1.300.0 以后"。
    pub fn check_minimum_version(&self, current: &str) -> Result<(), PackageError> {
        let Some(manifest) = &self.manifest else {
            return Ok(());
        };
        let Some(required) = &manifest.minimum_willdeep_version else {
            return Ok(());
        };
        if release_triple(current) >= release_triple(required) {
            return Ok(());
        }
        Err(PackageError::VersionTooOld {
            id: self.id.clone(),
            required: required.clone(),
            current: current.to_owned(),
        })
    }
}

fn release_triple(value: &str) -> (u64, u64, u64) {
    let core = value.split(['-', '+']).next().unwrap_or(value);
    let mut parts = core.split('.').map(|item| item.parse::<u64>().unwrap_or(0));
    (
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
    )
}

/// 预发布标识里的一段：`rc10` 拆成 `Text("rc")`、`Num(10)`。
/// 变体顺序即比较顺序——SemVer 规定数字标识低于字母标识。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum PrereleaseSegment {
    Num(u64),
    Text(String),
}

/// 变体顺序即比较顺序：同一正式版本下，任何预发布都低于正式版。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum PrereleaseRank {
    Prerelease(Vec<Vec<PrereleaseSegment>>),
    Release,
}

/// 选"最新已装版本"用的排序键。与 `release_triple` 不同，它区分预发布：
/// `1.2.3-rc1 < 1.2.3-rc2 < 1.2.3-rc10 < 1.2.3`。标识内的数字段按数值比
/// （SemVer 原文按字典序比 `rc10`/`rc9`，那样 rc10 会输给 rc9），`+` 后的
/// 构建元数据不参与。
fn version_order(value: &str) -> ((u64, u64, u64), PrereleaseRank) {
    let without_build = value.split('+').next().unwrap_or(value);
    let rank = match without_build.split_once('-') {
        None => PrereleaseRank::Release,
        Some((_, prerelease)) => {
            PrereleaseRank::Prerelease(prerelease.split('.').map(prerelease_segments).collect())
        }
    };
    (release_triple(without_build), rank)
}

fn prerelease_segments(identifier: &str) -> Vec<PrereleaseSegment> {
    let mut segments = Vec::new();
    let mut rest = identifier;
    while let Some(first) = rest.chars().next() {
        let is_digit = first.is_ascii_digit();
        let end = rest
            .find(|c: char| c.is_ascii_digit() != is_digit)
            .unwrap_or(rest.len());
        let (chunk, tail) = rest.split_at(end);
        segments.push(match chunk.parse::<u64>() {
            Ok(number) if is_digit => PrereleaseSegment::Num(number),
            _ => PrereleaseSegment::Text(chunk.to_owned()),
        });
        rest = tail;
    }
    segments
}

/// 版本目录名比较：先按 `version_order`，完全相同时按名字兜底，
/// 保证结果与目录遍历顺序无关。
fn compare_version_names(left: &str, right: &str) -> std::cmp::Ordering {
    compare_versions(left, right).then_with(|| left.cmp(right))
}

/// SemVer precedence used by both discovery and the plugin center.
pub fn compare_versions(left: &str, right: &str) -> std::cmp::Ordering {
    version_order(left).cmp(&version_order(right))
}

/// 把一个包内相对路径解析成绝对路径，拒绝一切逃逸。
///
/// 三道关缺一不可：先在**词法上**拒掉 `..` 与绝对路径，再对存在的父目录做
/// 真实符号链接解析，最后校验解析结果仍在包根之下。只做最后一步是不够的——
/// 中间某一层是符号链接时，词法拼接出来的路径看着很乖。
pub fn safe_resource_path(root: &Path, relative: &str) -> Result<PathBuf, PackageError> {
    let candidate = Path::new(relative);
    if candidate.is_absolute() {
        return Err(PackageError::PathEscape(relative.to_owned()));
    }
    let mut normalized = PathBuf::new();
    for component in candidate.components() {
        match component {
            Component::Normal(part) => normalized.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(PackageError::PathEscape(relative.to_owned()));
            }
        }
    }
    if normalized.as_os_str().is_empty() {
        return Err(PackageError::PathEscape(relative.to_owned()));
    }
    let root = root
        .canonicalize()
        .map_err(|error| PackageError::Unreadable {
            path: root.display().to_string(),
            reason: error.to_string(),
        })?;
    let joined = root.join(&normalized);
    let resolved = joined
        .canonicalize()
        .map_err(|error| PackageError::Unreadable {
            path: relative.to_owned(),
            reason: error.to_string(),
        })?;
    if !resolved.starts_with(&root) {
        return Err(PackageError::PathEscape(relative.to_owned()));
    }
    Ok(resolved)
}

const CODEX_MANIFEST: &str = ".codex-plugin/plugin.json";
const WILLDEEP_MANIFEST: &str = ".willdeep-plugin/plugin.json";
const MCP_MANIFEST: &str = "mcp.json";

fn is_package_metadata(path: &str) -> bool {
    matches!(path, CODEX_MANIFEST | WILLDEEP_MANIFEST | MCP_MANIFEST)
}

/// 扫描并解析一个插件包目录。
pub fn load_package(root: &Path, source: PluginSource) -> Result<PluginPackage, PackageError> {
    let mut metadata_hashes = BTreeMap::new();
    let mut read_metadata = |relative: &str| -> Result<String, PackageError> {
        let text = read_text(&root.join(relative), MAX_MANIFEST_BYTES)?;
        metadata_hashes.insert(relative.to_owned(), Sha256::digest(text.as_bytes()).into());
        Ok(text)
    };
    let codex_source = read_metadata(CODEX_MANIFEST)
        .map_err(|_| PackageError::MissingCodexManifest(root.display().to_string()))?;
    let codex = CodexManifest::parse(&codex_source)?;

    let manifest = if root.join(WILLDEEP_MANIFEST).is_file() {
        Some(PluginManifest::parse(&read_metadata(WILLDEEP_MANIFEST)?)?)
    } else {
        None
    };

    let locales = load_locales(root)?;
    if let Some(manifest) = &manifest {
        let english = locales.get("en").cloned().unwrap_or_default();
        manifest.validate_localization(&english)?;
    }

    let mcp_path = root.join(MCP_MANIFEST);
    let mcp_servers = if mcp_path.is_file() {
        parse_mcp_servers(&mcp_path, &read_metadata(MCP_MANIFEST)?)?
    } else {
        BTreeMap::new()
    };

    // 这里刻意**不**算 digest：算它要把包内容整个读一遍，而发现阶段只需要
    // 知道「装了什么」。本机 30 MB 的插件目录，光是列个清单就为此花掉数秒，
    // 而其中最大的那个包压根没被批准过、根本轮不到比对指纹。
    Ok(PluginPackage {
        id: codex.id.clone(),
        version: codex.version.clone(),
        root: root.to_path_buf(),
        source,
        codex,
        manifest,
        locales,
        mcp_servers,
        metadata_hashes,
    })
}

fn read_text(path: &Path, limit: u64) -> Result<String, PackageError> {
    let metadata = fs::metadata(path).map_err(|error| PackageError::Unreadable {
        path: path.display().to_string(),
        reason: error.to_string(),
    })?;
    if metadata.len() > limit {
        return Err(PackageError::TooLarge {
            path: path.display().to_string(),
            size: metadata.len(),
            limit,
        });
    }
    fs::read_to_string(path).map_err(|error| PackageError::Unreadable {
        path: path.display().to_string(),
        reason: error.to_string(),
    })
}

fn load_locales(root: &Path) -> Result<BTreeMap<String, BTreeMap<String, String>>, PackageError> {
    let mut locales = BTreeMap::new();
    let directory = root.join(".willdeep-plugin").join("locales");
    let Ok(entries) = fs::read_dir(&directory) else {
        return Ok(locales);
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|item| item.to_str()) != Some("json") {
            continue;
        }
        let Some(name) = path.file_stem().and_then(|item| item.to_str()) else {
            continue;
        };
        let source = read_text(&path, MAX_MANIFEST_BYTES)?;
        let parsed: BTreeMap<String, String> =
            serde_json::from_str(&source).map_err(|error| PackageError::Unreadable {
                path: path.display().to_string(),
                reason: error.to_string(),
            })?;
        locales.insert(name.to_owned(), parsed);
    }
    Ok(locales)
}

/// 明文凭据检测：`mcp.json` 的敏感 env 只能是 Keychain 引用或 `${setting:<id>}`。
/// 看见明文就拒载该服务——插件包会被复制、会被打包分发，一个写死的 token
/// 早晚会躺在某个人的下载目录里。
fn is_plaintext_credential(key: &str, value: &str) -> bool {
    let lowered = key.to_ascii_lowercase();
    let sensitive = [
        "token",
        "password",
        "secret",
        "api_key",
        "apikey",
        "credential",
    ];
    if !sensitive.iter().any(|needle| lowered.contains(needle)) {
        return false;
    }
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return false;
    }
    !(trimmed.starts_with("${setting:") || trimmed.starts_with("${keychain:"))
}

fn parse_mcp_servers(
    path: &Path,
    source: &str,
) -> Result<BTreeMap<String, McpServerSpec>, PackageError> {
    let mut servers = BTreeMap::new();
    let value: serde_json::Value =
        serde_json::from_str(source).map_err(|error| PackageError::Unreadable {
            path: path.display().to_string(),
            reason: error.to_string(),
        })?;
    let Some(table) = value.get("mcpServers").and_then(|item| item.as_object()) else {
        return Ok(servers);
    };
    for (name, entry) in table {
        let Some(entry) = entry.as_object() else {
            continue;
        };
        let Some(command) = entry.get("command").and_then(|item| item.as_str()) else {
            continue;
        };
        let args = entry
            .get("args")
            .and_then(|item| item.as_array())
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        let mut env = BTreeMap::new();
        if let Some(table) = entry.get("env").and_then(|item| item.as_object()) {
            for (key, value) in table {
                let Some(value) = value.as_str() else {
                    continue;
                };
                if is_plaintext_credential(key, value) {
                    return Err(PackageError::PlaintextCredential {
                        server: name.clone(),
                        key: key.clone(),
                    });
                }
                env.insert(key.clone(), value.to_owned());
            }
        }
        let startup_timeout_seconds = entry
            .get("startup_timeout_sec")
            .or_else(|| entry.get("startup_timeout_seconds"))
            .and_then(|item| item.as_u64())
            .unwrap_or(30)
            .clamp(1, 300);
        servers.insert(
            name.clone(),
            McpServerSpec {
                command: command.to_owned(),
                args,
                env,
                startup_timeout_seconds,
            },
        );
    }
    Ok(servers)
}

/// 一个包的 digest 缓存条目。指纹只由文件名、大小与 mtime 组成，
/// 算它不用读一个字节。
struct CachedDigest {
    fingerprint: u64,
    digest: String,
}

fn digest_cache() -> &'static Mutex<HashMap<PathBuf, CachedDigest>> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, CachedDigest>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 一个包内所有文件的 (相对路径, 大小, mtime) 汇总。
///
/// 只用于展示缓存：相同 metadata 不能证明字节未变，因而不能决定是否执行
/// 安装或审批所需的 SHA256。权威摘要始终读取当前包内容。
fn fingerprint(files: &[FileEntry]) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    for file in files {
        file.relative.hash(&mut hasher);
        file.size.hash(&mut hasher);
        file.modified.hash(&mut hasher);
    }
    hasher.finish()
}

#[derive(Debug, PartialEq, Eq)]
struct FileEntry {
    relative: String,
    size: u64,
    modified: u64,
}

/// 当前内容 digest：每次读取包字节，审批与不可变版本安装绑定此结果。
/// 路径、字节长度与内容的 SHA256 编码保持兼容；metadata 缓存只接受回填。
/// 这不是整个目录的原子快照，读取过程中并发修改仍由调用方约束。
pub fn package_digest(root: &Path) -> Result<String, PackageError> {
    let files = digest_files(root)?;
    hash_package_files(root, &files, |path| fs::read(path), |_, _| {})
}

fn digest_files(root: &Path) -> Result<Vec<FileEntry>, PackageError> {
    let mut files = Vec::new();
    collect_files(root, root, &mut files, &mut 0u64)?;
    files.sort_by(|left, right| left.relative.cmp(&right.relative));
    Ok(files)
}

/// 仅展示预览会按 metadata 命中缓存。可注入读取器，以确定性验证热缓存不读包。
fn cached_package_digest(
    root: &Path,
    read: impl FnMut(&Path) -> std::io::Result<Vec<u8>>,
) -> Result<String, PackageError> {
    let files = digest_files(root)?;
    let fingerprint = fingerprint(&files);
    if let Some(cached) = digest_cache()
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .get(root)
        .filter(|cached| cached.fingerprint == fingerprint)
    {
        return Ok(cached.digest.clone());
    }
    hash_package_files(root, &files, read, |_, _| {})
}

fn hash_package_files(
    root: &Path,
    files: &[FileEntry],
    mut read: impl FnMut(&Path) -> std::io::Result<Vec<u8>>,
    mut observe: impl FnMut(&str, &[u8]),
) -> Result<String, PackageError> {
    let mut hasher = Sha256::new();
    for file in files {
        hasher.update(file.relative.as_bytes());
        hasher.update([0u8]);
        let bytes = read(&root.join(&file.relative)).map_err(|error| PackageError::Unreadable {
            path: file.relative.clone(),
            reason: error.to_string(),
        })?;
        hasher.update((bytes.len() as u64).to_le_bytes());
        hasher.update(&bytes);
        observe(&file.relative, &bytes);
    }
    let digest = format!("sha256:{:x}", hasher.finalize());
    digest_cache()
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .insert(
            root.to_path_buf(),
            CachedDigest {
                fingerprint: fingerprint(files),
                digest: digest.clone(),
            },
        );
    Ok(digest)
}

fn collect_files(
    root: &Path,
    directory: &Path,
    out: &mut Vec<FileEntry>,
    total: &mut u64,
) -> Result<(), PackageError> {
    let entries = fs::read_dir(directory).map_err(|error| PackageError::Unreadable {
        path: directory.display().to_string(),
        reason: error.to_string(),
    })?;
    for entry in entries.flatten() {
        let path = entry.path();
        // 符号链接一律不跟进：包外的东西不属于这个包，也不该进 digest。
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(_) => continue,
        };
        if metadata.file_type().is_symlink() {
            continue;
        }
        // 装机产物与版本库内部状态不是插件的一部分，也不该把 digest 拖成
        // 分钟级。按**名字**跳过，不看它是目录还是文件：git worktree 的
        // `.git` 就是一个普通文件，只跳目录的话它会进 digest，而安装时的
        // 复制按名字跳过了它——两边算的不是同一个集合，结果是这个包永远
        // 报「package changed while copying」，装不上。
        if matches!(
            entry.file_name().to_str(),
            Some("node_modules") | Some(".git") | Some(".cache")
        ) {
            continue;
        }
        if metadata.is_dir() {
            collect_files(root, &path, out, total)?;
            continue;
        }
        if metadata.len() > MAX_FILE_BYTES {
            return Err(PackageError::TooLarge {
                path: path.display().to_string(),
                size: metadata.len(),
                limit: MAX_FILE_BYTES,
            });
        }
        *total += metadata.len();
        if *total > MAX_PACKAGE_BYTES {
            return Err(PackageError::PackageTooLarge(*total));
        }
        if out.len() >= MAX_PACKAGE_FILES {
            return Err(PackageError::TooManyFiles(out.len() + 1));
        }
        if let Ok(relative) = path.strip_prefix(root) {
            out.push(FileEntry {
                relative: relative.to_string_lossy().replace('\\', "/"),
                size: metadata.len(),
                modified: metadata
                    .modified()
                    .ok()
                    .and_then(|value| value.duration_since(UNIX_EPOCH).ok())
                    .map(|value| value.as_nanos() as u64)
                    .unwrap_or_default(),
            });
        }
    }
    Ok(())
}

/// A published web revision is immutable. A tiny atomic selector switches
/// between revisions without mutating an approved version in place.
pub const WEB_REVISIONS: &str = ".web-revisions";

pub fn web_revision(directory: &Path) -> Result<Option<(PathBuf, bool)>, PackageError> {
    let revisions = directory.join(WEB_REVISIONS);
    let marker = revisions.join("active");
    let invalid = || PackageError::PathEscape(marker.display().to_string());
    let regular = |path: &Path, directory: bool| match fs::symlink_metadata(path) {
        Ok(meta)
            if (directory && meta.is_dir())
                || (!directory && meta.is_file() && meta.len() <= 64) =>
        {
            Ok(true)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        _ => Err(invalid()),
    };
    if !regular(&revisions, true)? || !regular(&marker, false)? {
        return Ok(None);
    }
    let selected = read_text(&marker, 64)?;
    let (kind, id) = selected.split_once('-').ok_or_else(invalid)?;
    if !matches!(kind, "override" | "revision")
        || id.len() != 32
        || !id.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err(invalid());
    }
    let path = revisions.join(selected.as_str());
    if !regular(&path, true)? {
        return Err(invalid());
    }
    Ok(Some((path, kind == "override")))
}

fn selected_package(
    directory: &Path,
    latest: Option<&PathBuf>,
    source: PluginSource,
) -> Result<Option<PluginPackage>, PackageError> {
    if source == PluginSource::Shared
        && let Some((root, pinned)) = web_revision(directory)?
    {
        let package = load_package(&root, source)?;
        if directory.file_name().and_then(|v| v.to_str()) != Some(package.id.as_str()) {
            return Err(PackageError::StaleMetadata(package.id));
        }
        // A user override takes precedence even after the app ships a newer
        // bundled package. A same-version rebuild of a regular plugin yields
        // to later versioned CLI installs.
        if pinned
            || latest
                .and_then(|p| p.file_name()?.to_str())
                .is_none_or(|v| !compare_versions(v, &package.version).is_gt())
        {
            return Ok(Some(package));
        }
    }
    latest.map(|root| load_package(root, source)).transpose()
}

/// 发现一个目录下所有插件包。目录布局有两种：
/// `<root>/<plugin-id>/<version>/` （共享安装目录，多版本并存）
/// 与 `<root>/<plugin-id>/`（Codex 缓存与草案，单版本）。
pub fn discover(root: &Path, source: PluginSource) -> Vec<Result<PluginPackage, PackageError>> {
    let mut found = Vec::new();
    let Ok(entries) = fs::read_dir(root) else {
        return found;
    };
    let mut directories: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect();
    directories.sort();
    for directory in directories {
        if directory
            .join(".codex-plugin")
            .join("plugin.json")
            .is_file()
        {
            found.push(load_package(&directory, source));
            continue;
        }
        // 多版本布局：只加载版本号最大的那个，旧版本留着供回滚。
        let Ok(versions) = fs::read_dir(&directory) else {
            continue;
        };
        let mut candidates: Vec<PathBuf> = versions
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| {
                // A live scan can run while install is still populating a staging directory.
                !path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with(".staging-"))
                    && path.join(".codex-plugin").join("plugin.json").is_file()
            })
            .collect();
        let version_name = |path: &PathBuf| {
            path.file_name()
                .and_then(|name| name.to_str())
                .unwrap_or_default()
                .to_owned()
        };
        candidates.sort_by(|left, right| {
            compare_version_names(&version_name(left), &version_name(right))
        });
        if let Some(result) = selected_package(&directory, candidates.last(), source).transpose() {
            found.push(result);
        }
    }
    found
}

/// 列出一个插件已安装的全部版本，新的在前。
pub fn installed_versions(root: &Path, plugin_id: &str) -> Vec<String> {
    let mut versions: Vec<String> = fs::read_dir(root.join(plugin_id))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| {
            entry
                .path()
                .join(".codex-plugin")
                .join("plugin.json")
                .is_file()
        })
        .filter_map(|entry| entry.file_name().to_str().map(str::to_owned))
        .collect();
    if let Ok(Some((path, _))) = web_revision(&root.join(plugin_id))
        && let Ok(package) = load_package(&path, PluginSource::Shared)
        && package.id == plugin_id
        && !versions.contains(&package.version)
    {
        versions.push(package.version);
    }
    versions.sort_by(|left, right| compare_version_names(right, left));
    versions
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "willdeep-plugin-test-{name}-{}",
            uuid::Uuid::new_v4()
        ));
        fs::create_dir_all(&root).expect("scratch directory");
        root
    }

    fn write(path: &Path, contents: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("parent directory");
        }
        fs::write(path, contents).expect("write fixture");
    }

    fn fixture(root: &Path) {
        write(
            &root.join(".codex-plugin/plugin.json"),
            r#"{"name":"demo","version":"1.0.0","interface":{"displayName":"Demo"}}"#,
        );
        write(
            &root.join(".willdeep-plugin/plugin.json"),
            r#"{"schemaVersion":1,"minimumWillDeepVersion":"0.1.0","contributes":{
                "destinations":[{"id":"demo","titleKey":"destination.demo","mainPage":"demo.main"}],
                "pages":[{"id":"demo.main","runtime":"localWeb","entryPath":"ui/index.html"}]}}"#,
        );
        write(
            &root.join(".willdeep-plugin/locales/en.json"),
            r#"{"destination.demo":"Demo"}"#,
        );
        write(
            &root.join(".willdeep-plugin/locales/zh-Hans.json"),
            r#"{"destination.demo":"演示"}"#,
        );
        write(&root.join("ui/index.html"), "<html><body>hi</body></html>");
    }

    #[test]
    fn loads_a_package_with_identity_contributions_and_locales() {
        let root = scratch("load");
        fixture(&root);
        let package = load_package(&root, PluginSource::Shared).expect("package loads");
        assert_eq!(package.id, "demo");
        assert_eq!(package.version, "1.0.0");
        assert!(package.digest().expect("digest").starts_with("sha256:"));
        assert_eq!(package.localized("destination.demo", "zh-Hans"), "演示");
        // 浏览器报 zh / zh-CN 时也要落到 zh-Hans 上，否则中文界面全是英文。
        assert_eq!(package.localized("destination.demo", "zh"), "演示");
        assert_eq!(package.localized("destination.demo", "zh-CN"), "演示");
        assert_eq!(package.localized("destination.demo", "fr"), "Demo");
        // 缺失的键回落成键本身，让漏翻在界面上看得见。
        assert_eq!(package.localized("nope", "en"), "nope");
    }

    #[test]
    fn loading_a_package_does_not_read_its_contents() {
        let directory = scratch("lazy-digest");
        let root = directory.join("demo");
        fixture(&root);
        // 稀疏超限 payload：加载与发现只解析清单，摘要入口则必须拒绝。
        fs::File::create(root.join("ui/huge.bin"))
            .expect("payload")
            .set_len(MAX_FILE_BYTES + 1)
            .expect("sparse payload");
        let package = load_package(&root, PluginSource::Shared).expect("package loads");
        let found = discover(&directory, PluginSource::Shared);
        assert_eq!(found.len(), 1);
        assert!(
            found[0].is_ok(),
            "discovery must not read the oversized payload"
        );
        assert!(
            !digest_cache()
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .contains_key(&root)
        );
        assert!(matches!(
            package.digest(),
            Err(PackageError::TooLarge { .. })
        ));
        assert!(matches!(
            package.cached_digest(),
            Err(PackageError::TooLarge { .. })
        ));
    }

    #[test]
    fn cached_digest_preview_does_not_read_payload_on_a_hot_cache() {
        let root = scratch("hot-preview");
        fixture(&root);
        let package = load_package(&root, PluginSource::Shared).expect("package loads");
        let mut payload_reads = 0;
        let digest = cached_package_digest(&root, |path| {
            if path == root.join("ui/index.html") {
                payload_reads += 1;
            }
            fs::read(path)
        })
        .expect("cold preview");
        assert_eq!(payload_reads, 1);
        assert_eq!(package.cached_digest().expect("public preview"), digest);
        assert_eq!(
            cached_package_digest(&root, |_| panic!("hot preview must not read package bytes"))
                .expect("hot preview"),
            digest
        );
    }

    fn rewrite_preserving_metadata(path: &Path, contents: &str) {
        let before = fs::metadata(path).expect("original metadata");
        assert_eq!(before.len(), contents.len() as u64, "equal length rewrite");
        fs::write(path, contents).expect("rewrite payload only");
        fs::OpenOptions::new()
            .write(true)
            .open(path)
            .expect("open payload")
            .set_times(fs::FileTimes::new().set_modified(before.modified().expect("mtime")))
            .expect("restore mtime");
        let after = fs::metadata(path).expect("rewritten metadata");
        assert_eq!(after.len(), before.len());
        assert_eq!(
            after.modified().expect("mtime"),
            before.modified().expect("mtime")
        );
    }

    #[test]
    fn authoritative_digest_detects_equal_length_rewrite_with_restored_mtime() {
        let root = scratch("same-metadata");
        fixture(&root);
        let payload = root.join("ui/index.html");
        write(&payload, "one");
        let package = load_package(&root, PluginSource::Shared).expect("package loads");
        let old = package.cached_digest().expect("warm old cache");
        let before = digest_files(&root).expect("original file metadata");
        rewrite_preserving_metadata(&payload, "two");
        let after = digest_files(&root).expect("current file metadata");
        assert_eq!(before, after, "all paths, lengths and mtimes must match");
        assert_eq!(fingerprint(&before), fingerprint(&after));
        assert_eq!(package.cached_digest().expect("stale preview"), old);
        let fresh = package.digest().expect("authoritative digest");
        assert_ne!(fresh, old, "metadata cache must not hide changed bytes");
        assert_eq!(package_digest(&root).expect("public digest"), fresh);
        assert_eq!(package.cached_digest().expect("refilled preview"), fresh);
    }

    #[test]
    fn authoritative_digest_ignores_an_injected_matching_cache_entry() {
        let root = scratch("injected-cache");
        fixture(&root);
        let payload = root.join("ui/index.html");
        write(&payload, "one");
        let package = load_package(&root, PluginSource::Shared).expect("package loads");
        let old = package.cached_digest().expect("old digest");
        rewrite_preserving_metadata(&payload, "two");
        let expected = package.digest().expect("current bytes");
        assert_ne!(expected, old);
        for via_method in [false, true] {
            // 即便未来 fingerprint 加入 ctime/inode，完整命中也不能影响权威结果。
            let files = digest_files(&root).expect("current metadata");
            digest_cache()
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .insert(
                    root.clone(),
                    CachedDigest {
                        fingerprint: fingerprint(&files),
                        digest: old.clone(),
                    },
                );
            assert_eq!(package.cached_digest().expect("injected preview"), old);
            let actual = if via_method {
                package.digest()
            } else {
                package_digest(&root)
            };
            assert_eq!(actual.expect("fresh digest"), expected);
        }
    }

    #[test]
    fn digest_changes_when_content_changes() {
        let root = scratch("digest");
        fixture(&root);
        let first = package_digest(&root).expect("digest");
        write(&root.join("ui/index.html"), "<html><body>bye</body></html>");
        let second = package_digest(&root).expect("digest");
        assert_ne!(first, second);
    }

    #[test]
    fn resource_paths_cannot_escape_the_package() {
        let root = scratch("escape");
        fixture(&root);
        let package = load_package(&root, PluginSource::Shared).expect("package loads");
        assert!(package.resource_path("ui/index.html").is_ok());
        for attempt in ["../secrets", "/etc/passwd", "ui/../../etc/passwd", ""] {
            assert!(
                package.resource_path(attempt).is_err(),
                "path `{attempt}` should not resolve"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_pointing_outside_the_package_are_rejected() {
        let root = scratch("symlink");
        fixture(&root);
        let outside = scratch("symlink-target");
        write(&outside.join("secret.txt"), "hunter2");
        std::os::unix::fs::symlink(outside.join("secret.txt"), root.join("ui/leak.txt"))
            .expect("symlink");
        let package = load_package(&root, PluginSource::Shared).expect("package loads");
        assert!(matches!(
            package.resource_path("ui/leak.txt"),
            Err(PackageError::PathEscape(_))
        ));
        // 符号链接也不该被算进 digest——包外内容不属于这个包。
        assert!(!package.digest().expect("digest").is_empty());
    }

    #[test]
    fn plaintext_credentials_in_mcp_json_are_rejected() {
        let root = scratch("credential");
        fixture(&root);
        write(
            &root.join("mcp.json"),
            r#"{"mcpServers":{"demo":{"command":"/usr/bin/ruby","env":{"API_TOKEN":"sk-live-1234"}}}}"#,
        );
        assert!(matches!(
            load_package(&root, PluginSource::Shared),
            Err(PackageError::PlaintextCredential { .. })
        ));
        write(
            &root.join("mcp.json"),
            r#"{"mcpServers":{"demo":{"command":"/usr/bin/ruby","env":{"API_TOKEN":"${setting:token}"}}}}"#,
        );
        let package = load_package(&root, PluginSource::Shared).expect("reference form loads");
        assert_eq!(package.mcp_servers.len(), 1);
    }

    #[test]
    fn minimum_version_ignores_release_candidate_suffixes() {
        let root = scratch("minversion");
        fixture(&root);
        let package = load_package(&root, PluginSource::Shared).expect("package loads");
        assert!(package.check_minimum_version("0.50.0-rc1").is_ok());
        assert!(package.check_minimum_version("0.1.0-rc1").is_ok());
        assert!(matches!(
            package.check_minimum_version("0.0.9"),
            Err(PackageError::VersionTooOld { .. })
        ));
    }

    #[test]
    fn discovery_prefers_the_newest_installed_version() {
        let root = scratch("discovery");
        for version in ["1.0.0", "1.10.0", "1.2.0"] {
            let package_root = root.join("demo").join(version);
            fixture(&package_root);
            write(
                &package_root.join(".codex-plugin/plugin.json"),
                &format!(r#"{{"name":"demo","version":"{version}"}}"#),
            );
        }
        let found = discover(&root, PluginSource::Shared);
        assert_eq!(found.len(), 1);
        let package = found.into_iter().next().expect("one").expect("loads");
        assert_eq!(package.version, "1.10.0");
        assert_eq!(
            installed_versions(&root, "demo"),
            vec!["1.10.0", "1.2.0", "1.0.0"]
        );
    }

    fn install_versions(root: &Path, id: &str, versions: &[&str]) {
        for version in versions {
            let package_root = root.join(id).join(version);
            fixture(&package_root);
            write(
                &package_root.join(".codex-plugin/plugin.json"),
                &format!(r#"{{"name":"{id}","version":"{version}"}}"#),
            );
        }
    }

    #[test]
    fn discovery_prefers_the_newest_release_candidate() {
        // 复现：0.2.0-rc1 旁边装上 0.2.0-rc2 之后，加载的仍是 rc1。
        let root = scratch("discovery-rc");
        install_versions(&root, "demo", &["0.2.0-rc2", "0.2.0-rc1", "0.1.0"]);
        let package = discover(&root, PluginSource::Shared)
            .into_iter()
            .next()
            .expect("one")
            .expect("loads");
        assert_eq!(package.version, "0.2.0-rc2");
        assert_eq!(
            installed_versions(&root, "demo"),
            vec!["0.2.0-rc2", "0.2.0-rc1", "0.1.0"]
        );
    }

    #[test]
    fn discovery_compares_release_candidate_numbers_numerically() {
        let root = scratch("discovery-rc10");
        install_versions(&root, "demo", &["0.2.0-rc9", "0.2.0-rc10", "0.2.0-rc2"]);
        let package = discover(&root, PluginSource::Shared)
            .into_iter()
            .next()
            .expect("one")
            .expect("loads");
        assert_eq!(package.version, "0.2.0-rc10");
        assert_eq!(
            installed_versions(&root, "demo"),
            vec!["0.2.0-rc10", "0.2.0-rc9", "0.2.0-rc2"]
        );
    }

    #[test]
    fn discovery_prefers_a_release_over_its_release_candidates() {
        let root = scratch("discovery-release");
        install_versions(&root, "demo", &["1.2.3-rc5", "1.2.3", "1.2.3-rc12"]);
        let package = discover(&root, PluginSource::Shared)
            .into_iter()
            .next()
            .expect("one")
            .expect("loads");
        assert_eq!(package.version, "1.2.3");
        assert_eq!(
            installed_versions(&root, "demo"),
            vec!["1.2.3", "1.2.3-rc12", "1.2.3-rc5"]
        );
    }

    #[test]
    fn version_order_follows_semver_precedence() {
        use std::cmp::Ordering::{Greater, Less};
        let cases = [
            ("1.2.3-rc2", "1.2.3-rc1", Greater),
            ("1.2.3-rc10", "1.2.3-rc9", Greater),
            ("1.2.3", "1.2.3-rc99", Greater),
            ("1.2.4-rc1", "1.2.3", Greater),
            ("1.10.0-rc1", "1.9.0", Greater),
            ("1.2.3-alpha", "1.2.3-beta", Less),
            ("1.2.3-rc", "1.2.3-rc1", Less),
            ("1.2.3-1", "1.2.3-rc1", Less),
            ("1.2.3-rc.2", "1.2.3-rc.10", Less),
            ("1.2.3-rc1.1", "1.2.3-rc1", Greater),
            ("1.2.3+build5", "1.2.3-rc1", Greater),
        ];
        for (left, right, expected) in cases {
            assert_eq!(
                compare_version_names(left, right),
                expected,
                "{left} vs {right}"
            );
            assert_eq!(
                compare_version_names(right, left),
                expected.reverse(),
                "{right} vs {left}"
            );
        }
    }
}
