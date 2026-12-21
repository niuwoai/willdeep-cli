use super::*;
use base64::Engine;
use ratatui::Frame;
use std::io::Write;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Target {
    Draft,
    Queued(usize),
    Sent,
    /// 聊天区里点开的单个附件，只读预览。
    Viewed,
}
pub(super) struct AttachmentPanel {
    target: Target,
    selected: usize,
    editor: Option<PromptEditor>,
    preview: bool,
    scroll: u16,
    confirm_clear: bool,
}
fn gallery_preview(bytes: Vec<u8>) -> Result<Vec<u8>, String> {
    const INLINE_PREVIEW_BYTES: usize = 192 * 1024;
    const PREVIEW_EDGE: u32 = 384;
    if bytes.len() <= INLINE_PREVIEW_BYTES {
        return Ok(bytes);
    }
    let image = super::media_ui::decode_image(&bytes)?;
    let mut preview = std::io::Cursor::new(Vec::new());
    image
        .thumbnail(PREVIEW_EDGE, PREVIEW_EDGE)
        .write_to(&mut preview, image::ImageFormat::Png)
        .map_err(|error| format!("encode gallery thumbnail: {error}"))?;
    Ok(preview.into_inner())
}

fn result_gallery_preview(bytes: Vec<u8>) -> Result<Vec<u8>, String> {
    // Result images are clicked to inspect full-size in MuseTerm, so keep crisp resolution
    // up to 1.5 MiB inline and downscale larger images to 1600px PNG (well under 8 MiB limit).
    const RESULT_INLINE_BYTES: usize = 1_536 * 1024;
    const RESULT_MAX_EDGE: u32 = 1600;
    let decoded = super::media_ui::decode_image(&bytes)?;
    if bytes.len() <= RESULT_INLINE_BYTES {
        return Ok(bytes);
    }
    let mut preview = std::io::Cursor::new(Vec::new());
    decoded
        .thumbnail(RESULT_MAX_EDGE, RESULT_MAX_EDGE)
        .write_to(&mut preview, image::ImageFormat::Png)
        .map_err(|error| format!("encode result image preview: {error}"))?;
    Ok(preview.into_inner())
}

fn is_ssh_session() -> bool {
    std::env::var_os("SSH_CONNECTION").is_some()
        || std::env::var_os("SSH_TTY").is_some()
        || std::env::var_os("SSH_CLIENT").is_some()
}

impl App {
    pub(super) fn append_draft_attachment(&mut self, item: DraftAttachment) -> bool {
        const MAX_COUNT: usize = 12;
        const MAX_BYTES: usize = 10 * 1024 * 1024;
        let size = self
            .attachments
            .iter()
            .map(|item| &item.message)
            .chain(std::iter::once(&item.message))
            .try_fold(2usize, |total, message| {
                serde_json::to_vec(message).map(|bytes| total.saturating_add(bytes.len() + 1))
            });
        if self.attachments.len() >= MAX_COUNT
            || size.as_ref().is_ok_and(|bytes| *bytes > MAX_BYTES)
        {
            self.notice = Some(
                self.language
                    .text(
                        "附件超过限制（最多 12 个、合计 10 MiB），请先删减",
                        "Attachment limit exceeded (12 files, 10 MiB total); remove some first",
                        "添付の上限（12 件・合計 10 MiB）を超えています。先に削減してください",
                    )
                    .to_owned(),
            );
            return false;
        }
        if let Err(error) = size {
            self.notice = Some(format!("Attachment serialization failed: {error}"));
            return false;
        }
        self.attachments.push(item);
        self.selected_attachment = self.attachments.len() - 1;
        self.publish_gallery();
        true
    }

    /// Tells the terminal which images the column should show (draft attachments first,
    /// followed by newest read-only result images within the 12-item cap while reserving
    /// one slot for fresh pastes).
    pub(super) fn publish_gallery(&mut self) {
        // 只有装了过滤的终端（MuseTerm / QTerm）才有图片列；别的终端一个私有序列都不写。
        if !crate::gallery::active() {
            return;
        }
        let mut out = std::io::stdout().lock();
        self.publish_gallery_to(&mut out);
    }

    pub(super) fn publish_gallery_to(&mut self, out: &mut impl Write) {
        let images = crate::gallery::merged_gallery_images(&self.attachments, &self.result_images);
        let visible_ids: HashSet<String> = images.iter().map(|img| img.id.clone()).collect();
        if let Err(error) = crate::gallery::announce_list(out, &images).and_then(|()| out.flush()) {
            self.note_gallery_preview_error(&error.to_string());
            return;
        }
        // 终端原生粘贴已经有原图。其余附件只在首次发布时补图。
        for (id, bytes) in self.pending_gallery_blobs() {
            if !visible_ids.contains(&id.to_string()) {
                continue;
            }
            let result = gallery_preview(bytes).and_then(|preview| {
                crate::gallery::announce_blob(out, &id.to_string(), &preview)
                    .and_then(|()| out.flush())
                    .map_err(|error| error.to_string())
            });
            match result {
                Ok(()) => {
                    self.gallery_blobbed.insert(id);
                }
                Err(error) => self.note_gallery_preview_error(&error),
            }
        }
        // 结果图只在首次进入可见列表时读取磁盘并发送缩略图/原图；失败不无限重试。
        for (id, path) in self.pending_result_gallery_blobs(&visible_ids) {
            let result = std::fs::read(&path)
                .map_err(|error| format!("read image {}: {error}", path.display()))
                .and_then(result_gallery_preview)
                .and_then(|preview| {
                    crate::gallery::announce_blob(out, &id.to_string(), &preview)
                        .and_then(|()| out.flush())
                        .map_err(|error| error.to_string())
                });
            match result {
                Ok(()) => {
                    self.gallery_blobbed.insert(id);
                }
                Err(error) => {
                    self.gallery_blob_failed.insert(id);
                    self.note_result_gallery_fallback(&error);
                }
            }
        }
    }

    pub(super) fn deliver_result_images(
        &mut self,
        images: Vec<willdeep_core::tools::show_image::DeliveredImage>,
    ) {
        let is_ssh = is_ssh_session();
        let gallery_active = crate::gallery::active();
        if self.record_delivered_images(images, is_ssh, gallery_active) && gallery_active {
            self.publish_gallery();
        }
    }

    pub(super) fn record_delivered_images(
        &mut self,
        images: Vec<willdeep_core::tools::show_image::DeliveredImage>,
        is_ssh: bool,
        gallery_active: bool,
    ) -> bool {
        let mut added = false;
        for image in images {
            let Ok(id) = uuid::Uuid::parse_str(&image.id) else {
                continue;
            };
            if !self.delivered_image_ids.insert(id) {
                continue;
            }
            let title = image.title.clone();
            let path_display = image.path.clone();
            let dims = format!("{}×{}", image.width, image.height);
            self.result_images.push(crate::gallery::GalleryResultImage {
                id,
                title: image.title,
                path: std::path::PathBuf::from(&image.path),
                media_type: image.media_type,
                width: image.width,
                height: image.height,
                bytes: image.bytes,
            });
            let line = if is_ssh {
                format!(
                    "{} · {title} ({dims}) — {}: {path_display}",
                    self.language.text("图片", "Image", "画像"),
                    self.language
                        .text("远端路径", "remote path", "リモートパス"),
                )
            } else if gallery_active {
                format!(
                    "{} · {title} ({dims}) — {path_display}",
                    self.language.text(
                        "图片（已发至右侧图库）",
                        "Image (sent to sidebar gallery)",
                        "画像（右ギャラリーへ送信）"
                    ),
                )
            } else {
                format!(
                    "{} · {title} ({dims}) — {path_display}",
                    self.language.text("图片", "Image", "画像"),
                )
            };
            self.append_transcript(line);
            added = true;
        }
        added
    }

    fn note_gallery_preview_error(&mut self, error: &str) {
        let hint = self
            .language
            .text(
                "右侧图片预览暂不可用。按 {key} 查看草稿附件。",
                "Sidebar image preview unavailable. Press {key} to view draft attachments.",
                "サイドバーで画像をプレビューできません。{key} で下書きの添付を確認してください。",
            )
            .replace("{key}", self.ui.attachment_shortcut.label());
        self.notice = Some(format!("{hint} ({error})"));
    }

    fn note_result_gallery_fallback(&mut self, error: &str) {
        let hint = self.language.text(
            "右侧图库预览失败，已保留聊天记录中的文件路径。",
            "Sidebar gallery preview failed; file paths remain in the transcript.",
            "サイドバープレビューに失敗しました。ファイルパスは履歴に残っています。",
        );
        self.notice = Some(format!("{hint} ({error})"));
    }

    fn pending_result_gallery_blobs(
        &self,
        visible_ids: &HashSet<String>,
    ) -> Vec<(uuid::Uuid, std::path::PathBuf)> {
        self.result_images
            .iter()
            .filter(|image| {
                visible_ids.contains(&image.id.to_string())
                    && !self.gallery_blobbed.contains(&image.id)
                    && !self.gallery_blob_failed.contains(&image.id)
            })
            .map(|image| (image.id, image.path.clone()))
            .collect()
    }

    /// 像素还没有落到终端上的草稿图片。终端已经持有的、已经回传过的都跳过。
    fn pending_gallery_blobs(&self) -> Vec<(uuid::Uuid, Vec<u8>)> {
        let mut outgoing = Vec::new();
        for attachment in &self.attachments {
            let id = attachment.id;
            if self.gallery_staged.contains(&id) || self.gallery_blobbed.contains(&id) {
                continue;
            }
            let MessageAttachment::Image { data, .. } = &attachment.message else {
                continue;
            };
            if let Ok(png) = base64::engine::general_purpose::STANDARD.decode(data) {
                outgoing.push((id, png));
            }
        }
        outgoing
    }
    /// 从聊天区点开一个文本附件，直接进入预览。
    pub(super) fn open_text_attachment(&mut self, name: String, content: String) {
        self.viewed_attachment = vec![DraftAttachment {
            id: uuid::Uuid::new_v4(),
            message: MessageAttachment::Text { name, content },
        }];
        self.attachment_panel = Some(AttachmentPanel {
            target: Target::Viewed,
            selected: 0,
            editor: None,
            preview: true,
            scroll: 0,
            confirm_clear: false,
        });
    }

    /// Handle modified K before panels that use plain K to stop tasks or reorder items.
    pub(super) fn handle_attachment_shortcut(&mut self, key: KeyEvent) -> bool {
        use crate::config::AttachmentShortcut;
        let shortcut = match (key.code, key.modifiers) {
            (KeyCode::F(3), KeyModifiers::NONE) => AttachmentShortcut::F3,
            (KeyCode::Char('k' | 'K'), KeyModifiers::CONTROL) => AttachmentShortcut::CtrlK,
            (KeyCode::Char('k' | 'K'), KeyModifiers::ALT) => AttachmentShortcut::AltK,
            (KeyCode::Char('k' | 'K'), mods)
                if mods.intersects(
                    KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER,
                ) =>
            {
                return true;
            }
            _ => return false,
        };
        if (shortcut == AttachmentShortcut::F3 || shortcut == self.ui.attachment_shortcut)
            && !self.has_open_overlay()
            && self.permission_picker.is_none()
            && self.prompt_history.is_none()
            && !(self.approval.is_some() && self.approval_view.focused)
            && !self.native_selection_mode
            && !self.selection_mode
        {
            self.open_attachments(Target::Draft);
        }
        true
    }

    pub(super) fn open_attachments(&mut self, target: Target) {
        self.attachment_panel = Some(AttachmentPanel {
            target,
            selected: 0,
            editor: None,
            preview: false,
            scroll: 0,
            confirm_clear: false,
        });
    }
    fn attachment_items(&self, target: Target) -> &[DraftAttachment] {
        match target {
            Target::Draft => &self.attachments,
            Target::Sent => &self.sent_attachments,
            Target::Viewed => &self.viewed_attachment,
            Target::Queued(index) => self
                .queued_prompts
                .get(index)
                .map(|item| item.attachments.as_slice())
                .unwrap_or_default(),
        }
    }
    fn attachment_items_mut(&mut self, target: Target) -> Option<&mut Vec<DraftAttachment>> {
        match target {
            Target::Draft => Some(&mut self.attachments),
            Target::Sent | Target::Viewed => None,
            Target::Queued(index) => self
                .queued_prompts
                .get_mut(index)
                .map(|item| &mut item.attachments),
        }
    }
    pub(super) fn attachment_paste(&mut self, text: &str) {
        if let Some(editor) = self
            .attachment_panel
            .as_mut()
            .and_then(|panel| panel.editor.as_mut())
        {
            editor.insert(text);
        }
    }
    pub(super) fn handle_attachment_key(&mut self, key: KeyEvent) -> MediaAction {
        let Some(mut panel) = self.attachment_panel.take() else {
            return MediaAction::None;
        };
        let mut action = MediaAction::None;
        panel.selected = panel
            .selected
            .min(self.attachment_items(panel.target).len().saturating_sub(1));
        if matches!(panel.target, Target::Sent | Target::Viewed) {
            if key.code == KeyCode::Char('r')
                && let Some(item) = self.sent_attachments.get(panel.selected).cloned()
            {
                let mut copy = item;
                copy.id = uuid::Uuid::new_v4();
                if self.append_draft_attachment(copy) {
                    self.notice = Some(
                        self.language
                            .text(
                                "附件已引用到草稿",
                                "Attachment copied to draft",
                                "添付を下書きに引用しました",
                            )
                            .to_owned(),
                    );
                }
            }
            if matches!(
                key.code,
                KeyCode::Char('e')
                    | KeyCode::Char('d')
                    | KeyCode::Delete
                    | KeyCode::Char('c')
                    | KeyCode::Char('k')
                    | KeyCode::Char('j')
            ) {
                self.attachment_panel = Some(panel);
                return action;
            }
        }
        if panel.confirm_clear {
            if key.code == KeyCode::Char('y')
                && let Some(items) = self.attachment_items_mut(panel.target)
            {
                items.clear();
                if panel.target == Target::Draft {
                    self.publish_gallery();
                }
            }
            panel.confirm_clear = false;
        } else if let Some(editor) = panel.editor.as_mut() {
            match key.code {
                KeyCode::Esc => panel.editor = None,
                KeyCode::Enter
                    if key
                        .modifiers
                        .intersects(KeyModifiers::SHIFT | KeyModifiers::ALT) =>
                {
                    editor.insert("\n")
                }
                KeyCode::Char('j') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    editor.insert("\n")
                }
                KeyCode::Enter => {
                    if let Some(item) = self
                        .attachment_items_mut(panel.target)
                        .and_then(|items| items.get_mut(panel.selected))
                        && let MessageAttachment::Text { content, .. } = &mut item.message
                    {
                        *content = editor.take();
                    }
                    panel.editor = None;
                }
                KeyCode::Backspace => editor.backspace(),
                KeyCode::Delete => editor.delete(),
                KeyCode::Left => editor.left(),
                KeyCode::Right => editor.right(),
                KeyCode::Home => editor.home(),
                KeyCode::End => editor.end(),
                KeyCode::Up => editor.up_visual(self.transcript_width.max(1)),
                KeyCode::Down => editor.down_visual(self.transcript_width.max(1)),
                KeyCode::Char(value)
                    if !key
                        .modifiers
                        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
                {
                    editor.insert(&value.to_string())
                }
                _ => {}
            }
        } else if panel.preview {
            match key.code {
                KeyCode::Esc => panel.preview = false,
                KeyCode::Down => panel.scroll = panel.scroll.saturating_add(1),
                KeyCode::Up => panel.scroll = panel.scroll.saturating_sub(1),
                KeyCode::PageDown => panel.scroll = panel.scroll.saturating_add(10),
                KeyCode::PageUp => panel.scroll = panel.scroll.saturating_sub(10),
                _ => {}
            }
        } else {
            match key.code {
                KeyCode::Esc => return action,
                KeyCode::Up => panel.selected = panel.selected.saturating_sub(1),
                KeyCode::Down => {
                    panel.selected = (panel.selected + 1)
                        .min(self.attachment_items(panel.target).len().saturating_sub(1))
                }
                KeyCode::Home => panel.selected = 0,
                KeyCode::End => {
                    panel.selected = self.attachment_items(panel.target).len().saturating_sub(1)
                }
                KeyCode::Delete | KeyCode::Char('d') => {
                    if let Some(items) = self.attachment_items_mut(panel.target)
                        && panel.selected < items.len()
                    {
                        items.remove(panel.selected);
                        if panel.target == Target::Draft {
                            self.publish_gallery();
                        }
                    }
                }
                KeyCode::Char('c') => panel.confirm_clear = true,
                KeyCode::Char('k') | KeyCode::Char('j') => {
                    let delta: isize = if key.code == KeyCode::Char('k') {
                        -1
                    } else {
                        1
                    };
                    if let Some(items) = self.attachment_items_mut(panel.target)
                        && let Some(next) = panel.selected.checked_add_signed(delta)
                        && next < items.len()
                    {
                        items.swap(panel.selected, next);
                        panel.selected = next;
                    }
                }
                KeyCode::Char('e') => {
                    if let Some(item) = self.attachment_items(panel.target).get(panel.selected)
                        && let MessageAttachment::Text { content, .. } = &item.message
                    {
                        panel.editor = Some(PromptEditor::with_existing_text(content.clone()));
                    }
                }
                KeyCode::Enter => {
                    if let Some(item) = self.attachment_items(panel.target).get(panel.selected) {
                        match &item.message {
                            MessageAttachment::Text { .. } => {
                                panel.preview = true;
                                panel.scroll = 0;
                            }
                            MessageAttachment::Image {
                                name,
                                media_type,
                                data,
                                ..
                            } => {
                                let label = name.clone();
                                let target = format!("data:{media_type};base64,{data}");
                                action = self.media.open_attachment(label, target);
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        self.selected_attachment = self
            .selected_attachment
            .min(self.attachments.len().saturating_sub(1));
        self.attachment_panel = Some(panel);
        action
    }
}

pub(super) fn render(frame: &mut Frame<'_>, app: &App) {
    let Some(panel) = &app.attachment_panel else {
        return;
    };
    let popup = centered_rect(
        modal_width(frame.area()),
        frame.area().height.saturating_sub(4).max(1),
        frame.area(),
    );
    let items = app.attachment_items(panel.target);
    let title = match panel.target {
        Target::Draft => app
            .language
            .text("草稿附件", "Draft attachments", "下書きの添付"),
        Target::Queued(_) => app.language.text(
            "待发消息附件",
            "Queued message attachments",
            "送信待ちの添付",
        ),
        Target::Sent => app
            .language
            .text("已发送附件", "Sent attachments", "送信済みの添付"),
        Target::Viewed => app.language.text("附件", "Attachment", "添付"),
    };
    let hint = if panel.target == Target::Sent && !panel.preview {
        app.language.text("已发送附件只读 · ↑/↓ 选择 · Enter 预览 · r 引用到草稿 · Esc 返回", "Sent attachments are read-only · ↑/↓ select · Enter preview · r copy to draft · Esc back", "送信済み・読み取り専用 · ↑/↓ 選択 · Enter 表示 · r 下書きに引用 · Esc 戻る")
    } else if panel.confirm_clear {
        app.language.text(
            "清空附件？y 确认，其它键取消",
            "Clear attachments? y confirms, any other key cancels",
            "全添付を削除？y で確認、他のキーで取消",
        )
    } else if panel.editor.is_some() {
        app.language.text(
            "Enter 保存 · Alt+Enter 换行 · Esc 取消",
            "Enter save · Alt+Enter newline · Esc cancel",
            "Enter 保存 · Alt+Enter 改行 · Esc 取消",
        )
    } else if panel.preview {
        app.language.text(
            "↑/↓ 翻阅 · Esc 返回",
            "↑/↓ scroll · Esc back",
            "↑/↓ スクロール · Esc 戻る",
        )
    } else {
        app.language.text(
            "↑/↓ 选择 · Enter 预览 · e 编辑 · d 删除 · k/j 移动 · c 清空 · Esc 返回",
            "↑/↓ select · Enter preview · e edit · d remove · k/j move · c clear · Esc back",
            "↑/↓ 選択 · Enter 表示 · e 編集 · d 削除 · k/j 移動 · c 全削除 · Esc 戻る",
        )
    };
    let lines = if let Some(editor) = &panel.editor {
        editor
            .text()
            .lines()
            .map(|text| Line::raw(terminal_safe_text(text)))
            .collect::<Vec<_>>()
    } else if panel.preview {
        items
            .get(panel.selected)
            .and_then(|item| match &item.message {
                MessageAttachment::Text { content, .. } => Some(
                    content
                        .lines()
                        .map(|text| Line::raw(terminal_safe_text(text)))
                        .collect(),
                ),
                _ => None,
            })
            .unwrap_or_default()
    } else {
        items
            .iter()
            .enumerate()
            .map(|(index, item)| {
                Line::styled(
                    format!("{} {}", index + 1, terminal_safe_text(&item.summary())),
                    Style::default().fg(if index == panel.selected {
                        Color::LightCyan
                    } else {
                        Color::Gray
                    }),
                )
            })
            .collect()
    };
    frame.render_widget(Clear, popup);
    let cursor = panel
        .editor
        .as_ref()
        .map(|editor| editor.cursor_visual(popup.width.saturating_sub(2).max(1) as usize));
    let scroll = if let Some((row, _)) = cursor {
        row.saturating_sub(popup.height.saturating_sub(3) as usize)
            .min(u16::MAX as usize) as u16
    } else if panel.preview {
        panel.scroll
    } else {
        panel
            .selected
            .saturating_sub(popup.height.saturating_sub(4) as usize) as u16
    };
    let widget = Paragraph::new(lines)
        .block(
            Block::default()
                .title(format!("{title} · {}", items.len()))
                .title_bottom(hint)
                .borders(Borders::ALL),
        )
        .scroll((scroll, 0));
    frame.render_widget(
        if panel.preview || panel.editor.is_some() {
            widget.wrap(Wrap { trim: false })
        } else {
            widget
        },
        popup,
    );
    if let Some((row, column)) = cursor {
        let row = row.saturating_sub(scroll as usize);
        if row < popup.height.saturating_sub(2) as usize {
            frame.set_cursor_position((
                popup.x + 1 + column.min(popup.width.saturating_sub(3) as usize) as u16,
                popup.y + 1 + row as u16,
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }
    fn text(content: &str) -> DraftAttachment {
        DraftAttachment {
            id: uuid::Uuid::new_v4(),
            message: MessageAttachment::Text {
                name: "same.txt".to_owned(),
                content: content.to_owned(),
            },
        }
    }
    fn image(png: &[u8]) -> DraftAttachment {
        DraftAttachment {
            id: uuid::Uuid::new_v4(),
            message: MessageAttachment::Image {
                name: "clipboard.png".to_owned(),
                media_type: "image/png".to_owned(),
                data: base64::engine::general_purpose::STANDARD.encode(png),
                width: 1,
                height: 1,
            },
        }
    }
    #[test]
    fn large_draft_image_preview_is_bounded_and_preserves_the_original() {
        let mut png = std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgb8(1978, 1328)
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        let mut png = png.into_inner();
        // PNG permits trailing bytes. Pad the fixture to the reported attachment size.
        png.resize(2_900_000, 0);
        let mut app = App::new(Vec::new(), Language::En);
        app.attachments.push(image(&png));
        let (_, original) = app.pending_gallery_blobs().pop().unwrap();
        let preview = gallery_preview(original).unwrap();
        let preview = image::load_from_memory(&preview).unwrap();
        assert_eq!((preview.width(), preview.height()), (384, 258));
        assert_eq!(app.pending_gallery_blobs()[0].1, png);
    }

    #[test]
    fn only_draft_images_the_terminal_lacks_are_sent_once() {
        let mut app = App::new(Vec::new(), Language::En);
        let from_clipboard = image(b"png");
        let clipboard_id = from_clipboard.id;
        app.attachments.push(from_clipboard);
        let blobs = app.pending_gallery_blobs();
        assert_eq!(blobs.len(), 1);
        assert_eq!(blobs[0], (clipboard_id, b"png".to_vec()));
        // 回传过一次就不再重复。
        app.gallery_blobbed.insert(clipboard_id);
        assert!(app.pending_gallery_blobs().is_empty());

        // 终端自己粘贴进来的图片它手里有像素，不回传。
        let from_terminal = image(b"png");
        let terminal_id = from_terminal.id;
        app.attachments.push(from_terminal);
        app.gallery_staged.insert(terminal_id);
        assert!(app.pending_gallery_blobs().is_empty());
    }
    #[test]
    fn shortcuts_respect_panels_selection_and_draft_contents() {
        use crate::config::AttachmentShortcut;
        let mut app = App::new(Vec::new(), Language::En);
        app.input.insert("draft");
        app.input.left();
        app.attachments = vec![text("first"), text("second")];
        let ctrl_k = KeyEvent::new(KeyCode::Char('k'), KeyModifiers::CONTROL);
        let alt_k = KeyEvent::new(KeyCode::Char('k'), KeyModifiers::ALT);
        assert!(!app.handle_attachment_shortcut(key(KeyCode::Char('k'))));
        assert!(
            !app.handle_attachment_shortcut(KeyEvent::new(
                KeyCode::Char('q'),
                KeyModifiers::CONTROL
            ))
        );
        assert!(app.handle_attachment_shortcut(ctrl_k));
        assert!(
            app.attachment_panel
                .as_ref()
                .is_some_and(|panel| panel.target == Target::Draft)
        );
        app.handle_attachment_key(key(KeyCode::Down));
        app.handle_attachment_key(key(KeyCode::Char('e')));
        app.attachment_paste("!");
        assert!(app.handle_attachment_shortcut(ctrl_k));
        let panel = app.attachment_panel.as_ref().unwrap();
        assert_eq!(panel.selected, 1);
        assert_eq!(panel.editor.as_ref().unwrap().text(), "second!");
        app.handle_attachment_key(key(KeyCode::Esc));
        app.handle_attachment_key(key(KeyCode::Esc));
        app.ui.attachment_shortcut = AttachmentShortcut::AltK;
        assert!(app.handle_attachment_shortcut(ctrl_k));
        assert!(app.attachment_panel.is_none());
        assert!(app.handle_attachment_shortcut(alt_k));
        assert!(app.attachment_panel.is_some());
        app.handle_attachment_key(key(KeyCode::Esc));
        app.open_prompt_queue();
        assert!(app.handle_attachment_shortcut(alt_k));
        assert!(app.attachment_panel.is_none() && app.prompt_queue.is_some());
        app.prompt_queue = None;
        app.selection_mode = true;
        assert!(app.handle_attachment_shortcut(alt_k));
        assert!(app.attachment_panel.is_none() && app.selection_mode);
        app.selection_mode = false;
        assert!(app.handle_attachment_shortcut(key(KeyCode::F(3))));
        assert!(app.attachment_panel.is_some());
        app.handle_attachment_key(key(KeyCode::Esc));
        app.input.insert("!");
        assert_eq!(app.input.text(), "draf!t");
        assert!(
            matches!(&app.attachments[1].message, MessageAttachment::Text { content, .. } if content == "second")
        );
    }

    #[test]
    fn attachment_shortcut_is_visible_in_both_layouts_help_and_errors() {
        use crate::config::{AttachmentShortcut, UiMode};
        let session = Session::new(PathBuf::from("."), None, "");
        let error = anyhow::Error::new(willdeep_runtime_client::ClientError::PayloadTooLarge);
        for language in [Language::ZhCn, Language::En, Language::Ja] {
            let mut app = App::new(Vec::new(), language);
            app.attachments = vec![text("one")];
            for shortcut in [
                AttachmentShortcut::CtrlK,
                AttachmentShortcut::AltK,
                AttachmentShortcut::F3,
            ] {
                app.ui.attachment_shortcut = shortcut;
                let label = shortcut.label();
                for mode in [UiMode::Full, UiMode::Compact] {
                    app.ui.mode = mode;
                    let mut terminal =
                        Terminal::new(ratatui::backend::TestBackend::new(100, 32)).unwrap();
                    draw(&mut terminal, &mut app, &SkillCatalog::default(), &session).unwrap();
                    let screen = terminal
                        .backend()
                        .buffer()
                        .content()
                        .iter()
                        .map(|cell| cell.symbol())
                        .collect::<String>();
                    assert!(screen.contains(label), "missing {label} in {mode:?}");
                }
                assert!(help_content(language, shortcut).contains(label));
                assert!(runtime_ui::submission_error(&app, &error).contains(label));
                app.note_gallery_preview_error("fixture");
                assert!(app.notice.take().unwrap().contains(label));
            }
        }
    }

    #[test]
    fn moving_and_deleting_same_named_files_preserves_identity() {
        let mut app = App::new(Vec::new(), Language::En);
        let first = text("first");
        let second = text("second");
        let first_id = first.id;
        let second_id = second.id;
        app.attachments = vec![first, second];
        app.open_attachments(Target::Draft);
        app.handle_attachment_key(key(KeyCode::Char('j')));
        assert_eq!(app.attachments[0].id, second_id);
        assert_eq!(app.attachments[1].id, first_id);
        app.handle_attachment_key(key(KeyCode::Delete));
        assert_eq!(app.attachments.len(), 1);
        assert_eq!(app.attachments[0].id, second_id);
    }
    #[test]
    fn attachment_edit_preserves_existing_bytes_and_filters_new_input() {
        let mut app = App::new(Vec::new(), Language::En);
        let original = "first\r\n\t\u{1b}[31msecond\u{1b}[0m\0";
        app.attachments = vec![text(original)];
        app.open_attachments(Target::Draft);
        app.handle_attachment_key(key(KeyCode::Char('e')));
        app.handle_attachment_key(key(KeyCode::Enter));
        assert!(matches!(
            &app.attachments[0].message,
            MessageAttachment::Text { content, .. } if content == original
        ));

        app.handle_attachment_key(key(KeyCode::Char('e')));
        app.attachment_paste("\u{1b}[32m added\u{1b}[0m");
        app.handle_attachment_key(key(KeyCode::Enter));
        assert!(matches!(
            &app.attachments[0].message,
            MessageAttachment::Text { content, .. } if content == &format!("{original} added")
        ));
    }

    #[test]
    fn queued_edit_and_cancel_keep_draft_and_parent_queue() {
        let mut app = App::new(Vec::new(), Language::En);
        app.attachments = vec![text("draft")];
        let submission_order = app.next_submission_order();
        app.queued_prompts.push_back(QueuedPrompt {
            remote: None,
            text: "queued".to_owned(),
            attachments: vec![text("original")],
            submission_order,
            transcript_row: None,
        });
        app.open_prompt_queue();
        app.open_attachments(Target::Queued(0));
        app.handle_attachment_key(key(KeyCode::Char('e')));
        app.attachment_paste(" changed");
        app.handle_attachment_key(key(KeyCode::Esc));
        assert!(
            matches!(&app.queued_prompts[0].attachments[0].message, MessageAttachment::Text { content, .. } if content == "original")
        );
        app.handle_attachment_key(key(KeyCode::Char('e')));
        app.attachment_paste(" saved");
        app.handle_attachment_key(key(KeyCode::Enter));
        assert!(
            matches!(&app.queued_prompts[0].attachments[0].message, MessageAttachment::Text { content, .. } if content == "original saved")
        );
        assert!(
            matches!(&app.attachments[0].message, MessageAttachment::Text { content, .. } if content == "draft")
        );
        app.handle_attachment_key(key(KeyCode::Esc));
        assert!(app.attachment_panel.is_none());
        assert!(app.prompt_queue.is_some());
    }
    #[test]
    fn clearing_requires_confirmation() {
        let mut app = App::new(Vec::new(), Language::En);
        app.attachments.push(text("keep"));
        app.open_attachments(Target::Draft);
        app.handle_attachment_key(key(KeyCode::Char('c')));
        app.handle_attachment_key(key(KeyCode::Esc));
        assert_eq!(app.attachments.len(), 1);
        app.handle_attachment_key(key(KeyCode::Char('c')));
        app.handle_attachment_key(key(KeyCode::Char('y')));
        assert!(app.attachments.is_empty());
    }

    fn delivered(
        id: uuid::Uuid,
        title: &str,
        path: &std::path::Path,
    ) -> willdeep_core::tools::show_image::DeliveredImage {
        willdeep_core::tools::show_image::DeliveredImage {
            id: id.to_string(),
            title: title.to_owned(),
            path: path.display().to_string(),
            media_type: "image/png".to_owned(),
            width: 4,
            height: 4,
            bytes: 128,
            sha256: "sha256:test".to_owned(),
        }
    }

    fn valid_png_bytes() -> Vec<u8> {
        let mut bytes = Vec::new();
        let img = image::RgbaImage::from_pixel(4, 4, image::Rgba([30, 120, 220, 255]));
        image::DynamicImage::ImageRgba8(img)
            .write_to(
                &mut std::io::Cursor::new(&mut bytes),
                image::ImageFormat::Png,
            )
            .unwrap();
        bytes
    }

    #[test]
    fn merged_gallery_prioritizes_drafts_reserves_paste_slot_and_preserves_results_on_draft_clear()
    {
        let mut app = App::new(Vec::new(), Language::En);
        app.attachments.push(image(b"draft-1"));
        for idx in 0..12 {
            let id = uuid::Uuid::new_v4();
            let path = std::path::PathBuf::from(format!("/tmp/result-{idx}.png"));
            app.record_delivered_images(
                vec![delivered(id, &format!("版本 {idx}"), &path)],
                false,
                true,
            );
        }
        // 1 draft + 10 newest results = 11 total (1 slot reserved for fresh paste under 12-item cap)
        let merged = crate::gallery::merged_gallery_images(&app.attachments, &app.result_images);
        assert_eq!(merged.len(), 11);
        assert!(merged[0].mutable);
        assert!(!merged[1].mutable);
        assert_eq!(merged[1].name, "版本 2");
        assert_eq!(merged[10].name, "版本 11");

        // Clearing drafts via attachment panel does not clear result images
        app.open_attachments(Target::Draft);
        app.handle_attachment_key(key(KeyCode::Char('c')));
        app.handle_attachment_key(key(KeyCode::Char('y')));
        assert!(app.attachments.is_empty());
        assert_eq!(app.result_images.len(), 12);
        let after_clear =
            crate::gallery::merged_gallery_images(&app.attachments, &app.result_images);
        assert_eq!(after_clear.len(), 11);
        assert_eq!(after_clear[0].name, "版本 1");
        assert_eq!(after_clear[10].name, "版本 11");
    }

    #[test]
    fn duplicate_delivery_events_are_deduplicated_and_ssh_labels_remote_path() {
        let mut app = App::new(Vec::new(), Language::En);
        let id = uuid::Uuid::new_v4();
        let path = std::path::PathBuf::from("/remote/work/after.png");
        assert!(app.record_delivered_images(vec![delivered(id, "修改后", &path)], true, false));
        assert!(!app.record_delivered_images(vec![delivered(id, "修改后", &path)], true, false));
        assert_eq!(app.result_images.len(), 1);
        let line = app.transcript.last().unwrap();
        assert!(line.contains("remote path"), "{line}");
        assert!(line.contains("/remote/work/after.png"), "{line}");
    }

    #[test]
    fn publish_gallery_emits_result_blobs_once_and_falls_back_cleanly_on_missing_file() {
        let dir =
            std::env::temp_dir().join(format!("willdeep-gallery-res-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let good_path = dir.join("after.png");
        let missing_path = dir.join("gone.png");
        std::fs::write(&good_path, valid_png_bytes()).unwrap();

        let mut app = App::new(Vec::new(), Language::En);
        let good_id = uuid::Uuid::new_v4();
        let missing_id = uuid::Uuid::new_v4();
        app.record_delivered_images(
            vec![
                delivered(good_id, "After", &good_path),
                delivered(missing_id, "Missing", &missing_path),
            ],
            false,
            true,
        );
        let mut out = Vec::new();
        app.publish_gallery_to(&mut out);
        let frames = String::from_utf8(out).unwrap();
        assert!(
            frames.contains(&format!("\"id\":\"{good_id}\"")),
            "{frames}"
        );
        assert!(frames.contains("\"mutable\":false"), "{frames}");
        assert!(frames.contains(&format!("blob;{good_id};0;1;")), "{frames}");
        assert!(!frames.contains(&format!("blob;{missing_id};")), "{frames}");
        assert!(app.gallery_blobbed.contains(&good_id));
        assert!(app.gallery_blob_failed.contains(&missing_id));
        assert!(
            app.notice
                .as_deref()
                .unwrap_or("")
                .contains("file paths remain")
        );

        // Second publish does not re-send the blob or retry the failed file.
        app.notice = None;
        let mut second = Vec::new();
        app.publish_gallery_to(&mut second);
        let second_frames = String::from_utf8(second).unwrap();
        assert!(!second_frames.contains("blob;"), "{second_frames}");
        assert!(app.notice.is_none());

        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn session_reset_clears_delivered_results_without_cross_session_bleed() {
        let mut app = App::new(Vec::new(), Language::En);
        let id = uuid::Uuid::new_v4();
        let path = std::path::PathBuf::from("/tmp/before.png");
        app.record_delivered_images(vec![delivered(id, "Before", &path)], false, false);
        assert_eq!(app.result_images.len(), 1);
        let fresh = willdeep_core::Session::new(
            std::path::PathBuf::from("/tmp"),
            Some("default".to_owned()),
            "system",
        );
        app.load_session(&fresh);
        assert!(app.result_images.is_empty());
        assert!(app.delivered_image_ids.is_empty());
        assert!(app.gallery_blobbed.is_empty());
        assert!(app.gallery_blob_failed.is_empty());
    }
}
