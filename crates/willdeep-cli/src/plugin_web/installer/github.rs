//! Fetch public GitHub ZIPs without a Git checkout, stored credentials or
//! redirects outside GitHub's release-asset delivery paths.

use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail, ensure};
use reqwest::{Client, Response, StatusCode, Url, header, redirect};

use super::MAX_ZIP_BYTES;

pub(super) const TOO_LARGE: &str = "plugin_zip_too_large";

pub(super) fn valid_url(url: &str) -> bool {
    source_url(url).is_ok()
}

pub(super) async fn download(url: &str) -> Result<Vec<u8>> {
    let url = source_url(url)?;
    // One deadline covers every redirect and the streamed archive.
    tokio::time::timeout(Duration::from_secs(90), fetch(url))
        .await
        .context("GitHub download timed out")?
}

async fn fetch(mut url: Url) -> Result<Vec<u8>> {
    let client = Client::builder()
        .https_only(true)
        .redirect(redirect::Policy::none())
        .connect_timeout(Duration::from_secs(10))
        .user_agent(concat!("WillDeep/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|_| anyhow!("could not create GitHub download client"))?;
    // latest/download -> releases/download -> signed asset. Rebuild the GET
    // each time and never include a signed URL or response body in an error.
    for _ in 0..3 {
        let response = client
            .get(url.clone())
            .send()
            .await
            .map_err(|_| anyhow!("GitHub download failed"))?;
        match response.status() {
            StatusCode::OK => return read_zip(response, MAX_ZIP_BYTES).await,
            StatusCode::MOVED_PERMANENTLY
            | StatusCode::FOUND
            | StatusCode::SEE_OTHER
            | StatusCode::TEMPORARY_REDIRECT
            | StatusCode::PERMANENT_REDIRECT => {
                let location = response
                    .headers()
                    .get(header::LOCATION)
                    .and_then(|value| value.to_str().ok())
                    .context("GitHub release redirect missing")?;
                url = release_redirect(&url, location)?;
            }
            status => bail!("GitHub download returned HTTP {}", status.as_u16()),
        }
    }
    bail!("too many GitHub redirects")
}

async fn read_zip(mut response: Response, limit: usize) -> Result<Vec<u8>> {
    ensure!(
        response.content_length().is_none_or(|n| n <= limit as u64),
        TOO_LARGE
    );
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| anyhow!("GitHub download interrupted"))?
    {
        ensure!(chunk.len() <= limit - bytes.len(), TOO_LARGE);
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

fn valid_name(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 100
        && !matches!(value, "." | "..")
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}

// Inspect the raw path *before* URL parsing can normalize away dot segments.
// Allow Unicode and encoded UTF-8 in refs and filenames, but never escaped
// separators, dots, control characters or a second layer of escapes.
fn valid_segment(value: &str) -> bool {
    if value.is_empty() || matches!(value, "." | "..") {
        return false;
    }
    let mut bytes = value.bytes();
    while let Some(b) = bytes.next() {
        if b == b'%' {
            match (bytes.next(), bytes.next()) {
                (Some(b'2'), Some(b'0' | b'B' | b'b')) => {} // spaces and '+' in asset names
                (Some(b'8'..=b'9' | b'a'..=b'f' | b'A'..=b'F'), Some(c))
                    if c.is_ascii_hexdigit() => {}
                _ => return false,
            }
        } else if b.is_ascii() && !b.is_ascii_alphanumeric() && !b"-_.+@".contains(&b) {
            return false;
        }
    }
    true
}

fn source_url(input: &str) -> Result<Url> {
    let input = input.trim();
    ensure!(input.len() <= 2048, "GitHub URL too long");
    let (host, path) = if let Some((scheme, rest)) = input.split_once("://") {
        ensure!(scheme.eq_ignore_ascii_case("https"), "HTTPS required");
        rest.split_once('/').context("missing GitHub repository")?
    } else if let Some(path) = input.strip_prefix("github.com/") {
        ("github.com", path)
    } else {
        ensure!(
            input.trim_end_matches('/').matches('/').count() == 1,
            "expected owner/repository"
        );
        ("github.com", input)
    };
    let parts = path
        .strip_suffix('/')
        .unwrap_or(path)
        .split('/')
        .collect::<Vec<_>>();
    let [owner, repo, suffix @ ..] = parts.as_slice() else {
        bail!("missing GitHub repository")
    };
    let repo = if suffix.is_empty() {
        repo.strip_suffix(".git").unwrap_or(repo)
    } else {
        repo
    };
    ensure!(
        valid_name(owner)
            && !owner.contains('.')
            && valid_name(repo)
            && suffix.iter().all(|part| valid_segment(part)),
        "invalid GitHub path"
    );
    let code = format!("https://codeload.github.com/{owner}/{repo}/zip");
    let has_zip = suffix
        .last()
        .is_some_and(|s| s.len() > 4 && s.to_ascii_lowercase().ends_with(".zip"));
    let url = match (host.to_ascii_lowercase().as_str(), suffix) {
        ("github.com" | "www.github.com", []) => format!("{code}/HEAD"),
        ("github.com" | "www.github.com", ["tree", reference @ ..]) if !reference.is_empty() => {
            format!("{code}/{}", reference.join("/"))
        }
        ("github.com" | "www.github.com", ["archive", reference @ ..]) if has_zip => {
            let mut reference = reference.join("/");
            reference.truncate(reference.len() - 4);
            ensure!(
                reference.split('/').all(valid_segment),
                "invalid GitHub ref"
            );
            format!("{code}/{reference}")
        }
        ("codeload.github.com", ["zip", reference @ ..]) if !reference.is_empty() => {
            format!("{code}/{}", reference.join("/"))
        }
        (
            "github.com" | "www.github.com",
            ["releases", "download", _, .., _] | ["releases", "latest", "download", _],
        ) if has_zip => {
            format!("https://github.com/{owner}/{repo}/{}", suffix.join("/"))
        }
        _ => bail!("expected public GitHub repository, archive or ZIP release asset"),
    };
    Ok(Url::parse(&url)?)
}

fn release_redirect(current: &Url, location: &str) -> Result<Url> {
    ensure!(
        current.host_str() == Some("github.com")
            && location.len() <= 8192
            && !location.chars().any(char::is_control)
            && !location.contains(['#', '\\']),
        "invalid GitHub release redirect"
    );
    let (host, path) = match location.strip_prefix('/') {
        Some(path) => ("github.com", path),
        None => location
            .strip_prefix("https://")
            .and_then(|s| s.split_once('/'))
            .context("expected HTTPS GitHub release redirect")?,
    };
    match host {
        "github.com" => {
            let (repo, file) = current
                .path()
                .split_once("/releases/latest/download/")
                .context("unexpected GitHub release redirect")?;
            let target = source_url(&format!("https://github.com/{path}"))?;
            ensure!(
                target.host_str() == Some("github.com")
                    && target
                        .path()
                        .starts_with(&format!("{repo}/releases/download/"))
                    && target.path().ends_with(&format!("/{file}")),
                "GitHub release redirect changed repository or asset"
            );
            Ok(target)
        }
        "release-assets.githubusercontent.com" | "objects.githubusercontent.com" => {
            // Signed query is opaque and accepted only from a release redirect.
            let asset_path = path.split('?').next().unwrap_or_default();
            let mut parts = asset_path.split('/');
            ensure!(
                parts.next() == Some("github-production-release-asset")
                    && parts
                        .next()
                        .is_some_and(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()))
                    && parts.next().is_some_and(valid_name)
                    && parts.next().is_none(),
                "invalid GitHub release asset path"
            );
            Ok(Url::parse(location)?)
        }
        _ => bail!("unexpected GitHub release host"),
    }
}

#[cfg(test)]
mod tests;
