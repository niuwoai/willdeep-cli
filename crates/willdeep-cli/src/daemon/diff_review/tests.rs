use super::*;

fn run_git(root: &Path, args: &[&str]) {
    let output = Command::new("git")
        .args(args)
        .current_dir(root)
        .output()
        .expect("run git");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn full_mobile_diff_handles_clean_staged_deleted_and_long_line_files() {
    let root = std::env::temp_dir().join(format!("mobile-diff-kinds-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    run_git(&root, &["init", "--quiet"]);
    run_git(&root, &["config", "user.email", "test@willdeep.invalid"]);
    run_git(&root, &["config", "user.name", "WillDeep Test"]);
    run_git(&root, &["config", "commit.gpgsign", "false"]);
    std::fs::write(root.join("space 文件.txt"), "base\n").unwrap();
    std::fs::write(root.join("deleted.txt"), "removed content\n").unwrap();
    run_git(&root, &["add", "."]);
    run_git(&root, &["commit", "--quiet", "-m", "fixture"]);
    let limit = 4 * 1024 * 1024;
    assert!(
        super::full_file_diff(&root, "space 文件.txt", limit)
            .unwrap()
            .is_empty()
    );
    std::fs::write(root.join("space 文件.txt"), "staged\n").unwrap();
    run_git(&root, &["add", "space 文件.txt"]);
    std::fs::write(root.join("space 文件.txt"), "staged\nunstaged\n").unwrap();
    let both = super::full_file_diff(&root, "space 文件.txt", limit).unwrap();
    assert!(both.contains("+staged"));
    assert!(both.contains("+unstaged"));
    std::fs::remove_file(root.join("deleted.txt")).unwrap();
    assert!(
        super::full_file_diff(&root, "deleted.txt", limit)
            .unwrap()
            .contains("-removed content")
    );
    let long = format!("{}LONG_LINE_END\n", "中文👩🏽‍💻".repeat(8000));
    std::fs::write(root.join("long new.txt"), &long).unwrap();
    assert!(
        super::full_file_diff(&root, "long new.txt", limit)
            .unwrap()
            .contains(&long)
    );
    std::fs::write(root.join("empty.txt"), "").unwrap();
    assert!(
        super::full_file_diff(&root, "empty.txt", limit)
            .unwrap()
            .contains("@@ -0,0 +1,0 @@")
    );
    std::fs::remove_dir_all(root).unwrap();
}
#[test]
fn full_mobile_diff_preserves_large_tail_and_refuses_oversize() {
    let root = std::env::temp_dir().join(format!("mobile-full-diff-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    run_git(&root, &["init", "--quiet"]);
    let text = format!(
        "{}TAIL_AFTER_TEN_THOUSAND_LINES\n",
        "long fixture line\n".repeat(40_000)
    );
    std::fs::write(root.join("large.txt"), text).unwrap();
    let full = super::full_file_diff(&root, "large.txt", 4 * 1024 * 1024).unwrap();
    assert!(full.lines().count() > 10_000);
    assert!(full.contains("TAIL_AFTER_TEN_THOUSAND_LINES"));
    assert!(!full.contains("[diff truncated]"));
    assert!(super::full_file_diff(&root, "large.txt", 1024).is_err());
    assert!(super::full_file_diff(&root, "../outside", 4096).is_err());
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn dirty_submodule_content_invalidates_snapshot_and_attribution() {
    let root = std::env::temp_dir().join(format!("willdeep-submodule-{}", uuid::Uuid::new_v4()));
    let child = root.join("child");
    std::fs::create_dir_all(&child).unwrap();
    for repo in [&root, &child] {
        run_git(repo, &["init"]);
        run_git(repo, &["config", "user.email", "test@willdeep.invalid"]);
        run_git(repo, &["config", "user.name", "WillDeep Test"]);
    }
    std::fs::write(child.join("tracked.txt"), "base\n").unwrap();
    run_git(&child, &["add", "tracked.txt"]);
    run_git(&child, &["commit", "-m", "seed"]);
    run_git(&root, &["add", "child"]);
    run_git(&root, &["commit", "-m", "gitlink"]);
    run_git(&root, &["config", "diff.ignoreSubmodules", "all"]);
    std::fs::write(child.join("tracked.txt"), "user\n").unwrap();
    let before = capture(&root).unwrap();
    std::fs::write(child.join("tracked.txt"), "next\n").unwrap();
    let after = capture(&root).unwrap();
    assert_ne!(before.snapshot.id, after.snapshot.id);
    assert_ne!(
        before.fingerprints.get("child"),
        after.fingerprints.get("child")
    );
    run_git(&child, &["add", "tracked.txt"]);
    let staged = snapshot(&root).unwrap();
    assert_ne!(after.snapshot.id, staged.id);
    std::fs::write(child.join("untracked.txt"), "one\n").unwrap();
    let untracked = snapshot(&root).unwrap();
    std::fs::write(child.join("untracked.txt"), "two\n").unwrap();
    assert_ne!(untracked.id, snapshot(&root).unwrap().id);
    assert_eq!(snapshot(&root).unwrap().id, snapshot(&root).unwrap().id);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn uninitialized_submodule_does_not_recurse_into_parent() {
    let root =
        std::env::temp_dir().join(format!("willdeep-uninitialized-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(root.join("empty")).unwrap();
    run_git(&root, &["init"]);
    let mut first = DefaultHasher::new();
    submodule_fingerprint(&root.join("empty"), &mut first, 0).unwrap();
    let mut second = DefaultHasher::new();
    submodule_fingerprint(&root.join("empty"), &mut second, 0).unwrap();
    assert_eq!(first.finish(), second.finish());
    assert!(submodule_fingerprint(&root, &mut second, fingerprints::MAX_SUBMODULE_DEPTH).is_err());
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn clean_commits_have_distinct_snapshot_ids() {
    let root = std::env::temp_dir().join(format!("willdeep-diff-head-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    run_git(&root, &["init"]);
    run_git(&root, &["config", "user.email", "test@willdeep.invalid"]);
    run_git(&root, &["config", "user.name", "WillDeep Test"]);
    let unborn = snapshot(&root).unwrap();
    run_git(&root, &["commit", "--allow-empty", "-m", "first"]);
    let first = snapshot(&root).unwrap();
    std::fs::write(root.join("tracked.txt"), "different code\n").unwrap();
    run_git(&root, &["add", "tracked.txt"]);
    run_git(&root, &["commit", "-m", "second"]);
    let second = snapshot(&root).unwrap();
    assert!(unborn.files.is_empty() && first.files.is_empty() && second.files.is_empty());
    assert_ne!(unborn.id, first.id);
    assert_ne!(first.id, second.id);
    run_git(
        &root,
        &["checkout", "--detach", first.head.as_deref().unwrap()],
    );
    assert_eq!(snapshot(&root).unwrap().id, first.id);
    std::fs::remove_dir_all(root).unwrap();
}

/// 大量未跟踪文件省略行数统计，内容指纹也有硬上限并标记 incomplete。
#[test]
fn capture_omits_line_counts_when_untracked_files_explode() {
    let root = std::env::temp_dir().join(format!("willdeep-diff-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(root.join(".cache")).expect("workspace");
    run_git(&root, &["init"]);
    run_git(&root, &["config", "user.email", "test@willdeep.invalid"]);
    run_git(&root, &["config", "user.name", "WillDeep Test"]);
    std::fs::write(root.join("tracked.txt"), "one\n").expect("seed");
    run_git(&root, &["add", "tracked.txt"]);
    run_git(&root, &["commit", "-m", "seed"]);
    std::fs::write(root.join("untouched.txt"), "user content\n").unwrap();
    for index in 0..UNTRACKED_SCAN_MAX_FILES + 64 {
        std::fs::write(
            root.join(".cache").join(format!("{index}.bin")),
            "payload\n",
        )
        .expect("cache entry");
    }

    let captured = capture(&root).expect("capture");
    assert!(captured.snapshot.files.len() > UNTRACKED_SCAN_MAX_FILES);
    assert!(
        captured.snapshot.untracked_fingerprint_incomplete,
        "content fingerprint must degrade past the untracked budget"
    );
    // 越过阈值后省略行数统计。
    assert!(
        captured
            .snapshot
            .files
            .iter()
            .filter(|file| file.kind == DiffFileKind::Untracked)
            .all(|file| file.additions == 0)
    );
    std::fs::remove_dir_all(root).expect("cleanup");
}

/// 预算内未跟踪文件的内容变化仍须进入 snapshot id 与路径指纹。
#[test]
fn capture_still_fingerprints_untracked_within_budget() {
    let root = std::env::temp_dir().join(format!("willdeep-diff-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(root.join("cache")).expect("workspace");
    run_git(&root, &["init"]);
    run_git(&root, &["config", "user.email", "test@willdeep.invalid"]);
    run_git(&root, &["config", "user.name", "WillDeep Test"]);
    std::fs::write(root.join("tracked.txt"), "one\n").expect("seed");
    run_git(&root, &["add", "tracked.txt"]);
    run_git(&root, &["commit", "-m", "seed"]);
    // `aaa.txt` 排在 `cache/` 之前，保证落在 512 条预算内。
    std::fs::write(root.join("aaa.txt"), "alpha\n").unwrap();
    for index in 0..64 {
        std::fs::write(root.join("cache").join(format!("{index}.bin")), "payload\n")
            .expect("cache entry");
    }
    let before = capture(&root).expect("before");
    assert!(!before.snapshot.untracked_fingerprint_incomplete);
    std::fs::write(root.join("aaa.txt"), "beta\n").unwrap();
    let after = capture(&root).expect("after");
    assert_ne!(before.snapshot.id, after.snapshot.id);
    assert_ne!(
        before.fingerprints.get("aaa.txt"),
        after.fingerprints.get("aaa.txt")
    );
    std::fs::remove_dir_all(root).expect("cleanup");
}

/// 超大未跟踪文件不读全文，只记元数据哨兵，并标记 incomplete。
#[test]
fn capture_skips_oversized_untracked_content() {
    let root = std::env::temp_dir().join(format!("willdeep-diff-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).expect("workspace");
    run_git(&root, &["init"]);
    run_git(&root, &["config", "user.email", "test@willdeep.invalid"]);
    run_git(&root, &["config", "user.name", "WillDeep Test"]);
    std::fs::write(root.join("tracked.txt"), "one\n").expect("seed");
    run_git(&root, &["add", "tracked.txt"]);
    run_git(&root, &["commit", "-m", "seed"]);
    let huge = vec![b'x'; UNTRACKED_SCAN_MAX_BYTES as usize + 8];
    std::fs::write(root.join("huge.bin"), &huge).expect("huge");
    let captured = capture(&root).expect("capture");
    assert!(captured.snapshot.untracked_fingerprint_incomplete);
    assert!(captured.fingerprints.contains_key("huge.bin"));
    // 等长改写不应再要求读全文；元数据哨兵在长度不变时保持稳定。
    let rewritten = vec![b'y'; huge.len()];
    std::fs::write(root.join("huge.bin"), &rewritten).expect("rewrite");
    let after = capture(&root).expect("after");
    assert_eq!(
        captured.fingerprints.get("huge.bin"),
        after.fingerprints.get("huge.bin"),
        "oversized untracked files must not full-content hash"
    );
    std::fs::remove_dir_all(root).expect("cleanup");
}

/// 未跟踪文件的内容变化必须进入归因。
#[test]
fn capture_still_notices_untracked_content_changes() {
    let root = std::env::temp_dir().join(format!("willdeep-diff-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).expect("workspace");
    run_git(&root, &["init"]);
    run_git(&root, &["config", "user.email", "test@willdeep.invalid"]);
    run_git(&root, &["config", "user.name", "WillDeep Test"]);
    std::fs::write(root.join("tracked.txt"), "one\n").expect("seed");
    run_git(&root, &["add", "tracked.txt"]);
    run_git(&root, &["commit", "-m", "seed"]);
    std::fs::write(root.join("scratch.txt"), "alpha\n").expect("untracked");

    let before = capture(&root).expect("before");
    std::fs::write(root.join("scratch.txt"), "beta\n").expect("rewrite");
    let after = capture(&root).expect("after");

    assert_ne!(before.snapshot.id, after.snapshot.id);
    assert_ne!(
        before.fingerprints.get("scratch.txt"),
        after.fingerprints.get("scratch.txt")
    );
    std::fs::remove_dir_all(root).expect("cleanup");
}

#[test]
fn attribution_detects_equal_length_changes_with_preserved_mtime() {
    let root = std::env::temp_dir().join(format!(
        "willdeep-attribution-content-{}",
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir_all(&root).unwrap();
    run_git(&root, &["init", "--quiet"]);
    run_git(&root, &["config", "user.email", "test@willdeep.invalid"]);
    run_git(&root, &["config", "user.name", "WillDeep Test"]);
    std::fs::write(root.join("tracked.txt"), "clean\n").unwrap();
    run_git(&root, &["add", "tracked.txt"]);
    run_git(&root, &["commit", "--quiet", "-m", "seed"]);
    for name in ["tracked.txt", "untracked.txt"] {
        let path = root.join(name);
        std::fs::write(&path, "alpha\n").unwrap();
        let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
        let before = capture(&root).unwrap();
        std::fs::write(&path, "bravo\n").unwrap();
        std::fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_times(std::fs::FileTimes::new().set_modified(modified))
            .unwrap();
        let after = capture(&root).unwrap();
        assert_ne!(before.snapshot.id, after.snapshot.id);
        assert_ne!(
            before.fingerprints.get(name),
            after.fingerprints.get(name),
            "changed bytes must be attributed for {name}"
        );
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn attribution_detects_index_changes_when_worktree_bytes_are_unchanged() {
    let root = std::env::temp_dir().join(format!(
        "willdeep-attribution-index-{}",
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir_all(&root).unwrap();
    run_git(&root, &["init", "--quiet"]);
    run_git(&root, &["config", "user.email", "test@willdeep.invalid"]);
    run_git(&root, &["config", "user.name", "WillDeep Test"]);
    let path = root.join("tracked.txt");
    std::fs::write(&path, "clean\n").unwrap();
    run_git(&root, &["add", "tracked.txt"]);
    run_git(&root, &["commit", "--quiet", "-m", "seed"]);
    std::fs::write(&path, "alpha\n").unwrap();
    run_git(&root, &["add", "tracked.txt"]);
    std::fs::write(&path, "bravo\n").unwrap();
    let before = capture(&root).unwrap();
    std::fs::write(&path, "delta\n").unwrap();
    run_git(&root, &["add", "tracked.txt"]);
    std::fs::write(&path, "bravo\n").unwrap();
    let after = capture(&root).unwrap();
    assert_ne!(
        before.fingerprints.get("tracked.txt"),
        after.fingerprints.get("tracked.txt")
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn untracked_verification_detects_equal_length_changes_with_preserved_mtime() {
    let root = std::env::temp_dir().join(format!("willdeep-content-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    run_git(&root, &["init", "--quiet"]);
    let path = root.join("input.txt");
    std::fs::write(&path, "alpha\n").unwrap();
    let original_time = std::fs::metadata(&path).unwrap().modified().unwrap();
    let before = snapshot(&root).unwrap();
    std::fs::write(&path, "bravo\n").unwrap();
    std::fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_times(std::fs::FileTimes::new().set_modified(original_time))
        .unwrap();
    assert_eq!(
        std::fs::metadata(&path).unwrap().modified().unwrap(),
        original_time
    );
    let after = snapshot(&root).unwrap();
    assert_ne!(before.id, after.id);
    assert_eq!(after.id, snapshot(&root).unwrap().id);
    std::fs::remove_dir_all(root).unwrap();
}

#[cfg(unix)]
#[test]
fn content_fingerprint_hashes_links_without_following_them() {
    let root = std::env::temp_dir().join(format!("willdeep-link-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let path = root.join("link");
    std::os::unix::fs::symlink("missing-a", &path).unwrap();
    let mut before = DefaultHasher::new();
    content_fingerprint(&path, &mut before).unwrap();
    std::fs::remove_file(&path).unwrap();
    std::os::unix::fs::symlink("missing-b", &path).unwrap();
    let mut after = DefaultHasher::new();
    content_fingerprint(&path, &mut after).unwrap();
    assert_ne!(before.finish(), after.finish());
    assert!(content_fingerprint(&root, &mut DefaultHasher::new()).is_err());
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn snapshot_tracks_staged_unstaged_untracked_and_content_changes() {
    let root = std::env::temp_dir().join(format!("willdeep-diff-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).expect("workspace");
    run_git(&root, &["init"]);
    run_git(&root, &["config", "user.email", "test@willdeep.invalid"]);
    run_git(&root, &["config", "user.name", "WillDeep Test"]);
    std::fs::write(root.join("tracked.txt"), "one\n").expect("seed");
    run_git(&root, &["add", "tracked.txt"]);
    run_git(&root, &["commit", "-m", "seed"]);

    std::fs::write(root.join("tracked.txt"), "one\ntwo\n").expect("modify");
    run_git(&root, &["add", "tracked.txt"]);
    std::fs::write(root.join("new.txt"), "alpha\nbeta\n").expect("untracked");
    let first = snapshot(&root).expect("snapshot");
    assert_eq!(first.files.len(), 2);
    assert_eq!(first.additions, 3);
    assert!(
        first
            .files
            .iter()
            .any(|file| { file.path == "tracked.txt" && file.staged && file.additions == 1 })
    );
    assert!(first.files.iter().any(|file| {
        file.path == "new.txt" && file.kind == DiffFileKind::Untracked && file.additions == 2
    }));
    let content = file_diff(&root, "new.txt", DiffArea::Combined).expect("content");
    assert!(content.contains("+alpha"));

    std::fs::write(root.join("new.txt"), "alpha\nbeta\ngamma\n").expect("change");
    let second = snapshot(&root).expect("changed snapshot");
    assert_ne!(first.id, second.id);
    std::fs::remove_dir_all(root).expect("cleanup");
}

#[test]
fn file_diff_rejects_paths_outside_workspace() {
    let root = std::env::temp_dir().join(format!("willdeep-diff-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).expect("workspace");
    run_git(&root, &["init"]);

    let error = file_diff(&root, "../outside.txt", DiffArea::Combined)
        .expect_err("parent traversal must fail");
    assert!(error.to_string().contains("escapes Workspace"));
    std::fs::remove_dir_all(root).expect("cleanup");
}

#[test]
fn safe_revert_requires_exact_content_and_restores_tracked_file() {
    let root = std::env::temp_dir().join(format!("willdeep-revert-{}", uuid::Uuid::new_v4()));
    let home = root.join("home");
    let workspace = root.join("workspace");
    std::fs::create_dir_all(&workspace).expect("workspace");
    run_git(&workspace, &["init"]);
    run_git(
        &workspace,
        &["config", "user.email", "test@willdeep.invalid"],
    );
    run_git(&workspace, &["config", "user.name", "WillDeep Test"]);
    std::fs::write(workspace.join("tracked.txt"), "original\n").expect("seed");
    run_git(&workspace, &["add", "tracked.txt"]);
    run_git(&workspace, &["commit", "-m", "seed"]);
    std::fs::write(workspace.join("tracked.txt"), "staged\n").expect("staged");
    run_git(&workspace, &["add", "tracked.txt"]);
    std::fs::write(workspace.join("tracked.txt"), "unstaged\n").expect("unstaged");

    let before = snapshot(&workspace).expect("snapshot");
    let file = before
        .files
        .iter()
        .find(|file| file.path == "tracked.txt")
        .expect("tracked change");
    let recovery =
        safe_revert(&home, &workspace, file, DiffArea::Combined, &before.id).expect("safe revert");

    assert!(recovery.is_none());
    assert_eq!(
        std::fs::read_to_string(workspace.join("tracked.txt")).unwrap(),
        "original\n"
    );
    assert!(snapshot(&workspace).unwrap().files.is_empty());
    std::fs::remove_dir_all(root).expect("cleanup");
}

#[test]
fn safe_revert_moves_untracked_file_to_recovery() {
    let root = std::env::temp_dir().join(format!("willdeep-revert-{}", uuid::Uuid::new_v4()));
    let home = root.join("home");
    let workspace = root.join("workspace");
    std::fs::create_dir_all(&workspace).expect("workspace");
    run_git(&workspace, &["init"]);
    std::fs::write(workspace.join("draft.txt"), "recover me\n").expect("draft");

    let before = snapshot(&workspace).expect("snapshot");
    let file = before.files.first().expect("untracked file");
    let recovery = safe_revert(&home, &workspace, file, DiffArea::Combined, &before.id)
        .expect("safe revert")
        .expect("recovery path");

    assert!(!workspace.join("draft.txt").exists());
    assert_eq!(
        std::fs::read_to_string(recovery.join("draft.txt")).unwrap(),
        "recover me\n"
    );
    std::fs::remove_dir_all(root).expect("cleanup");
}

#[test]
fn exact_snapshot_rejects_changes_made_after_review_opened() {
    let root = std::env::temp_dir().join(format!("willdeep-stale-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).expect("workspace");
    run_git(&root, &["init"]);
    std::fs::write(root.join("draft.txt"), "first\n").expect("first");
    let opened = snapshot(&root).expect("opened snapshot");
    std::fs::write(root.join("draft.txt"), "second\n").expect("changed");

    assert_eq!(
        exact_snapshot(&root, &opened.id).expect_err("stale snapshot must fail"),
        StatusCode::CONFLICT
    );
    std::fs::remove_dir_all(root).expect("cleanup");
}

#[test]
fn commit_preview_redacts_remote_credentials_and_blocks_sensitive_stage() {
    let root = std::env::temp_dir().join(format!("willdeep-preview-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).expect("workspace");
    run_git(&root, &["init"]);
    run_git(&root, &["config", "user.email", "test@willdeep.invalid"]);
    run_git(&root, &["config", "user.name", "WillDeep Test"]);
    run_git(
        &root,
        &[
            "remote",
            "add",
            "origin",
            "https://token-value@github.com/example/project.git",
        ],
    );
    std::fs::write(root.join(".env"), "API_KEY=real-secret\n").expect("secret");
    run_git(&root, &["add", ".env"]);
    let snapshot = snapshot(&root).expect("snapshot");

    let preview = build_commit_preview(
        &root,
        snapshot,
        "feat: preview".to_owned(),
        "origin".to_owned(),
        Some("v1.2.3-rc1".to_owned()),
    )
    .expect("preview");

    assert!(
        preview
            .push_target
            .as_deref()
            .is_some_and(|target| target.contains("https://github.com/example/project.git"))
    );
    assert!(!preview.push_target.unwrap().contains("token-value"));
    assert!(!preview.sensitive_findings.is_empty());
    assert!(
        preview
            .blockers
            .iter()
            .any(|value| value.contains("sensitive"))
    );
    std::fs::remove_dir_all(root).expect("cleanup");
}

#[test]
fn release_tag_validation_is_semver_shaped() {
    assert!(valid_release_tag("v1.2.3"));
    assert!(valid_release_tag("v1.2.3-rc4"));
    assert!(!valid_release_tag("1.2.3"));
    assert!(!valid_release_tag("v1.2"));
    assert!(!valid_release_tag("v1.2.3;push"));
}

#[test]
fn confirmed_paths_accept_only_successful_builtin_write_receipts() {
    let created = r#"{"status":"created","files_touched":["proof.txt"]}"#;
    let applied = r#"{"status":"applied","files_touched":["proof.txt"]}"#;
    let preview = r#"{"status":"preview","files_touched":["proof.txt"]}"#;
    for (tool, output, is_error, confirmed) in [
        ("create_file", created, false, true),
        ("edit_file", applied, false, true),
        ("file_changes", applied, false, true),
        ("lsp", applied, false, false),
        ("file_changes", preview, false, false),
        ("file_changes", applied, true, false),
        ("run_command", applied, false, false),
        ("edit_file", "legacy text", false, false),
    ] {
        let expected: &[&str] = if confirmed { &["proof.txt"] } else { &[] };
        assert_eq!(confirmed_write_paths(tool, output, is_error), expected);
    }
}

#[tokio::test]
async fn tool_attribution_records_only_paths_changed_inside_the_tool_window() {
    let root = std::env::temp_dir().join(format!("willdeep-attribution-{}", uuid::Uuid::new_v4()));
    let home = root.join("home");
    let workspace = root.join("workspace");
    std::fs::create_dir_all(&home).expect("home");
    std::fs::create_dir_all(&workspace).expect("workspace");
    run_git(&workspace, &["init"]);
    run_git(
        &workspace,
        &["config", "user.email", "test@willdeep.invalid"],
    );
    run_git(&workspace, &["config", "user.name", "WillDeep Test"]);
    std::fs::write(workspace.join("existing.txt"), "base\n").expect("base");
    run_git(&workspace, &["add", "existing.txt"]);
    run_git(&workspace, &["commit", "-m", "base"]);
    std::fs::write(workspace.join("existing.txt"), "dirty before tool\n")
        .expect("preexisting dirty change");
    let before = capture(&workspace).expect("before capture");
    std::fs::write(workspace.join("created-by-agent.txt"), "new\n").expect("agent-created file");
    let session_id = uuid::Uuid::new_v4();
    let turn_id = uuid::Uuid::new_v4();
    let task_id = uuid::Uuid::new_v4();
    let agent_id = uuid::Uuid::new_v4();

    let record = record_tool_attribution(
        &home,
        before,
        &workspace,
        AttributionContext {
            session_id: Some(session_id),
            turn_id: Some(turn_id),
            task_id,
            agent_id,
            tool: "create_file".to_owned(),
            confirmed_paths: vec!["created-by-agent.txt".to_owned()],
        },
    )
    .await
    .expect("record attribution")
    .expect("changed workspace");

    assert_eq!(record.paths, vec!["created-by-agent.txt"]);
    // 调用结束时的状态跟着路径留下，导出时据此判断改动还在不在。
    assert_eq!(record.path_states, vec![AttributedPathState::Untracked]);
    assert_eq!(record.session_id, Some(session_id));
    assert_eq!(record.turn_id, Some(turn_id));
    assert_eq!(record.task_id, task_id);
    assert_eq!(record.agent_id, agent_id);
    assert_eq!(record.tool, "create_file");
    let second_before = capture(&workspace).expect("second capture");
    std::fs::write(workspace.join("second.txt"), "second\n").expect("second file");
    let second = record_tool_attribution(
        &home,
        second_before,
        &workspace,
        AttributionContext {
            session_id: Some(session_id),
            turn_id: Some(turn_id),
            task_id,
            agent_id,
            tool: "edit_file".to_owned(),
            confirmed_paths: Vec::new(),
        },
    )
    .await
    .expect("second attribution")
    .expect("second changed workspace");
    let stored = load_attributions(&attribution_store_path(&home)).expect("load records");
    assert_eq!(
        attribution_lineage(stored, &workspace, &second.after_snapshot_id)
            .iter()
            .map(|record| record.paths.clone())
            .collect::<Vec<_>>(),
        vec![vec!["created-by-agent.txt"], vec!["second.txt"]]
    );
    let artifacts = workspace_change_artifacts(
        &home,
        willdeep_runtime_protocol::ListArtifactsParams {
            session_id: Some(session_id),
            ..Default::default()
        },
    )
    .expect("workspace change artifacts");
    assert_eq!(artifacts.len(), 2);
    assert_eq!(artifacts[0].source_id, second.after_snapshot_id);
    assert_eq!(artifacts[0].item_count, 1);
    let public_json = serde_json::to_string(&artifacts).unwrap();
    assert!(!public_json.contains("created-by-agent.txt"));
    assert!(!public_json.contains(workspace.to_string_lossy().as_ref()));
    std::fs::remove_dir_all(root).expect("cleanup");
}
