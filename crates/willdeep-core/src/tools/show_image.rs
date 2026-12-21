//! Deliver one or more validated image files to the active user interface.
//!
//! Separate from `view_image` (which attaches an image to the model context for
//! inspection) and `browser` (which captures PNG artifacts). `show_image` never
//! attaches pixels to model messages and never guesses terminal capabilities;
//! it validates paths, image format, size and dimensions within existing file
//! boundaries, assigns stable independent IDs, and returns a structured receipt
//! that the foreground client renders (MuseTerm right gallery or plain terminal
//! file paths).

use std::io::Cursor;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::*;

pub const MAX_DELIVERED_IMAGES: usize = 12;
const MAX_IMAGE_BYTES: usize = 10 * 1024 * 1024;
const MAX_IMAGE_PIXELS: u64 = 100_000_000;
const MAX_TITLE_CHARS: usize = 80;

#[derive(Deserialize)]
pub(super) struct ShowImageArgs {
    images: Vec<ShowImageItem>,
}

#[derive(Deserialize)]
struct ShowImageItem {
    path: String,
    #[serde(default)]
    title: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeliveredImage {
    pub id: String,
    pub title: String,
    pub path: String,
    pub media_type: String,
    pub width: u32,
    pub height: u32,
    pub bytes: u64,
    pub sha256: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShowImageReceipt {
    pub tool: String,
    pub status: String,
    pub note: String,
    pub images: Vec<DeliveredImage>,
}

pub fn extract_delivered_images(output: &str, is_error: bool) -> Option<Vec<DeliveredImage>> {
    if is_error {
        return None;
    }
    let receipt: ShowImageReceipt = serde_json::from_str(output).ok()?;
    if receipt.tool != "show_image" || receipt.status != "delivered" || receipt.images.is_empty() {
        return None;
    }
    Some(receipt.images)
}

pub(super) fn definition() -> crate::types::ToolDefinition {
    super::definition(
        "show_image",
        "Deliver one or more finished images (PNG, JPEG, WebP or GIF) to the user. In MuseTerm, thumbnails appear in the right sidebar with full-size preview; in standard terminals, titles and copyable file paths are shown. Separate from view_image (model inspection) and browser screenshot capture. Only call this when the user asked to see result images—never for internal self-checks, debug screenshots, or save-only files. Accepts workspace paths or host-generated browser artifact paths. Delivery registration does not prove the user saw the image.",
        serde_json::json!({
            "type": "object",
            "properties": {
                "images": {
                    "type": "array",
                    "minItems": 1,
                    "maxItems": MAX_DELIVERED_IMAGES,
                    "description": "Ordered list of images to present to the user (1 to 12 items).",
                    "items": {
                        "type": "object",
                        "properties": {
                            "path": {
                                "type": "string",
                                "description": "Workspace-relative path, absolute path inside the workspace, or a host-generated browser screenshot artifact path."
                            },
                            "title": {
                                "type": "string",
                                "description": "Optional short label shown alongside the image (e.g. '修改前', '修改后'). Defaults to the filename."
                            }
                        },
                        "required": ["path"],
                        "additionalProperties": false
                    }
                }
            },
            "required": ["images"],
            "additionalProperties": false
        }),
    )
}

impl ToolRegistry {
    pub(super) async fn show_image(&self, args: ShowImageArgs) -> Result<String, ToolError> {
        if args.images.is_empty() {
            return Err(ToolError::InvalidImage(
                "show_image requires at least one image".to_owned(),
            ));
        }
        if args.images.len() > MAX_DELIVERED_IMAGES {
            return Err(ToolError::InvalidImage(format!(
                "show_image accepts at most {MAX_DELIVERED_IMAGES} images per call"
            )));
        }
        let mut delivered = Vec::with_capacity(args.images.len());
        for item in args.images {
            let path = self.resolve_deliverable_image_path(&item.path)?;
            let metadata = tokio::fs::metadata(&path).await?;
            if !metadata.is_file() {
                return Err(ToolError::InvalidImage(format!(
                    "not a regular file: {}",
                    item.path
                )));
            }
            if metadata.len() == 0 {
                return Err(ToolError::InvalidImage(format!(
                    "image file is empty: {}",
                    item.path
                )));
            }
            if metadata.len() > MAX_IMAGE_BYTES as u64 {
                return Err(ToolError::InvalidImage(format!(
                    "image is {} bytes, above the {MAX_IMAGE_BYTES}-byte limit: {}",
                    metadata.len(),
                    item.path
                )));
            }
            let bytes = tokio::fs::read(&path).await?;
            if bytes.is_empty() {
                return Err(ToolError::InvalidImage(format!(
                    "image file is empty: {}",
                    item.path
                )));
            }
            if bytes.len() > MAX_IMAGE_BYTES {
                return Err(ToolError::InvalidImage(format!(
                    "image is {} bytes, above the {MAX_IMAGE_BYTES}-byte limit: {}",
                    bytes.len(),
                    item.path
                )));
            }
            let (format, media_type) = detect_format(&bytes, &item.path)?;
            let (width, height) = read_dimensions(&bytes).map_err(|error| {
                ToolError::InvalidImage(format!("corrupted image {}: {error}", item.path))
            })?;
            if width == 0
                || height == 0
                || u64::from(width).saturating_mul(u64::from(height)) > MAX_IMAGE_PIXELS
            {
                return Err(ToolError::InvalidImage(format!(
                    "image dimensions are invalid or exceed {MAX_IMAGE_PIXELS} pixels: {}",
                    item.path
                )));
            }
            // Decode to catch truncated or corrupted image payloads before delivery.
            image::load_from_memory_with_format(&bytes, format).map_err(|error| {
                ToolError::InvalidImage(format!("corrupted image {}: {error}", item.path))
            })?;
            let fallback_name = path
                .file_name()
                .and_then(|value| value.to_str())
                .unwrap_or("image");
            let title = sanitize_title(item.title.as_deref(), fallback_name);
            let sha256 = format!("sha256:{:x}", Sha256::digest(&bytes));
            delivered.push(DeliveredImage {
                id: uuid::Uuid::new_v4().to_string(),
                title,
                path: path.display().to_string(),
                media_type: media_type.to_owned(),
                width,
                height,
                bytes: bytes.len() as u64,
                sha256,
            });
        }
        let receipt = ShowImageReceipt {
            tool: "show_image".to_owned(),
            status: "delivered".to_owned(),
            note: "Image delivery registered for the active client. Displaying or writing to a terminal gallery does not confirm the user saw the image.".to_owned(),
            images: delivered,
        };
        serde_json::to_string(&receipt).map_err(|error| {
            ToolError::InvalidImage(format!("serialize show_image receipt: {error}"))
        })
    }

    fn resolve_deliverable_image_path(&self, requested: &str) -> Result<PathBuf, ToolError> {
        let trimmed = requested.trim();
        if trimmed.is_empty() || trimmed.contains('\0') {
            return Err(ToolError::OutsideWorkspace(requested.to_owned()));
        }
        let path = Path::new(trimmed);
        if path
            .components()
            .any(|component| matches!(component, Component::ParentDir))
        {
            return Err(ToolError::OutsideWorkspace(requested.to_owned()));
        }
        let candidate = if path.is_absolute() {
            path.to_path_buf()
        } else {
            self.workspace.join(path)
        };
        let canonical = candidate.canonicalize().map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                ToolError::InvalidImage(format!("image file not found: {requested}"))
            } else {
                ToolError::Io(error)
            }
        })?;
        if canonical.starts_with(&self.workspace) {
            return Ok(canonical);
        }
        if let Some(artifact_dir) = self.browser.artifact_dir()
            && let Ok(canonical_artifacts) = artifact_dir.canonicalize()
            && canonical.starts_with(&canonical_artifacts)
        {
            return Ok(canonical);
        }
        Err(ToolError::OutsideWorkspace(requested.to_owned()))
    }
}

fn detect_format(
    bytes: &[u8],
    path: &str,
) -> Result<(image::ImageFormat, &'static str), ToolError> {
    let format = image::guess_format(bytes).map_err(|error| {
        ToolError::InvalidImage(format!("unsupported or corrupted image {path}: {error}"))
    })?;
    let media_type = match format {
        image::ImageFormat::Png => "image/png",
        image::ImageFormat::Jpeg => "image/jpeg",
        image::ImageFormat::WebP => "image/webp",
        image::ImageFormat::Gif => "image/gif",
        other => {
            return Err(ToolError::InvalidImage(format!(
                "unsupported image format {other:?} for {path}; use PNG, JPEG, WebP or GIF"
            )));
        }
    };
    Ok((format, media_type))
}

fn read_dimensions(bytes: &[u8]) -> Result<(u32, u32), image::ImageError> {
    image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()?
        .into_dimensions()
}

fn sanitize_title(title: Option<&str>, fallback: &str) -> String {
    let candidate = title
        .map(|raw| {
            raw.chars()
                .filter(|ch| !ch.is_control())
                .collect::<String>()
        })
        .map(|clean| clean.trim().to_owned())
        .filter(|clean| !clean.is_empty());
    let chosen = candidate.unwrap_or_else(|| {
        fallback
            .chars()
            .filter(|ch| !ch.is_control())
            .collect::<String>()
            .trim()
            .to_owned()
    });
    let chosen = if chosen.is_empty() {
        "image".to_owned()
    } else {
        chosen
    };
    chosen.chars().take(MAX_TITLE_CHARS).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::browser::BrowserConfig;

    fn tiny_png() -> Vec<u8> {
        let mut bytes = Vec::new();
        let img = image::RgbaImage::from_pixel(2, 2, image::Rgba([255, 0, 128, 255]));
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut Cursor::new(&mut bytes), image::ImageFormat::Png)
            .unwrap();
        bytes
    }

    fn show_call(args: serde_json::Value) -> ToolCall {
        ToolCall {
            id: "call_show_image".to_owned(),
            name: "show_image".to_owned(),
            arguments: args.to_string(),
        }
    }

    #[tokio::test]
    async fn delivers_multiple_workspace_images_with_distinct_ids_and_no_model_attachments() {
        let root =
            std::env::temp_dir().join(format!("willdeep-show-image-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let before = root.join("before.png");
        let after = root.join("after.png");
        std::fs::write(&before, tiny_png()).unwrap();
        std::fs::write(&after, tiny_png()).unwrap();

        let tools = ToolRegistry::new(root.clone(), ApprovalMode::ReadOnly).unwrap();
        let out = tools
            .execute(&show_call(serde_json::json!({
                "images": [
                    {"path": "before.png", "title": "修改前"},
                    {"path": after.display().to_string(), "title": "修改后"}
                ]
            })))
            .await
            .unwrap();
        assert!(
            out.attachments.is_empty(),
            "result images must not attach to model turns"
        );
        let delivered = extract_delivered_images(&out.text, false).unwrap();
        assert_eq!(delivered.len(), 2);
        assert_eq!(delivered[0].title, "修改前");
        assert_eq!(delivered[1].title, "修改后");
        assert_ne!(delivered[0].id, delivered[1].id);
        assert_eq!(delivered[0].width, 2);
        assert_eq!(delivered[0].height, 2);
        assert_eq!(delivered[0].media_type, "image/png");
        assert_eq!(
            PathBuf::from(&delivered[0].path),
            before.canonicalize().unwrap()
        );
        assert_eq!(
            PathBuf::from(&delivered[1].path),
            after.canonicalize().unwrap()
        );

        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn allows_browser_artifact_dir_but_rejects_escape_missing_and_corrupt_files() {
        let base =
            std::env::temp_dir().join(format!("willdeep-show-bounds-{}", uuid::Uuid::new_v4()));
        let workspace = base.join("ws");
        let artifacts = base.join("artifacts");
        let outside = base.join("outside");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::create_dir_all(&artifacts).unwrap();
        std::fs::create_dir_all(&outside).unwrap();

        let shot = artifacts.join("screenshot-1.png");
        std::fs::write(&shot, tiny_png()).unwrap();
        let secret = outside.join("secret.png");
        std::fs::write(&secret, tiny_png()).unwrap();
        let corrupt = workspace.join("corrupt.png");
        let mut bad_png = tiny_png();
        bad_png.truncate(24);
        std::fs::write(&corrupt, bad_png).unwrap();

        let cfg = BrowserConfig {
            artifact_dir: Some(artifacts.clone()),
            ..BrowserConfig::default()
        };
        let tools = ToolRegistry::new(workspace.clone(), ApprovalMode::FullAccess)
            .unwrap()
            .with_browser_config(cfg)
            .unwrap();

        let ok = tools
            .execute(&show_call(serde_json::json!({
                "images": [{"path": shot.display().to_string()}]
            })))
            .await
            .unwrap();
        let delivered = extract_delivered_images(&ok.text, false).unwrap();
        assert_eq!(delivered.len(), 1);
        assert_eq!(delivered[0].title, "screenshot-1.png");

        let outside_err = tools
            .execute(&show_call(serde_json::json!({
                "images": [{"path": secret.display().to_string()}]
            })))
            .await
            .unwrap_err();
        assert!(matches!(outside_err, ToolError::OutsideWorkspace(_)));

        let missing_err = tools
            .execute(&show_call(serde_json::json!({
                "images": [{"path": "does-not-exist.png"}]
            })))
            .await
            .unwrap_err();
        assert!(
            missing_err.to_string().contains("not found"),
            "{missing_err}"
        );

        let corrupt_err = tools
            .execute(&show_call(serde_json::json!({
                "images": [{"path": "corrupt.png"}]
            })))
            .await
            .unwrap_err();
        assert!(
            matches!(corrupt_err, ToolError::InvalidImage(_)),
            "{corrupt_err}"
        );

        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn show_image_is_main_session_only_and_excluded_from_read_only_children() {
        let root =
            std::env::temp_dir().join(format!("willdeep-show-scope-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let main = ToolRegistry::new(root.clone(), ApprovalMode::ReadOnly).unwrap();
        assert!(
            main.definitions()
                .iter()
                .any(|tool| tool.name == "show_image")
        );
        let child = ToolRegistry::new(root.clone(), ApprovalMode::ReadOnly)
            .unwrap()
            .with_delegation_read_only();
        assert!(
            !child
                .definitions()
                .iter()
                .any(|tool| tool.name == "show_image")
        );
        std::fs::remove_dir_all(root).unwrap();
    }
}
