//! Read-only postconditions for a delivery. Invoked explicitly via run_command:
//! the caller's sandbox, network approvals and check snapshot still apply.
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use willdeep_core::delivery::DeliveryCheck;

pub(crate) const HELP: &str = "Checks (one per invocation, use full commit IDs):
  commit SHA                        Local HEAD equals SHA
  push BRANCH SHA                   origin/BRANCH currently points to SHA
  pr OWNER/REPO NUMBER HEAD_SHA     Open or merged PR with this source commit
  merge OWNER/REPO NUMBER HEAD_SHA  Merged PR with this source commit
  release OWNER/REPO TAG ASSET      Published stable release with a nonempty asset
  download OWNER/REPO TAG ASSET SHA256  Stream the published asset and verify its hash
  installed VERSION                 Running WillDeep executable matches VERSION
GitHub checks use the authenticated gh CLI. Checks never create or retry a deployment.";

pub(crate) async fn run(args: &[String], cwd: Option<&Path>) -> Result<()> {
    let Some(check) = DeliveryCheck::parse(args) else {
        bail!("Invalid delivery check. {HELP}")
    };
    let deadline = if matches!(check, DeliveryCheck::Download { .. }) {
        540
    } else {
        30
    };
    tokio::time::timeout(Duration::from_secs(deadline), verify(check, cwd))
        .await
        .context("Delivery check timed out. Check the current state before retrying.")??;
    println!("verified {}", args.join(" "));
    Ok(())
}

fn process(bin: &str, args: &[&str], cwd: Option<&Path>) -> Command {
    let mut command = Command::new(bin);
    if let Some(dir) = cwd {
        command.current_dir(dir);
    }
    command
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GH_PROMPT_DISABLED", "1")
        .env("GH_PAGER", "cat")
        .kill_on_drop(true);
    command
}

// Drop raw provider diagnostics. A failed request is never a positive assertion.
async fn metadata(mut cmd: Command) -> Result<String> {
    let mut child = cmd
        .spawn()
        .context("Could not start Git or GitHub CLI for verification")?;
    let mut bytes = Vec::new();
    const LIMIT: u64 = 4 * 1024 * 1024;
    child
        .stdout
        .take()
        .context("Missing verifier stream")?
        .take(LIMIT + 1)
        .read_to_end(&mut bytes)
        .await?;
    ensure!(
        bytes.len() as u64 <= LIMIT,
        "Verification response is too large"
    );
    ensure!(
        child.wait().await?.success(),
        "Could not verify delivery. Check repository access, network and object identity."
    );
    Ok(String::from_utf8(bytes)?)
}

async fn api(path: &str, cwd: Option<&Path>) -> Result<Value> {
    let raw = metadata(process(
        "gh",
        &["api", "--hostname", "github.com", "--method", "GET", path],
        cwd,
    ))
    .await?;
    Ok(serde_json::from_str(&raw).context("Invalid GitHub response")?)
}

fn check_pr(value: &Value, repo: &str, number: u64, head: &str, require_merge: bool) -> Result<()> {
    ensure!(
        value["number"].as_u64() == Some(number)
            && value["base"]["repo"]["full_name"]
                .as_str()
                .is_some_and(|name| name.eq_ignore_ascii_case(repo))
            && value["head"]["sha"]
                .as_str()
                .is_some_and(|sha| sha.eq_ignore_ascii_case(head)),
        "PR number, base repository or head commit does not match"
    );
    let merged = value["merged"] == true
        && value["state"] == "closed"
        && value["merged_at"]
            .as_str()
            .is_some_and(|date| !date.is_empty());
    ensure!(
        merged || (!require_merge && value["state"] == "open" && value["merged"] == false),
        "PR is not in the requested state"
    );
    Ok(())
}

fn release_asset(value: &Value, tag: &str, asset: &str) -> Result<(u64, u64)> {
    ensure!(
        value["tag_name"] == tag
            && value["draft"] == false
            && value["prerelease"] == false
            && value["published_at"]
                .as_str()
                .is_some_and(|date| !date.is_empty()),
        "No published stable release for this tag"
    );
    let item = value["assets"]
        .as_array()
        .and_then(|assets| {
            assets
                .iter()
                .find(|item| item["name"] == asset && item["state"] == "uploaded")
        })
        .context("Release asset is missing or not yet uploaded")?;
    let id = item["id"]
        .as_u64()
        .filter(|n| *n > 0)
        .context("Invalid release asset ID")?;
    let size = item["size"]
        .as_u64()
        .filter(|n| *n > 0)
        .context("Empty release asset")?;
    Ok((id, size))
}

async fn digest(
    mut reader: impl tokio::io::AsyncRead + Unpin,
    size: u64,
    expected: &str,
) -> Result<()> {
    let mut hasher = Sha256::new();
    let mut received = 0u64;
    let mut buf = vec![0; 64 * 1024];
    loop {
        let n = reader.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        received += n as u64;
        ensure!(received <= size, "Release asset exceeds expected length");
        hasher.update(&buf[..n]);
    }
    ensure!(received == size, "Incomplete release download");
    ensure!(
        format!("{:x}", hasher.finalize()).eq_ignore_ascii_case(expected),
        "Release asset SHA-256 mismatch"
    );
    Ok(())
}

async fn verify(check: DeliveryCheck<'_>, cwd: Option<&Path>) -> Result<()> {
    match check {
        DeliveryCheck::Commit(sha) => {
            let actual = metadata(process(
                "git",
                &["rev-parse", "--verify", "HEAD^{commit}"],
                cwd,
            ))
            .await?;
            ensure!(
                actual.trim().eq_ignore_ascii_case(sha),
                "Local HEAD does not match the expected commit"
            );
        }
        DeliveryCheck::Push { branch, sha } => {
            let reference = format!("refs/heads/{branch}");
            let output = metadata(process(
                "git",
                &["ls-remote", "--refs", "--exit-code", "origin", &reference],
                cwd,
            ))
            .await?;
            ensure!(
                output
                    .trim_end()
                    .split_once('\t')
                    .is_some_and(|(id, r)| r == reference && id.eq_ignore_ascii_case(sha)),
                "Remote branch does not match the expected commit"
            );
        }
        DeliveryCheck::Pull {
            repo,
            number,
            head,
            merged,
        } => {
            let pr = api(&format!("repos/{repo}/pulls/{number}"), cwd).await?;
            check_pr(&pr, repo, number, head, merged)?;
        }
        DeliveryCheck::Release { repo, tag, asset }
        | DeliveryCheck::Download {
            repo, tag, asset, ..
        } => {
            let release = api(&format!("repos/{repo}/releases/tags/{tag}"), cwd).await?;
            let (id, size) = release_asset(&release, tag, asset)?;
            if let DeliveryCheck::Download { sha256, .. } = check {
                let path = format!("repos/{repo}/releases/assets/{id}");
                let mut child = process(
                    "gh",
                    &[
                        "api",
                        "--hostname",
                        "github.com",
                        "--method",
                        "GET",
                        "-H",
                        "Accept: application/octet-stream",
                        &path,
                    ],
                    cwd,
                )
                .spawn()?;
                digest(
                    child.stdout.take().context("Missing asset stream")?,
                    size,
                    sha256,
                )
                .await?;
                ensure!(child.wait().await?.success(), "Asset request failed");
            }
        }
        DeliveryCheck::Installed(version) => {
            ensure!(
                env!("CARGO_PKG_VERSION") == version,
                "Running WillDeep is version {}",
                env!("CARGO_PKG_VERSION")
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn pr_is_bound_to_the_head_and_base_and_open_is_not_merged() {
        let sha = "a".repeat(40);
        let mut pr = json!({"number":7,"base":{"repo":{"full_name":"org/repo"}},"head":{"sha":sha},"merged":false,"state":"open"});
        assert!(check_pr(&pr, "org/repo", 7, &sha, false).is_ok());
        assert!(check_pr(&pr, "org/repo", 7, &sha, true).is_err());
        pr["state"] = json!("closed");
        assert!(check_pr(&pr, "org/repo", 7, &sha, false).is_err());
        pr["merged"] = json!(true);
        pr["merged_at"] = json!("2026-12-15");
        assert!(check_pr(&pr, "org/repo", 7, &sha, true).is_ok());
        assert!(check_pr(&pr, "org/repo", 7, &"b".repeat(40), true).is_err());
        assert!(check_pr(&pr, "wrong/repo", 7, &sha, true).is_err());
    }
    #[test]
    fn stable_release_needs_the_requested_uploaded_binary() {
        let release = json!({"tag_name":"v1","draft":false,"prerelease":false,"published_at":"2026-12-15",
            "assets":[{"name":"app.zip","state":"uploaded","size":37,"id":5}]});
        assert_eq!(release_asset(&release, "v1", "app.zip").unwrap(), (5, 37));
        for path in [
            "/draft",
            "/prerelease",
            "/published_at",
            "/tag_name",
            "/assets/0/state",
            "/assets/0/size",
            "/assets/0/name",
        ] {
            let mut invalid = release.clone();
            *invalid.pointer_mut(path).unwrap() = Value::Null;
            assert!(release_asset(&invalid, "v1", "app.zip").is_err());
        }
    }
    #[tokio::test]
    async fn incomplete_or_corrupt_download_cannot_verify() {
        let expected = format!("{:x}", Sha256::digest(b"abc"));
        assert!(digest(&b"abc"[..], 3, &expected).await.is_ok());
        assert!(digest(&b"abcd"[..], 3, &expected).await.is_err());
        assert!(digest(&b"ab"[..], 3, &expected).await.is_err());
        assert!(digest(&b"abd"[..], 3, &expected).await.is_err());
    }
}
