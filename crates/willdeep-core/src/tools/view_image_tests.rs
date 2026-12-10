use std::io::Cursor;
use std::path::{Path, PathBuf};

use base64::Engine as _;

use super::*;
use crate::types::MessageAttachment;

fn fixture(name: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "willdeep-view-image-{name}-{}",
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir_all(&path).expect("create fixture workspace");
    path
}

fn write_png(root: &Path, name: &str, width: u32, height: u32) -> Vec<u8> {
    let mut bytes = Vec::new();
    image::DynamicImage::new_rgba8(width, height)
        .write_to(&mut Cursor::new(&mut bytes), image::ImageFormat::Png)
        .expect("encode fixture png");
    std::fs::write(root.join(name), &bytes).expect("write fixture png");
    bytes
}

fn call(path: &str) -> ToolCall {
    ToolCall {
        id: "view-image".to_owned(),
        name: "view_image".to_owned(),
        arguments: serde_json::json!({ "path": path }).to_string(),
    }
}

#[tokio::test]
async fn view_image_returns_a_multimodal_attachment_with_dimensions() {
    let root = fixture("attachment");
    let bytes = write_png(&root, "shot.png", 3, 2);
    let registry = ToolRegistry::new(&root, ApprovalMode::ReadOnly).unwrap();

    let output = registry.execute(&call("shot.png")).await.unwrap();

    assert_eq!(output.attachments.len(), 1);
    match &output.attachments[0] {
        MessageAttachment::Image {
            name,
            media_type,
            data,
            width,
            height,
        } => {
            assert_eq!(name, "shot.png");
            assert_eq!(media_type, "image/png");
            assert_eq!((*width, *height), (3, 2));
            let decoded = base64::engine::general_purpose::STANDARD
                .decode(data)
                .expect("attachment data is base64");
            assert_eq!(decoded, bytes);
        }
        other => panic!("expected an image attachment, got {other:?}"),
    }
    assert!(output.text.contains("shot.png"));
    assert!(output.text.contains("image/png"));
    assert!(output.text.contains("3×2"));
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn view_image_rejects_paths_that_escape_the_workspace() {
    let root = fixture("escape");
    write_png(&root, "shot.png", 1, 1);
    let registry = ToolRegistry::new(&root, ApprovalMode::ReadOnly).unwrap();

    for path in ["../shot.png", "/etc/hostname", "nested/../../shot.png"] {
        let error = registry.execute(&call(path)).await.unwrap_err();
        assert!(
            matches!(error, ToolError::OutsideWorkspace(_)),
            "{path}: {error}"
        );
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn view_image_rejects_oversized_and_unsupported_files() {
    let root = fixture("limits");
    // 一字节之差就要在解码前拒绝，避免把超大文件整个读进内存。
    std::fs::write(root.join("huge.png"), vec![0_u8; 10 * 1024 * 1024 + 1]).unwrap();
    std::fs::write(root.join("empty.png"), b"").unwrap();
    std::fs::write(root.join("fake.png"), b"this is not an image").unwrap();
    let registry = ToolRegistry::new(&root, ApprovalMode::ReadOnly).unwrap();

    for path in ["huge.png", "empty.png", "fake.png"] {
        let error = registry.execute(&call(path)).await.unwrap_err();
        assert!(
            matches!(error, ToolError::InvalidImage(_)),
            "{path}: {error}"
        );
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn view_image_is_available_to_the_main_agent_and_read_only_children() {
    let root = fixture("policy");
    write_png(&root, "shot.png", 1, 1);
    let definitions = |registry: &ToolRegistry| {
        registry
            .definitions()
            .into_iter()
            .any(|tool| tool.name == "view_image")
    };

    let main = ToolRegistry::new(&root, ApprovalMode::ReadOnly).unwrap();
    assert!(definitions(&main), "main session keeps view_image");
    main.execute(&call("shot.png")).await.unwrap();

    let child = ToolRegistry::new(&root, ApprovalMode::ReadOnly)
        .unwrap()
        .with_delegation_read_only();
    assert!(definitions(&child), "read-only child keeps view_image");
    child.execute(&call("shot.png")).await.unwrap();

    let unknown = ToolCall {
        name: "run_command".to_owned(),
        ..call("shot.png")
    };
    assert!(matches!(
        child.execute(&unknown).await.unwrap_err(),
        ToolError::ReadOnlyPolicy(_)
    ));
    std::fs::remove_dir_all(root).unwrap();
}
