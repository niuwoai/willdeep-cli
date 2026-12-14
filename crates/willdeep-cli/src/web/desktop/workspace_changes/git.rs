//! Bounded Git reads for the web changes panel. Never run Git in an ancestor
//! of the selected project or pass through the server's Git environment.
use std::path::Path;
use std::process::Stdio;

use sha2::{Digest, Sha256};
use tokio::io::AsyncReadExt;
use tokio::process::Command;

use super::WebError;

const NULL: &str = if cfg!(windows) { "NUL" } else { "/dev/null" };

pub(super) struct Git<'a> {
    root: &'a Path,
    excludes: Option<std::path::PathBuf>,
}

pub(super) struct Output {
    pub bytes: Vec<u8>,
    pub truncated: bool,
    pub tail: Option<[u8; 32]>,
    code: Option<i32>,
}

// Copy only the user's global ignore-file setting. Loading the entire
// configuration into status/diff would also enable filters, helpers and hooks.
async fn global_excludes() -> Option<std::path::PathBuf> {
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))?;
    let mut git = Command::new("git");
    git.env_clear()
        .env("HOME", &home)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let configs = std::env::var_os("XDG_CONFIG_HOME")
        .map(std::path::PathBuf::from)
        .filter(|path| path.is_absolute());
    if let Some(dir) = &configs {
        git.env("XDG_CONFIG_HOME", dir);
    }
    let result = git
        .args([
            "config",
            "--global",
            "--no-includes",
            "--path",
            "--null",
            "--get",
            "core.excludesFile",
        ])
        .output()
        .await
        .ok()?;
    let path = if result.status.success() {
        let raw = result.stdout.strip_suffix(&[0])?;
        std::path::PathBuf::from(std::str::from_utf8(raw).ok()?)
    } else {
        configs
            .unwrap_or_else(|| std::path::PathBuf::from(home).join(".config"))
            .join("git/ignore")
    };
    if !path.is_absolute() {
        return None;
    }
    let meta = tokio::fs::metadata(&path).await.ok()?;
    (meta.is_file() && meta.len() <= 4 * 1024 * 1024).then_some(path)
}

fn failed() -> WebError {
    // Git diagnostics can contain paths, remote credentials and file content.
    WebError::internal("could not read Git changes")
}

impl<'a> Git<'a> {
    pub async fn open(root: &'a Path) -> Result<Option<Self>, WebError> {
        let unavailable = || WebError::forbidden("workspace is unavailable");
        if tokio::fs::canonicalize(root)
            .await
            .map_err(|_| unavailable())?
            != root
        {
            return Err(unavailable());
        }
        let marker = root.join(".git");
        let linked = match tokio::fs::symlink_metadata(&marker).await {
            Ok(meta) if meta.is_dir() => false,
            Ok(meta) if meta.is_file() => true,
            Ok(_) => return Err(unavailable()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(unavailable()),
        };
        let git = Self {
            root,
            excludes: global_excludes().await,
        };
        // Explicitly pin .git and the worktree even if core.worktree points
        // elsewhere. A linked worktree must have a reciprocal Git backlink.
        let info = git
            .run(
                &[
                    "rev-parse",
                    "--show-prefix",
                    "--is-inside-work-tree",
                    "--absolute-git-dir",
                ],
                16384,
            )
            .await?;
        if info.code != Some(0) {
            return Ok(None);
        }
        let directory = std::str::from_utf8(&info.bytes)
            .ok()
            .and_then(|text| text.strip_prefix("\ntrue\n"))
            .and_then(|text| text.strip_suffix('\n'))
            .filter(|_| !info.truncated)
            .ok_or_else(unavailable)?;
        let directory = Path::new(directory);
        if linked {
            let backlink = directory.join("gitdir");
            let meta = tokio::fs::symlink_metadata(&backlink)
                .await
                .map_err(|_| unavailable())?;
            if !meta.is_file() || meta.len() > 16384 {
                return Err(unavailable());
            }
            let path = tokio::fs::read_to_string(backlink)
                .await
                .map_err(|_| unavailable())?;
            let target = directory.join(path.trim_end_matches(['\r', '\n']));
            if tokio::fs::canonicalize(target)
                .await
                .map_err(|_| unavailable())?
                != marker
            {
                return Err(unavailable());
            }
        } else if directory != marker {
            return Err(unavailable());
        }

        // --no-ext-diff and --no-textconv do not prevent a clean/process
        // filter from running while Git examines a tracked worktree file.
        let filters = git
            .run(
                &[
                    "config",
                    "--name-only",
                    "--get-regexp",
                    r"^filter\..*\.(clean|process)$",
                ],
                4096,
            )
            .await?;
        match filters.code {
            Some(1) if filters.bytes.is_empty() => Ok(Some(git)),
            Some(0) => Err(WebError::forbidden(
                "Git clean filters are disabled for workspace previews",
            )),
            _ => Err(failed()),
        }
    }

    pub async fn head(&self) -> Result<Option<String>, WebError> {
        let result = self
            .run(&["rev-parse", "--verify", "--quiet", "HEAD"], 128)
            .await?;
        match result.code {
            Some(0) if !result.truncated => Ok(Some(
                String::from_utf8(result.bytes)
                    .map_err(|_| failed())?
                    .trim()
                    .to_owned(),
            )),
            Some(1) => Ok(None),
            _ => Err(failed()),
        }
    }

    pub async fn read(&self, args: &[&str], budget: usize) -> Result<Output, WebError> {
        let result = self.run(args, budget).await?;
        if result.code != Some(0) {
            return Err(failed());
        }
        Ok(result)
    }

    async fn run(&self, args: &[&str], budget: usize) -> Result<Output, WebError> {
        let mut command = Command::new("git");
        command
            .current_dir(self.root)
            .env_clear()
            .env("LC_ALL", "C")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", NULL)
            .env("GIT_ATTR_NOSYSTEM", "1")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_NO_LAZY_FETCH", "1")
            .env("GIT_ALLOW_PROTOCOL", "")
            .env("GIT_OPTIONAL_LOCKS", "0")
            .args([
                "--no-pager",
                "--literal-pathspecs",
                "--git-dir=.git",
                "--work-tree=.",
                "-c",
                "core.fsmonitor=false",
                "-c",
                "core.untrackedCache=false",
                "-c",
                "status.submoduleSummary=false",
                "-c",
                "diff.submodule=short",
                "-c",
                "diff.renameLimit=500",
                "-c",
                &format!("core.hooksPath={NULL}"),
            ]);
        if let Some(path) = &self.excludes {
            let mut value = std::ffi::OsString::from("core.excludesFile=");
            value.push(path);
            command.arg("-c").arg(value);
        }
        command
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        let mut child = command.spawn().map_err(|_| failed())?;
        let mut bytes = Vec::new();
        let mut stdout = child.stdout.take().ok_or_else(failed)?;
        (&mut stdout)
            .take(budget as u64 + 1)
            .read_to_end(&mut bytes)
            .await
            .map_err(|_| failed())?;
        let mut tail = None;
        if bytes.len() > budget && args.contains(&"--numstat") {
            // Continue hashing oversized tracked patches without retaining them.
            // Even same-size edits beyond the preview budget invalidate detail.
            let mut hash = Sha256::new();
            hash.update(&bytes[budget..]);
            bytes.truncate(budget);
            let mut buffer = [0u8; 16 * 1024];
            let mut remaining = 96 * 1024 * 1024;
            loop {
                let length = stdout.read(&mut buffer).await.map_err(|_| failed())?;
                if length == 0 {
                    break;
                }
                if length > remaining {
                    return Err(WebError::internal(
                        "Git changes exceed the workspace preview budget",
                    ));
                }
                remaining -= length;
                hash.update(&buffer[..length]);
            }
            tail = Some(hash.finalize().into());
        } else if bytes.len() > budget {
            // Don't wait for a child blocked on a full pipe.
            let _ = child.kill().await;
            bytes.truncate(budget);
            return Ok(Output {
                bytes,
                truncated: true,
                tail: None,
                code: Some(0),
            });
        }
        let code = child.wait().await.map_err(|_| failed())?.code();
        Ok(Output {
            bytes,
            truncated: tail.is_some(),
            tail,
            code,
        })
    }
}
