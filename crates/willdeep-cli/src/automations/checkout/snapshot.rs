//! Materialize only tracked source. Neither the linked .git file, a host cache,
//! nor a test-created artifact can be carried into another verification run.
use super::{
    allowed, changed, git, git_command, path_str, paths, private_directory, process, relative,
};
use anyhow::{Context, Result, ensure};
use std::{
    fs,
    path::{Path, PathBuf},
};
use uuid::Uuid;

pub(super) struct Snapshot {
    root: PathBuf,
    pub(super) source: PathBuf,
    pub(super) temp: PathBuf,
}

impl Drop for Snapshot {
    fn drop(&mut self) {
        if let Err(err) = fs::remove_dir_all(&self.root) {
            eprintln!("could not remove private verification directory: {err}");
        }
    }
}

fn validate_entry(entry: &str) -> Result<()> {
    let (mode, name) = entry.split_once('\t').context("invalid test index entry")?;
    ensure!(
        matches!(mode.split_once(' '), Some(("100644" | "100755", _))) && mode.ends_with(" 0"),
        "verification requires regular tracked files without links or submodules"
    );
    relative(name)?;
    let mut parts = name.split('/').peekable();
    while let Some(part) = parts.next() {
        let lower = part.to_ascii_lowercase();
        let plain = lower.trim_start_matches('.');
        // Names like credentials/ can be source modules. Check credential
        // filenames at the leaf and sensitive hidden paths at every level.
        let directory = parts.peek().is_some() && !lower.starts_with('.');
        ensure!(
            (directory || super::super::policy::safe_path(plain))
                && !matches!(
                    plain,
                    "ssh"
                        | "aws"
                        | "gnupg"
                        | "kube"
                        | "netrc"
                        | "npmrc"
                        | "pypirc"
                        | "git-credentials"
                        | "id_dsa"
                        | "id_ecdsa"
                        | "credentials.toml"
                        | "auth.json"
                        | "secrets.yaml"
                        | "secrets.yml"
                )
                && lower != ".env"
                && !lower.starts_with(".env."),
            "credential-like paths are not allowed in a verification snapshot"
        );
    }
    Ok(())
}

impl Snapshot {
    pub(super) fn empty(parent: &Path) -> Result<Self> {
        let root = parent
            .canonicalize()?
            .join(format!("check-{}", Uuid::new_v4()));
        private_directory(&root)?;
        let snapshot = Self {
            source: root.join("src"),
            temp: root.join("tmp"),
            root,
        };
        private_directory(&snapshot.source)?;
        private_directory(&snapshot.temp)?;
        Ok(snapshot)
    }

    pub(super) fn create(
        dir: &Path,
        head: &str,
        regression: Option<(&str, &[String])>,
    ) -> Result<Self> {
        Self::create_in(
            dir,
            head,
            regression,
            dir.parent().context("missing checkout parent")?,
        )
    }

    pub(super) fn create_in(
        dir: &Path,
        head: &str,
        regression: Option<(&str, &[String])>,
        parent: &Path,
    ) -> Result<Self> {
        let snapshot = Self::empty(parent)?;
        let index = |args: &[&str]| {
            let mut cmd = git_command(dir);
            cmd.env("GIT_INDEX_FILE", snapshot.root.join("index"))
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env(
                    "GIT_CONFIG_GLOBAL",
                    if cfg!(windows) { "NUL" } else { "/dev/null" },
                )
                .args([
                    "-c",
                    "core.sparseCheckout=false",
                    "-c",
                    "core.splitIndex=false",
                    "-c",
                    "core.autocrlf=false",
                ])
                .args(args);
            process::git_output(cmd, args[0])
        };
        let start = regression.map_or(head, |(base, _)| base);
        index(&["read-tree", start])?;
        if let Some((base, tests)) = regression {
            git(dir, &["merge-base", "--is-ancestor", base, head])?;
            let delta = changed(dir, base, head)?;
            ensure!(
                paths(&delta).any(|name| !tests.iter().any(|t| t == name)),
                "regression requires a separate implementation change"
            );
            for test in tests {
                ensure!(
                    paths(&delta).any(|name| name == test)
                        && fs::symlink_metadata(dir.join(test))?.is_file(),
                    "regression path must be a changed test file"
                );
            }
            let mut args = vec!["restore", "--source", head, "--staged", "--"];
            args.extend(tests.iter().map(String::as_str));
            index(&args)?;
            let tree = index(&["write-tree"])?;
            let replayed = changed(dir, base, tree.trim())?;
            allowed(&replayed, tests)?;
            ensure!(
                paths(&replayed).count() == tests.len(),
                "regression snapshot differs from approved tests"
            );
        }
        for entry in paths(&index(&["ls-files", "--stage", "-z"])?) {
            validate_entry(entry)?;
        }
        // checkout-index can invoke a configured smudge/process filter before
        // the sandbox starts. Reject local drivers and ignore global ones.
        let keys = index(&["config", "--name-only", "--list", "-z"])?;
        ensure!(
            !paths(&keys).any(|key| key.starts_with("filter.")),
            "checkout filters require manual verification"
        );
        let prefix = format!("--prefix={}/", path_str(&snapshot.source)?);
        index(&["checkout-index", "--all", &prefix])?;
        Ok(snapshot)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_links_hidden_credentials_and_conflict_entries() {
        assert!(validate_entry("100644 oid 0\tproject/credentials.rs").is_ok());
        assert!(validate_entry("100644 oid 0\tproject/credentials/tests.rs").is_ok());
        for entry in [
            "100644 oid 0\tproject/credentials",
            "120000 oid 0\tlink",
            "160000 oid 0\tmodule",
            "100644 oid 2\tconflict",
            "100644 oid 0\tproject/.env",
            "100644 oid 0\t.cargo/credentials.toml",
            "100644 oid 0\tkey.pem",
            "100644 oid 0\t.git/config",
        ] {
            assert!(validate_entry(entry).is_err(), "{entry:?}");
        }
    }
}
