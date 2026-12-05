#![cfg(unix)]

use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::process::{Command, Stdio};

fn fixture(executor: &str, script: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("willdeep-external-test-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&dir).unwrap();
    let binary = dir.join(executor);
    std::fs::write(&binary, script).unwrap();
    std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700)).unwrap();
    dir
}

fn invoke(dir: &std::path::Path, executor: &str, timeout: &str) -> std::process::Output {
    let mut process = Command::new(env!("CARGO_BIN_EXE_willdeep"))
        .args([
            "external",
            executor,
            "--run",
            "--timeout",
            timeout,
            "--workspace",
        ])
        .arg(dir)
        .env("PATH", dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    process
        .stdin
        .take()
        .unwrap()
        .write_all(b"test prompt")
        .unwrap();
    process.wait_with_output().unwrap()
}

#[test]
fn unsupported_status_reports_presence_without_launching_or_enabling_the_binary() {
    for name in ["hermes", "cline"] {
        let dir = fixture(name, "#!/bin/sh\nprintf started > launched\n");
        let status = |path: &std::path::Path| {
            let output = Command::new(env!("CARGO_BIN_EXE_willdeep"))
                .args(["external", name])
                .current_dir(&dir)
                .env("PATH", path)
                .output()
                .unwrap();
            assert!(output.status.success(), "{output:?}");
            serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap()
        };
        let present = status(&dir);
        assert_eq!(present["status"], "unsupported");
        assert_eq!(present["executable_present"], true);
        assert_eq!(present["execution_supported"], false);
        assert!(!present.to_string().contains(dir.to_str().unwrap()));
        let relative = status(std::path::Path::new("."));
        assert_eq!(relative["status"], "unsupported");
        assert_eq!(relative["executable_present"], false);
        let output = Command::new(env!("CARGO_BIN_EXE_willdeep"))
            .args(["external", name, "--run"])
            .current_dir(&dir)
            .env("PATH", &dir)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert!(!dir.join("launched").exists());
        std::fs::remove_dir_all(dir).unwrap();
    }
}

/// OpenCode is only executable on Apple silicon macOS; elsewhere it stays a
/// presence-only status like Hermes and Cline.
#[test]
fn opencode_status_matches_platform_execution_support() {
    let dir = fixture("opencode", "#!/bin/sh\nprintf started > launched\n");
    let output = Command::new(env!("CARGO_BIN_EXE_willdeep"))
        .args(["external", "opencode"])
        .current_dir(&dir)
        .env("PATH", &dir)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let present = serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap();
    assert_eq!(present["executable_present"], true);
    let supported = cfg!(all(target_os = "macos", target_arch = "aarch64"));
    assert_eq!(present["execution_supported"], supported);
    assert_eq!(
        present["status"],
        if supported { "ready" } else { "unsupported" }
    );
    assert!(!present.to_string().contains(dir.to_str().unwrap()));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn executes_with_fixed_flags_and_redacts_output() {
    let dir = fixture(
        "claude",
        "#!/bin/sh\nprintf '%s\\n' \"$PWD\" \"$1 $2 $3\"\nread prompt\nprintf 'API_KEY=private-value %s\\n' \"$prompt\"\n",
    );
    let output = invoke(&dir, "claude", "5");
    let receipt: serde_json::Value = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|error| panic!("receipt: {error}, process: {output:?}"));
    assert!(output.status.success(), "{:?}", output);
    assert_eq!(receipt["status"], "completed");
    assert_eq!(receipt["exit_code"], 0);
    assert!(receipt["stdout"].as_str().unwrap().contains("test prompt"));
    assert!(
        receipt["stdout"]
            .as_str()
            .unwrap()
            .contains("--print --restricted --strict-mcp-config")
    );
    assert!(
        receipt["stdout"]
            .as_str()
            .unwrap()
            .contains("API_KEY=[REDACTED]")
    );
    assert!(!receipt.to_string().contains("SECRET_"));
    assert!(
        receipt["stdout"]
            .as_str()
            .unwrap()
            .contains(dir.to_str().unwrap())
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn pi_uses_stdin_with_tools_extensions_and_sessions_disabled() {
    let dir = fixture(
        "pi",
        "#!/bin/sh\nprintf '%s\\n' \"$@\"\nread prompt\nprintf 'prompt=%s\\n' \"$prompt\"\n",
    );
    let output = invoke(&dir, "pi", "5");
    assert!(output.status.success(), "{output:?}");
    let receipt: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(receipt["status"], "completed");
    assert_eq!(receipt["executor"], "pi");
    assert_eq!(
        receipt["stdout"].as_str().unwrap(),
        "--offline\n--no-tools\n--no-mcp\n--no-extensions\n--no-context-files\n--no-approve\n--no-session\n--print\nprompt=test prompt\n"
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn times_out_and_reports_status() {
    let dir = fixture("claude", "#!/bin/sh\n/bin/sleep 30\n");
    let start = std::time::Instant::now();
    let output = invoke(&dir, "claude", "1");
    assert!(
        start.elapsed().as_secs() < 15,
        "descendant kept stdout open"
    );
    let receipt: serde_json::Value = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|error| panic!("receipt: {error}, process: {output:?}"));
    assert!(!output.status.success());
    assert_eq!(receipt["status"], "timeout");
    assert_eq!(receipt["exit_code"], serde_json::Value::Null);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn ends_when_descendant_keeps_output_pipes_open() {
    let dir = fixture(
        "claude",
        "#!/bin/sh\nread prompt\n/bin/sleep 30 &\nexit 0\n",
    );
    let start = std::time::Instant::now();
    let output = invoke(&dir, "claude", "1");
    assert!(
        start.elapsed().as_secs() < 15,
        "orphan held output pipes open"
    );
    let receipt: serde_json::Value = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|error| panic!("receipt: {error}, process: {output:?}"));
    assert!(!output.status.success());
    assert_eq!(receipt["status"], "timeout");
    assert_eq!(receipt["truncated"], true);
    std::fs::remove_dir_all(dir).unwrap();
}
