//! An owned, private tsserver entry point with a pinned trusted runtime. Neither
//! environment variables nor workspace packages participate in runtime selection.
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::json;

use super::config::snapshot;
use super::typescript_config::ConfigGraph;
use crate::sandbox::{SandboxPolicy, SandboxSpec};

const HOST: &str = include_str!("typescript_host.cjs");
const MAX_RUNTIME_BYTES: u64 = 64 * 1024 * 1024;
const MAX_RUNTIME_BLOCKING_JOBS: usize = 1;
static RUNTIME_BLOCKING_JOBS: tokio::sync::Semaphore =
    tokio::sync::Semaphore::const_new(MAX_RUNTIME_BLOCKING_JOBS);

pub(super) async fn run_blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    let permit = RUNTIME_BLOCKING_JOBS
        .acquire()
        .await
        .map_err(|e| format!("acquire LSP runtime preparation slot: {e}"))?;
    // A timed-out caller drops its JoinHandle, not the blocking operation. Keep
    // this permit in the closure until all content checks/construction finish;
    // abandoned outputs (including RestrictedRuntime) are dropped by Tokio.
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        work()
    })
    .await
    .map_err(|e| format!("LSP runtime preparation task failed: {e}"))?
}

#[derive(Clone, Debug, Serialize)]
pub(super) struct TrustedTypeScript {
    pub(super) library: PathBuf,
    pub(super) runtime: PathBuf,
    pub(super) tsserver: PathBuf,
    pub(super) version: String,
    files: BTreeMap<PathBuf, String>,
}

impl TrustedTypeScript {
    pub(super) fn resolve(library: &Path, root: &Path) -> Result<Self, String> {
        let library = library
            .canonicalize()
            .map_err(|e| format!("resolve trusted TypeScript library: {e}"))?;
        if library.starts_with(root) || !library.is_dir() {
            return Err("TypeScript library must be outside the workspace".into());
        }
        let mut files = BTreeMap::new();
        for name in ["typescript.js", "tsserver.js"] {
            let path = library.join(name);
            let canonical = path
                .canonicalize()
                .map_err(|e| format!("resolve trusted TypeScript {name}: {e}"))?;
            if canonical != path || !path.is_file() {
                return Err(format!(
                    "trusted TypeScript {name} must be a regular canonical library file"
                ));
            }
            files.insert(path.clone(), fingerprint_file(&path)?);
        }
        let package = library
            .parent()
            .ok_or("TypeScript library has no package directory")?
            .join("package.json");
        if package
            .canonicalize()
            .map_err(|e| format!("resolve trusted TypeScript package: {e}"))?
            != package
        {
            return Err("trusted TypeScript package manifest cannot be a symlink".into());
        }
        fingerprint_file(&package)?;
        let raw = std::fs::read(&package)
            .map_err(|e| format!("read trusted TypeScript manifest: {e}"))?;
        let value: serde_json::Value = serde_json::from_slice(&raw)
            .map_err(|e| format!("parse trusted TypeScript manifest: {e}"))?;
        let version = value["version"]
            .as_str()
            .filter(|v| !v.is_empty())
            .ok_or("trusted TypeScript manifest lacks version")?
            .to_owned();
        if !supported_version(&version) {
            return Err("trusted TypeScript requires a valid semantic version >= 5.0.0; no runtime fallback is permitted".into());
        }
        files.insert(package, snapshot(&raw));
        Ok(Self {
            runtime: library.join("typescript.js"),
            tsserver: library.join("tsserver.js"),
            library,
            version,
            files,
        })
    }

    fn verify(&self, root: &Path) -> Result<(), String> {
        for (path, expected) in &self.files {
            if path.starts_with(root)
                || path
                    .canonicalize()
                    .map_err(|e| format!("recheck trusted TypeScript path: {e}"))?
                    != *path
                || fingerprint_file(path)? != *expected
            {
                return Err(
                    "trusted TypeScript installation changed after selection; retry the query"
                        .into(),
                );
            }
        }
        Ok(())
    }
}

fn supported_version(version: &str) -> bool {
    fn identifiers(value: &str, numeric_zeroes: bool) -> bool {
        value.split('.').all(|part| {
            !part.is_empty()
                && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                && (numeric_zeroes
                    || !part.bytes().all(|b| b.is_ascii_digit())
                    || part.len() == 1
                    || !part.starts_with('0'))
        })
    }
    if version.len() > 256 {
        return false;
    }
    let (with_pre, build) = version
        .split_once('+')
        .map_or((version, None), |(v, b)| (v, Some(b)));
    if build.is_some_and(|v| !identifiers(v, true)) {
        return false;
    }
    let (core, pre) = with_pre
        .split_once('-')
        .map_or((with_pre, None), |(v, p)| (v, Some(p)));
    if pre.is_some_and(|v| !identifiers(v, false)) {
        return false;
    }
    let parts: Vec<_> = core.split('.').collect();
    parts.len() == 3
        && parts.iter().all(|part| {
            !part.is_empty()
                && part.bytes().all(|b| b.is_ascii_digit())
                && (part.len() == 1 || !part.starts_with('0'))
                && part.parse::<u32>().is_ok()
        })
        && parts[0].parse::<u32>().is_ok_and(|major| major >= 5)
}

fn fingerprint_file(path: &Path) -> Result<String, String> {
    let metadata = std::fs::metadata(path)
        .map_err(|e| format!("inspect trusted runtime {}: {e}", path.display()))?;
    if !metadata.is_file() || metadata.len() > MAX_RUNTIME_BYTES {
        return Err(format!(
            "trusted runtime must be a regular file below 64 MiB: {}",
            path.display()
        ));
    }
    std::fs::read(path)
        .map(|bytes| snapshot(&bytes))
        .map_err(|e| format!("read trusted runtime {}: {e}", path.display()))
}

pub(super) struct RestrictedRuntime {
    directory: PathBuf,
}

impl RestrictedRuntime {
    pub(super) fn build(trusted: &TrustedTypeScript, graph: &ConfigGraph) -> Result<Self, String> {
        trusted.verify(&graph.root)?;
        let temporary = std::env::temp_dir()
            .canonicalize()
            .map_err(|e| format!("resolve private TypeScript temp directory: {e}"))?;
        if temporary.starts_with(&graph.root) {
            return Err("restricted TypeScript host requires a private temporary directory outside the workspace".into());
        }
        let directory = temporary.join(format!("willdeep-ts-host-{}", uuid::Uuid::new_v4()));
        let mut builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder
            .create(&directory)
            .map_err(|e| format!("create private TypeScript host: {e}"))?;
        let owned = Self { directory };
        std::fs::create_dir(owned.directory.join("lib"))
            .map_err(|e| format!("create TypeScript host lib directory: {e}"))?;
        builder
            .create(owned.state_directory())
            .map_err(|e| format!("create private TypeScript host state directory: {e}"))?;
        let manifest = json!({
            "root":graph.root,"library":trusted.library,"tsserver":trusted.tsserver,"version":trusted.version,
            "files":graph.files.values().collect::<Vec<_>>(),
            "violation":owned.violation(),
        });
        // Static absolute paths and immutable snapshots are embedded in the
        // generated entry. It never reads environment-provided runtime paths.
        let entry = format!(
            "'use strict';\nfor (const name of ['NODE_OPTIONS','NODE_PATH','TS_ETW_MODULE_PATH','TSS_DEBUG','TSS_DEBUG_BRK','TSS_LOG','TSS_TRACE']) delete process.env[name];\nconst manifest = {};\ntry {{\nconst ts = require({});\nrequire('./host.cjs').start(ts, manifest);\n}} catch (error) {{\nrequire('node:fs').writeFileSync(manifest.violation, 'Restricted TypeScript host startup failed: ' + error.message, {{flag:'wx', mode:0o600}});\nprocess.exit(1);\n}}\n",
            serde_json::to_string(&manifest)
                .map_err(|e| format!("encode restricted TypeScript manifest: {e}"))?,
            serde_json::to_string(&trusted.runtime)
                .map_err(|e| format!("encode trusted TypeScript runtime path: {e}"))?,
        );
        owned.write("lib/tsserver.js", entry.as_bytes())?;
        owned.write("lib/host.cjs", HOST.as_bytes())?;
        owned.write(
            "package.json",
            serde_json::to_vec(
                &json!({"name":"typescript", "version":trusted.version, "private":true}),
            )
            .map_err(|e| format!("encode private TypeScript package: {e}"))?
            .as_slice(),
        )?;
        // Fail before TSLS can fall back to another runtime on an invalid path.
        trusted.verify(&graph.root)?;
        Ok(owned)
    }

    fn write(&self, relative: &str, bytes: &[u8]) -> Result<(), String> {
        use std::io::Write;
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options
            .open(self.directory.join(relative))
            .map_err(|e| format!("create restricted TypeScript {relative}: {e}"))?;
        file.write_all(bytes)
            .map_err(|e| format!("write restricted TypeScript {relative}: {e}"))
    }

    pub(super) fn entry(&self) -> PathBuf {
        self.directory.join("lib/tsserver.js")
    }

    fn state_directory(&self) -> PathBuf {
        self.directory.join("state")
    }

    fn violation(&self) -> PathBuf {
        self.state_directory().join("violation")
    }

    pub(super) fn sandbox_for_host(&self, sandbox: &SandboxSpec) -> Result<SandboxSpec, String> {
        let mut scoped = sandbox.clone();
        if scoped.policy == SandboxPolicy::WorkspaceWrite {
            let state = self.state_directory();
            let canonical = state
                .canonicalize()
                .map_err(|e| format!("resolve private TypeScript host state directory: {e}"))?;
            if canonical != state || !canonical.is_dir() {
                return Err("private TypeScript host state directory changed before launch".into());
            }
            // Only the process-owned control directory is writable. The runtime
            // entry, package, host code and temporary parent remain outside this
            // grant; preserve every original root, policy and network decision.
            if !scoped.writable_roots.contains(&canonical) {
                scoped.writable_roots.push(canonical);
            }
        }
        Ok(scoped)
    }

    pub(super) fn verify_boundary(&self) -> Result<(), String> {
        match std::fs::read_to_string(self.violation()) {
            Ok(reason) => Err(format!(
                "{}; query result discarded",
                super::short_text(&reason, 2000)
            )),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(format!(
                "cannot verify restricted TypeScript host boundary: {e}"
            )),
        }
    }
}

#[cfg(test)]
#[path = "typescript_runtime_tests.rs"]
mod tests;

impl Drop for RestrictedRuntime {
    fn drop(&mut self) {
        // Only these owned files are ever removed; never recursively clean a
        // directory chosen by a workspace path or an environment plugin setting.
        for file in ["lib/tsserver.js", "lib/host.cjs", "package.json"] {
            let _ = std::fs::remove_file(self.directory.join(file));
        }
        let _ = std::fs::remove_file(self.violation());
        let _ = std::fs::remove_dir(self.state_directory());
        let _ = std::fs::remove_dir(self.directory.join("lib"));
        let _ = std::fs::remove_dir(&self.directory);
    }
}
