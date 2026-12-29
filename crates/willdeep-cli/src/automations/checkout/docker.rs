//! A separately opted-in Cargo runner for local Docker installations.
//! Never mount a workspace, socket, credential, or host cache into a container.
use super::{LOG_LIMIT, Snapshot, active, run};
use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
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
    execute(snapshot, IMAGE, "cargo", &argv[1..], deadline, cancel)
}

fn web_targets(delta: &str, root: &Path) -> Option<Vec<String>> {
    let files: Vec<_> = delta
        .split_terminator('\0')
        .filter_map(|name| name.strip_prefix("web/"))
        .filter(|name| name.starts_with("src/"))
        .collect();
    if files.is_empty() {
        return None;
    }
    // Only literal, existing test files may be CLI filters. Otherwise run the suite.
    let mut targets = Vec::new();
    for file in files {
        let Some((stem, ext)) = file.rsplit_once('.') else {
            continue;
        };
        if !matches!(ext, "tsx" | "ts" | "js" | "jsx") {
            continue;
        }
        let name = format!("{}.test.{ext}", stem.strip_suffix(".test").unwrap_or(stem));
        if name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-/".contains(&b))
            && !name.contains("..")
            && root.join(&name).is_file()
        {
            targets.push(name);
        }
    }
    targets.sort();
    targets.dedup();
    Some(targets)
}

pub(super) fn web_check(
    snapshot: &Snapshot,
    delta: &str,
    deadline: Instant,
    cancel: &AtomicBool,
) -> Result<Option<super::Check>> {
    let web = snapshot.source.join("web");
    let Some(targets) = web_targets(delta, &web) else {
        return Ok(None);
    };
    if !web.join("yarn.lock").is_file() {
        return Ok(None);
    }
    let lock = std::fs::read(web.join("yarn.lock"))?;
    let image = format!("willdeep-verify-web:{:x}", Sha256::digest(lock));
    // Preparing an image for this exact lockfile opts in. Never fetch dependencies here.
    let mut images = Local::discover()?.command();
    images.args(["image", "ls", "--quiet", "--no-trunc", &image]);
    let id = checked(images, deadline, cancel)?;
    if id.is_empty() {
        return Ok(None);
    }
    ensure!(
        id.starts_with("sha256:") && id.len() == 71,
        "Invalid Web test image"
    );
    ensure!(
        !web.join("node_modules").exists(),
        "Tracked Web dependencies are not allowed"
    );
    let mut args = vec![
        "node_modules/vitest/vitest.mjs".to_owned(),
        "run".into(),
        "--maxWorkers=2".into(),
    ];
    args.extend(targets);
    let (code, output) = execute(snapshot, &id, "node", &args, deadline, cancel)?;
    super::Runner::Javascript.assess(code, &output)?;
    let mut result = super::Check {
        passed: code == 0,
        output: format!("web: node {} (exit {code})\n{output}", args.join(" ")),
    };
    // Fresh containers keep tests, type checks and builds from sharing writable state.
    for args in build_steps(&web) {
        if !result.passed {
            break;
        }
        let (code, log) = execute(snapshot, &id, "node", &args, deadline, cancel)?;
        let note = format!("web: node {} (exit {code})", args.join(" "));
        result.passed = code == 0;
        result.output = if result.passed {
            format!("{note}\n{}", result.output)
        } else {
            format!("{note}\n{log}\n{}", result.output)
        };
    }
    Ok(Some(result))
}

fn build_steps(web: &Path) -> Vec<Vec<String>> {
    let mut steps = Vec::new();
    let mut configs = vec!["tsconfig.app.json", "tsconfig.node.json"];
    configs.retain(|name| web.join(name).is_file());
    if configs.is_empty() && web.join("tsconfig.json").is_file() {
        configs.push("tsconfig.json");
    }
    for config in configs {
        // Checkout files are read-only for the verification UID.
        steps.push(
            [
                "node_modules/typescript/bin/tsc",
                "-p",
                config,
                "--noEmit",
                "--incremental",
                "--tsBuildInfoFile",
                "/tmp/check.tsbuildinfo",
            ]
            .map(String::from)
            .to_vec(),
        );
    }
    if web.join("vite.config.ts").is_file() || web.join("vite.config.js").is_file() {
        steps.push(
            [
                "node_modules/vite/bin/vite.js",
                "build",
                "--outDir",
                "/tmp/dist",
            ]
            .map(String::from)
            .to_vec(),
        );
    }
    steps
}

fn execute(
    snapshot: &Snapshot,
    image: &str,
    program: &str,
    args: &[String],
    deadline: Instant,
    cancel: &AtomicBool,
) -> Result<(i32, String)> {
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
            "--entrypoint",
            program,
            image,
        ])
        .args(args);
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
    fn web_build_checks_both_typescript_projects_and_uses_private_outputs() -> Result<()> {
        let snap = Snapshot::empty(&std::env::temp_dir())?;
        assert!(build_steps(&snap.source).is_empty());
        for file in [
            "tsconfig.json",
            "tsconfig.node.json",
            "tsconfig.app.json",
            "vite.config.ts",
        ] {
            std::fs::write(snap.source.join(file), "")?;
        }
        let steps = build_steps(&snap.source);
        assert_eq!(steps.len(), 3);
        assert_eq!(steps[0][2], "tsconfig.app.json");
        assert_eq!(steps[1][2], "tsconfig.node.json");
        assert_eq!(steps[2][1], "build");
        assert!(
            steps
                .iter()
                .all(|step| step.last().unwrap().starts_with("/tmp/"))
        );
        Ok(())
    }
    #[test]
    fn web_filters_use_only_existing_tests_on_the_snapshot() -> Result<()> {
        let snap = Snapshot::empty(&std::env::temp_dir())?;
        std::fs::create_dir(snap.source.join("src"))?;
        std::fs::write(snap.source.join("src/App.test.tsx"), "")?;
        assert_eq!(web_targets("docs/readme.md\0", &snap.source), None);
        assert_eq!(
            web_targets("web/src/App.tsx\0web/src/App.test.tsx\0", &snap.source).unwrap(),
            ["src/App.test.tsx"]
        );
        assert!(
            web_targets("web/src/style.css\0", &snap.source)
                .unwrap()
                .is_empty()
        );
        Ok(())
    }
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
