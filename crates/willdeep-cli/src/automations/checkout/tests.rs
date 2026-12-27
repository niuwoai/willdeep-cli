use super::*;

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Result<Self> {
        let root = std::env::temp_dir()
            .canonicalize()?
            .join(format!("automation-checkout-{}", Uuid::new_v4()));
        private_directory(&root)?;
        Ok(Self(root))
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).expect("remove isolated Git fixture");
    }
}

#[test]
fn additions_distinguish_structure_from_credentials() {
    assert!(!adds_credentials(
        " key=previous\n-token=deleted\n+<option key={item.id} />\n+token_budget=0,"
    ));
    for delta in [
        "+key=\"literal\"",
        "+key={\"literal\"}",
        "+token_budget=opaque",
        "+Authorization: Bearer\n+value",
        "+++token=value",
        "+token=value",
    ] {
        assert!(adds_credentials(delta));
    }
}

#[test]
fn exact_files_only_and_sensitive_drift_requires_review() {
    let scope = ["src/main.rs".to_owned()];
    assert!(allowed("src/main.rs\0", &scope).is_ok());
    for input in [
        "src/main.rs/extra\0",
        "src/main.rs\0other\0",
        "src/main.rs.bak\0",
        "src/../main.rs\0",
    ] {
        assert!(allowed(input, &scope).is_err());
    }
    for input in [
        ".git/config",
        "a/*",
        "..",
        "a/../b",
        "a\\b",
        "a\nfile",
        "C:/file",
        "a/.env",
        "a/id_rsa",
    ] {
        assert!(validate_scope(&[input.to_owned()]).is_err(), "{input:?}");
    }
    assert!(compatible("docs/guide.md\0", &scope));
    for input in [
        "src\0",
        "src/main.rs\0",
        "src/dependency.rs\0",
        "config/default.yaml\0",
        "docs/requirements.txt\0",
        "sub/build.rs\0",
        "SRC/Main.rs\0",
        "tests/conftest.py\0",
        "web/vitest.config.ts\0",
        ".github/workflows/ci.yml\0",
    ] {
        assert!(!compatible(input, &scope));
    }
}

#[cfg(unix)]
#[test]
fn checkout_parent_must_not_follow_links() -> Result<()> {
    let fixture = Fixture::new()?;
    std::os::unix::fs::symlink(&fixture.0, fixture.0.join("alias"))?;
    assert!(directory(&fixture.0.join("alias/unexpected"), true).is_err());
    assert!(!fixture.0.join("unexpected").exists());
    Ok(())
}

#[test]
fn local_candidate_replay_and_forward_only_integration() -> Result<()> {
    // All Git objects, refs and worktree metadata live under this fixture.
    let fixture = Fixture::new()?;
    let root = &fixture.0.join("repo");
    let dir = &fixture.0.join("candidate");
    private_directory(root)?;
    git(root, &["init", "-q", "-b", "trunk"])?;
    git(root, &["config", "user.name", "Test"])?;
    git(root, &["config", "user.email", "test@example.invalid"])?;
    git(root, &["config", "core.autocrlf", "false"])?;
    git(root, &["remote", "add", "local", "."])?;
    fs::write(root.join("impl.txt"), "old\n")?;
    fs::write(
        root.join(".gitignore"),
        "ignored.txt\n/target/\n/web/node_modules/\n/web/tsconfig.app.tsbuildinfo\n",
    )?;
    git(root, &["add", "--", "impl.txt", ".gitignore"])?;
    git(root, &["commit", "-qm", "base"])?;
    let base = git(root, &["rev-parse", "HEAD"])?;
    let base = base.trim();
    assert!(verify(root, base).is_err());
    prepare(root, dir, "local", "trunk", base, "candidate")?;
    let auto = fixture.0.join("auto");
    prepare(root, &auto, "local", "trunk", base, "repair")?;
    fs::write(auto.join("secrets.yml"), "private")?;
    assert!(check_continuation(&auto, base, "repair").is_err());
    assert!(commit_autonomous(&auto, base, base, "repair", "unsafe").is_err());
    fs::remove_file(auto.join("secrets.yml"))?;
    fs::create_dir_all(auto.join("target/debug"))?;
    fs::write(auto.join("target/debug/.cargo-lock"), "retained")?;
    fs::create_dir_all(auto.join("web/node_modules"))?;
    fs::write(auto.join("web/tsconfig.app.tsbuildinfo"), "retained")?;
    fs::write(auto.join("ignored.txt"), "unexpected")?;
    assert!(commit_autonomous(&auto, base, base, "repair", "unexpected").is_err());
    assert!(auto.join("target/debug/.cargo-lock").is_file());
    fs::remove_file(auto.join("ignored.txt"))?;
    fs::write(auto.join("test example.rb"), "test\n")?;
    assert!(check_continuation(&auto, base, "wrong").is_err());
    check_continuation(&auto, base, "repair")?;
    assert!(git(&auto, &["diff", "--cached", "--name-only"])?.is_empty());
    let candidate = commit_autonomous(&auto, base, base, "repair", "automatic")?;
    assert!(check_continuation(&auto, base, "repair").is_err());
    verify(&auto, &candidate)?;
    assert!(!auto.join("target").exists());
    let outputs = fs::read_dir(&fixture.0)?
        .flatten()
        .find(|e| e.file_name().to_string_lossy().starts_with("build-"))
        .unwrap()
        .path();
    assert_eq!(
        fs::read_to_string(outputs.join("target/debug/.cargo-lock"))?,
        "retained"
    );
    assert!(outputs.join("web/node_modules").is_dir());
    assert!(outputs.join("web/tsconfig.app.tsbuildinfo").is_file());
    assert!(diff(&auto, base, &candidate)?.contains("+test"));
    assert!(commit_autonomous(&auto, base, base, "repair", "stale").is_err());
    let empty = fixture.0.join("empty");
    prepare(root, &empty, "local", "trunk", base, "early")?;
    let scope = ["impl.txt".to_owned(), "case.rb".to_owned()];
    fs::write(dir.join("ignored.txt"), "stale artifact")?;
    assert!(verify(dir, base).is_err());
    fs::remove_file(dir.join("ignored.txt"))?;
    git(dir, &["update-index", "--assume-unchanged", "impl.txt"])?;
    assert!(verify(dir, base).is_err());
    git(dir, &["update-index", "--no-assume-unchanged", "impl.txt"])?;
    fs::write(dir.join("impl.txt"), "new\n")?;
    fs::write(dir.join("case.rb"), "test\n")?;
    assert!(commit(dir, base, &scope[..1], "too narrow").is_err());
    let head = commit(dir, base, &scope, "candidate")?;
    assert!(diff(dir, base, &head)?.contains("+new"));
    let baseline = snapshot::Snapshot::create(dir, &head, Some((base, &scope[1..])))?;
    assert_eq!(
        fs::read_to_string(baseline.source.join("impl.txt"))?,
        "old\n"
    );
    assert_eq!(
        fs::read_to_string(baseline.source.join("case.rb"))?,
        "test\n"
    );
    assert!(!baseline.source.join(".git").exists());
    assert!(snapshot::Snapshot::create(dir, &head, Some((base, &scope))).is_err());
    verify(dir, &head)?;
    fs::write(root.join("README.md"), "update\n")?;
    git(root, &["add", "--", "README.md"])?;
    git(root, &["commit", "-qm", "advance trunk"])?;
    let new = git(root, &["rev-parse", "HEAD"])?;
    let new = new.trim();
    assert_eq!(
        advance(&empty, "local", "trunk", base, new, &scope)?.as_deref(),
        Some(new)
    );
    verify(&empty, new)?;
    let merged = advance(dir, "local", "trunk", base, new, &scope)?.expect("compatible advance");
    verify(dir, &merged)?;
    assert_eq!(raw_delta(dir, base, &head)?, raw_delta(dir, new, &merged)?);
    assert_eq!(git(dir, &["rev-parse", "HEAD^1"])?.trim(), head);
    assert_eq!(git(dir, &["rev-parse", "HEAD^2"])?.trim(), new);
    git(dir, &["switch", "-c", "other-branch"])?;
    assert!(verify(dir, &merged).is_err());
    fs::write(dir.join("impl.txt"), "unapproved\n")?;
    assert!(commit(dir, new, &scope, "wrong branch").is_err());
    assert_eq!(git(dir, &["rev-parse", "HEAD"])?.trim(), merged);
    Ok(())
}
