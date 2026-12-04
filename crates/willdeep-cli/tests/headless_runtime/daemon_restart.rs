use super::*;

#[test]
fn daemon_restart_starts_daemon_when_not_running() {
    let _serial = process_test_guard();
    let root = temporary_root();
    let home = root.join("home");
    std::fs::create_dir_all(&home).unwrap();
    let _guard = TestGuard::new(root, home.clone());
    assert!(daemon_status(&home).contains("stopped"));
    let output = willdeep(&home)
        .args(["daemon", "restart"])
        .output()
        .unwrap();
    assert_success(&output, "restart a stopped daemon");
    assert!(daemon_status(&home).starts_with("running\t"));
}

#[test]
fn daemon_restart_keeps_the_pending_question_and_old_process() {
    let _serial = process_test_guard();
    let root = temporary_root();
    let home = root.join("home");
    let workspace = root.join("workspace");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    let provider = MockProvider::start_with_mode(MockMode::DeferredHumanWait);
    let config = root.join("config.toml");
    write_private_config(&config, provider.api_base());
    let _guard = TestGuard::new(root, home.clone());
    let run = willdeep(&home)
        .args([
            "run",
            "--config",
            path_text(&config),
            "--workspace",
            path_text(&workspace),
            "ask the fixture question",
        ])
        .output()
        .unwrap();
    assert_eq!(
        run.status.code(),
        Some(4),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    let before = daemon_status(&home);
    let pending = || {
        let result = willdeep(&home)
            .args(["daemon", "pending"])
            .output()
            .unwrap();
        assert_success(&result, "list pending question");
        String::from_utf8(result.stdout).unwrap()
    };
    let question = pending();
    assert!(question.contains("keep the root active?"), "{question}");
    let output = willdeep(&home)
        .args(["daemon", "restart", "--timeout", "10"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("willdeep daemon pending"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let after = daemon_status(&home);
    assert!(after.starts_with("running\t"));
    assert_eq!(status_value(&before, "pid"), status_value(&after, "pid"));
    assert_eq!(pending(), question);
}
