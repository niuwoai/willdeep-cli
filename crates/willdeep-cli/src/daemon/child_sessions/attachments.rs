//! Parent images travel by content-addressed reference, never as model-supplied bytes.
//!
//! A reference selects one durable message's whole attachment array in the parent
//! Session. The runtime Turn record keeps the original bytes even after image
//! fallback rewrites the Core history, so references stay resolvable while the
//! parent Turn is still running and after it completed.
use super::*;
use sha2::{Digest, Sha256};
use std::path::Path;
use willdeep_core::types::MessageAttachment;

const MAX_FORWARDED_IMAGES: usize =
    willdeep_runtime_protocol::child_session::CHILD_SESSION_ATTACHMENT_LIMIT;
/// Mirrors the control plane's per-Turn attachment budget.
const MAX_FORWARDED_ATTACHMENT_BYTES: usize = 10 * 1024 * 1024;

/// Host-resolved forwarding request persisted with an assignment. Only references
/// and Turn identities are stored here; image bytes stay in the parent Turn record.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub(in crate::daemon) struct ForwardedImages {
    pub parent_session_id: Uuid,
    /// The parent Turn that requested forwarding, preserved for operator-confirmed
    /// proposals after their originating Turn has ended.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_turn_id: Option<Uuid>,
    #[serde(default)]
    pub forward_current_turn_images: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub refs: Vec<String>,
}

impl ForwardedImages {
    fn from_parts(
        parent_session_id: Uuid,
        source_turn_id: Option<Uuid>,
        forward_current_turn_images: bool,
        refs: &[String],
    ) -> Option<Self> {
        (forward_current_turn_images || !refs.is_empty()).then(|| Self {
            parent_session_id,
            source_turn_id,
            forward_current_turn_images,
            refs: refs.to_vec(),
        })
    }

    pub(super) fn from_start(
        params: &StartChildSessionParams,
        source_turn_id: Option<Uuid>,
    ) -> Option<Self> {
        Self::from_parts(
            params.parent_session_id,
            source_turn_id.or(params.created_from_turn_id),
            params.forward_current_turn_images,
            &params.attachment_refs,
        )
    }

    pub(super) fn from_continue(
        params: &ContinueChildSessionParams,
        source_turn_id: Option<Uuid>,
    ) -> Option<Self> {
        Self::from_parts(
            params.parent_session_id,
            source_turn_id.or(params.created_from_turn_id),
            params.forward_current_turn_images,
            &params.attachment_refs,
        )
    }

    pub(super) fn is_requested(&self) -> bool {
        self.forward_current_turn_images || !self.refs.is_empty()
    }
}

/// Resolve the images this request may forward. Every reference must select a
/// message owned by `parent_session_id`; anything else is refused.
pub(super) fn resolve(
    sessions: &RuntimeSessionStore,
    spec: &ForwardedImages,
) -> Result<Vec<MessageAttachment>> {
    let mut images = Vec::new();
    if spec.forward_current_turn_images {
        let turn_id = spec
            .source_turn_id
            .context("forward_current_turn_images requires the calling parent Turn")?;
        let turn = sessions
            .get_turn(turn_id)?
            .context("calling parent Turn not found")?;
        anyhow::ensure!(
            turn.session_id == spec.parent_session_id,
            "calling parent Turn belongs to another Session"
        );
        let attachments = sessions.turn_attachments(turn_id)?.unwrap_or_default();
        append_images(&mut images, &attachments, "the calling parent Turn")?;
    }
    for reference in &spec.refs {
        let attachments = lookup_reference(sessions, spec.parent_session_id, reference)?
            .with_context(|| {
                format!("attachment reference {reference} is not available in the parent Session")
            })?;
        append_images(&mut images, &attachments, reference)?;
    }
    anyhow::ensure!(
        !images.is_empty(),
        "no image attachments were resolved for forwarding"
    );
    // The same image may appear in the calling Turn and an explicitly referenced
    // message. Keep the first occurrence so names stay stable.
    let mut seen = std::collections::BTreeSet::new();
    images.retain(|attachment| match attachment {
        MessageAttachment::Image {
            media_type, data, ..
        } => {
            let mut hasher = Sha256::new();
            hasher.update(media_type.as_bytes());
            hasher.update(data.as_bytes());
            seen.insert(format!("{:x}", hasher.finalize()))
        }
        MessageAttachment::Text { .. } => true,
    });
    anyhow::ensure!(
        images.len() <= MAX_FORWARDED_IMAGES,
        "a child assignment can forward at most {MAX_FORWARDED_IMAGES} images"
    );
    let bytes = images.iter().fold(0usize, |total, attachment| {
        let size = match attachment {
            MessageAttachment::Image {
                name,
                media_type,
                data,
                ..
            } => name
                .len()
                .saturating_add(media_type.len())
                .saturating_add(data.len()),
            MessageAttachment::Text { name, content } => name.len().saturating_add(content.len()),
        };
        total.saturating_add(size)
    });
    anyhow::ensure!(
        bytes <= MAX_FORWARDED_ATTACHMENT_BYTES,
        "forwarded images exceed 10 MiB"
    );
    Ok(images)
}

fn append_images(
    out: &mut Vec<MessageAttachment>,
    attachments: &[MessageAttachment],
    source: &str,
) -> Result<()> {
    let before = out.len();
    out.extend(
        attachments
            .iter()
            .filter(|attachment| matches!(attachment, MessageAttachment::Image { .. }))
            .cloned(),
    );
    anyhow::ensure!(
        out.len() > before,
        "attachment reference {source} contains no image"
    );
    Ok(())
}

/// Prefer the Runtime Turn record: it retains the original bytes after image
/// fallback rewrites the Core message. Core history covers imported or older
/// messages that no Turn record points at.
fn lookup_reference(
    sessions: &RuntimeSessionStore,
    parent_session_id: Uuid,
    reference: &str,
) -> Result<Option<Vec<MessageAttachment>>> {
    let mut turns = sessions.list_turns(parent_session_id)?;
    turns.sort_by_key(|turn| turn.queue_sequence);
    for turn in turns {
        let Some(attachments) = sessions.turn_attachments(turn.id)? else {
            continue;
        };
        if willdeep_core::conversation::attachment_reference(&attachments).as_deref()
            == Some(reference)
        {
            return Ok(Some(attachments));
        }
    }
    let core = sessions.core_session(parent_session_id)?;
    for message in core.messages {
        if willdeep_core::conversation::attachment_reference(&message.attachments).as_deref()
            == Some(reference)
        {
            return Ok(Some(message.attachments));
        }
    }
    Ok(None)
}

/// Resolve references against one Session for peer notes. The same ownership
/// rule as child forwarding applies: only messages of this Session qualify.
pub(in crate::daemon) fn resolve_refs(
    sessions: &RuntimeSessionStore,
    session_id: Uuid,
    refs: &[String],
) -> Result<Vec<MessageAttachment>> {
    resolve(
        sessions,
        &ForwardedImages {
            parent_session_id: session_id,
            source_turn_id: None,
            forward_current_turn_images: false,
            refs: refs.to_vec(),
        },
    )
}

/// A pending proposal keeps its source Turn's attachments after the parent Turn
/// completes. Without this marker a successful completion clears the private
/// copy, and image fallback may already have removed the bytes from Core.
pub(in crate::daemon) fn require_turn_retention(home: &Path, turn_id: Uuid) -> Result<()> {
    let directory = retention_directory(home);
    std::fs::create_dir_all(&directory)?;
    let path = directory.join(turn_id.to_string());
    let mut options = std::fs::OpenOptions::new();
    options.create(true).write(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(&path)?;
    Ok(())
}

pub(in crate::daemon) fn turn_retention_required(home: &Path, turn_id: Uuid) -> bool {
    retention_directory(home).join(turn_id.to_string()).exists()
}

pub(in crate::daemon) fn release_turn_retention(home: &Path, turn_id: Uuid) {
    // Best-effort cleanup: a missing marker means retention was already released.
    let _ = std::fs::remove_file(retention_directory(home).join(turn_id.to_string()));
}

fn retention_directory(home: &Path) -> std::path::PathBuf {
    home.join("runtime/child-image-retention")
}

/// Read-only summary for proposal cards. Resolution failures stay visible without
/// blocking the rest of the proposal list.
pub(super) fn summary(
    sessions: &RuntimeSessionStore,
    spec: Option<&ForwardedImages>,
) -> Option<serde_json::Value> {
    let spec = spec?;
    Some(match resolve(sessions, spec) {
        Ok(images) => serde_json::json!({
            "count": images.len(),
            "names": images.iter().map(|image| match image {
                MessageAttachment::Image { name, .. } => name.clone(),
                MessageAttachment::Text { name, .. } => name.clone(),
            }).collect::<Vec<_>>(),
            "error": serde_json::Value::Null,
        }),
        Err(error) => serde_json::json!({
            "count": 0,
            "names": Vec::<String>::new(),
            "error": willdeep_core::provider::safe_error_detail(&format!("{error:#}")),
        }),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(name: &str, data: &str) -> MessageAttachment {
        MessageAttachment::Image {
            name: name.into(),
            media_type: "image/png".into(),
            data: data.into(),
            width: 4,
            height: 4,
        }
    }

    #[test]
    fn only_refs_or_the_current_turn_opt_into_forwarding() {
        assert!(ForwardedImages::from_parts(Uuid::new_v4(), None, false, &[]).is_none());
        let spec = ForwardedImages::from_parts(Uuid::new_v4(), None, true, &[]).unwrap();
        assert!(spec.is_requested());
        assert!(spec.forward_current_turn_images);
    }

    #[test]
    fn append_images_rejects_text_only_sources() {
        let mut out = Vec::new();
        let text = MessageAttachment::Text {
            name: "notes.txt".into(),
            content: "hello".into(),
        };
        assert!(append_images(&mut out, &[text], "fixture").is_err());
        append_images(&mut out, &[image("shot.png", "AAAA")], "fixture").unwrap();
        assert_eq!(out.len(), 1);
    }
}
