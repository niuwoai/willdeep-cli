//! The worker supplies literal replacements. Only the host creates patch
//! headers, selects the directory, stages files and chooses a commit message.
use super::*;
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, fs, io::ErrorKind, process::Stdio};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use willdeep_core::tools::read_workspace_artifact;

pub(super) const MAX_FILES_BYTES: usize = 192 * 1024;
const MAX_EDITS: usize = 64;
const MAX_GIT_OUTPUT: u64 = 64 * 1024;
const LOCAL_GIT_TIMEOUT: Duration = Duration::from_secs(30);

pub(super) type Sources = BTreeMap<String, Option<String>>;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Edits {
    edits: Vec<Edit>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Edit {
    path: String,
    before: String,
    after: String,
}

pub(super) fn safe_name(name: &str) -> bool {
    policy::safe_path(name)
        && !name.contains(['*', '?', '[', ']', '"', '<', '>', '|'])
        && name.to_ascii_lowercase().split('/').all(|part| {
            let stem = part.split('.').next().unwrap_or_default();
            !matches!(
                stem,
                "credentials"
                    | "credential"
                    | "secrets"
                    | "secret"
                    | "token"
                    | "tokens"
                    | "password"
                    | "passwd"
                    | "id_rsa"
                    | "id_dsa"
                    | "id_ecdsa"
                    | "id_ed25519"
                    | "netrc"
                    | "kubeconfig"
                    | "con"
                    | "aux"
                    | "nul"
                    | "prn"
            ) && !part.ends_with(".env")
                && !part.ends_with(".keystore")
                && !part.ends_with(".jks")
                && !part.ends_with(".p8")
        })
}

pub(super) fn scope(approval: &Approval) -> Result<()> {
    for (i, name) in approval.files.iter().enumerate() {
        ensure!(
            safe_name(name),
            Block("Invalid path or sensitive file in approved scope")
        );
        let path = name.to_lowercase();
        ensure!(
            !approval.files[..i].iter().any(|other| {
                let other = other.to_lowercase();
                Path::new(&path).starts_with(&other) || Path::new(&other).starts_with(&path)
            }),
            Block("Approved paths alias or overlap one another")
        );
    }
    Ok(())
}

/// Local metadata and host-generated patch input only. Never interpret paths as
/// options, run hooks or include patch contents in a command line or error.
async fn git(dir: &Path, args: &[&str], patch: Option<&str>) -> Result<String> {
    tokio::time::timeout(LOCAL_GIT_TIMEOUT, async {
        let mut child = tokio::process::Command::from(checkout::git_command(dir))
            .args(args)
            .stdin(if patch.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()?;
        if let Some(data) = patch {
            child
                .stdin
                .take()
                .context("Missing patch stream")?
                .write_all(data.as_bytes())
                .await?;
        }
        let mut out = Vec::new();
        child
            .stdout
            .take()
            .context("Missing Git result")?
            .take(MAX_GIT_OUTPUT + 1)
            .read_to_end(&mut out)
            .await?;
        ensure!(
            out.len() as u64 <= MAX_GIT_OUTPUT,
            "Unexpectedly large delivery metadata"
        );
        ensure!(
            child.wait().await?.success(),
            "Delivery git {} failed",
            args[0]
        );
        String::from_utf8(out).context("Non-UTF8 Git result")
    })
    .await
    .context("Local delivery operation timed out")?
}

pub(super) async fn fast_forward(root: &Path, old: &str, new: &str) -> Result<bool> {
    // inspect() has already fetched the new base and checked both full SHAs.
    Ok(git(root, &["merge-base", old, new], None).await?.trim_end() == old)
}

pub(super) fn regular(root: &Path, name: &str) -> Result<bool> {
    ensure!(safe_name(name), Block("Unsafe delivery path"));
    let mut path = root.to_owned();
    let mut parts = name.split('/').peekable();
    while let Some(part) = parts.next() {
        path.push(part);
        match fs::symlink_metadata(&path) {
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(false),
            Err(err) => return Err(err.into()),
            Ok(meta) => ensure!(
                if parts.peek().is_some() {
                    meta.is_dir()
                } else {
                    meta.is_file()
                },
                Block("A delivery path uses a link or non-regular file")
            ),
        }
    }
    Ok(true)
}

// An autonomous brief may suggest auxiliary files that cannot be edited.
// Only sizes escape this probe. Explicit approvals and the final index snapshot stay strict.
pub(super) fn eligible_size(dir: &Path, name: &str) -> Option<usize> {
    if !regular(dir, name).ok()? {
        return None;
    }
    let bytes = read_workspace_artifact(dir, Path::new(name), MAX_FILES_BYTES).ok()?;
    let text = std::str::from_utf8(&bytes).ok()?;
    if text.contains('\0') || text.contains("PRIVATE KEY-----") {
        return None;
    }
    (text.is_empty() || source_lines(text).any(|(line, hidden)| !hidden && !line.trim().is_empty()))
        .then_some(bytes.len())
}

fn snapshot(dir: &Path, names: &[String], indexed: &str) -> Result<Sources> {
    let mut remaining = MAX_FILES_BYTES;
    let mut files = Sources::new();
    for name in names {
        let exists = regular(dir, name)?;
        ensure!(
            exists == indexed.split_terminator('\0').any(|p| p == name),
            Block("Approved files differ from the Git index")
        );
        let content = if exists {
            let data = read_workspace_artifact(dir, Path::new(name), remaining).context(Block(
                "Cannot safely read approved files within the size limit",
            ))?;
            remaining -= data.len();
            let text =
                String::from_utf8(data).context(Block("Only UTF-8 text files may be edited"))?;
            ensure!(
                !text.contains('\0') && !text.contains("PRIVATE KEY-----"),
                Block("An approved file contains binary or sensitive data")
            );
            Some(text)
        } else {
            None
        };
        files.insert(name.clone(), content);
    }
    Ok(files)
}

// Keep the original only in the host. A CLI example or a React key can
// resemble a credential. Mask the entire affected line and freeze it.
fn source_lines(source: &str) -> impl Iterator<Item = (&str, bool)> {
    let redacted = triage::redact_source(source);
    let shape_changed = redacted.lines().count() != source.lines().count();
    let flags: Vec<_> = source
        .lines()
        .zip(redacted.lines())
        .map(|(a, b)| a != b)
        .collect();
    source
        .split_inclusive('\n')
        .enumerate()
        .map(move |(i, line)| (line, shape_changed || flags.get(i).copied().unwrap_or(true)))
}

pub(super) fn preview(files: &Sources) -> Sources {
    files
        .iter()
        .map(|(path, text)| {
            let visible = text.as_deref().map(|source| {
                source_lines(source)
                    .map(|(line, hidden)| if hidden { "[REDACTED]\n" } else { line })
                    .collect()
            });
            (path.clone(), visible)
        })
        .collect()
}

fn protected_lines(text: &str) -> impl Iterator<Item = &str> {
    source_lines(text).filter_map(|(line, hidden)| hidden.then_some(line))
}

fn lines(out: &mut String, sign: char, text: &str) {
    for line in text.split_inclusive('\n') {
        out.push(sign);
        out.push_str(line);
        if !line.ends_with('\n') {
            out.push_str("\n\\ No newline at end of file\n");
        }
    }
}

pub(super) fn patch(files: &Sources, plan: Edits) -> Result<(String, Sources)> {
    ensure!(
        (1..=MAX_EDITS).contains(&plan.edits.len()),
        Block("No progress or too many edits")
    );
    let mut result = files.clone();
    for edit in plan.edits {
        let current = result
            .get_mut(&edit.path)
            .context(Block("Worker attempted an unapproved file"))?;
        ensure!(
            safe_name(&edit.path)
                && !edit.after.contains('\0')
                && edit.before != edit.after
                && !edit.before.contains("[REDACTED]")
                && !edit.after.contains("[REDACTED]"),
            Block("Invalid or ineffective file edit")
        );
        let text = current.get_or_insert_with(String::new);
        let offset = text
            .find(&edit.before)
            .context(Block("Edit no longer matches its approved input"))?;
        ensure!(
            (edit.before.is_empty() && text.is_empty())
                || (!edit.before.is_empty() && text.rfind(&edit.before) == Some(offset)),
            Block("Ambiguous file edit")
        );
        text.replace_range(offset..offset + edit.before.len(), &edit.after);
    }
    let mut diff = String::new();
    let mut remaining = MAX_FILES_BYTES;
    for (path, after) in &result {
        let before = &files[path];
        let new = after.as_deref().unwrap_or_default();
        remaining = remaining
            .checked_sub(new.len())
            .context(Block("Candidate files exceed the size limit"))?;
        if before == after {
            continue;
        }
        ensure!(
            !new.trim().is_empty()
                && !new.contains("PRIVATE KEY-----")
                && protected_lines(new).eq(protected_lines(before.as_deref().unwrap_or_default())),
            Block("Refusing an empty or sensitive replacement")
        );
        append_patch(&mut diff, path, before.as_deref(), new);
    }
    ensure!(!diff.is_empty(), Block("Worker made no progress"));
    Ok((diff, result))
}

fn append_patch(diff: &mut String, path: &str, before: Option<&str>, new: &str) {
    let old = before.unwrap_or_default();
    diff.push_str(&format!("diff --git \"a/{path}\" \"b/{path}\"\n"));
    if before.is_none() {
        diff.push_str("new file mode 100644\n--- /dev/null\n");
    } else {
        diff.push_str(&format!("--- \"a/{path}\"\n"));
    }
    diff.push_str(&format!(
        "+++ \"b/{path}\"\n@@ -{},{} +1,{} @@\n",
        usize::from(!old.is_empty()),
        old.lines().count(),
        new.lines().count()
    ));
    lines(diff, '-', old);
    lines(diff, '+', new);
}

impl Delivery {
    pub(super) async fn verify_checkout(&self) -> Result<()> {
        let dir = self.dir();
        ensure!(
            dir.canonicalize().ok().as_ref() == Some(&dir),
            Block("Delivery checkout is missing or redirected")
        );
        let path = dir.clone();
        let head = self.head().to_owned();
        blocking(move || checkout::verify(&path, &head))
            .await
            .context(Block(
                "Delivery checkout changed. Inspect it before resuming.",
            ))?;
        let common = ["rev-parse", "--path-format=absolute", "--git-common-dir"];
        ensure!(
            git(&dir, &["symbolic-ref", "HEAD"], None).await?.trim_end()
                == format!("refs/heads/{}", self.local_branch())
                && git(&dir, &common, None).await? == git(&self.root, &common, None).await?,
            Block("Delivery checkout belongs to another branch or repository")
        );
        Ok(())
    }

    pub(super) async fn prepare(&mut self) -> Result<()> {
        let dir = self.dir();
        if !dir.try_exists()? && self.run.head_sha.is_empty() {
            self.guard()?;
            let parent = dir.parent().context("Invalid delivery directory")?;
            let ledger = parent.parent().context("Invalid ledger directory")?;
            ensure!(
                ledger.canonicalize()? == ledger,
                Block("Automation directory is redirected")
            );
            fs::create_dir_all(parent)?;
            ensure!(
                parent.canonicalize()? == parent,
                Block("Worktree directory is redirected")
            );
            let root = self.root.clone();
            let branch = self.local_branch();
            let binding = self.binding.clone();
            self.record(
                "checkout",
                &format!("Preparing {branch} at {}", binding.base_sha),
                |_| {},
            )?;
            blocking(move || {
                checkout::prepare(
                    &root,
                    &dir,
                    &binding.remote,
                    &binding.branch,
                    &binding.base_sha,
                    &branch,
                )
            })
            .await?;
        }
        self.verify_checkout().await
    }

    pub(super) async fn sources(&self) -> Result<Sources> {
        let dir = self.dir();
        let names = self.edit_paths()?;
        let mut args = vec!["ls-files", "-z", "--"];
        args.extend(names.iter().map(String::as_str));
        let indexed = git(&dir, &args, None).await?;
        blocking(move || snapshot(&dir, &names, &indexed)).await
    }

    pub(super) async fn commit(
        &mut self,
        files: Sources,
        (mut diff, expected): (String, Sources),
    ) -> Result<()> {
        let digest = Sha256::digest(serde_json::to_vec(&(&self.run.base_sha, &expected))?);
        let fingerprint = format!("{digest:x}");
        ensure!(
            !self
                .run
                .events
                .iter()
                .rev()
                .take_while(|e| e.stage != "restart_builtin")
                .any(|e| e.stage == "candidate" && e.message.contains(&fingerprint)),
            Block("Repair repeated a previous candidate without progress")
        );
        self.verify_checkout().await?;
        ensure!(
            self.sources().await? == files,
            Block("Checkout changed during implementation")
        );
        let mut scope = self.edit_paths()?;
        if self.pipeline() {
            let (version, files) = self.release_files().await?;
            if self.run.head_sha.is_empty() {
                for (path, (before, after)) in &files {
                    append_patch(&mut diff, path, before.as_deref(), after);
                }
                self.record(
                    "candidate",
                    &format!("Preparing {version} and CHANGELOG.md"),
                    |_| {},
                )?;
            } else {
                self.check_release().await?;
            }
            scope.extend(files.into_keys());
        }
        self.guard()?;
        let dir = self.dir();
        git(
            &dir,
            &["apply", "--index", "--whitespace=nowarn", "-"],
            Some(&diff),
        )
        .await?;
        ensure!(
            self.sources().await? == expected,
            Block("Staged content differs from approved replacements")
        );
        let tree = git(&dir, &["write-tree"], None)
            .await?
            .trim_end()
            .to_owned();
        self.guard()?;
        let base = self.run.base_sha.clone();
        let message = format!("Address regression for {}", self.run.references());
        let path = dir.clone();
        let head = blocking(move || checkout::commit(&path, &base, &scope, &message)).await?;
        ensure!(
            git(&dir, &["rev-parse", "HEAD^{tree}"], None)
                .await?
                .trim_end()
                == tree
                && git(&dir, &["rev-list", "--parents", "-1", "HEAD"], None)
                    .await?
                    .trim_end()
                    == format!("{head} {}", self.head()),
            Block("Commit no longer matches the staged candidate or parent")
        );
        self.record(
            "candidate",
            &format!("Commit {head} scope {fingerprint}"),
            |r| {
                r.head_sha = head;
                r.verified.clear();
            },
        )
    }

    pub(super) async fn candidate_diff(&self) -> Result<String> {
        let dir = self.dir();
        let base = self.run.base_sha.clone();
        let head = self.run.head_sha.clone();
        let names = git(
            &dir,
            &[
                "diff",
                "--name-only",
                "-z",
                "--no-renames",
                &base,
                &head,
                "--",
            ],
            None,
        )
        .await?;
        let names: Vec<_> = names.split_terminator('\0').collect();
        let approval = &self.run.approval;
        ensure!(
            names
                .iter()
                .all(|name| approval.files.iter().any(|p| p.as_str() == *name))
                && approval
                    .test_files
                    .iter()
                    .all(|path| names.contains(&path.as_str()))
                && names
                    .iter()
                    .any(|name| !approval.test_files.iter().any(|p| p.as_str() == *name)),
            Block("Candidate must change the approved regression tests and implementation only")
        );
        blocking(move || checkout::diff(&dir, &base, &head)).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one(path: &str, before: &str, after: &str) -> Edits {
        Edits {
            edits: vec![Edit {
                path: path.into(),
                before: before.into(),
                after: after.into(),
            }],
        }
    }

    #[test]
    fn edits_must_be_literal_unique_and_make_progress() {
        let files = Sources::from([("src/lib.rs".into(), Some("abab\n".into()))]);
        for edit in [
            one("src/other.rs", "ab", "c"),
            one("src/lib.rs", "ab", "c"),
            one("src/lib.rs", "", "c"),
            one("src/lib.rs", "abab", "abab"),
            one("src/lib.rs", "abab", "\0"),
            one("src/lib.rs", "absent", "c"),
        ] {
            assert!(patch(&files, edit).is_err());
        }
        let (_, result) = patch(&files, one("src/lib.rs", "abab", "abc")).unwrap();
        assert_eq!(result["src/lib.rs"].as_deref(), Some("abc\n"));
        assert!(serde_json::from_str::<Edits>(r#"{"edits":[],"command":"ignored"}"#).is_err());
    }

    #[test]
    fn model_sees_only_unmasked_lines_and_cannot_change_protected_content() {
        let path = "src/view.tsx";
        let source = "const token = 'fixture';\n<option key={item.id} />\nreturn 1;\n";
        let files = Sources::from([(path.to_owned(), Some(source.into()))]);
        let visible = preview(&files);
        assert_eq!(
            visible[path].as_deref(),
            Some("[REDACTED]\n[REDACTED]\nreturn 1;\n")
        );
        assert!(patch(&files, one(path, "return 1;", "return 2;")).is_ok());
        for (before, after) in [
            ("fixture", "value"),
            ("item.id", "other"),
            ("return 1;", "token=example"),
            ("return 1;", "[REDACTED]"),
        ] {
            assert!(patch(&files, one(path, before, after)).is_err());
        }
    }

    #[test]
    fn patch_headers_are_host_owned_even_for_new_files() {
        let file = "tests/new file.rs";
        let files = Sources::from([(file.into(), None)]);
        let content = "diff --git a/other b/other\n--- a/other\n+++ b/other\n@@ -1 +1 @@";
        let (diff, _) = patch(&files, one(file, "", content)).unwrap();
        assert_eq!(
            diff.lines()
                .filter(|s| s.starts_with("diff --git "))
                .count(),
            1
        );
        assert!(diff.contains("new file mode 100644\n--- /dev/null\n"));
        assert!(diff.contains("@@ -0,0 +1,4 @@\n+diff --git"));
        assert!(diff.ends_with("\\ No newline at end of file\n"));
    }

    #[test]
    fn unsafe_names_are_refused_even_when_in_the_approval() {
        for path in [
            "../src",
            "/outside",
            "a//b",
            "a\\b",
            "src/*",
            "a/.git/config",
            "a/.env",
            "src/a\nb",
            "id_dsa",
            "SECRETS.yml",
            "auth.pem",
            "foo/credentials.json",
            "x\"y",
        ] {
            assert!(!safe_name(path), "{path:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn leaf_and_parent_symlinks_are_not_creation_targets() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("delivery-path-{}", Uuid::new_v4()));
        fs::create_dir(&dir)?;
        let link = dir.join("link");
        std::os::unix::fs::symlink("missing", &link)?;
        assert!(regular(&dir, "link").is_err());
        assert!(regular(&dir, "link/new.rs").is_err());
        assert!(!regular(&dir, "new.rs")?);
        fs::remove_file(link)?;
        fs::remove_dir(dir)?;
        Ok(())
    }
}
