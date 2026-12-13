use super::*;

use std::fs;
use std::process::Command;

struct Repo(PathBuf);

impl Repo {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("willdeep-changes-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let repo = Self(root.canonicalize().unwrap());
        repo.git(&["init", "--quiet"]);
        repo.write("notes", "base\n");
        repo.git(&["add", "notes"]);
        repo.git(&["commit", "--quiet", "-m", "base"]);
        repo
    }

    fn git(&self, args: &[&str]) {
        let output = Command::new("git")
            .current_dir(&self.0)
            .env_clear()
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "fixture Git command failed: {args:?}"
        );
    }

    fn write(&self, path: &str, text: &str) {
        fs::write(self.0.join(path), text).unwrap();
    }

    async fn snapshot(&self) -> Snapshot {
        list(&self.0, 0, "").await.unwrap().unwrap().1
    }
}

impl Drop for Repo {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[tokio::test]
async fn changes_separate_index_worktree_and_untracked_content() {
    let repo = Repo::new();
    repo.write("notes", "base\nindex\n");
    repo.git(&["add", "notes"]);
    repo.write("notes", "base\nindex\nworktree\nmore\n");
    repo.write("private", "never include this content\n");
    let snapshot = repo.snapshot().await;
    assert_eq!(snapshot.total_files, 2);
    assert_eq!(snapshot.untracked_total, 1);
    assert_eq!((snapshot.additions, snapshot.deletions), (3, 0));
    let tracked = &snapshot.files[0];
    assert_eq!(tracked.path, "notes");
    assert!(tracked.staged && tracked.unstaged);
    assert_eq!(
        (tracked.staged_additions, tracked.unstaged_additions),
        (1, 2)
    );
    let private = &snapshot.files[1];
    assert_eq!(private.kind, DiffFileKind::Untracked);
    assert!(!private.staged && !private.unstaged && !private.binary);
    assert_eq!((private.additions, private.deletions), (0, 0));
    assert!(
        !serde_json::to_string(&snapshot)
            .unwrap()
            .contains("never include")
    );
    repo.write("private", "entirely different\nuntracked\nbytes\n");
    assert_eq!(repo.snapshot().await.id, snapshot.id);
    assert!(
        content(&repo.0, &snapshot.id, "private", DiffArea::Combined)
            .await
            .is_err()
    );

    // Untracked churn updates the listing but not the tracked file preview.
    repo.write("new-build-output", "temporary");
    assert_ne!(repo.snapshot().await.id, snapshot.id);
    let staged = content(&repo.0, &snapshot.id, "notes", DiffArea::Staged)
        .await
        .unwrap();
    assert!(staged.contains("+index") && !staged.contains("+worktree"));
    let unstaged = content(&repo.0, &snapshot.id, "notes", DiffArea::Unstaged)
        .await
        .unwrap();
    assert!(unstaged.contains("+worktree") && !unstaged.contains("+index"));
    repo.write("notes", "base\nindex\nmodified\nmore\n");
    let stale = content(&repo.0, &snapshot.id, "notes", DiffArea::Unstaged)
        .await
        .unwrap_err();
    assert_eq!(stale.status, axum::http::StatusCode::CONFLICT);
}

#[tokio::test]
async fn changes_staged_deletion_cannot_expose_untracked_replacement() {
    let repo = Repo::new();
    repo.git(&["rm", "--cached", "notes"]);
    repo.write("notes", "untracked replacement\n");
    let snapshot = repo.snapshot().await;
    assert_eq!(snapshot.total_files, 1);
    assert_eq!(snapshot.files.len(), 2);
    assert_eq!(snapshot.files[0].kind, DiffFileKind::Deleted);
    assert_eq!(snapshot.files[0].staged_deletions, 1);
    assert_eq!(snapshot.files[1].kind, DiffFileKind::Untracked);
    assert!(
        content(&repo.0, &snapshot.id, "notes", DiffArea::Unstaged)
            .await
            .is_err()
    );
    let patch = content(&repo.0, &snapshot.id, "notes", DiffArea::Combined)
        .await
        .unwrap();
    assert!(patch.contains("-base") && !patch.contains("replacement"));
}

#[tokio::test]
async fn changes_preserve_tracked_attribution_and_literal_pathspecs() {
    let repo = Repo::new();
    repo.write("[ab]", "only me\n");
    repo.write("a", "another patch\n");
    repo.git(&["add", "--all"]);
    let snapshot = repo.snapshot().await;
    let original = crate::daemon::diff_review::snapshot(&repo.0).unwrap();
    assert_eq!(
        snapshot.attribution_id.as_deref(),
        Some(original.id.as_str())
    );
    let patch = content(&repo.0, &snapshot.id, "[ab]", DiffArea::Staged)
        .await
        .unwrap();
    assert!(patch.contains("+only me") && !patch.contains("another patch"));
    for invalid in ["../notes", ".git/config", "/etc/passwd", ":(glob)*"] {
        assert!(
            content(&repo.0, &snapshot.id, invalid, DiffArea::Combined)
                .await
                .is_err()
        );
    }
    let subfolder = repo.0.join("subfolder");
    fs::create_dir(&subfolder).unwrap();
    assert!(list(&subfolder, 0, "").await.unwrap().is_none());
    let other = Repo::new();
    other.write("[ab]", "only me\n");
    other.write("a", "another patch\n");
    other.git(&["add", "--all"]);
    assert!(
        content(&other.0, &snapshot.id, "a", DiffArea::Staged)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn changes_bind_binary_and_unstaged_edits_to_the_same_review() {
    let repo = Repo::new();
    repo.write("asset", "bin\0a");
    repo.git(&["add", "asset"]);
    repo.write("notes", "updated\n");
    let snapshot = repo.snapshot().await;
    let original = crate::daemon::diff_review::snapshot(&repo.0).unwrap();
    assert_eq!(snapshot.attribution_id, Some(original.id));
    assert!(snapshot.files.iter().any(|file| file.staged_binary));
    assert!(
        !serde_json::to_string(&snapshot)
            .unwrap()
            .contains("GIT binary patch")
    );
    repo.write("asset", "bin\0b");
    repo.git(&["add", "asset"]);
    assert_ne!(repo.snapshot().await.id, snapshot.id);
}

#[tokio::test]
async fn changes_do_not_run_local_clean_filters_or_follow_gitdir_redirects() {
    let repo = Repo::new();
    repo.write(".gitattributes", "notes filter=fixture\n");
    repo.git(&["config", "filter.fixture.clean", "touch marker; cat"]);
    repo.write("notes", "changed\n");
    assert!(list(&repo.0, 0, "").await.is_err());
    assert!(!repo.0.join("marker").exists());
    let other = Repo::new();
    let fake = other.0.join("other-workspace");
    fs::create_dir(&fake).unwrap();
    fs::write(
        fake.join(".git"),
        format!("gitdir: {}\n", repo.0.join(".git").display()),
    )
    .unwrap();
    assert!(list(&fake, 0, "").await.is_err());
}

#[test]
fn changes_paginate_large_untracked_sets_without_losing_tracked_changes() {
    use std::fmt::Write;
    let mut status = " M source.rs\0".to_owned();
    for i in 0..87_923 {
        write!(status, "?? cache/{i:05}.txt\0").unwrap();
    }
    let mut rows = Rows::default();
    rows.parse(status.as_bytes(), 87_800, "");
    assert!(rows.tracked.contains_key("source.rs"));
    assert_eq!(rows.page.len(), 123);
    assert_eq!(rows.page[0].path, "cache/87800.txt");
    assert_eq!(rows.total, 87_923);
    assert!(!rows.truncated);
    let mut rows = Rows::default();
    rows.parse(status.as_bytes(), 0, "CACHE/878");
    assert_eq!(rows.total, 87_923);
    assert_eq!(rows.matched, 100);
    assert_eq!(rows.page.len(), 100);
    assert!(!rows.truncated);
}

#[test]
fn changes_parse_rename_binary_tabs_and_invalid_paths_without_aliasing() {
    let mut rows = Rows::default();
    rows.parse(
        b"RM new\tname\0old\nname\0 M binary\0?? \xff\0?? incomplete",
        0,
        "",
    );
    let (stats, patch) = split_stats(b"4\t2\t\0old\nname\0new\tname\0\0diff --git a/old");
    assert_eq!(patch, b"diff --git a/old");
    rows.counts(stats, true);
    rows.counts(b"2\t1\tnew\tname\0-\t-\tbinary\0", false);
    let file = &rows.tracked["new\tname"];
    assert_eq!(file.old_path.as_deref(), Some("old\nname"));
    assert_eq!((file.staged_additions, file.staged_deletions), (4, 2));
    assert_eq!((file.unstaged_additions, file.unstaged_deletions), (2, 1));
    assert!(rows.tracked["binary"].unstaged_binary);
    assert_eq!(rows.total, 0);
    assert!(rows.truncated);
}

#[tokio::test]
async fn changes_existing_workspace_read_only() {
    let Some(root) = std::env::var_os("WILLDEEP_TEST_GIT_ROOT") else {
        return;
    };
    let root = PathBuf::from(root)
        .canonicalize()
        .expect("workspace unavailable");
    let started = std::time::Instant::now();
    let (_, snapshot) = list(&root, 0, "")
        .await
        .unwrap()
        .expect("Git workspace required");
    let listed = started.elapsed();
    let tracked = snapshot
        .files
        .iter()
        .filter(|file| file.kind != DiffFileKind::Untracked)
        .count();
    if let Some(file) = snapshot
        .files
        .iter()
        .find(|file| file.kind != DiffFileKind::Untracked && !file.binary)
    {
        let area = if file.unstaged {
            DiffArea::Unstaged
        } else {
            DiffArea::Staged
        };
        let _ = content(&root, &snapshot.id, &file.path, area)
            .await
            .unwrap();
    }
    let previewed = started.elapsed();
    if let Some(file) = snapshot
        .files
        .iter()
        .find(|file| file.kind == DiffFileKind::Untracked)
    {
        let error = content(&root, &snapshot.id, &file.path, DiffArea::Unstaged)
            .await
            .unwrap_err();
        assert_eq!(error.status, axum::http::StatusCode::NOT_FOUND);
    }
    eprintln!(
        "tracked={tracked} untracked={} rows={} list_ms={} content_ms={} total_ms={}",
        snapshot.untracked_total,
        snapshot.files.len(),
        listed.as_millis(),
        (previewed - listed).as_millis(),
        started.elapsed().as_millis(),
    );
}

#[tokio::test]
async fn tracked_only_view_previews_patches_and_pages_stay_bound_to_their_list() {
    let repo = Repo::new();
    repo.write("notes", "new content\n");
    for index in 0..=PAGE {
        repo.write(&format!("output-{index:04}"), "ignored body");
    }
    let (_, fast) = list_page(&repo.0, 0, "", true, None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!((fast.total_files, fast.untracked_total), (1, 0));
    assert!(fast.attribution_id.is_none());
    let diff = content(&repo.0, &fast.id, "notes", DiffArea::Unstaged)
        .await
        .unwrap();
    assert!(diff.contains("+new content"));
    let full = repo.snapshot().await;
    assert_eq!(full.files.len(), PAGE + 1);
    let (_, second) = list_page(&repo.0, PAGE, "", false, Some(&full.id))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(second.id, full.id);
    assert_eq!(second.files.len(), 2);
    assert_eq!(second.files[1].path, "output-0200");
    assert!(
        list_page(&repo.0, PAGE, "", false, Some(&fast.id))
            .await
            .is_err()
    );
    repo.write("notes", "edits after snapshot\n");
    assert!(
        list_page(&repo.0, PAGE, "", false, Some(&full.id))
            .await
            .is_err()
    );
}
