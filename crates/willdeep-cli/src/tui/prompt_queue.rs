use super::*;
use ratatui::Frame;

const QUEUE_FEEDBACK_DURATION: Duration = Duration::from_secs(3);

#[derive(Default)]
pub(super) struct QueuePanel {
    pub(super) selected: usize,
    pub(super) editor: Option<PromptEditor>,
    /// The original remote ID and expected text survive list refresh/removal.
    pub(super) remote_edit: Option<willdeep_runtime_protocol::QueuedTurnMessage>,
    pub(super) status: Option<String>,
    status_deadline: Option<Instant>,
    scroll: u16,
    hits: Vec<(Rect, KeyCode)>,
    rows: Vec<(Rect, usize)>,
}

impl QueuePanel {
    pub(super) fn set_status(&mut self, message: Option<String>) {
        self.status = message;
        self.status_deadline = None;
    }

    pub(super) fn show_feedback(&mut self, message: String, now: Instant) {
        self.status = Some(message);
        self.status_deadline = Some(now + QUEUE_FEEDBACK_DURATION);
    }
}

impl App {
    pub(super) fn queue_feedback_deadline(&self) -> Option<Instant> {
        self.prompt_queue.as_ref()?.status_deadline
    }

    pub(super) fn expire_queue_feedback(&mut self, now: Instant) {
        if self
            .queue_feedback_deadline()
            .is_some_and(|deadline| now >= deadline)
            && let Some(panel) = self.prompt_queue.as_mut()
        {
            panel.set_status(None);
        }
    }

    pub(super) fn queue_mouse_key(&mut self, mouse: MouseEvent) -> Option<KeyEvent> {
        let panel = self.prompt_queue.as_mut()?;
        match mouse.kind {
            MouseEventKind::ScrollUp => panel.scroll = panel.scroll.saturating_sub(3),
            MouseEventKind::ScrollDown => panel.scroll = panel.scroll.saturating_add(3),
            MouseEventKind::Down(MouseButton::Left) => {
                let point = (mouse.column, mouse.row).into();
                if let Some((_, code)) = panel.hits.iter().find(|(rect, _)| rect.contains(point)) {
                    return Some(KeyEvent::new(*code, KeyModifiers::NONE));
                }
                if let Some((_, selected)) =
                    panel.rows.iter().find(|(rect, _)| rect.contains(point))
                {
                    panel.selected = *selected;
                }
            }
            _ => {}
        }
        None
    }

    pub(super) fn queued_steering_ready(&self) -> bool {
        self.running
            // 压缩请求正在飞，插话进不了这次请求。等压缩结束再按普通队列处理，
            // 否则纯文本会在下一拍被送进正在压缩的那一轮。
            && !self.compression_in_progress()
            && self.prompt_queue.is_none()
            && self.attachment_panel.is_none()
            && self.queued_prompts.front().is_some_and(|item| {
                item.remote.is_none()
                    && item.attachments.is_empty()
                    && !command_catalog::is_command(&item.text)
            })
    }

    pub(super) fn queued_prompt_ready(&self) -> bool {
        !self.running
            && !self.queued_prompts.is_empty()
            && self
                .queued_prompts
                .front()
                .is_some_and(|item| item.remote.is_none())
            && self.prompt_queue.is_none()
            && self.attachment_panel.is_none()
    }

    /// 把输入框里的内容挪到一边，腾出位置敲 `/queue add`。再按一次换回来。
    /// 只在本进程内，关掉 TUI 就没了。
    pub(super) fn stash_input_for_queue(&mut self) {
        if self.input.is_empty() && self.attachments.is_empty() {
            if self.queue_draft.is_empty() && self.queue_draft_attachments.is_empty() {
                return;
            }
            self.restore_queue_draft();
            self.notice = Some(
                self.language
                    .text(
                        "已取回暂存的输入",
                        "Restored the input set aside for the queue",
                        "キュー用に取っておいた入力を戻しました",
                    )
                    .to_owned(),
            );
            return;
        }
        if !self.queue_draft.is_empty() || !self.queue_draft_attachments.is_empty() {
            self.notice = Some(
                self.language
                    .text(
                        "已经有一份暂存；先 /queue add 把它入队，或在空输入框里按 Ctrl+U 取回",
                        "Input is already set aside; /queue add it, or press Ctrl+U in an empty box to restore it",
                        "取っておいた入力があります。/queue add で追加するか、空の入力欄で Ctrl+U を押して戻してください",
                    )
                    .to_owned(),
            );
            return;
        }
        self.queue_draft = std::mem::take(&mut self.input);
        self.queue_draft_attachments = std::mem::take(&mut self.attachments);
        self.selected_attachment = 0;
        self.notice = Some(
            self.language
                .text(
                    "已暂存当前输入 · /queue add 入队 · Ctrl+U 取回",
                    "Input set aside · /queue add to queue it · Ctrl+U to restore",
                    "入力を取っておきました · /queue add で追加 · Ctrl+U で戻す",
                )
                .to_owned(),
        );
    }

    /// 把暂存的草稿放回输入框。调用方要先确认输入框是空的。
    pub(super) fn restore_queue_draft(&mut self) {
        self.input = std::mem::take(&mut self.queue_draft);
        self.attachments = std::mem::take(&mut self.queue_draft_attachments);
        self.selected_attachment = 0;
    }

    pub(super) fn next_submission_order(&mut self) -> u64 {
        let order = self.next_prompt_submission_order;
        self.next_prompt_submission_order = order.saturating_add(1);
        order
    }

    pub(super) fn queue_submitted_prompt(&mut self) {
        let text = self.take_submitted_input();
        self.append_transcript(self.queued_prompt_row(&text));
        let transcript_row = Some(self.transcript.len() - 1);
        let submission_order = self.next_submission_order();
        let attachments = std::mem::take(&mut self.attachments);
        self.attach_to_latest_user_row(
            attachments
                .iter()
                .map(|item| item.message.clone())
                .collect(),
        );
        self.queued_prompts.push_back(QueuedPrompt {
            remote: None,
            text,
            attachments,
            submission_order,
            transcript_row,
        });
        self.selected_attachment = 0;
        let waiting = if self.compression_in_progress() {
            self.language.text(
                "正在压缩上下文，已排队，压缩结束后按顺序发送",
                "Context is compressing, so this is queued and sends in order once compression finishes",
                "コンテキスト圧縮中のためキューに追加しました。完了後に順番に送信します",
            )
        } else {
            self.language.text(
                "文字自动送达，模型下一步读取；命令和附件等下一轮",
                "Text auto-delivers for the next model step; commands and attachments wait for the next turn",
                "テキストは次のモデル処理へ自動送達。コマンド・添付は次のターン待ち",
            )
        };
        self.notice = Some(format!(
            "{} · {} {}",
            waiting,
            self.queued_prompts.len(),
            self.language.text(
                "条等待 · Ctrl+Q 编辑/删除/插话",
                "waiting · Ctrl+Q edit/delete/steer",
                "件待機 · Ctrl+Q 編集/削除/送達"
            ),
        ));
    }

    /// 排队时保留原始命令；发送前才启用目标，避免改变仍在执行的轮次。
    pub(super) fn queued_prompt_execution(
        &mut self,
        prompt: &str,
        session: &mut Session,
        store: &SessionStore,
    ) -> Result<PromptExecution> {
        let Some(goal) = runtime_ui::goal_command_to_start(prompt) else {
            return Ok(prompt_execution(prompt));
        };
        let previous = session.goal.replace(goal.to_owned());
        if let Err(error) = store.save(session) {
            session.goal = previous;
            return Err(error.into());
        }
        self.goal = session.goal.clone();
        Ok(PromptExecution::Runtime(goal.to_owned()))
    }

    pub(super) fn open_prompt_queue(&mut self) {
        self.prompt_queue = Some(QueuePanel::default());
        self.command_menu_dismissed = true;
    }

    pub(super) fn finish_queue_steer(&mut self, index: usize, text: &str) {
        let submission_order = self.queued_prompts[index].submission_order;
        self.note_steering_delivered_with_order(
            text,
            self.queued_submission_time(index),
            submission_order,
        );
        self.remove_queued_prompt_row(index);
        self.queued_prompts.remove(index);
        self.close_sent_queue();
    }

    pub(super) fn close_sent_queue(&mut self) {
        self.prompt_queue = None;
        self.focus = FocusPane::Prompt;
    }

    pub(super) fn queue_activity(&self) -> Option<String> {
        let queued = self.queued_prompts.len();
        let delivered = self.deferred_steering.len();
        if queued == 0 && delivered == 0 {
            return None;
        }
        let preview = self
            .queued_prompts
            .front()
            .map(|item| item.text.as_str())
            .or_else(|| {
                self.deferred_steering
                    .first()
                    .map(|item| item.text.as_str())
            })
            .unwrap_or_default();
        let preview = terminal_safe_text(preview)
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let mut parts = Vec::new();
        let held = self
            .queued_prompts
            .iter()
            .filter(|item| item.remote.as_ref().is_some_and(|remote| remote.held))
            .count();
        if queued > held {
            parts.push(format!(
                "{} {}",
                self.language.text("待发", "Queued", "送信待ち"),
                queued - held,
            ));
        }
        if held > 0 {
            parts.push(format!(
                "{} {held}",
                self.language.text(
                    "暂缓（不会自动发送）",
                    "Held (will not auto-send)",
                    "保留中（自動送信なし）",
                )
            ));
        }
        let priority = self
            .queued_prompts
            .iter()
            .filter(|item| {
                item.remote
                    .as_ref()
                    .is_some_and(|remote| remote.priority_requested)
            })
            .count();
        if priority > 0 {
            parts.push(format!(
                "{} {priority}",
                self.language.text("优先", "Priority", "優先")
            ));
        }
        if delivered > 0 {
            parts.push(format!(
                "{} {delivered}",
                self.language.text(
                    "已送达待读取",
                    "Delivered, awaiting next step",
                    "送達済み・次のステップ待ち"
                )
            ));
        }
        if self.approval.is_some() || self.question.is_some() || !self.runtime_gates.is_empty() {
            parts.push(
                self.language
                    .text(
                        "等待审批/回答后处理",
                        "Processed after approval/answer",
                        "承認・回答後に処理",
                    )
                    .to_owned(),
            );
        }
        if self.queued_prompts.front().is_some_and(|item| {
            !item.attachments.is_empty() || command_catalog::is_command(&item.text)
        }) {
            parts.push(
                self.language
                    .text(
                        "命令/附件等待下一轮",
                        "Commands/attachments wait for next turn",
                        "コマンド・添付は次のターン待ち",
                    )
                    .to_owned(),
            );
        }
        parts.push("Ctrl+Q /queue".to_owned());
        parts.push(preview.chars().take(48).collect());
        Some(parts.join(" · "))
    }

    fn queued_transcript_index(&self, selected: usize) -> Option<usize> {
        let item = self.queued_prompts.get(selected)?;
        if item.remote.is_none() {
            return self.local_queue_record(item);
        }
        let id = item.remote.as_ref()?.id;
        self.pending_runtime_echoes
            .iter()
            .find(|echo| echo.turn_id == id)
            .and_then(|echo| echo.record)
            .filter(|&index| index < self.transcript.len())
    }

    pub(super) fn remove_queued_prompt_row(&mut self, selected: usize) {
        if let Some(index) = self.queued_transcript_index(selected) {
            self.drop_transcript_row(index);
        }
    }

    pub(super) fn queued_submission_time(&self, selected: usize) -> u64 {
        self.queued_transcript_index(selected)
            .and_then(|index| self.message_times.time_at(index))
            .unwrap_or_else(message_time::now)
    }

    /// 返回 true 时由事件循环尝试插话，只有 Runtime 接收成功才移除消息。
    pub(super) fn handle_queue_key(&mut self, key: KeyEvent) -> bool {
        let Some(mut panel) = self.prompt_queue.take() else {
            return false;
        };
        panel.selected = panel
            .selected
            .min(self.queued_prompts.len().saturating_sub(1));
        if let Some(editor) = panel.editor.as_mut() {
            match key.code {
                KeyCode::Esc => {
                    panel.editor = None;
                    panel.remote_edit = None;
                    panel.show_feedback(
                        self.language
                            .text("已取消编辑", "Edit cancelled", "編集をキャンセルしました")
                            .to_owned(),
                        Instant::now(),
                    );
                }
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
                KeyCode::Enter if panel.remote_edit.is_some() => {
                    // Remote saves are handled by runtime_queue::handle_key,
                    // including when the original disappeared from the list.
                    panel.set_status(Some(self.language.text(
                        "改写已保留，等待 Runtime 确认原消息状态",
                        "Rewrite retained; waiting for Runtime to confirm the original message",
                        "編集内容を保持しました。Runtime に元のメッセージの状態を確認します",
                    ).to_owned()));
                }
                KeyCode::Enter if !editor.is_empty() => {
                    let row_index = self.queued_transcript_index(panel.selected);
                    if let Some(item) = self.queued_prompts.get_mut(panel.selected) {
                        item.text = editor.take();
                        let new = self.queued_prompt_row(&self.queued_prompts[panel.selected].text);
                        if let Some(index) = row_index {
                            self.transcript[index] = new;
                        }
                        self.refresh_transcript_height();
                    }
                    panel.editor = None;
                    panel.show_feedback(
                        self.language
                            .text("已保存修改", "Changes saved", "変更を保存しました")
                            .to_owned(),
                        Instant::now(),
                    );
                }
                KeyCode::Backspace => editor.backspace(),
                KeyCode::Delete => editor.delete(),
                KeyCode::Left => editor.left(),
                KeyCode::Right => editor.right(),
                KeyCode::Home => editor.home(),
                KeyCode::End => editor.end(),
                KeyCode::PageDown => panel.scroll = panel.scroll.saturating_add(5),
                KeyCode::PageUp => panel.scroll = panel.scroll.saturating_sub(5),
                KeyCode::Up => editor.up_visual(self.transcript_width.max(1)),
                KeyCode::Down => editor.down_visual(self.transcript_width.max(1)),
                KeyCode::Char(character)
                    if !key
                        .modifiers
                        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
                {
                    editor.insert(&character.to_string())
                }
                _ => {}
            }
        } else {
            if matches!(
                key.code,
                KeyCode::Up | KeyCode::Down | KeyCode::Enter | KeyCode::Char('e')
            ) {
                panel.scroll = 0;
            }
            match key.code {
                KeyCode::Esc => return false,
                KeyCode::PageDown => panel.scroll = panel.scroll.saturating_add(5),
                KeyCode::PageUp => panel.scroll = panel.scroll.saturating_sub(5),
                KeyCode::Up => panel.selected = panel.selected.saturating_sub(1),
                KeyCode::Down => {
                    panel.selected =
                        (panel.selected + 1).min(self.queued_prompts.len().saturating_sub(1))
                }
                KeyCode::Char('e') | KeyCode::Enter => {
                    if let Some(item) = self.queued_prompts.get(panel.selected) {
                        let mut editor = PromptEditor::default();
                        editor.insert(&item.text);
                        panel.remote_edit = item.remote.clone();
                        panel.editor = Some(editor);
                    }
                }
                KeyCode::Char('d') | KeyCode::Delete => {
                    self.remove_queued_prompt_row(panel.selected);
                    if self.queued_prompts.remove(panel.selected).is_some() {
                        panel.show_feedback(
                            self.language
                                .text(
                                    "已从待发队列删除",
                                    "Removed from queue",
                                    "送信待ちから削除しました",
                                )
                                .to_owned(),
                            Instant::now(),
                        );
                    }
                }
                KeyCode::Char('s') if !self.queued_prompts.is_empty() => {
                    self.prompt_queue = Some(panel);
                    return true;
                }
                _ => {}
            }
        }
        panel.selected = panel
            .selected
            .min(self.queued_prompts.len().saturating_sub(1));
        self.prompt_queue = Some(panel);
        false
    }
}

fn send_now_label(app: &App) -> &'static str {
    let remote = app
        .prompt_queue
        .as_ref()
        .and_then(|panel| app.queued_prompts.get(panel.selected))
        .is_some_and(|item| item.remote.is_some());
    if !remote {
        return app.language.text("S 插话", "S Steer", "S 割り込み");
    }
    if !app.runtime_gates.is_empty() || app.approval.is_some() || app.question.is_some() {
        return app
            .language
            .text("S 优先处理", "S Prioritize", "S 優先処理");
    }
    if app.running && app.runtime_turn {
        return app.language.text(
            "S 优先发送（不中断）",
            "S Prioritize without stopping",
            "S 中断せずに優先送信",
        );
    }
    app.language
        .text("S 立即开始", "S Start now", "S 今すぐ開始")
}

fn remote_queue_status(
    language: Language,
    remote: &willdeep_runtime_protocol::QueuedTurnMessage,
) -> String {
    let mut flags = vec![if remote.held {
        language.text(
            "暂缓·不会自动发送",
            "held · will not auto-send",
            "保留中・自動送信なし",
        )
    } else {
        language.text("已接收·排队", "accepted · queued", "受信済み・順番待ち")
    }];
    if remote.delivery_uncertain {
        flags.push(language.text(
            "送达未确认·检查后再发",
            "delivery unconfirmed · check before resending",
            "送達未確認・再送信前に確認",
        ));
    }
    if remote.priority_requested {
        flags.push(language.text("优先处理", "priority requested", "優先処理を要求済み"));
    }
    if remote.independence_confirmed {
        flags.push(language.text(
            "已确认独立处理",
            "independent work confirmed",
            "独立処理を確認済み",
        ));
    }
    flags.join(" · ")
}

fn wrapped_rows(text: &str, width: usize) -> usize {
    Paragraph::new(text)
        .wrap(Wrap { trim: false })
        .line_count(width.max(1) as u16)
}

pub(super) fn render(f: &mut Frame<'_>, app: &mut App) {
    app.expire_queue_feedback(Instant::now());
    let Some(panel) = app.prompt_queue.as_ref() else {
        return;
    };
    if app.approval.is_some() || app.question.is_some() || app.mobile_qr.is_some() {
        return;
    }
    let area = f.area();
    let width = area.width.saturating_sub(4).min(100);
    let height = area.height.saturating_sub(4).min(24);
    let rect = Rect::new(
        area.x + (area.width - width) / 2,
        area.y + (area.height - height) / 2,
        width,
        height,
    );
    let footer_actions = if panel.editor.is_some() {
        vec![
            (
                KeyCode::Enter,
                app.language.text("Enter 保存", "Enter Save", "Enter 保存"),
            ),
            (
                KeyCode::Esc,
                app.language
                    .text("Esc 取消编辑", "Esc Cancel edit", "Esc 編集取消"),
            ),
        ]
    } else {
        let mut actions = Vec::new();
        if !app.queued_prompts.is_empty() {
            if app
                .queued_prompts
                .get(panel.selected)
                .is_some_and(|prompt| prompt.remote.is_some())
            {
                actions.push((
                    KeyCode::Char('i'),
                    app.language
                        .text("I 独立处理", "I Independent", "I 独立処理"),
                ));
            }
            actions.extend([
                (KeyCode::Char('s'), send_now_label(app)),
                (
                    KeyCode::Char('e'),
                    app.language.text("E 编辑", "E Edit", "E 編集"),
                ),
                (
                    KeyCode::Char('a'),
                    app.language.text("A 附件", "A Attachments", "A 添付"),
                ),
                (
                    KeyCode::Delete,
                    app.language.text("D 删除", "D Delete", "D 削除"),
                ),
            ]);
        }
        actions.push((
            KeyCode::Esc,
            app.language.text("Esc 关闭", "Esc Close", "Esc 閉じる"),
        ));
        actions
    };
    let mut footer_hits = Vec::new();
    let mut footer_labels = Vec::new();
    let available = width.saturating_sub(2);
    let (mut x, mut row) = (0u16, 0u16);
    for (code, label) in footer_actions {
        let label = format!("[{label}]");
        let length = (UnicodeWidthStr::width(label.as_str()) as u16).min(available);
        if x > 0 && x + length > available {
            x = 0;
            row += 1;
        }
        footer_labels.push((x, row, length, label, code));
        footer_hits.push((Rect::new(x, row, length, 1), code));
        x += length + 2;
    }
    let footer_height = (row + 1).min(height.saturating_sub(3));
    let footer_y = rect.bottom().saturating_sub(1 + footer_height);
    let mut list_rows = Vec::new();
    let mut lines = vec![
        app.language
            .text(
                "↑/↓ 或鼠标点击选择消息；底部操作可点击",
                "↑/↓ or click to select; click an action below",
                "↑/↓ またはクリックで選択。下の操作をクリック",
            )
            .to_owned(),
        if app.queued_prompts.iter().any(|item| item.remote.is_some()) {
            app.language.text("Runtime 队列与其他端同步；打开面板不会暂停执行。", "Runtime queue is synced across clients; opening this panel does not pause execution.", "Runtime キューは端末間で同期。パネルを開いても実行は停止しません。").to_owned()
        } else {
            app.language
                .text(
                    "管理期间暂停自动发送；关闭后按顺序发送。",
                    "Auto-send paused while managing; resumes in order on close.",
                    "管理中は自動送信を停止。閉じると順番に送信。",
                )
                .to_owned()
        },
    ];
    if app.queued_prompts.iter().any(|item| item.remote.is_some())
        && (!app.runtime_gates.is_empty() || app.approval.is_some() || app.question.is_some())
    {
        lines.push(app.language.text(
            "S 只调整优先级，不代替审批或回答；原请求仍等待处理。",
            "S changes priority without approving or answering; the original request remains pending.",
            "S は優先度のみ変更し、承認や回答はしません。元のリクエストは保留のままです。",
        ).to_owned());
    }
    if let Some(editor) = &panel.editor {
        lines.push(
            app.language
                .text(
                    "编辑：Enter 保存 · Alt+Enter 换行 · Esc 取消（附件保留）",
                    "Edit: Enter saves · Alt+Enter newline · Esc cancels (attachments kept)",
                    "編集：Enter 保存 · Alt+Enter 改行 · Esc 取消（添付を保持）",
                )
                .to_owned(),
        );
        lines.push(terminal_safe_text(editor.text()));
    } else {
        if app.queued_prompts.is_empty() {
            lines.push(
                app.language
                    .text(
                        "没有待发消息",
                        "No queued messages",
                        "送信待ちメッセージなし",
                    )
                    .to_owned(),
            );
        }
        let visible = usize::from(height.saturating_sub(8)).max(1);
        let offset = panel.selected.saturating_sub(visible.saturating_sub(1));
        for (index, item) in app
            .queued_prompts
            .iter()
            .enumerate()
            .skip(offset)
            .take(visible)
        {
            let text = terminal_safe_text(&item.text)
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            let start = lines
                .iter()
                .map(|line| wrapped_rows(line, available.max(1) as usize))
                .sum::<usize>();
            let age = app
                .queued_transcript_index(index)
                .and_then(|row| app.message_times.time_at(row))
                .map(|sent| {
                    format!(
                        " · {}",
                        message_time::relative_time(sent, message_time::now(), app.language)
                    )
                })
                .unwrap_or_default();
            let prefix = format!(
                "{} {}. [{} {}] ",
                if index == panel.selected { "▶" } else { " " },
                index + 1,
                item.remote
                    .as_ref()
                    .map(|item| item.image_count + item.text_attachment_count)
                    .unwrap_or(item.attachments.len()),
                app.language.text("附件", "attachments", "添付"),
            );
            let capacity = usize::from(available).saturating_sub(
                UnicodeWidthStr::width(prefix.as_str()) + UnicodeWidthStr::width(age.as_str()),
            );
            let mut used = 0;
            let preview: String = text
                .chars()
                .take_while(|ch| {
                    used += UnicodeWidthChar::width(*ch).unwrap_or_default();
                    used <= capacity
                })
                .collect();
            let state = item
                .remote
                .as_ref()
                .map(|remote| remote_queue_status(app.language, remote))
                .unwrap_or_default();
            let state = if state.is_empty() {
                state
            } else {
                format!("\n  {state}")
            };
            lines.push(format!("{prefix}{preview}{age}{state}"));
            let count = wrapped_rows(lines.last().unwrap(), available.max(1) as usize);
            list_rows.push((start, count, index));
        }
        if let Some(item) = app.queued_prompts.get(panel.selected) {
            lines.push(format!(
                "\n{}\n{}",
                app.language.text(
                    "所选消息全文 · Enter 编辑 · A 查看附件",
                    "Selected message · Enter edits · A opens attachments",
                    "選択メッセージ · Enter 編集 · A 添付"
                ),
                terminal_safe_text(&item.text)
            ));
        }
        for message in &app.deferred_steering {
            lines.push(format!(
                "{}: {} · {}",
                app.language.text(
                    "已送达，不可撤回",
                    "Delivered, cannot recall",
                    "送達済み・取消不可"
                ),
                terminal_safe_text(&message.text),
                message_time::relative_time(message.sent_at, message_time::now(), app.language)
            ));
        }
    }
    if let Some(status) = &panel.status {
        lines.insert(0, terminal_safe_text(status));
        let shift = wrapped_rows(&terminal_safe_text(status), available.max(1) as usize);
        for (start, _, _) in &mut list_rows {
            *start += shift;
        }
    }
    let inner_width = width.saturating_sub(2).max(1) as usize;
    let inner_height = height.saturating_sub(2 + footer_height) as usize;
    let paragraph = Paragraph::new(lines.join("\n")).wrap(Wrap { trim: false });
    let max_scroll = paragraph
        .line_count(inner_width as u16)
        .saturating_sub(inner_height);
    let mut scroll = (panel.scroll as usize).min(max_scroll);
    let cursor = panel.editor.as_ref().map(|editor| {
        let (row, column) = editor.cursor_visual(inner_width);
        let prefix_rows: usize = lines
            .iter()
            .take(lines.len().saturating_sub(1))
            .map(|line| wrapped_rows(line, inner_width))
            .sum();
        (row + prefix_rows, column)
    });
    if let Some((row, _)) = cursor {
        scroll = scroll.min(row).max((row + 1).saturating_sub(inner_height));
    }
    f.render_widget(Clear, rect);
    f.render_widget(
        Block::default()
            .title(format!(
                "{} · {}/{} · PgUp/PgDn",
                app.language.text("待发消息", "Queued messages", "送信待ち"),
                if app.queued_prompts.is_empty() {
                    0
                } else {
                    panel.selected.min(app.queued_prompts.len() - 1) + 1
                },
                app.queued_prompts.len()
            ))
            .borders(Borders::ALL)
            .border_style(Style::default().fg(Color::Cyan)),
        rect,
    );
    let content = Rect::new(rect.x + 1, rect.y + 1, available, inner_height as u16);
    f.render_widget(
        paragraph.scroll((scroll.min(u16::MAX as usize) as u16, 0)),
        content,
    );
    for (x, row, length, label, code) in footer_labels {
        if row < footer_height {
            let button = Rect::new(rect.x + 1 + x, footer_y + row, length, 1);
            let style = queue_button_style(code);
            f.render_widget(Paragraph::new(label).style(style), button);
        }
    }
    let rows = list_rows
        .into_iter()
        .filter_map(|(start, count, index)| {
            let top = start.max(scroll);
            let bottom = (start + count).min(scroll + inner_height);
            (bottom > top).then(|| {
                (
                    Rect::new(
                        content.x,
                        content.y + (top - scroll) as u16,
                        content.width,
                        (bottom - top) as u16,
                    ),
                    index,
                )
            })
        })
        .collect();
    let panel = app.prompt_queue.as_mut().unwrap();
    panel.rows = rows;
    panel.hits = footer_hits
        .into_iter()
        .filter_map(|(mut hit, code)| {
            if hit.y >= footer_height {
                return None;
            }
            hit.x += rect.x + 1;
            hit.y += footer_y;
            Some((hit, code))
        })
        .collect();
    if let Some((row, column)) = cursor {
        let row = row.saturating_sub(scroll);
        if row < inner_height {
            f.set_cursor_position((
                rect.x + 1 + column.min(width.saturating_sub(3) as usize) as u16,
                rect.y + 1 + row as u16,
            ));
        }
    }
}

fn queue_button_style(code: KeyCode) -> Style {
    let (foreground, background) = match code {
        KeyCode::Char('s') | KeyCode::Enter => (Color::Black, Color::Cyan),
        KeyCode::Delete => (Color::LightRed, Color::DarkGray),
        _ => (Color::White, Color::DarkGray),
    };
    Style::default()
        .fg(foreground)
        .bg(background)
        .add_modifier(Modifier::BOLD)
}

#[cfg(test)]
#[path = "prompt_queue_delivery_tests.rs"]
mod delivery_tests;

#[cfg(test)]
mod tests {
    use super::*;

    fn paint_queue(app: &mut App, width: u16, height: u16) {
        let mut terminal =
            Terminal::new(ratatui::backend::TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| render(frame, app)).unwrap();
    }

    fn click(x: u16, y: u16) -> MouseEvent {
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: x,
            row: y,
            modifiers: KeyModifiers::NONE,
        }
    }

    fn click_action(app: &mut App, code: KeyCode) -> KeyEvent {
        let rect = app
            .prompt_queue
            .as_ref()
            .unwrap()
            .hits
            .iter()
            .find(|(_, key)| *key == code)
            .unwrap()
            .0;
        app.queue_mouse_key(click(rect.x, rect.y)).unwrap()
    }

    #[test]
    fn mouse_selects_message_and_footer_dispatches_existing_actions() {
        let mut app = queued_app();
        paint_queue(&mut app, 100, 30);
        let row = app
            .prompt_queue
            .as_ref()
            .unwrap()
            .rows
            .iter()
            .find(|(_, index)| *index == 1)
            .unwrap()
            .0;
        assert!(app.queue_mouse_key(click(row.x, row.y)).is_none());
        assert_eq!(app.prompt_queue.as_ref().unwrap().selected, 1);
        let key = click_action(&mut app, KeyCode::Char('s'));
        assert!(app.handle_queue_key(key));
        assert_eq!(
            app.queued_prompts.len(),
            3,
            "sending must await actual delivery"
        );
        let key = click_action(&mut app, KeyCode::Delete);
        app.handle_queue_key(key);
        assert_eq!(
            app.queued_prompts
                .iter()
                .map(|p| p.text.as_str())
                .collect::<Vec<_>>(),
            ["first", "first"]
        );
        assert!(!app.transcript.iter().any(|line| line.contains("second")));
    }

    #[test]
    fn acknowledged_mouse_steer_closes_panel_and_preserves_draft_and_remaining_order() {
        let mut app = queued_app();
        app.focus = FocusPane::Chat;
        app.input.insert("unfinished draft");
        app.prompt_queue.as_mut().unwrap().selected = 1;
        paint_queue(&mut app, 100, 30);
        let key = click_action(&mut app, KeyCode::Char('s'));
        assert!(app.handle_queue_key(key));
        assert!(app.prompt_queue.is_some(), "still waiting for delivery");
        app.finish_queue_steer(1, "second");
        assert!(app.prompt_queue.is_none());
        assert!(app.focus == FocusPane::Prompt);
        assert_eq!(app.input.text(), "unfinished draft");
        assert_eq!(
            app.queued_prompts
                .iter()
                .map(|p| p.submission_order)
                .collect::<Vec<_>>(),
            [0, 2]
        );
        assert_eq!(app.deferred_steering.len(), 1);
    }

    #[test]
    fn footer_wraps_with_inert_gaps_and_never_overlaps_scrolled_content() {
        for width in [32, 60, 100] {
            let mut app = queued_app();
            app.prompt_queue.as_mut().unwrap().scroll = 3;
            paint_queue(&mut app, width, 24);
            let panel = app.prompt_queue.as_ref().unwrap();
            assert_eq!(panel.hits.len(), 5);
            let top = panel.hits.iter().map(|(rect, _)| rect.y).min().unwrap();
            assert!(panel.rows.iter().all(|(rect, _)| rect.bottom() <= top));
            for (rect, _) in &panel.hits {
                assert_eq!(rect.height, 1);
                assert!(rect.right() < width && rect.bottom() < 24);
            }
            let first = panel.hits[0].0;
            assert!(app.queue_mouse_key(click(first.right(), first.y)).is_none());
        }
    }

    #[test]
    fn localized_buttons_paint_only_their_clickable_cells() {
        for language in [Language::ZhCn, Language::En, Language::Ja] {
            for width in [32, 60, 100] {
                let mut app = queued_app();
                app.language = language;
                let mut terminal =
                    Terminal::new(ratatui::backend::TestBackend::new(width, 24)).unwrap();
                terminal.draw(|frame| render(frame, &mut app)).unwrap();
                let panel = app.prompt_queue.as_ref().unwrap();
                let buffer = terminal.backend().buffer();
                for (rect, _) in &panel.hits {
                    let mut x = rect.x;
                    while x < rect.right() {
                        let cell = &buffer[(x, rect.y)];
                        assert_ne!(
                            cell.bg,
                            Color::Reset,
                            "{language:?}, width={width}, rect={rect:?}, x={x}, symbol={:?}",
                            cell.symbol()
                        );
                        // A terminal paints a wide glyph and its background
                        // from its first cell; TestBackend skips continuation cells.
                        x += UnicodeWidthStr::width(cell.symbol()).max(1) as u16;
                    }
                    if rect.right() < width - 1 {
                        assert_eq!(
                            buffer[(rect.right(), rect.y)].bg,
                            Color::Reset,
                            "gap must not look clickable"
                        );
                    }
                }
                let key = click_action(&mut app, KeyCode::Char('s'));
                assert!(app.handle_queue_key(key));
                assert_eq!(
                    app.queued_prompts.len(),
                    3,
                    "click must still await delivery"
                );
            }
        }
    }

    #[test]
    fn delete_feedback_expires_without_closing_the_queue_or_sending_another_message() {
        let mut app = queued_app();
        app.handle_queue_key(KeyEvent::new(KeyCode::Delete, KeyModifiers::NONE));
        assert_eq!(app.queued_prompts.len(), 2);
        assert!(app.prompt_queue.as_ref().unwrap().status.is_some());
        let deadline = app.queue_feedback_deadline().unwrap();
        app.expire_queue_feedback(deadline - Duration::from_millis(1));
        assert!(app.prompt_queue.as_ref().unwrap().status.is_some());
        app.expire_queue_feedback(deadline);
        assert!(app.prompt_queue.as_ref().unwrap().status.is_none());
        assert!(app.queue_feedback_deadline().is_none());
        assert_eq!(app.queued_prompts.len(), 2);
        assert!(
            !app.queued_prompt_ready(),
            "the panel keeps automatic dispatch paused"
        );
    }

    #[test]
    fn feedback_restarts_its_timer_and_never_expires_a_later_error() {
        let mut app = queued_app();
        let now = Instant::now();
        app.prompt_queue
            .as_mut()
            .unwrap()
            .show_feedback("sent".into(), now);
        assert_eq!(
            app.queue_feedback_deadline(),
            Some(now + Duration::from_secs(3))
        );
        app.prompt_queue
            .as_mut()
            .unwrap()
            .show_feedback("deleted".into(), now + Duration::from_secs(2));
        app.expire_queue_feedback(now + Duration::from_secs(3));
        assert_eq!(
            app.prompt_queue.as_ref().unwrap().status.as_deref(),
            Some("deleted")
        );
        app.prompt_queue
            .as_mut()
            .unwrap()
            .set_status(Some("message retained after failure".into()));
        app.expire_queue_feedback(now + Duration::from_secs(30));
        assert_eq!(
            app.prompt_queue.as_ref().unwrap().status.as_deref(),
            Some("message retained after failure")
        );
        assert!(app.queue_feedback_deadline().is_none());
    }

    #[test]
    fn mouse_editor_cancel_keeps_original_and_save_updates_selected_only() {
        let mut app = queued_app();
        paint_queue(&mut app, 60, 24);
        let key = click_action(&mut app, KeyCode::Char('e'));
        app.handle_queue_key(key);
        paint_queue(&mut app, 60, 24);
        assert_eq!(app.prompt_queue.as_ref().unwrap().hits.len(), 2);
        app.prompt_queue
            .as_mut()
            .unwrap()
            .editor
            .as_mut()
            .unwrap()
            .insert(" changed");
        let key = click_action(&mut app, KeyCode::Esc);
        app.handle_queue_key(key);
        assert_eq!(app.queued_prompts[0].text, "first");
        paint_queue(&mut app, 60, 24);
        let key = click_action(&mut app, KeyCode::Char('e'));
        app.handle_queue_key(key);
        app.prompt_queue
            .as_mut()
            .unwrap()
            .editor
            .as_mut()
            .unwrap()
            .insert(" saved");
        paint_queue(&mut app, 60, 24);
        let key = click_action(&mut app, KeyCode::Enter);
        app.handle_queue_key(key);
        assert_eq!(app.queued_prompts[0].text, "first saved");
        assert_eq!(app.queued_prompts[1].text, "second");
        paint_queue(&mut app, 60, 24);
        let key = click_action(&mut app, KeyCode::Esc);
        app.handle_queue_key(key);
        assert!(app.prompt_queue.is_none());
    }

    #[test]
    fn empty_queue_only_offers_close_even_with_delivered_messages() {
        let mut app = queued_app();
        app.queued_prompts.clear();
        app.deferred_steering.push("already delivered".into());
        paint_queue(&mut app, 60, 24);
        let panel = app.prompt_queue.as_ref().unwrap();
        assert_eq!(panel.hits.len(), 1);
        assert_eq!(panel.hits[0].1, KeyCode::Esc);
        assert!(panel.rows.is_empty());
    }

    fn queued_app() -> App {
        let mut app = App::new(Vec::new(), Language::En);
        for text in ["first", "second", "first"] {
            app.append_transcript(app.queued_prompt_row(text));
            let submission_order = app.next_submission_order();
            app.queued_prompts.push_back(QueuedPrompt {
                remote: None,
                text: text.to_owned(),
                attachments: Vec::new(),
                submission_order,
                transcript_row: Some(app.transcript.len() - 1),
            });
        }
        app.open_prompt_queue();
        app
    }

    #[test]
    fn plain_text_delivers_without_waiting_for_background_or_turn_completion() {
        let mut app = queued_app();
        app.prompt_queue = None;
        app.begin_turn(true, "running".into());
        assert!(app.queued_steering_ready());
        // 压缩请求正在飞时不插话：这一拍送进去也进不了正在飞的摘要请求。
        app.note_compression_started();
        assert!(
            !app.queued_steering_ready(),
            "compression holds plain text until it finishes"
        );
        app.note_compression_completed();
        assert!(app.queued_steering_ready());
        app.waiting_background = true;
        assert!(app.queued_steering_ready());
        app.open_prompt_queue();
        assert!(!app.queued_steering_ready(), "editing pauses auto-send");
        app.prompt_queue = None;
        app.queued_prompts.front_mut().unwrap().text = "/goal new goal".into();
        assert!(
            !app.queued_steering_ready(),
            "commands cannot bypass turn ownership"
        );
        app.queued_prompts.front_mut().unwrap().text = "first".into();
        app.queued_prompts
            .front_mut()
            .unwrap()
            .attachments
            .push(encode_clipboard_image(1, 1, vec![255, 0, 0, 255]).unwrap());
        assert!(
            !app.queued_steering_ready(),
            "attachments must stay with their message"
        );
        app.queued_prompts.front_mut().unwrap().attachments.clear();
        app.note_steering_delivered("first", message_time::now());
        app.remove_queued_prompt_row(0);
        app.queued_prompts.pop_front();
        assert!(
            app.queued_steering_ready(),
            "the next plain message can be delivered in FIFO order"
        );
        assert!(
            app.running,
            "sending a message must not complete or cancel background work"
        );
    }

    #[test]
    fn unknown_slash_prompts_queue_and_steer_like_plain_text() {
        for prompt in [
            "/wat",
            "/wat 请解释这段文字",
            "/Users/example/project 分析项目\n保留正文",
            "/help/file inspect this",
        ] {
            for compressing in [false, true] {
                let mut app = App::new(Vec::new(), Language::En);
                app.begin_turn(true, "working".to_owned());
                if compressing {
                    app.note_compression_started();
                }
                app.input.insert(prompt);
                assert_eq!(busy_input(app.input.text()), BusyInput::Queue);
                app.queue_submitted_prompt();
                assert!(app.input.is_empty());
                assert_eq!(app.queued_prompts[0].text, prompt);
                assert!(
                    !app.queue_activity()
                        .unwrap()
                        .contains("Commands/attachments")
                );
                assert_eq!(app.queued_steering_ready(), !compressing);
                if compressing {
                    app.note_compression_completed();
                    assert!(app.queued_steering_ready());
                }
                app.finish_turn();
                assert!(app.queued_prompt_ready());
            }
        }
    }

    #[test]
    fn known_commands_with_invalid_arguments_do_not_auto_steer() {
        for command in ["/verbose on", "/compress invalid", "/plugin:demo:echo []"] {
            let mut app = App::new(Vec::new(), Language::En);
            app.begin_turn(true, "working".to_owned());
            app.input.insert(command);
            app.queue_submitted_prompt();
            assert!(!app.queued_steering_ready());
            assert!(
                app.queue_activity()
                    .unwrap()
                    .contains("Commands/attachments")
            );
        }
    }

    #[test]
    fn approval_wait_does_not_trap_text_in_queue_or_answer_the_gate() {
        let mut app = queued_app();
        app.prompt_queue = None;
        app.begin_turn(true, "waiting for approval".into());
        let id = uuid::Uuid::new_v4();
        app.runtime_gates.push(crate::daemon::RemoteGate::Approval {
            parked: false,
            id,
            task_id: uuid::Uuid::new_v4(),
            description: "pending tool".into(),
            always_allow_available: false,
            task_allow_available: false,
            allow_delayed_review: false,
        });
        assert!(app.queued_steering_ready());
        app.note_steering_delivered("first", message_time::now());
        app.remove_queued_prompt_row(0);
        app.queued_prompts.pop_front();
        let hint = app.queue_activity().unwrap();
        assert!(hint.contains("Delivered") && hint.contains("approval/answer"));
        assert_eq!(app.runtime_gates[0].id(), id);
        assert!(app.running);
        assert_eq!(app.deferred_steering.len(), 1);
        assert!(!app.transcript.iter().any(|row| row == "You: first"));
        app.note_model_step_started();
        assert!(app.deferred_steering.is_empty());
        assert_eq!(
            app.transcript
                .iter()
                .filter(|row| *row == "You: first")
                .count(),
            1
        );
        assert_eq!(app.runtime_gates[0].id(), id);
    }

    #[test]
    fn runtime_completion_dispatches_user_queue_despite_pending_kernel_events() {
        use willdeep_runtime_protocol::kernel_event::{
            EventPriority, EventSource, InterruptPolicy,
        };
        let home = std::env::temp_dir().join(format!("queued-runtime-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&home).unwrap();
        let store = SessionStore::new(&home);
        let mut session = Session::new(home.clone(), None, "queue test");
        let kernel = willdeep_core::EventKernel::new();
        kernel.publish(
            willdeep_core::host_event(
                session.id,
                EventSource::Task,
                "task.completed",
                EventPriority::Normal,
                InterruptPolicy::YieldAtBoundary,
                "background result",
                None,
                None,
                false,
            ),
            willdeep_core::DedupPolicy::Once,
        );
        let mut app = queued_app();
        app.prompt_queue = None;
        app.begin_turn(true, "running".into());
        assert!(!app.queued_prompt_ready());
        runtime_ui::apply_runtime_events(
            &mut app,
            vec![crate::daemon::RemoteRuntimeEvent {
                timestamp: 0,
                sequence: 1,
                kind: "turn.completed".into(),
                message: format!("session_id={} turn_id={}", session.id, uuid::Uuid::new_v4()),
                visible: true,
                session_id: Some(session.id),
            }],
            &mut session,
            &store,
        )
        .unwrap();
        assert!(kernel.pending_wake_authority(session.id).is_some());
        assert!(
            app.queued_prompt_ready(),
            "pending host events must not starve an already submitted user prompt"
        );
        assert_eq!(app.queued_prompts.pop_front().unwrap().text, "first");
        assert_eq!(app.queued_prompts.front().unwrap().text, "second");
        assert!(
            kernel.pending_wake_authority(session.id).is_some(),
            "user dispatch does not discard background events"
        );
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn queued_messages_keep_idle_composer_out_of_your_turn_state() {
        let mut app = queued_app();
        app.finish_turn();
        assert_eq!(app.composer_state().1, Color::Yellow);
        assert!(app.composer_state().0.contains("Queued messages"));
        assert!(
            !app.bell_pending,
            "the user should not be signaled to send again"
        );
        assert!(
            !app.queued_prompt_ready(),
            "editing the queue pauses dispatch"
        );
        app.prompt_queue = None;
        assert!(app.queued_prompt_ready());
        app.open_attachments(attachment_panel::Target::Queued(0));
        assert!(
            !app.queued_prompt_ready(),
            "attachment editing retains the pending message"
        );
        app.attachment_panel = None;
        app.queued_prompts.clear();
        assert_eq!(app.composer_state().1, Color::Green);
        assert!(app.composer_state().0.starts_with("Your turn"));
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    /// 压缩期间回车：输入区和附件都清空，原文连同附件进队列，并说明为什么要等。
    /// 压完之前这条纯文本不会被插进正在飞的那一轮。
    #[test]
    fn enter_during_compression_queues_the_draft_and_holds_it() {
        let mut app = App::new(vec!["You: hi".to_owned()], Language::ZhCn);
        app.begin_turn(true, "working".to_owned());
        app.note_compression_started();
        app.input.insert("压缩完再看这一段");
        app.attachments
            .push(encode_clipboard_image(1, 1, vec![255, 0, 0, 255]).unwrap());

        app.queue_submitted_prompt();

        assert!(app.input.is_empty(), "the composer is cleared");
        assert!(
            app.attachments.is_empty(),
            "attachments leave with the text"
        );
        assert_eq!(app.queued_prompts.len(), 1);
        assert_eq!(app.queued_prompts[0].text, "压缩完再看这一段");
        assert_eq!(app.queued_prompts[0].attachments.len(), 1);
        assert!(
            app.notice.as_deref().unwrap().contains("正在压缩上下文"),
            "the notice says why it is waiting: {:?}",
            app.notice
        );
        assert!(app.transcript.iter().any(|row| row.contains("［待发］")));
        assert!(
            !app.queued_steering_ready(),
            "it stays queued while compression is still running"
        );
        assert!(app.composer_state().0.contains("回车排队"));

        // 打字不受影响：压缩期间输入框照常接收字符。
        app.edit_input(|input| input.insert("下一条"));
        assert_eq!(app.input.text(), "下一条");

        app.note_compression_completed();
        assert!(!app.compression_in_progress());
        assert!(app.composer_state().0.contains("本轮进行中"));
        // 带附件的条目压完也不插话，等这一轮结束再整段发送。
        assert!(!app.queued_steering_ready());
        assert!(!app.queued_prompt_ready());
    }

    #[test]
    fn goal_enter_queues_without_changing_the_running_turn_or_the_next_draft() {
        let mut app = App::new(vec!["You: hi".to_owned()], Language::ZhCn);
        app.goal = Some("当前目标".to_owned());
        app.begin_turn(true, "working".to_owned());
        let request = "/goal 请读一下 DESIGN.md 并按新设计要求更新一版";
        app.input.insert(request);
        app.attachments
            .push(encode_clipboard_image(1, 1, vec![255, 0, 0, 255]).unwrap());
        assert!(!app.handle_command_key(key(KeyCode::Enter)));
        assert_eq!(busy_input(app.input.text()), BusyInput::Queue);

        app.queue_submitted_prompt();
        assert!(app.running);
        assert_eq!(app.goal.as_deref(), Some("当前目标"));
        assert!(app.input.is_empty());
        assert!(app.attachments.is_empty());
        assert_eq!(app.queued_prompts.len(), 1);
        assert_eq!(app.queued_prompts[0].text, request);
        assert_eq!(app.queued_prompts[0].attachments.len(), 1);
        assert!(app.queue_activity().unwrap().contains("待发 1"));

        app.input.insert("下一条尚未发送的草稿");
        app.note_reply("hi 的回复里有 kubectl get pods");
        app.finish_turn();
        assert_eq!(app.input.text(), "下一条尚未发送的草稿");
        assert_eq!(app.queued_prompts[0].text, request);
        app.open_prompt_queue();
        app.handle_queue_key(key(KeyCode::Enter));
        assert_eq!(
            app.prompt_queue
                .as_ref()
                .unwrap()
                .editor
                .as_ref()
                .unwrap()
                .text(),
            request
        );
    }

    #[test]
    fn queued_goal_is_persisted_and_stripped_only_when_dispatching() {
        let root =
            std::env::temp_dir().join(format!("willdeep-queued-goal-{}", uuid::Uuid::new_v4()));
        let store = SessionStore::new(&root);
        let mut session = Session::new(root.clone(), None, "queued goal");
        session.goal = Some("old goal".to_owned());
        store.save(&mut session).unwrap();
        let mut app = App::new(Vec::new(), Language::ZhCn);
        app.goal = session.goal.clone();
        app.input.insert("未发送草稿");

        assert_eq!(
            app.queued_prompt_execution("/goal\t读 DESIGN.md\n更新一版", &mut session, &store)
                .unwrap(),
            PromptExecution::Runtime("读 DESIGN.md\n更新一版".to_owned())
        );
        assert_eq!(store.load(session.id).unwrap().goal, session.goal);
        assert_eq!(app.goal, session.goal);
        assert!(
            app.enrich_prompt("读 DESIGN.md\n更新一版", &SkillCatalog::default())
                .contains("<goal>\n读 DESIGN.md\n更新一版\n</goal>")
        );
        assert_eq!(app.input.text(), "未发送草稿");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn failed_goal_persistence_preserves_the_previous_goal_and_queued_message() {
        let root = std::env::temp_dir().join(format!(
            "willdeep-queued-goal-failure-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::write(&root, b"not a directory").unwrap();
        let store = SessionStore::new(&root);
        let mut session = Session::new(root.clone(), None, "queued goal failure");
        session.goal = Some("old goal".to_owned());
        let mut app = App::new(Vec::new(), Language::En);
        app.goal = session.goal.clone();
        app.input.insert("/goal new goal");
        app.queue_submitted_prompt();
        assert!(
            app.queued_prompt_execution("/goal new goal", &mut session, &store)
                .is_err()
        );
        assert_eq!(session.goal.as_deref(), Some("old goal"));
        assert_eq!(app.goal, session.goal);
        assert_eq!(app.queued_prompts[0].text, "/goal new goal");
        std::fs::remove_file(root).unwrap();
    }

    #[test]
    fn queued_input_invalidates_late_suggestions_without_appending_them() {
        let mut app = App::new(Vec::new(), Language::En);
        let epoch = app.input_suggestion_epoch;
        assert!(app.adopt_input_suggestion(Some("kubectl get pods".to_owned()), epoch));
        app.input.insert("/goal read DESIGN.md");
        app.queue_submitted_prompt();
        assert!(app.input_suggestion.is_none());
        assert!(!app.adopt_input_suggestion(Some("kubectl get pods".to_owned()), epoch));
        let current_epoch = app.input_suggestion_epoch;
        assert!(!app.adopt_input_suggestion(Some("kubectl get pods".to_owned()), current_epoch));
        assert!(!app.accept_input_suggestion());
        assert!(app.input.is_empty());
        assert_eq!(app.queued_prompts[0].text, "/goal read DESIGN.md");
    }

    #[test]
    fn goal_queue_is_visible_in_the_actual_layout_while_hi_streams() {
        use ratatui::backend::TestBackend;
        let mut app = App::new(vec!["You: hi".to_owned()], Language::ZhCn);
        app.begin_turn(true, "working".to_owned());
        app.input.insert("/goal 请读一下 DESIGN.md 并更新一版");
        app.queue_submitted_prompt();
        app.stream_transient(StreamKind::Reply, "hi 的回复仍在生成");
        let mut terminal = Terminal::new(TestBackend::new(100, 32)).unwrap();
        draw(
            &mut terminal,
            &mut app,
            &SkillCatalog::default(),
            &quiet_test_session(),
        )
        .unwrap();
        let screen: String = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        let compact: String = screen
            .chars()
            .filter(|character| !character.is_whitespace())
            .collect();
        assert!(compact.contains("待发1"), "{screen}");
        assert!(screen.contains("DESIGN.md"), "{screen}");
        assert!(compact.contains("hi的回复仍在生成"), "{screen}");
        assert!(screen.contains("Ctrl+Q"), "{screen}");
    }

    #[test]
    fn delete_keeps_remaining_order_and_draft() {
        let mut app = queued_app();
        app.input.insert("draft");
        app.handle_queue_key(key(KeyCode::Down));
        app.handle_queue_key(key(KeyCode::Delete));
        assert_eq!(
            app.queued_prompts
                .iter()
                .map(|p| p.text.as_str())
                .collect::<Vec<_>>(),
            ["first", "first"]
        );
        assert_eq!(app.input.text(), "draft");
        assert!(!app.transcript.iter().any(|row| row.contains("second")));
    }

    #[test]
    fn edit_save_and_cancel_do_not_send() {
        let mut app = queued_app();
        app.handle_queue_key(key(KeyCode::Enter));
        app.prompt_queue
            .as_mut()
            .unwrap()
            .editor
            .as_mut()
            .unwrap()
            .insert(" edited");
        app.handle_queue_key(key(KeyCode::Enter));
        assert_eq!(app.queued_prompts[0].text, "first edited");
        app.handle_queue_key(key(KeyCode::Enter));
        app.prompt_queue
            .as_mut()
            .unwrap()
            .editor
            .as_mut()
            .unwrap()
            .insert(" discarded");
        app.handle_queue_key(key(KeyCode::Esc));
        assert_eq!(app.queued_prompts[0].text, "first edited");
        assert!(app.prompt_queue.is_some());
        app.handle_queue_key(key(KeyCode::Esc));
        assert!(app.prompt_queue.is_none());
    }

    #[test]
    fn activity_remains_visible_for_queued_and_delivered_messages() {
        let mut app = queued_app();
        app.notice = None;
        assert!(app.queue_activity().unwrap().contains("Queued 3"));
        app.queued_prompts.clear();
        app.deferred_steering.push("steered".into());
        assert!(
            app.queue_activity()
                .unwrap()
                .contains("awaiting next step 1")
        );
        assert!(matches!(busy_input("/queue"), BusyInput::RunNow));
    }

    #[test]
    fn duplicate_text_edit_targets_the_selected_occurrence() {
        let mut app = queued_app();
        app.handle_queue_key(key(KeyCode::Down));
        app.handle_queue_key(key(KeyCode::Down));
        app.handle_queue_key(key(KeyCode::Enter));
        app.prompt_queue
            .as_mut()
            .unwrap()
            .editor
            .as_mut()
            .unwrap()
            .insert(" third");
        app.handle_queue_key(key(KeyCode::Enter));
        assert_eq!(app.queued_prompts[0].text, "first");
        assert_eq!(app.queued_prompts[2].text, "first third");
        assert_eq!(app.transcript[0], "You: [queued] first");
        assert_eq!(app.transcript[2], "You: [queued] first third");
    }

    #[test]
    fn editing_keeps_attachments_and_a_steer_request_keeps_the_message_until_acknowledged() {
        let mut app = queued_app();
        app.queued_prompts[0]
            .attachments
            .push(encode_clipboard_image(1, 1, vec![255, 0, 0, 255]).unwrap());
        app.handle_queue_key(key(KeyCode::Enter));
        app.prompt_queue
            .as_mut()
            .unwrap()
            .editor
            .as_mut()
            .unwrap()
            .insert(" modified");
        app.handle_queue_key(key(KeyCode::Enter));
        assert_eq!(app.queued_prompts[0].attachments.len(), 1);
        assert!(app.handle_queue_key(key(KeyCode::Char('s'))));
        assert_eq!(app.queued_prompts.len(), 3);
        assert_eq!(app.queued_prompts[0].text, "first modified");
    }

    #[test]
    fn long_edit_scrolls_to_the_cursor() {
        use ratatui::backend::TestBackend;
        let mut app = queued_app();
        app.handle_queue_key(key(KeyCode::Enter));
        app.prompt_queue
            .as_mut()
            .unwrap()
            .editor
            .as_mut()
            .unwrap()
            .insert(&format!("{}\nvisible tail", "\nline".repeat(40)));
        let mut terminal = Terminal::new(TestBackend::new(60, 24)).unwrap();
        draw(
            &mut terminal,
            &mut app,
            &SkillCatalog::default(),
            &quiet_test_session(),
        )
        .unwrap();
        let screen: String = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(screen.contains("visible tail"), "{screen}");
    }

    #[test]
    fn real_layout_keeps_queue_visible_during_stream_and_lists_messages() {
        use ratatui::backend::TestBackend;
        for language in [Language::En, Language::ZhCn, Language::Ja] {
            for (width, height) in [(100, 32), (60, 24)] {
                let mut app = queued_app();
                app.language = language;
                app.prompt_queue = None;
                app.running = true;
                app.note_model_step_started();
                app.stream_transient(StreamKind::Reply, "Streaming reply");
                let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
                draw(
                    &mut terminal,
                    &mut app,
                    &SkillCatalog::default(),
                    &quiet_test_session(),
                )
                .unwrap();
                let screen: String = terminal
                    .backend()
                    .buffer()
                    .content
                    .iter()
                    .map(|cell| cell.symbol())
                    .collect();
                assert!(screen.contains("Ctrl+Q"), "{screen}");
                assert!(screen.contains("first"), "{screen}");
                assert!(screen.contains("Streaming reply"), "{screen}");
                app.open_prompt_queue();
                draw(
                    &mut terminal,
                    &mut app,
                    &SkillCatalog::default(),
                    &quiet_test_session(),
                )
                .unwrap();
                let screen: String = terminal
                    .backend()
                    .buffer()
                    .content
                    .iter()
                    .map(|cell| cell.symbol())
                    .collect();
                assert!(screen.contains("1/3"), "{screen}");
                assert!(screen.contains("second"), "{screen}");
                assert!(screen.contains("Esc"), "{screen}");
            }
        }
    }
}
