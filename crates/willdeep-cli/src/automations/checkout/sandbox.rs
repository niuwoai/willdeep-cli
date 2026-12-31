//! The general workspace fence permits host reads. Verification instead runs
//! with an allowlist of system runtimes, a read-only export and private temp.
use super::Snapshot;
use anyhow::{Result, bail, ensure};
use std::{path::Path, process::Command};

const BWRAP: &str = "/usr/bin/bwrap";
const SEATBELT: &str = "/usr/bin/sandbox-exec";
const PYTHON: &str = "/Library/Developer/CommandLineTools/usr/bin/python3";
pub(super) const SWIFT: &str = "/Library/Developer/CommandLineTools/usr/bin/swift-frontend";
pub(super) const SDK: &str = "/Library/Developer/CommandLineTools/SDKs/MacOSX.sdk";

pub(crate) fn swift_available() -> bool {
    cfg!(target_os = "macos")
        && Path::new(SEATBELT).is_file()
        && Path::new(SWIFT).is_file()
        && Path::new(SDK)
            .join("System/Library/Frameworks/SwiftUI.framework")
            .is_dir()
}

pub(super) fn supported(program: &str) -> Result<()> {
    if program == "docker-cargo" {
        ensure!(super::docker::available(), "Local Docker unavailable");
        return Ok(());
    }
    if cfg!(target_os = "linux") {
        ensure!(
            Path::new(BWRAP).is_file(),
            "isolated verification requires system bubblewrap"
        );
    } else if cfg!(target_os = "macos") {
        // There is no PID namespace on macOS. These runners can execute in a
        // single process with fork and arbitrary child exec denied by Seatbelt.
        ensure!(
            matches!(program, "ruby" | "python3") && Path::new(SEATBELT).is_file(),
            "macOS isolation requires a single-process system Ruby or Python test runner"
        );
    } else {
        bail!("isolated automation verification is unavailable on this platform");
    }
    ensure!(
        Path::new(&binary(program)).is_file(),
        "approved system test runner unavailable"
    );
    Ok(())
}

fn binary(program: &str) -> String {
    if cfg!(target_os = "macos") && program == "python3" {
        PYTHON.to_owned()
    } else {
        format!("/usr/bin/{program}")
    }
}

fn linux(source: &Path) -> Command {
    let mut cmd = Command::new(BWRAP);
    // Bubblewrap's PID namespace init tears down detached descendants too.
    // Do not bind the host root, HOME, /run, /tmp, /etc or the daemon's PATH.
    cmd.args([
        "--unshare-all",
        "--die-with-parent",
        "--new-session",
        "--cap-drop",
        "ALL",
        "--proc",
        "/proc",
        "--dev",
        "/dev",
        "--tmpfs",
        "/tmp",
    ]);
    for root in [
        "/bin",
        "/lib",
        "/lib64",
        "/usr/bin",
        "/usr/lib",
        "/usr/lib64",
        "/usr/share",
    ] {
        cmd.args(["--ro-bind-try", root, root]);
    }
    cmd.arg("--ro-bind")
        .arg(source)
        .args(["/src", "--chdir", "/src", "--"]);
    cmd
}

fn macos(snapshot: &Snapshot, binary: &str) -> Result<Command> {
    let source = super::super::path_str(&snapshot.source)?;
    let temp = super::super::path_str(&snapshot.temp)?;
    ensure!(
        [source, temp, binary]
            .iter()
            .all(|s| !s.contains(['"', '\\']) && !s.chars().any(char::is_control)),
        "invalid verification sandbox path"
    );
    // realpath walks the ancestors of the working directory and executable.
    // Permit stat on those exact directories without granting directory reads.
    let metadata = snapshot
        .source
        .ancestors()
        .skip(1)
        .chain(Path::new(binary).ancestors().skip(1))
        .map(|path| format!("(literal \"{}\")", path.display()))
        .collect::<Vec<_>>()
        .join(" ");
    let profile = format!(
        r#"(version 1)
(deny default)
(deny network*)
(deny process-fork)
(allow sysctl-read (require-not (sysctl-name-prefix "kern.proc")))
(allow process-exec (literal "{binary}"))
(allow file-read-metadata {metadata} (literal "/usr") (literal "/usr/bin") (literal "/System") (literal "/dev"))
(allow file-read* (literal "/") (literal "{binary}") (subpath "{source}") (subpath "{temp}")
    (subpath "/System/Library") (subpath "/usr/lib") (subpath "/usr/share/icu")
    (subpath "/Library/Developer/CommandLineTools/Library/Frameworks/Python3.framework")
    (subpath "/usr/share/zoneinfo") (subpath "/private/var/db/timezone")
    (literal "/private/etc/localtime") (literal "/dev/null") (literal "/dev/random") (literal "/dev/urandom"))
(allow file-write* (subpath "{temp}") (literal "/dev/null"))"#
    );
    let mut profile = profile;
    if binary == SWIFT {
        profile.push_str(
            r#"
(allow file-read* (subpath "/Library/Developer/CommandLineTools"))"#,
        );
    }
    let mut cmd = Command::new(SEATBELT);
    cmd.args(["-p", &profile, "--"]);
    Ok(cmd)
}

// Internal compiler modes only. No driver, build scripts, plug-ins or user flags.
pub(super) fn swift(snapshot: &Snapshot, typecheck: bool) -> Result<Command> {
    ensure!(swift_available(), "isolated SwiftUI compiler unavailable");
    let mut cmd = macos(snapshot, SWIFT)?;
    cmd.arg(SWIFT)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", &snapshot.temp)
        .env("TMPDIR", &snapshot.temp)
        .current_dir(&snapshot.source);
    if typecheck {
        cmd.args(["-typecheck", "-sdk", SDK, "-module-cache-path"])
            .arg(snapshot.temp.join("modules"))
            .arg("Views.swift");
    } else {
        cmd.arg("-parse");
    }
    Ok(cmd)
}

pub(super) fn command(snapshot: &Snapshot, argv: &[String]) -> Result<Command> {
    let program = binary(&argv[0]);
    // Apple's python3 is a launcher that needs to spawn Python.app. Select
    // that same interpreter directly instead of allowing subprocesses.
    let program = if cfg!(target_os = "macos") && argv[0] == "python3" {
        let launcher = Path::new(&program).canonicalize()?;
        let version = launcher
            .ancestors()
            .nth(2)
            .ok_or_else(|| anyhow::anyhow!("missing Python framework"))?;
        let resolved = version
            .join("Resources/Python.app/Contents/MacOS/Python")
            .canonicalize()?;
        ensure!(
            resolved.starts_with(
                "/Library/Developer/CommandLineTools/Library/Frameworks/Python3.framework"
            ),
            "unexpected system runtime path"
        );
        super::super::path_str(&resolved)?.to_owned()
    } else {
        program
    };
    let (mut cmd, home) = if cfg!(target_os = "linux") {
        (linux(&snapshot.source), Path::new("/tmp"))
    } else if cfg!(target_os = "macos") {
        (macos(snapshot, &program)?, snapshot.temp.as_path())
    } else {
        bail!("isolated automation verification is unavailable on this platform");
    };
    cmd.arg(program)
        .args(&argv[1..])
        .current_dir(&snapshot.source)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", home)
        .env("TMPDIR", home)
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env("CARGO_HOME", home.join("cargo"))
        .env("CARGO_TARGET_DIR", home.join("target"))
        .env("CARGO_NET_OFFLINE", "true")
        .env("GOPROXY", "off")
        .env("GOTOOLCHAIN", "local")
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .env("PYTEST_DISABLE_PLUGIN_AUTOLOAD", "1")
        .env("PYTEST_ADDOPTS", "-p no:cacheprovider")
        .env("LANG", "C")
        .env("CI", "1")
        .env("NO_COLOR", "1")
        .env("GIT_TERMINAL_PROMPT", "0");
    // System RubyGems probes the host with a child process during startup.
    // Keep the no-fork rule in force and only use vendored or standard code.
    if cfg!(target_os = "macos") && argv[0] == "ruby" {
        cmd.env("RUBYOPT", "--disable-gems");
    }
    Ok(cmd)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[ignore = "requires system Ruby and a working OS sandbox"]
    fn sandbox_confines_a_live_runner_to_its_private_temp() -> Result<()> {
        use std::{
            fs,
            sync::atomic::AtomicBool,
            time::{Duration, Instant},
        };
        supported("ruby")?;
        let snapshot = Snapshot::empty(&std::env::temp_dir())?;
        fs::write(
            snapshot.source.parent().unwrap().join("outside"),
            "synthetic",
        )?;
        fs::write(
            snapshot.source.join("probe.rb"),
            r#"
File.write(File.join(ENV.fetch('TMPDIR'), 'probe'), 'scratch')
begin
  File.read('../outside')
  abort 'outside read permitted'
rescue Errno::ENOENT, Errno::EPERM, Errno::EACCES
end
begin
  File.write('unexpected', 'source')
  abort 'source write permitted'
rescue Errno::EPERM, Errno::EACCES, Errno::EROFS
end
if RUBY_PLATFORM.include?('darwin')
  begin
    Process.wait(fork { exit! 0 })
    abort 'unexpected child process'
  rescue Errno::EPERM, Errno::EACCES
  end
end
puts 'confined'
"#,
        )?;
        let argv = ["ruby".to_owned(), "probe.rb".to_owned()];
        super::super::runner::Runner::parse(&argv)?;
        let cmd = command(&snapshot, &argv)?;
        let (status, out, err) = super::super::run(
            cmd,
            Instant::now() + Duration::from_secs(5),
            &AtomicBool::new(false),
            4096,
        )?;
        assert!(status.success(), "{status}: {}", err.log());
        assert_eq!(out.log().trim(), "confined");
        Ok(())
    }

    #[test]
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[ignore = "requires system Python and a working OS sandbox"]
    fn sandboxed_python_reports_real_failures_and_passes() -> Result<()> {
        use std::{
            fs,
            sync::atomic::AtomicBool,
            time::{Duration, Instant},
        };
        supported("python3")?;
        let snapshot = Snapshot::empty(&std::env::temp_dir())?;
        let argv = [
            "python3".to_owned(),
            "-m".to_owned(),
            "unittest".to_owned(),
            "discover".to_owned(),
        ];
        let runner = super::super::runner::Runner::parse(&argv)?;
        for expected in [false, true] {
            let value = if expected { "True" } else { "False" };
            fs::write(
                snapshot.source.join("test_fixture.py"),
                format!(
                    "import unittest\nclass Fixture(unittest.TestCase):\n    def test_feature(self): self.assertTrue({value})\n"
                ),
            )?;
            let cmd = command(&snapshot, &argv)?;
            let (status, out, err) = super::super::run(
                cmd,
                Instant::now() + Duration::from_secs(5),
                &AtomicBool::new(false),
                4096,
            )?;
            let output = format!("{}\n{}", out.log(), err.log());
            assert_eq!(status.success(), expected, "{output}");
            runner
                .assess(status.code().unwrap(), &output)
                .map_err(|err| anyhow::anyhow!("{err}: {output}"))?;
        }
        Ok(())
    }

    #[test]
    fn linux_uses_private_namespaces_and_never_binds_host_root() {
        let cmd = linux(Path::new("/private/export"));
        let args = cmd
            .get_args()
            .map(|s| s.to_str().unwrap())
            .collect::<Vec<_>>();
        assert!(args.contains(&"--unshare-all") && args.contains(&"--die-with-parent"));
        assert!(!args.contains(&"/") && !args.contains(&"--bind"));
        assert!(
            args.windows(3)
                .any(|a| a == ["--ro-bind", "/private/export", "/src"])
        );
    }
}
