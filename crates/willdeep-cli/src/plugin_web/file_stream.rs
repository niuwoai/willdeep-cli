//! Shared single-range streaming for opened media and verified production exports.
//! Callers own path checks, authorization and optional delivery verification.
use super::*;
use std::io::{Seek, SeekFrom};
use tokio::io::AsyncReadExt;

pub(super) const CHUNK_BYTES: usize = 64 * 1024;

pub(super) fn stream(
    mut file: std::fs::File,
    bytes: u64,
    headers: &HeaderMap,
    builder: http::response::Builder,
) -> Result<Response, PluginWebError> {
    let invalid = || PluginWebError::Internal("media_stream_failed".to_owned());
    let range = match byte_range(
        headers
            .get(header::RANGE)
            .and_then(|value| value.to_str().ok()),
        bytes,
    ) {
        Some(range) => range,
        None => {
            return Ok((
                StatusCode::RANGE_NOT_SATISFIABLE,
                [(header::CONTENT_RANGE, format!("bytes */{}", bytes))],
            )
                .into_response());
        }
    };
    file.seek(SeekFrom::Start(range.0)).map_err(|_| invalid())?;
    let length = range.1 - range.0 + 1;
    let stream = futures_util::stream::try_unfold(
        (tokio::fs::File::from_std(file), length),
        |(mut file, remaining)| async move {
            if remaining == 0 {
                return Ok::<_, std::io::Error>(None);
            }
            let mut chunk = vec![0; remaining.min(CHUNK_BYTES as u64) as usize];
            let read = file.read(&mut chunk).await?;
            if read == 0 {
                return Err(std::io::Error::from(std::io::ErrorKind::UnexpectedEof));
            }
            chunk.truncate(read);
            Ok(Some((chunk, (file, remaining - read as u64))))
        },
    );
    let mut response = builder
        .status(if headers.contains_key(header::RANGE) {
            StatusCode::PARTIAL_CONTENT
        } else {
            StatusCode::OK
        })
        .header(header::CONTENT_LENGTH, length)
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff");
    if headers.contains_key(header::RANGE) {
        response = response.header(
            header::CONTENT_RANGE,
            format!("bytes {}-{}/{}", range.0, range.1, bytes),
        );
    }
    let mut response = response
        .body(Body::from_stream(stream))
        .map_err(|_| invalid())?;
    apply_sandbox_cors(&mut response, headers);
    Ok(response)
}

pub(super) fn byte_range(value: Option<&str>, bytes: u64) -> Option<(u64, u64)> {
    if bytes == 0 {
        return None;
    }
    let Some(value) = value else {
        return Some((0, bytes - 1));
    };
    let (first, last) = value.strip_prefix("bytes=")?.split_once('-')?;
    if first.is_empty() {
        let suffix = last.parse::<u64>().ok()?;
        return (suffix > 0).then(|| (bytes.saturating_sub(suffix), bytes - 1));
    }
    let first = first.parse::<u64>().ok()?;
    let last = if last.is_empty() {
        bytes - 1
    } else {
        last.parse::<u64>().ok()?.min(bytes - 1)
    };
    (first <= last && first < bytes).then_some((first, last))
}
