//! 只读的多模态工具：把工作区里的一张图片交给模型直接看。
//!
//! 路径校验复用 `read_file` 的那一套：先拒绝绝对路径与 `..`，再把已有文件
//! canonicalize 一次并确认仍在工作区内，符号链接不能把读取带出工作区。
//! 格式与体积上限和 CLI 粘贴附件保持一致（10 MiB、1 亿像素），不额外放宽。

use std::io::Cursor;

use base64::Engine as _;

use super::*;
use crate::types::MessageAttachment;

/// 与 `willdeep run --attach`、TUI 粘贴附件共用的单文件上限。
const MAX_IMAGE_BYTES: usize = 10 * 1024 * 1024;
/// 解码前就拒绝的像素上限：一张 1 亿像素的图在视觉模型里既昂贵又通常无用。
const MAX_IMAGE_PIXELS: u64 = 100_000_000;

#[derive(Deserialize)]
pub(super) struct ViewImageArgs {
    path: String,
}

pub(super) fn definition() -> crate::types::ToolDefinition {
    super::definition(
        "view_image",
        "Open a workspace image (PNG, JPEG, WebP or GIF) as a multimodal tool result so you can inspect it visually. Read-only and path-checked like read_file; rejects files over 10 MiB, empty files, unsupported formats and images over 100 megapixels. The result also states the media type, pixel dimensions and byte size.",
        serde_json::json!({
            "type": "object",
            "properties": {
                "path": {"type": "string", "description": "Workspace-relative path to the image file."}
            },
            "required": ["path"], "additionalProperties": false
        }),
    )
}

impl ToolRegistry {
    pub(super) async fn view_image(&self, args: ViewImageArgs) -> Result<ToolOutput, ToolError> {
        let path = self.resolve_existing(&args.path)?;
        let metadata = tokio::fs::metadata(&path).await?;
        if !metadata.is_file() {
            return Err(ToolError::InvalidImage(format!(
                "not a regular file: {}",
                args.path
            )));
        }
        if metadata.len() == 0 {
            return Err(ToolError::InvalidImage(format!(
                "image file is empty: {}",
                args.path
            )));
        }
        if metadata.len() > MAX_IMAGE_BYTES as u64 {
            return Err(ToolError::InvalidImage(format!(
                "image is {} bytes, above the {MAX_IMAGE_BYTES}-byte limit: {}",
                metadata.len(),
                args.path
            )));
        }
        let bytes = tokio::fs::read(&path).await?;
        // 元数据与读取之间文件可以变大；以真正读到的字节为准。
        if bytes.len() > MAX_IMAGE_BYTES {
            return Err(ToolError::InvalidImage(format!(
                "image is {} bytes, above the {MAX_IMAGE_BYTES}-byte limit: {}",
                bytes.len(),
                args.path
            )));
        }
        let media_type = media_type(&bytes, &args.path)?;
        let (width, height) = dimensions(&bytes).map_err(|error| {
            ToolError::InvalidImage(format!("read image dimensions {}: {error}", args.path))
        })?;
        if width == 0
            || height == 0
            || u64::from(width).saturating_mul(u64::from(height)) > MAX_IMAGE_PIXELS
        {
            return Err(ToolError::InvalidImage(format!(
                "image dimensions are invalid or exceed {MAX_IMAGE_PIXELS} pixels: {}",
                args.path
            )));
        }
        let name = path
            .file_name()
            .and_then(|value| value.to_str())
            .unwrap_or("image")
            .to_owned();
        let attachment = MessageAttachment::Image {
            name: name.clone(),
            media_type: media_type.to_owned(),
            data: base64::engine::general_purpose::STANDARD.encode(&bytes),
            width,
            height,
        };
        Ok(ToolOutput::text(format!(
            "[image: {name} — {media_type}, {width}×{height}, {} KiB]\nThe image is attached to this tool result; inspect it directly. This is a read-only view of {}.",
            bytes.len().div_ceil(1024),
            args.path
        ))
        .with_attachments(vec![attachment]))
    }
}

fn media_type(bytes: &[u8], path: &str) -> Result<&'static str, ToolError> {
    let format = image::guess_format(bytes).map_err(|error| {
        ToolError::InvalidImage(format!("unsupported image format {path}: {error}"))
    })?;
    match format {
        image::ImageFormat::Png => Ok("image/png"),
        image::ImageFormat::Jpeg => Ok("image/jpeg"),
        image::ImageFormat::WebP => Ok("image/webp"),
        image::ImageFormat::Gif => Ok("image/gif"),
        other => Err(ToolError::InvalidImage(format!(
            "unsupported image format {other:?} for {path}; use PNG, JPEG, WebP or GIF"
        ))),
    }
}

fn dimensions(bytes: &[u8]) -> Result<(u32, u32), image::ImageError> {
    image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()?
        .into_dimensions()
}
