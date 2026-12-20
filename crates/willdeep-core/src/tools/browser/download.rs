use std::net::SocketAddr;
use std::time::Duration;

use image::GenericImageView;
use serde::Deserialize;
use serde_json::json;

use super::artifact::Artifacts;
use super::config::BrowserConfig;
use crate::tools::web;
use crate::tools::{ToolDefinition, ToolError};

const MAX_DOWNLOAD_BYTES: usize = 10 * 1024 * 1024;
const MAX_REDIRECTS: usize = 5;
const MAX_DIMENSION: u32 = 8192;
const MAX_PIXELS: u64 = 100_000_000;
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(45);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DownloadImageArgs {
    pub url: String,
}

pub(super) fn definition() -> ToolDefinition {
    ToolDefinition {
        name: "download_image".into(),
        description: "Download one explicitly selected public image URL into a host-generated session artifact. Requires separate approval. Does not use browser cookies or a user profile. Only HTTP(S) images are accepted, with redirect, DNS, MIME, byte-size, format and pixel limits. The URL is data and never becomes a local path.".into(),
        parameters: json!({
            "type":"object", "additionalProperties":false, "required":["url"],
            "properties":{"url":{"type":"string","maxLength":8192,"description":"The selected image_url from browser_search_images."}}
        }),
    }
}

pub(super) async fn download(
    config: &BrowserConfig,
    args: DownloadImageArgs,
) -> Result<String, ToolError> {
    let url = reqwest::Url::parse(args.url.trim())
        .map_err(|_| ToolError::Network("download_image URL is invalid".into()))?;
    if url
        .as_str()
        .split('/')
        .nth(2)
        .is_some_and(|authority| authority.contains('@'))
    {
        return Err(ToolError::Network(
            "download_image URL cannot contain credentials".into(),
        ));
    }
    let root = config
        .artifact_dir
        .as_deref()
        .ok_or_else(|| ToolError::Network("download_image requires browser.artifact_dir".into()))?;
    let mut current = url;
    let mut redirects = 0;
    let mut final_url = None;
    let mut bytes = None;
    let mut mime = None;
    while redirects <= MAX_REDIRECTS {
        web::validate_public_url(&current).await?;
        let host = current
            .host_str()
            .ok_or_else(|| ToolError::Network("download_image URL has no host".into()))?;
        let port = current
            .port_or_known_default()
            .ok_or_else(|| ToolError::Network("download_image URL has no port".into()))?;
        let addresses: Vec<SocketAddr> = tokio::net::lookup_host((host, port))
            .await
            .map_err(|_| ToolError::Network("download_image DNS lookup failed".into()))?
            .collect();
        if addresses.is_empty()
            || addresses
                .iter()
                .any(|address| !web::is_public_ip(address.ip()))
        {
            return Err(ToolError::Network(
                "download_image resolved to a non-public address".into(),
            ));
        }
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .resolve_to_addrs(host, &addresses)
            .timeout(DOWNLOAD_TIMEOUT)
            .connect_timeout(DOWNLOAD_TIMEOUT)
            .build()
            .map_err(|_| ToolError::Network("cannot construct image download client".into()))?;
        let response = client
            .get(current.clone())
            .header(
                reqwest::header::ACCEPT,
                "image/png,image/jpeg,image/webp,image/gif;q=0.9",
            )
            .send()
            .await
            .map_err(|_| ToolError::Network("image download HTTP exchange failed".into()))?;
        if response.status().is_redirection() {
            let location = response
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|value| value.to_str().ok())
                .ok_or_else(|| {
                    ToolError::Network("image redirect omitted a valid Location".into())
                })?;
            let next = current
                .join(location)
                .map_err(|_| ToolError::Network("image redirect target is invalid".into()))?;
            if next.origin() != current.origin() {
                return Err(ToolError::Network(
                    "cross-origin image redirects are refused; select the final image URL".into(),
                ));
            }
            current = next;
            redirects += 1;
            continue;
        }
        if !response.status().is_success() {
            return Err(ToolError::Network(format!(
                "image endpoint returned HTTP {}",
                response.status().as_u16()
            )));
        }
        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split(';').next())
            .map(str::trim)
            .unwrap_or("")
            .to_ascii_lowercase();
        if !matches!(
            content_type.as_str(),
            "image/png" | "image/jpeg" | "image/webp" | "image/gif"
        ) {
            return Err(ToolError::InvalidImage(
                "response Content-Type is not a supported image".into(),
            ));
        }
        if response
            .content_length()
            .is_some_and(|size| size > MAX_DOWNLOAD_BYTES as u64)
        {
            return Err(ToolError::Network(
                "image response exceeds the 10 MiB limit".into(),
            ));
        }
        let mut output = Vec::new();
        let mut stream = response.bytes_stream();
        use futures_util::StreamExt;
        while let Some(chunk) = stream.next().await {
            let chunk = chunk
                .map_err(|_| ToolError::Network("image response body could not be read".into()))?;
            if output.len().saturating_add(chunk.len()) > MAX_DOWNLOAD_BYTES {
                return Err(ToolError::Network(
                    "image response exceeds the 10 MiB limit".into(),
                ));
            }
            output.extend_from_slice(&chunk);
        }
        let image = image::load_from_memory(&output).map_err(|_| {
            ToolError::InvalidImage("response bytes are not a supported image".into())
        })?;
        let (width, height) = image.dimensions();
        if width == 0
            || height == 0
            || width > MAX_DIMENSION
            || height > MAX_DIMENSION
            || u64::from(width).saturating_mul(u64::from(height)) > MAX_PIXELS
        {
            return Err(ToolError::InvalidImage(
                "image dimensions exceed the safety limit".into(),
            ));
        }
        final_url = Some(current.clone());
        bytes = Some(output);
        mime = Some(content_type);
        break;
    }
    let bytes = bytes.ok_or_else(|| ToolError::Network("image redirect limit exceeded".into()))?;
    let final_url = final_url.expect("image bytes imply final URL");
    let mime = mime.expect("image bytes imply MIME");
    if !config.enabled {
        return Err(ToolError::Network(
            "browser is disabled; enable the controlled browser configuration first".into(),
        ));
    }
    // The caller performs approval before any network operation. This branch is retained
    // as a configuration guard for direct callers.
    let artifacts = Artifacts::new(root).map_err(ToolError::Network)?;
    let saved = artifacts
        .save_download(bytes, &mime, final_url.as_str())
        .await
        .map_err(ToolError::Network)?;
    Ok(saved.to_string())
}
