//! OpenCode text-only execution in a private macOS sandbox.
use std::fs::{self, DirBuilder};
use std::num::NonZeroU16;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use anyhow::{Context, Result, bail};
use serde_json::json;
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio::time::{Instant, timeout_at};

const SANDBOX: &str = "/usr/bin/sandbox-exec";
const VERSION: &str = "1.19.6";
const PROVIDER: &str = "willdeep-local";
const ENV_DIRECTORIES: &[(&str, &str)] = &[
    ("HOME", "home"),
    ("XDG_CONFIG_HOME", "config"),
    ("XDG_DATA_HOME", "data"),
    ("XDG_CACHE_HOME", "cache"),
    ("XDG_STATE_HOME", "state"),
    ("TMPDIR", "tmp"),
    ("OPENCODE_TEST_MANAGED_CONFIG_DIR", "managed"),
    ("PWD", "cwd"),
];

pub(super) struct Isolation<'a> {
    root: PathBuf,
    binary: &'a Path,
    profile: String,
    port: NonZeroU16,
    model: &'a str,
}

impl<'a> Isolation<'a> {
    pub(super) fn new(binary: &'a Path, port: NonZeroU16, model: &'a str) -> Result<Self> {
        if model.is_empty()
            || model.len() > 128
            || !model.bytes().all(|byte| {
                byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b':' | b'/')
            })
        {
            bail!("invalid OpenCode model ID (use 1–128 ASCII letters, digits, or -_.:/)");
        }
        let root = PathBuf::from("/private/tmp")
            .join(format!("willdeep-opencode-{}", uuid::Uuid::new_v4()));
        let profile = sandbox_profile(&root, binary)?;
        DirBuilder::new()
            .mode(0o700)
            .create(&root)
            .context("creating private OpenCode directory")?;
        let isolation = Self {
            root,
            binary,
            profile,
            port,
            model,
        };
        for (_, name) in ENV_DIRECTORIES {
            fs::create_dir(isolation.root.join(name))
                .context("creating isolated OpenCode environment")?;
        }
        Ok(isolation)
    }

    fn command(&self, profile: &str) -> Command {
        let mut command = Command::new(SANDBOX);
        command
            .args(["-p", profile])
            .arg(self.binary)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("LANG", "en_US.UTF-8")
            .env("OPENCODE_TEST_HOME", self.root.join("home"))
            .env("OPENCODE_PURE", "1")
            .env("OPENCODE_DISABLE_AUTOUPDATE", "1")
            .env("OPENCODE_DISABLE_MODELS_FETCH", "1")
            .env("OPENCODE_DISABLE_PROJECT_CONFIG", "1")
            .env("OPENCODE_DISABLE_CLAUDE_CODE", "1")
            .env("OPENCODE_DISABLE_EXTERNAL_SKILLS", "1")
            .env("OPENCODE_DISABLE_LSP_DOWNLOAD", "1")
            .env("OPENCODE_DISABLE_DEFAULT_PLUGINS", "1")
            .env("OPENCODE_DISABLE_FFF", "1")
            .current_dir(self.root.join("cwd"))
            .kill_on_drop(true);
        for (key, name) in ENV_DIRECTORIES {
            command.env(key, self.root.join(name));
        }
        command
    }

    pub(super) async fn verify_version(&self, deadline: Instant) -> Result<()> {
        let mut child = self
            .command(&self.profile)
            .arg("--version")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .context("starting sandboxed OpenCode version check")?;
        let (status, version) = timeout_at(deadline, async {
            let mut version = Vec::new();
            let stdout = child
                .stdout
                .take()
                .context("missing OpenCode version pipe")?;
            stdout
                .take((VERSION.len() + 2) as u64)
                .read_to_end(&mut version)
                .await?;
            Ok::<_, anyhow::Error>((child.wait().await?, version))
        })
        .await
        .context("OpenCode version check timed out")??;
        if !status.success() || version != format!("{VERSION}\n").as_bytes() {
            bail!("sandboxed OpenCode {VERSION} is required; version check failed ({status})");
        }
        Ok(())
    }

    pub(super) fn run_command(&self) -> Command {
        let mut command = self.command(&with_loopback(&self.profile, self.port));
        let config = json!({
            "permission": { "*": "deny" },
            "plugin": [],
            "mcp": {},
            "lsp": false,
            "autoupdate": false,
            "share": "disabled",
            "enabled_providers": [PROVIDER],
            "provider": {
                PROVIDER: {
                    "npm": "@ai-sdk/openai-compatible",
                    "name": "WillDeep loopback",
                    "options": {
                        "baseURL": format!("http://127.0.0.1:{}/v1", self.port),
                        "apiKey": PROVIDER
                    },
                    "models": { self.model: { "name": self.model } }
                }
            }
        });
        command
            .env("OPENCODE_CONFIG_CONTENT", config.to_string())
            .args(["run", "--pure", "--format", "json", "--model"])
            .arg(format!("{PROVIDER}/{}", self.model));
        command
    }
}

impl Drop for Isolation<'_> {
    fn drop(&mut self) {
        if let Err(err) = fs::remove_dir_all(&self.root) {
            eprintln!("could not remove private OpenCode directory: {err}");
        }
    }
}

fn with_loopback(profile: &str, port: NonZeroU16) -> String {
    // Seatbelt's IP filter uses `localhost` for loopback. The provider URL
    // uses a numeric address, so it needs neither DNS nor a wildcard rule.
    format!("{profile}\n(allow network-outbound (remote ip \"localhost:{port}\"))")
}

fn sandbox_profile(root: &Path, binary: &Path) -> Result<String> {
    fn literal(path: &Path) -> Result<String> {
        let path = path
            .to_str()
            .context("OpenCode sandbox requires UTF-8 paths")?;
        if path
            .chars()
            .any(|ch| ch.is_control() || matches!(ch, '"' | '\\'))
        {
            bail!("invalid path for the OpenCode sandbox profile");
        }
        Ok(format!("(literal \"{path}\")"))
    }
    let metadata = root
        .ancestors()
        .skip(1)
        .chain(binary.ancestors().skip(1))
        .map(literal)
        .collect::<Result<Vec<_>>>()?
        .join(" ");
    let binary = literal(binary)?;
    let root = root
        .to_str()
        .context("OpenCode sandbox requires UTF-8 paths")?;
    Ok(format!(
        r#"(version 1)
(deny default)
(allow sysctl-read)
(allow file-read-metadata {metadata} (literal "/System") (literal "/usr") (literal "/usr/bin") (literal "/usr/share") (literal "/dev"))
(allow process-exec {binary})
(allow file-read* {binary} (literal "/") (subpath "{root}")
    (subpath "/System/Library") (subpath "/usr/lib") (subpath "/usr/share/icu")
    (subpath "/usr/share/zoneinfo") (subpath "/private/var/db/timezone")
    (literal "/private/etc/localtime") (literal "/dev/null")
    (literal "/dev/random") (literal "/dev/urandom"))
(allow file-write* (subpath "{root}") (literal "/dev/null"))"#
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::os::unix::net::UnixListener;

    #[test]
    fn sandbox_only_allows_the_selected_loopback_port_and_private_files() -> Result<()> {
        let ruby = Path::new("/usr/bin/ruby");
        let allowed = TcpListener::bind("127.0.0.1:0")?;
        let denied = TcpListener::bind("127.0.0.1:0")?;
        let port = NonZeroU16::new(allowed.local_addr()?.port()).expect("bound port is nonzero");
        let probe = Isolation::new(ruby, port, "fixture")?;
        let outside = Isolation::new(ruby, port, "fixture")?;
        let canary = outside.root.join("canary");
        let unix_socket = outside.root.join("fixture.sock");
        let _unix = UnixListener::bind(&unix_socket)?;
        fs::write(&canary, "synthetic outside data")?;
        let output = std::process::Command::new(SANDBOX)
            .args(["-p", &with_loopback(&probe.profile, port)])
            .arg(ruby)
            .args([
                "--disable-gems",
                "-rsocket",
                "-e",
                r#"
                allowed, denied, canary, unix_socket = ARGV
                TCPSocket.open('127.0.0.1', allowed.to_i).close
                File.write('inside', 'synthetic inside data')
                checks = {
                  'other loopback' => -> { TCPSocket.open('127.0.0.1', denied.to_i).close },
                  # connect on UDP checks the policy without sending a packet.
                  'non-loopback same port' => -> { UDPSocket.open { |s| s.connect('192.0.2.1', allowed.to_i) } },
                  'outside Unix socket' => -> { UNIXSocket.open(unix_socket).close },
                  'outside read' => -> { File.read(canary) },
                  'outside write' => -> { File.write(canary, 'unexpected write') },
                  'child exec' => -> { Process.spawn('/usr/bin/true') },
                }
                checks.each do |name, action|
                  begin
                    action.call
                  rescue Errno::EPERM, Errno::EACCES
                    next
                  end
                  abort(name + ' unexpectedly permitted')
                end
            "#,
            ])
            .args([port.to_string(), denied.local_addr()?.port().to_string()])
            .arg(&canary)
            .arg(&unix_socket)
            .env_clear()
            .current_dir(probe.root.join("cwd"))
            .output()?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(fs::read_to_string(canary)?, "synthetic outside data");
        assert!(
            !probe.profile.contains("network-outbound"),
            "version probe must have no network rule"
        );
        let root = probe.root.clone();
        drop(probe);
        assert!(!root.exists());
        Ok(())
    }

    #[test]
    fn rejects_profile_injection_and_invalid_model_ids() {
        let binary = Path::new("/usr/bin/ruby");
        let port = NonZeroU16::MIN;
        for model in ["", "bad model", "x\n", "\u{4e2d}", &"x".repeat(129)] {
            assert!(Isolation::new(binary, port, model).is_err());
        }
        assert!(
            sandbox_profile(Path::new("/private/tmp/fixture"), Path::new("/bad\"path")).is_err()
        );
    }
}
