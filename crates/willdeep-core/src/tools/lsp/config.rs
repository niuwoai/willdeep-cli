//! Fixed server profiles. These reduce automatic execution; they do not turn
//! language-server processes into a read sandbox.
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::typescript_config::{self, ConfigGraph};
use super::typescript_runtime::TrustedTypeScript;

pub(super) const MAX_DOCUMENT_BYTES: usize = 512 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Language {
    Rust,
    TypeScript,
}

impl Language {
    pub(super) fn from_path(path: &Path) -> Result<Self, String> {
        match path.extension().and_then(|ext| ext.to_str()) {
            Some("rs") => Ok(Self::Rust),
            Some("ts" | "tsx") => Ok(Self::TypeScript),
            _ => Err("lsp path must name a Rust (.rs) or TypeScript (.ts/.tsx) file".into()),
        }
    }

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Rust => "rust",
            Self::TypeScript => "typescript",
        }
    }

    pub(super) fn command(self) -> &'static str {
        match self {
            Self::Rust => "rust-analyzer",
            Self::TypeScript => "typescript-language-server --stdio",
        }
    }

    pub(super) fn executable(self) -> &'static str {
        match self {
            Self::Rust => "rust-analyzer",
            Self::TypeScript => "typescript-language-server",
        }
    }

    pub(super) fn installation_hint(self) -> &'static str {
        match self {
            Self::Rust => {
                "Install rust-analyzer yourself (for rustup: rustup component add rust-analyzer), then put it on PATH. No dependency was downloaded."
            }
            Self::TypeScript => {
                "Install typescript-language-server and typescript yourself in a trusted tool installation and put the server on PATH. No dependency was downloaded."
            }
        }
    }

    pub(super) fn initialization_options(self) -> Value {
        match self {
            Self::Rust => json!({
                "cargo": {"buildScripts": {"enable": false}, "autoreload": true},
                "procMacro": {"enable": false},
                "checkOnSave": false,
                "check": {"enable": false},
                "files": {"watcher": "client"},
                "cachePriming": {"enable": false}
            }),
            Self::TypeScript => json!({
                "hostInfo": "willdeep",
                "plugins": [],
                "disableAutomaticTypingAcquisition": true,
                "preferences": {"includePackageJsonAutoImports": "off"},
                // One semantic server avoids partial syntax-server answers.
                "tsserver": {"logVerbosity": "off", "useSyntaxServer": "never"}
            }),
        }
    }

    pub(super) fn configuration(self) -> Value {
        match self {
            Self::Rust => self.initialization_options(),
            Self::TypeScript => json!({
                "typescript": {"disableAutomaticTypeAcquisition": true,
                    "preferences": {"includePackageJsonAutoImports": "off"}},
                "javascript": {"disableAutomaticTypeAcquisition": true,
                    "preferences": {"includePackageJsonAutoImports": "off"}},
                "completions": {"completeFunctionCalls": false}
            }),
        }
    }

    pub(super) fn document_language(self, path: &Path) -> &'static str {
        match (self, path.extension().and_then(|ext| ext.to_str())) {
            (Self::Rust, _) => "rust",
            (_, Some("tsx")) => "typescriptreact",
            _ => "typescript",
        }
    }
}

pub(super) struct Launch {
    pub(super) command: String,
    pub(super) options: Value,
    pub(super) path: String,
    pub(super) typescript: Option<TrustedTypeScript>,
}

/// Resolve only fixed server names in absolute PATH directories outside the
/// workspace. TypeScript's compiler and server are pinned here, never selected
/// from NODE_PATH, initialization environment hooks or workspace packages.
pub(super) async fn resolve_launch(language: Language, root: &Path) -> Result<Launch, String> {
    let paths = std::env::var_os("PATH").ok_or_else(|| language.installation_hint().to_owned())?;
    let root = root.to_path_buf();
    super::typescript_runtime::run_blocking(move || {
        resolve_launch_from_path(language, &root, &paths)
    })
    .await
}

fn resolve_launch_from_path(
    language: Language,
    root: &Path,
    paths: &std::ffi::OsStr,
) -> Result<Launch, String> {
    let root = root
        .canonicalize()
        .map_err(|e| format!("resolve LSP workspace: {e}"))?;
    let mut directories = Vec::new();
    for directory in std::env::split_paths(paths).filter(|p| p.is_absolute()) {
        if let Ok(real) = directory.canonicalize()
            && real.is_dir()
            && !directory.starts_with(&root)
            && !real.starts_with(&root)
            && !directories.contains(&real)
        {
            directories.push(real);
        }
    }
    let trusted_path = std::env::join_paths(&directories)
        .map_err(|e| format!("construct trusted LSP PATH: {e}"))?
        .into_string()
        .map_err(|_| "trusted LSP PATH is not UTF-8")?;
    let mut candidates = Vec::new();
    for directory in &directories {
        candidates.push(directory.join(language.executable()));
        #[cfg(windows)]
        for suffix in [".cmd", ".exe", ".bat"] {
            candidates.push(directory.join(format!("{}{suffix}", language.executable())));
        }
    }
    let mut executable = candidates
        .into_iter()
        .find(|candidate| {
            candidate.is_file()
                && candidate
                    .canonicalize()
                    .is_ok_and(|real| !real.starts_with(&root))
                && is_executable(candidate)
        })
        .ok_or_else(|| {
            format!(
                "{} is missing from trusted PATH directories outside the workspace. {}",
                language.executable(),
                language.installation_hint()
            )
        })?;
    let options = language.initialization_options();
    let mut typescript = None;
    if language == Language::TypeScript {
        // Pin the actual JS entry, rather than a mutable bin symlink. Keep the
        // rustup rust-analyzer shim name unchanged for argv[0] dispatch.
        executable = executable
            .canonicalize()
            .map_err(|e| format!("resolve TypeScript server installation: {e}"))?;
        for directory in executable.ancestors().skip(1).take(6) {
            for library in [
                directory.join("typescript/lib"),
                directory.join("node_modules/typescript/lib"),
            ] {
                if library.exists() {
                    typescript = Some(TrustedTypeScript::resolve(&library, &root)?);
                    break;
                }
            }
            if typescript.is_some() {
                break;
            }
        }
        if typescript.is_none() {
            return Err("TypeScript runtime was not found beside the trusted language-server installation. Install typescript alongside typescript-language-server outside the workspace; workspace tsserver code is not executed.".into());
        }
        // The private restricted entry is supplied only after approval and graph
        // revalidation, immediately before spawning. No stock fallback is set.
    }
    #[cfg(windows)]
    let command = format!(
        "& '{}'{}",
        executable.to_string_lossy().replace('\'', "''"),
        if language == Language::TypeScript {
            " --stdio"
        } else {
            ""
        }
    );
    #[cfg(not(windows))]
    let command = format!(
        "'{}'{}",
        executable.to_string_lossy().replace('\'', "'\\''"),
        if language == Language::TypeScript {
            " --stdio"
        } else {
            ""
        }
    );
    Ok(Launch {
        command,
        options,
        path: trusted_path,
        typescript,
    })
}

fn is_executable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        path.metadata()
            .is_ok_and(|m| m.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        path.is_file()
    }
}

pub(super) fn uri(path: &Path) -> Result<String, String> {
    reqwest::Url::from_file_path(path)
        .map(String::from)
        .map_err(|_| "cannot encode workspace file URI".into())
}

pub(super) fn workspace_path(root: &Path, raw_uri: &str) -> Option<PathBuf> {
    let url = reqwest::Url::parse(raw_uri).ok()?;
    if url.scheme() != "file" || url.query().is_some() || url.fragment().is_some() {
        return None;
    }
    let path = url.to_file_path().ok()?.canonicalize().ok()?;
    if !path.starts_with(root) || !path.is_file() || Language::from_path(&path).is_err() {
        return None;
    }
    Some(path)
}

pub(super) fn snapshot(bytes: &[u8]) -> String {
    format!("sha256:{:x}", Sha256::digest(bytes))
}

pub(super) async fn read_document(path: &Path) -> Result<String, String> {
    use tokio::io::AsyncReadExt;
    let file = tokio::fs::File::open(path)
        .await
        .map_err(|e| format!("open source file: {e}"))?;
    if !file
        .metadata()
        .await
        .map_err(|e| format!("source metadata: {e}"))?
        .is_file()
    {
        return Err("lsp requires a regular source file".into());
    }
    let mut bytes = Vec::new();
    file.take(MAX_DOCUMENT_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .await
        .map_err(|e| format!("read source file: {e}"))?;
    if bytes.len() > MAX_DOCUMENT_BYTES {
        return Err("lsp source file exceeds 512 KiB limit".into());
    }
    String::from_utf8(bytes).map_err(|_| "lsp source file is not UTF-8".into())
}

pub(super) struct Configuration {
    pub(super) id: String,
    pub(super) typescript: Option<ConfigGraph>,
}

pub(super) async fn inspect_configuration(
    language: Language,
    root: &Path,
) -> Result<Configuration, String> {
    match language {
        Language::Rust => Ok(Configuration {
            id: String::new(),
            typescript: None,
        }),
        Language::TypeScript => {
            let graph = typescript_config::inspect(root).await?;
            Ok(Configuration {
                id: graph.fingerprint()?,
                typescript: Some(graph),
            })
        }
    }
}

pub(super) async fn configuration_id(language: Language, root: &Path) -> Result<String, String> {
    Ok(inspect_configuration(language, root).await?.id)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    #[test]
    fn launch_rejects_workspace_servers_and_requires_external_typescript_runtime() {
        use crate::tools::lsp::tests::Fixture;
        use std::os::unix::fs::PermissionsExt;
        let fixture = Fixture::new();
        let root = fixture.root.join("workspace");
        let local = fixture.write(
            "workspace/bin/typescript-language-server",
            "#!/usr/bin/env node\n",
        );
        let trusted = fixture.write(
            "installed/bin/typescript-language-server",
            "#!/usr/bin/env node\n",
        );
        for executable in [&local, &trusted] {
            std::fs::set_permissions(executable, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        fixture.write(
            "workspace/node_modules/typescript/lib/tsserver.js",
            "// workspace code\n",
        );
        let local_path = std::env::join_paths([root.join("bin")]).unwrap();
        assert!(resolve_launch_from_path(Language::TypeScript, &root, &local_path).is_err());
        let paths =
            std::env::join_paths([root.join("bin"), fixture.root.join("installed/bin")]).unwrap();
        assert!(resolve_launch_from_path(Language::TypeScript, &root, &paths).is_err());
        fixture.write(
            "installed/node_modules/typescript/lib/tsserver.js",
            "// trusted fixture\n",
        );
        assert!(resolve_launch_from_path(Language::TypeScript, &root, &paths).is_err());
        let runtime = fixture.write(
            "installed/node_modules/typescript/lib/typescript.js",
            "// trusted compiler\n",
        );
        fixture.write(
            "installed/node_modules/typescript/package.json",
            r#"{"version":"5.3.3"}"#,
        );
        let launch = resolve_launch_from_path(Language::TypeScript, &root, &paths).unwrap();
        assert!(
            launch
                .command
                .contains("installed/bin/typescript-language-server")
        );
        assert_eq!(launch.typescript.as_ref().unwrap().runtime, runtime);
        assert!(launch.options["tsserver"].get("path").is_none());
        assert!(!launch.path.contains("workspace"));
        assert_eq!(launch.options["disableAutomaticTypingAcquisition"], true);
        assert_eq!(launch.options["plugins"], json!([]));
        assert_eq!(launch.options["tsserver"]["useSyntaxServer"], "never");
    }

    #[test]
    fn rust_profile_disables_automatic_execution() {
        let options = Language::Rust.initialization_options();
        assert_eq!(options.pointer("/cargo/autoreload"), Some(&json!(true)));
        for pointer in [
            "/cargo/buildScripts/enable",
            "/procMacro/enable",
            "/check/enable",
            "/checkOnSave",
        ] {
            assert_eq!(options.pointer(pointer), Some(&json!(false)));
        }
    }
}
