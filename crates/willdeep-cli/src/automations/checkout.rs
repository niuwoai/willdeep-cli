//! Host-owned operations in an isolated checkout. All entry points block and
//! belong on the blocking pool. The caller owns the approval and operation log.
use anyhow::{Context, Result, ensure};
use std::{
    fs,
    path::{Component, Path, PathBuf},
    process::Command,
    sync::atomic::AtomicBool,
    time::Duration,
};
use uuid::Uuid;

pub(super) struct Inspection(snapshot::Snapshot);

impl Inspection {
    pub(super) fn source(&self) -> &Path {
        &self.0.source
    }

    pub(super) fn new(root: &Path, base: &str, fetch_from: Option<(&str, &str)>) -> Result<Self> {
        sha(base)?;
        // A GitHub scan can observe a newer commit than the local tracking ref.
        // Only a writable grant may import missing objects. Never replace the
        // pinned SHA with the remote's current tip or use local working files.
        if let Some((remote, target)) = fetch_from
            && git(root, &["cat-file", "-e", &format!("{base}^{{commit}}")]).is_err()
        {
            fetch(root, remote, target, base)?;
        }
        snapshot::Snapshot::create_in(root, base, None, &std::env::temp_dir()).map(Self)
    }
}

#[path = "checkout/process.rs"]
mod process;
pub(crate) use process::{Check, Runner};
pub(super) const SWIFT_UI: &str = "swiftui-view-check";
pub(super) use process::check_xcode;

pub(super) fn swift_available() -> bool {
    process::swift_available()
}
#[path = "checkout/snapshot.rs"]
mod snapshot;
#[cfg(test)]
#[path = "checkout/tests.rs"]
mod tests;

pub(super) fn verification_programs() -> Vec<&'static str> {
    process::verification_programs()
}

pub(super) fn git_command(dir: &Path) -> Command {
    let mut cmd = Command::new("git");
    // A daemon can itself have been started from a Git hook. Never import
    // another repository's index, object store, namespace or inline config.
    for key in std::env::vars_os().map(|(key, _)| key) {
        if key
            .to_string_lossy()
            .to_ascii_uppercase()
            .starts_with("GIT_")
        {
            cmd.env_remove(key);
        }
    }
    cmd.current_dir(dir)
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_LITERAL_PATHSPECS", "1")
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.untrackedCache=false",
            "-c",
            "submodule.recurse=false",
            "-c",
            "diff.ignoreSubmodules=none",
        ]);
    cmd
}

pub(super) fn git(dir: &Path, args: &[&str]) -> Result<String> {
    let mut cmd = git_command(dir);
    cmd.args(args);
    process::git_output(cmd, args[0])
}

pub(super) fn test_paths(dir: &Path, base: &str, head: &str) -> Result<(Vec<String>, Vec<String>)> {
    sha(base)?;
    sha(head)?;
    let names = git(dir, &["ls-tree", "-r", "--name-only", "-z", base])?;
    let changed = git(dir, &["diff", "--name-only", "-z", base, head])?;
    let paths = |s: &str| s.split_terminator('\0').map(str::to_owned).collect();
    Ok((paths(&names), paths(&changed)))
}

fn sha(value: &str) -> Result<()> {
    ensure!(
        matches!(value.len(), 40 | 64) && value.bytes().all(|b| b.is_ascii_hexdigit()),
        "expected a full commit SHA"
    );
    Ok(())
}

fn path_str(path: &Path) -> Result<&str> {
    path.to_str().context("automation requires UTF-8 paths")
}

fn branch_name(dir: &Path, name: &str) -> Result<()> {
    ensure!(
        !name.starts_with('-') && !name.contains('@'),
        "invalid branch"
    );
    git(dir, &["check-ref-format", &format!("refs/heads/{name}")])?;
    Ok(())
}

/// Fetch precisely the target ref into a fresh, private destination. A shared
/// FETCH_HEAD or a user's tracking branch can change beneath another run.
fn fetch(root: &Path, remote: &str, target: &str, expected: &str) -> Result<()> {
    sha(expected)?;
    branch_name(root, target)?;
    ensure!(
        remote.starts_with(|c: char| c.is_ascii_alphanumeric())
            && remote
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
            && git(root, &["remote"])?.lines().any(|r| r == remote),
        "unknown Git remote"
    );
    let scratch = format!("refs/willdeep/automation/{}", Uuid::new_v4());
    git(
        root,
        &[
            "fetch",
            "--no-tags",
            "--no-prune",
            "--no-recurse-submodules",
            "--no-write-fetch-head",
            "--no-auto-maintenance",
            "--refmap=",
            remote,
            &format!("refs/heads/{target}:{scratch}"),
        ],
    )?;
    let actual = git(
        root,
        &["rev-parse", "--verify", &format!("{scratch}^{{commit}}")],
    );
    git(root, &["update-ref", "-d", &scratch])?;
    ensure!(
        actual?.trim() == expected,
        "target advanced during fetch; review the new base"
    );
    Ok(())
}

fn directory(path: &Path, create: bool) -> Result<()> {
    ensure!(path.is_absolute(), "expected an absolute checkout path");
    let mut current = PathBuf::new();
    for component in path.components() {
        ensure!(
            component != Component::ParentDir,
            "checkout traverses a parent directory"
        );
        current.push(component);
        if !matches!(component, Component::Normal(_)) {
            continue;
        }
        // macOS uses these system-owned aliases for its temporary directories.
        #[cfg(target_os = "macos")]
        if current == Path::new("/tmp") || current == Path::new("/var") {
            continue;
        }
        if create && !current.try_exists()? {
            private_directory(&current)?;
        }
        let metadata = fs::symlink_metadata(&current)?;
        ensure!(
            metadata.is_dir(),
            "checkout path contains a link or non-directory"
        );
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            const REPARSE_POINT: u32 = 0x400;
            ensure!(
                metadata.file_attributes() & REPARSE_POINT == 0,
                "checkout path contains a reparse point"
            );
        }
    }
    Ok(())
}

fn private_directory(path: &Path) -> Result<()> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder
        .recursive(false)
        .create(path)
        .context("creating private automation directory")
}

fn linked(dir: &Path) -> Result<PathBuf> {
    directory(dir, false)?;
    ensure!(
        fs::symlink_metadata(dir.join(".git"))?.is_file(),
        "an isolated linked checkout is required"
    );
    let top = git(dir, &["rev-parse", "--show-toplevel"])?;
    ensure!(
        Path::new(top.trim_end()).canonicalize()? == dir.canonicalize()?,
        "checkout root changed"
    );
    let meta = git(dir, &["rev-parse", "--absolute-git-dir"])?;
    let meta = Path::new(meta.trim_end()).canonicalize()?;
    let common = git(dir, &["rev-parse", "--git-common-dir"])?;
    let worktrees = dir
        .join(common.trim_end())
        .canonicalize()?
        .join("worktrees");
    ensure!(
        meta.parent() == Some(worktrees.as_path()),
        "invalid worktree metadata directory"
    );
    let link = fs::read_to_string(meta.join("gitdir"))?;
    ensure!(
        meta.join(link.trim_end()).canonicalize()? == dir.join(".git").canonicalize()?,
        "invalid worktree back-reference"
    );
    Ok(meta.join("willdeep-candidate"))
}

// Keep ownership in the host's per-worktree metadata. A checkout switched to
// another branch at the same SHA must never be committed into or advanced.
fn candidate(dir: &Path) -> Result<(PathBuf, String, String)> {
    let marker = linked(dir)?;
    ensure!(
        fs::symlink_metadata(&marker)?.is_file(),
        "missing automation checkout record"
    );
    let branch = git(dir, &["symbolic-ref", "HEAD"])?.trim().to_owned();
    let head = git(dir, &["rev-parse", "--verify", "HEAD"])?
        .trim()
        .to_owned();
    sha(&head)?;
    ensure!(
        branch.starts_with("refs/heads/")
            && fs::read_to_string(&marker)? == format!("{branch}\n{head}"),
        "candidate branch or HEAD changed outside automation"
    );
    Ok((marker, branch, head))
}

pub(crate) fn prepare(
    root: &Path,
    dir: &Path,
    remote: &str,
    target: &str,
    base: &str,
    branch: &str,
) -> Result<()> {
    ensure!(
        dir.is_absolute()
            && !dir.try_exists()?
            && !dir.components().any(|p| p == Component::ParentDir)
            && !path_str(dir)?.chars().any(char::is_control),
        "expected a new absolute checkout directory"
    );
    ensure!(
        branch != target,
        "refusing to use the target branch as a candidate"
    );
    branch_name(root, branch)?;
    fetch(root, remote, target, base)?;
    fork_candidate(root, dir, base, branch)
}

pub(super) fn fork_candidate(root: &Path, dir: &Path, base: &str, branch: &str) -> Result<()> {
    sha(base)?;
    branch_name(root, branch)?;
    ensure!(!dir.try_exists()?, "candidate path already exists");
    directory(dir.parent().context("missing checkout parent")?, true)?;
    private_directory(dir)?;
    git(
        root,
        &[
            "worktree",
            "add",
            "--no-track",
            "-b",
            branch,
            path_str(dir)?,
            base,
        ],
    )?;
    let marker = linked(dir)?;
    fs::File::create_new(&marker)?;
    fs::write(marker, format!("refs/heads/{branch}\n{base}"))?;
    verify(dir, base)
}

fn relative(name: &str) -> Result<()> {
    ensure!(
        !name.contains(['\\', '*', '?', '[', ']', ':'])
            && !name.chars().any(char::is_control)
            && name
                .split('/')
                .all(|p| !matches!(p, "" | "." | "..") && !p.eq_ignore_ascii_case(".git")),
        "expected a literal, repository-relative path"
    );
    Ok(())
}

fn validate_scope(scope: &[String]) -> Result<()> {
    ensure!(!scope.is_empty(), "an explicit write scope is required");
    for path in scope {
        relative(path)?;
        ensure!(super::policy::safe_path(path), "unsafe approved file path");
    }
    Ok(())
}

fn paths(names: &str) -> impl Iterator<Item = &str> {
    names.split_terminator('\0')
}

fn allowed(names: &str, scope: &[String]) -> Result<()> {
    for name in paths(names) {
        relative(name)?;
        ensure!(
            scope.iter().any(|p| name == p),
            "change outside the approved scope: {name}"
        );
    }
    Ok(())
}

fn changed(dir: &Path, from: &str, to: &str) -> Result<String> {
    sha(from)?;
    sha(to)?;
    git(
        dir,
        &["diff", "--name-only", "-z", "--no-renames", from, to, "--"],
    )
}

/// We don't have a dependency graph for arbitrary projects. Limit smart
/// carry-over to disjoint documentation; code or unknown inputs need review.
fn compatible(names: &str, scope: &[String]) -> bool {
    paths(names).all(|name| {
        let folded = name.to_ascii_lowercase();
        let path = Path::new(&folded);
        let documentation = matches!(folded.as_str(), "readme.md" | "changelog.md")
            || (folded.starts_with("docs/") && folded.ends_with(".md"));
        documentation
            && relative(name).is_ok()
            && !scope.iter().any(|file| {
                let file = file.to_ascii_lowercase();
                path.starts_with(&file) || Path::new(&file).starts_with(path)
            })
            && !folded.split('/').any(|part| {
                part.starts_with('.') || matches!(part, "scripts" | "agents.md" | "claude.md")
            })
    })
}

pub(crate) fn inspect(
    root: &Path,
    remote: &str,
    target: &str,
    old: &str,
    new: &str,
    scope: &[String],
) -> Result<bool> {
    validate_scope(scope)?;
    sha(old)?;
    fetch(root, remote, target, new)?;
    let mut ancestry = git_command(root);
    ancestry.args(["merge-base", "--is-ancestor", old, new]);
    if !process::is_ancestor(ancestry)? || !compatible(&changed(root, old, new)?, scope) {
        return Ok(false);
    }
    raw_delta(root, old, new)?;
    Ok(true)
}

pub(crate) fn verify(dir: &Path, head: &str) -> Result<()> {
    sha(head)?;
    ensure!(candidate(dir)?.2 == head, "candidate HEAD changed");
    ensure!(
        git(dir, &["write-tree"])?.trim()
            == git(dir, &["rev-parse", &format!("{head}^{{tree}}")])?.trim(),
        "candidate index changed"
    );
    ensure!(
        paths(&git(dir, &["ls-files", "-v", "-z"])?).all(|entry| entry.starts_with("H ")),
        "hidden or unmerged index entries"
    );
    ensure!(
        git(
            dir,
            &[
                "status",
                "--porcelain=v1",
                "-z",
                "--untracked-files=all",
                "--ignored=matching",
                "--ignore-submodules=none"
            ]
        )?
        .is_empty(),
        "candidate checkout is dirty"
    );
    Ok(())
}

// Create the commit from the inspected tree and update only the owned ref,
// conditional on its previous value. Never implicitly commit a MERGE_HEAD or
// move whichever branch happens to be checked out when a command starts.
fn publish_local(
    dir: &Path,
    parent: &str,
    tree: &str,
    merge: Option<&str>,
    message: &str,
) -> Result<String> {
    let (marker, branch, current) = candidate(dir)?;
    ensure!(current == parent, "candidate changed during integration");
    let mut args = vec!["commit-tree", tree, "-p", parent];
    if let Some(other) = merge {
        args.extend(["-p", other]);
    }
    args.extend(["--no-gpg-sign", "-m", message]);
    let head = git(dir, &args)?.trim().to_owned();
    update_candidate(dir, marker, &branch, parent, head)
}

fn update_candidate(
    dir: &Path,
    marker: PathBuf,
    branch: &str,
    parent: &str,
    head: String,
) -> Result<String> {
    sha(&head)?;
    git(dir, &["update-ref", "--no-deref", branch, &head, parent])?;
    fs::write(marker, format!("{branch}\n{head}"))?;
    verify(dir, &head)?;
    Ok(head)
}

/// Only the host commits. Inspect both rename endpoints and all untracked
/// files, then validate the actual index again before creating the commit.
pub(crate) fn commit(dir: &Path, base: &str, scope: &[String], message: &str) -> Result<String> {
    commit_tree(dir, base, Some(scope), message)
}

fn safe_changed_path(path: &str) -> bool {
    super::policy::safe_path(path)
        && !path.contains(['*', '?', '[', ']', '"', '<', '>', '|'])
        && path.to_ascii_lowercase().split('/').all(|part| {
            let stem = part.split('.').next().unwrap_or_default();
            !matches!(
                stem,
                "credentials"
                    | "secrets"
                    | "id_rsa"
                    | "id_dsa"
                    | "id_ecdsa"
                    | "id_ed25519"
                    | "netrc"
                    | "kubeconfig"
            ) && !part.ends_with(".env")
                && !part.ends_with(".keystore")
                && !part.ends_with(".jks")
                && !part.ends_with(".p8")
        })
}

fn check_autonomous_head(dir: &Path, expected: &str, branch: &str) -> Result<()> {
    let (_, current, head) = candidate(dir)?;
    ensure!(
        current == format!("refs/heads/{branch}") && head == expected,
        "candidate checkout changed"
    );
    Ok(())
}

/// A partial implementation may be dirty. Check its identity and paths
/// without staging files or treating the partial tree as a tested commit.
pub(super) fn check_continuation(dir: &Path, expected: &str, branch: &str) -> Result<()> {
    check_autonomous_head(dir, expected, branch)?;
    for args in [
        &["diff", "--name-only", "--no-renames", "-z", expected, "--"][..],
        &[
            "diff",
            "--cached",
            "--name-only",
            "--no-renames",
            "-z",
            expected,
            "--",
        ],
        &["ls-files", "--others", "--exclude-standard", "-z"],
    ] {
        ensure!(
            paths(&git(dir, args)?).all(safe_changed_path),
            "unsafe partial implementation"
        );
    }
    Ok(())
}

pub(super) fn commit_autonomous(
    dir: &Path,
    base: &str,
    expected: &str,
    branch: &str,
    message: &str,
) -> Result<String> {
    check_autonomous_head(dir, expected, branch)?;
    retain_build_outputs(dir, base)?;
    commit_tree(dir, base, None, message)
}

// A real test run can leave tens of thousands of ignored files. Never
// expand those trees into the commit, carry them into the next repair, or
// weaken verify() for unrelated hidden files. Preserve them beside the
// automation checkout and only move explicitly ignored, untracked outputs.
fn retain_build_outputs(dir: &Path, base: &str) -> Result<()> {
    const OUTPUTS: &[&str] = &[
        "target/",
        "node_modules/",
        "web/node_modules/",
        "web/dist/",
        "web/tsconfig.app.tsbuildinfo",
        "web/tsconfig.node.tsbuildinfo",
    ];
    let status = git(
        dir,
        &[
            "status",
            "--porcelain=v1",
            "-z",
            "--no-renames",
            "--untracked-files=normal",
            "--ignored=matching",
        ],
    )?;
    let outputs: Vec<_> = paths(&status)
        .filter_map(|s| s.strip_prefix("!! "))
        .collect();
    if outputs.is_empty() {
        return Ok(());
    }
    ensure!(
        outputs.iter().all(|path| OUTPUTS.contains(path)),
        "unexpected ignored files in automation checkout"
    );
    for path in &outputs {
        let name = path.trim_end_matches('/');
        let source = dir.join(name);
        directory(source.parent().context("missing output parent")?, false)?;
        let entry = fs::symlink_metadata(&source)?;
        ensure!(
            if path.ends_with('/') {
                entry.is_dir()
            } else {
                entry.is_file()
            },
            "unexpected build output type"
        );
        ensure!(
            git(dir, &["ls-files", "-z", "--", name])?.is_empty()
                && git(dir, &["ls-tree", "-z", base, "--", name])?.is_empty(),
            "build output overlaps tracked sources"
        );
    }
    let parent = dir.parent().context("missing checkout parent")?;
    let stash = parent.join(format!("build-{}", Uuid::new_v4()));
    private_directory(&stash)?;
    for path in outputs {
        let name = path.trim_end_matches('/');
        let dest = stash.join(name);
        directory(dest.parent().context("missing output destination")?, true)?;
        fs::rename(dir.join(name), dest).context("retaining isolated build outputs")?;
    }
    Ok(())
}

// The command redactor is deliberately broad. Existing context and deleted
// lines are still redacted before review, but are not additions to the repo.
// Exempt only structural syntax, never quoted values or template strings.
fn adds_credentials(delta: &str) -> bool {
    static STRUCTURE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"^(?:key=\{[a-zA-Z_][a-zA-Z_0-9.]*\}|token_budget=0[,.]?)$")
            .expect("static structural token pattern")
    });
    let additions = delta
        .lines()
        .filter_map(|line| line.strip_prefix('+'))
        .flat_map(str::split_whitespace)
        .map(|word| {
            if STRUCTURE.is_match(word) {
                "field"
            } else {
                word
            }
        })
        .collect::<Vec<_>>()
        .join(" ");
    willdeep_core::judge::redact_credentials(&additions) != additions
}

fn commit_tree(dir: &Path, base: &str, scope: Option<&[String]>, message: &str) -> Result<String> {
    if let Some(scope) = scope {
        validate_scope(scope)?;
    }
    let check = |names: &str| -> Result<()> {
        if let Some(scope) = scope {
            return allowed(names, scope);
        }
        ensure!(
            paths(names).all(safe_changed_path),
            "unsafe autonomous change"
        );
        Ok(())
    };
    sha(base)?;
    let (_, _, parent) = candidate(dir)?;
    git(dir, &["merge-base", "--is-ancestor", base, &parent])?;
    check(&changed(dir, base, &parent)?)?;
    for args in [
        &["diff", "--name-only", "--no-renames", "-z", base, "--"][..],
        &[
            "diff",
            "--cached",
            "--name-only",
            "--no-renames",
            "-z",
            base,
            "--",
        ],
        &["ls-files", "--others", "-z"],
    ] {
        check(&git(dir, args)?)?;
    }
    git(dir, &["add", "--all", "--", "."])?;
    let tree = git(dir, &["write-tree"])?;
    let tree = tree.trim();
    let indexed = changed(dir, base, tree)?;
    check(&indexed)?;
    ensure!(
        !indexed.is_empty() && !changed(dir, &parent, tree)?.is_empty(),
        "no candidate changes"
    );
    raw_delta(dir, base, tree)?;
    if scope.is_none() {
        let delta = tree_diff(dir, base, tree)?;
        ensure!(!adds_credentials(&delta), "candidate contains credentials");
    }
    publish_local(dir, &parent, tree, None, message)
}

fn raw_delta(dir: &Path, from: &str, to: &str) -> Result<String> {
    let delta = git(
        dir,
        &[
            "diff",
            "--raw",
            "--no-abbrev",
            "--no-renames",
            "-z",
            from,
            to,
            "--",
        ],
    )?;
    for meta in paths(&delta).step_by(2) {
        ensure!(
            meta.trim_start_matches(':')
                .split_whitespace()
                .take(2)
                .all(|mode| matches!(mode, "100644" | "100755" | "000000")),
            "symlinks and submodules require manual review"
        );
    }
    Ok(delta)
}

/// Preserve the old candidate's ancestry, including a previously pushed head,
/// so a CI repair can be pushed without ever forcing a branch update.
pub(crate) fn advance(
    dir: &Path,
    remote: &str,
    target: &str,
    old: &str,
    new: &str,
    scope: &[String],
) -> Result<Option<String>> {
    let (marker, branch, head) = candidate(dir)?;
    verify(dir, &head)?;
    if !inspect(dir, remote, target, old, new, scope)? {
        return Ok(None);
    }
    git(dir, &["merge-base", "--is-ancestor", old, &head])?;
    allowed(&changed(dir, old, &head)?, scope)?;
    if old == new {
        return Ok(Some(head));
    }
    let before = raw_delta(dir, old, &head)?;
    verify(dir, &head)?;
    // Only a trivial three-tree integration is eligible for automatic replay.
    // No repository merge driver, auto-stash, or unreviewed conflict resolution.
    git(
        dir,
        &["read-tree", "-m", "-u", "--trivial", old, &head, new],
    )?;
    let tree = git(dir, &["write-tree"])?;
    ensure!(
        raw_delta(dir, new, tree.trim())? == before,
        "candidate contents changed during integration"
    );
    // If the base advanced before the first edit, the owned ref still points
    // to the old base. Fast-forward it rather than manufacturing a merge.
    if head == old {
        return update_candidate(dir, marker, &branch, old, new.to_owned()).map(Some);
    }
    publish_local(
        dir,
        &head,
        tree.trim(),
        Some(new),
        "Merge updated automation base",
    )
    .map(Some)
}

pub(crate) fn diff(dir: &Path, base: &str, head: &str) -> Result<String> {
    sha(base)?;
    verify(dir, head)?;
    let content = tree_diff(dir, base, head)?;
    Ok(super::triage::redact_source(&content))
}

fn tree_diff(dir: &Path, base: &str, head: &str) -> Result<String> {
    let content = git(
        dir,
        &[
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--no-renames",
            "--no-color",
            base,
            head,
            "--",
        ],
    )?;
    ensure!(
        !content.is_empty()
            && content.len() <= 192 * 1024
            && !content
                .lines()
                .any(|line| line.starts_with("Binary files ")),
        "empty, binary, or oversized diff needs manual review"
    );
    Ok(content)
}

pub(crate) fn check(
    dir: &Path,
    head: &str,
    argv: &[String],
    timeout: Duration,
    cancelled: &AtomicBool,
) -> Result<Check> {
    process::run_check(dir, head, None, None, argv, timeout, cancelled)
}

pub(super) fn check_batch(
    dir: &Path,
    base: &str,
    head: &str,
    argv: &[String],
    timeout: Duration,
    cancelled: &AtomicBool,
) -> Result<Check> {
    process::run_check(dir, head, None, Some(base), argv, timeout, cancelled)
}

/// Re-run the trusted regression check against the old *implementation*, with
/// just the named test files from the candidate. The caller must verify that
/// the failure matches the expected assertion, not an infrastructure error.
pub(crate) fn regression(
    dir: &Path,
    base: &str,
    head: &str,
    test_paths: &[String],
    argv: &[String],
    timeout: Duration,
    cancelled: &AtomicBool,
) -> Result<Check> {
    sha(base)?;
    validate_scope(test_paths)?;
    process::run_check(
        dir,
        head,
        Some((base, test_paths)),
        None,
        argv,
        timeout,
        cancelled,
    )
}
