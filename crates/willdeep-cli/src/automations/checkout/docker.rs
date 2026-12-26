//! A separately opted-in Cargo runner for local Docker installations.
//! Never mount a workspace, socket, credential, or host cache into a container.
use super::{LOG_LIMIT, Snapshot, active, run};
use anyhow::{Context, Result, ensure};
use std::{
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::AtomicBool,
    time::{Duration, Instant},
};
use uuid::Uuid;

const IMAGE: &str = "willdeep-verify-rust:1.94.1";

struct Local {
    binary: &'static str,
    socket: PathBuf,
}

impl Local {
    fn discover() -> Result<Self> {
        let binary = [
            "/opt/homebrew/bin/docker",
            "/usr/local/bin/docker",
            "/usr/bin/docker",
        ]
        .into_iter()
        .find(|p| Path::new(p).is_file())
        .context("Docker CLI unavailable")?;
        let home = PathBuf::from(std::env::var_os("HOME").context("Missing home")?);
        let socket = [
            home.join(".colima/default/docker.sock"),
            home.join(".docker/run/docker.sock"),
            PathBuf::from("/var/run/docker.sock"),
        ]
        .into_iter()
        .find(|p| p.exists())
        .context("Local Docker socket unavailable")?;
        Ok(Self { binary, socket })
    }

    fn command(&self) -> Command {
        let mut cmd = Command::new(self.binary);
        cmd.env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", "/var/empty")
            .args(["--host", &format!("unix://{}", self.socket.display())]);
        cmd
    }
}

pub(super) fn available() -> bool {
    Local::discover().is_ok()
}

struct Container {
    local: Local,
    name: String,
}

impl Drop for Container {
    fn drop(&mut self) {
        let mut cmd = self.local.command();
        cmd.args(["rm", "--force", &self.name]);
        if !matches!(run(cmd,Instant::now()+Duration::from_secs(15),&AtomicBool::new(false),4096),Ok((s,_,_)) if s.success())
        {
            eprintln!("Unable to remove automation test container {}", self.name);
        }
    }
}

fn checked(cmd: Command, deadline: Instant, cancel: &AtomicBool) -> Result<String> {
    let (s, out, _) = run(cmd, deadline, cancel, 4096)?;
    ensure!(
        s.success() && !out.truncated,
        "Docker operation failed. Check local offline test image and container runtime"
    );
    Ok(out.log().trim().to_string())
}

pub(super) fn check(
    snapshot: &Snapshot,
    argv: &[String],
    deadline: Instant,
    cancel: &AtomicBool,
) -> Result<(i32, String)> {
    active(deadline, cancel)?;
    ensure!(
        argv.get(1).is_some_and(|v| v == "test"),
        "Expected Cargo tests"
    );
    // RustEmbed checks for its directory when compiling WillDeep tests.
    // Never import generated host assets into an untrusted build.
    if snapshot
        .source
        .join("crates/willdeep-cli/src/web.rs")
        .is_file()
        && snapshot.source.join("web").is_dir()
    {
        std::fs::create_dir_all(snapshot.source.join("web/dist"))?;
    }
    let local = Local::discover()?;
    let name = format!("willdeep-test-{}", Uuid::new_v4().simple());
    let mut create = local.command();
    create
        .args([
            "create",
            "--pull=never",
            "--name",
            &name,
            "--network=none",
            "--cap-drop=ALL",
            "--security-opt=no-new-privileges",
            "--user=65532:65532",
            "--cpus=3",
            "--memory=5g",
            "--pids-limit=256",
            "--entrypoint=cargo",
            IMAGE,
        ])
        .args(&argv[1..]);
    // The random name also permits cleanup if cancellation races creation.
    let owner = Container { local, name };
    checked(create, deadline, cancel)?;
    let mut copy = owner.local.command();
    copy.arg("cp")
        .arg(snapshot.source.join("."))
        .arg(format!("{}:/src/", owner.name));
    checked(copy, deadline, cancel)?;
    let mut start = owner.local.command();
    start.args(["start", "--attach", &owner.name]);
    let (status, out, err) = run(start, deadline, cancel, LOG_LIMIT)?;
    ensure!(
        !out.truncated && !err.truncated,
        "Incomplete Docker test evidence"
    );
    let mut inspect = owner.local.command();
    inspect.args([
        "inspect",
        "--format",
        "{{.State.Status}} {{.State.OOMKilled}} {{.State.ExitCode}}",
        &owner.name,
    ]);
    let state = checked(inspect, deadline, cancel)?;
    let code = status.code().context("Docker test interrupted")?;
    ensure!(
        state == format!("exited false {code}"),
        "Unconfirmed Docker test exit"
    );
    Ok((code, format!("{}\n{}", out.log(), err.log())))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "requires the local offline Docker Cargo image"]
    fn local_cargo_tests_use_an_isolated_copy() -> Result<()> {
        let snap = Snapshot::empty(&std::env::temp_dir())?;
        std::fs::create_dir(snap.source.join("src"))?;
        std::fs::write(
            snap.source.join("Cargo.toml"),
            "[package]\nname='fixture'\nversion='1.0.0'\nedition='2024'\n",
        )?;
        std::fs::write(
            snap.source.join("Cargo.lock"),
            "# This file is automatically @generated by Cargo.\n# It is not intended for manual editing.\nversion = 4\n\n[[package]]\nname = \"fixture\"\nversion = \"1.0.0\"\n",
        )?;
        std::fs::write(
            snap.source.join("src/lib.rs"),
            r#"#[test] fn check(){
            assert!(std::fs::write("Cargo.toml","bad").is_err());
            assert!(!std::path::Path::new("/var/run/docker.sock").exists());
            assert!(!std::path::Path::new(".git").exists());
            assert_eq!(std::env::var("CARGO_NET_OFFLINE").unwrap(),"true");
        }"#,
        )?;
        let args = ["docker-cargo", "test", "--locked", "--offline"].map(str::to_owned);
        let (code, out) = check(
            &snap,
            &args,
            Instant::now() + Duration::from_secs(60),
            &AtomicBool::new(false),
        )?;
        anyhow::ensure!(code == 0, "fixture failed: {out}");
        super::super::Runner::parse(&args)?.assess(code, &out)?;
        Ok(())
    }
}
