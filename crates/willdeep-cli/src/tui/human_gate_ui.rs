use super::*;

mod question_view;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum QuestionFocus {
    #[default]
    Option,
    Answer,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum QuestionAction {
    Option(usize),
    Answer(usize),
    Send,
    Skip,
}

/// Persistent body scroll and the exact controls painted during the last frame.
pub(super) struct QuestionViewport {
    pub(super) offset: usize,
    pub(super) body: Rect,
    pub(super) hits: Vec<(Rect, QuestionAction)>,
    total_lines: usize,
    answer_prefix: String,
    content_width: usize,
    last_selected: Option<usize>,
    last_answer: Option<String>,
    size: (u16, u16),
    pub(super) focus: QuestionFocus,
    pub(super) reveal: bool,
}

impl Default for QuestionViewport {
    fn default() -> Self {
        Self {
            offset: 0,
            body: Rect::default(),
            hits: Vec::new(),
            total_lines: 0,
            answer_prefix: String::new(),
            content_width: 1,
            last_selected: None,
            last_answer: None,
            size: (0, 0),
            focus: QuestionFocus::Option,
            reveal: true,
        }
    }
}

const QUESTION_SCROLL_ROWS: usize = 3;
const APPROVAL_SCROLL_ROWS: usize = 3;
const LOW_RISK_REVIEW_DELAY: Duration = Duration::from_secs(5);

/// Scroll state for the approval description. Long commands must be read
/// to the end before Allow is accepted.
#[derive(Default)]
pub(super) struct ApprovalViewport {
    pub(super) offset: usize,
    pub(super) body: Rect,
    pub(super) total_lines: usize,
    pub(super) focused: bool,
    pub(super) expanded: bool,
    pub(super) allow_delayed_review: bool,
    pub(super) local_example: bool,
    pub(super) visible_since: Option<Instant>,
    pub(super) details_hit: Rect,
}

pub(super) fn approval_decision_blocked(
    decision: ApprovalDecision,
    view: &ApprovalViewport,
) -> bool {
    match decision {
        ApprovalDecision::Deny => false,
        ApprovalDecision::AllowOnce => !(view.at_bottom() || view.delay_complete(Instant::now())),
        ApprovalDecision::AlwaysAllow => !view.at_bottom(),
    }
}

pub(super) fn approval_allow_if_read(
    view: &ApprovalViewport,
    decision: ApprovalDecision,
) -> Option<ApprovalDecision> {
    if approval_decision_blocked(decision, view) {
        None
    } else {
        Some(decision)
    }
}

impl ApprovalViewport {
    pub(super) fn at_bottom(&self) -> bool {
        self.visible_since.is_some()
            && self.body.height > 0
            && self.offset + usize::from(self.body.height) >= self.total_lines
    }

    fn delay_complete(&self, now: Instant) -> bool {
        self.allow_delayed_review
            && self.body.height > 0
            && self
                .visible_since
                .is_some_and(|since| now.saturating_duration_since(since) >= LOW_RISK_REVIEW_DELAY)
    }

    pub(super) fn deadline(&self) -> Option<Instant> {
        self.visible_since
            .filter(|_| self.allow_delayed_review && !self.at_bottom())
            .map(|since| since + LOW_RISK_REVIEW_DELAY)
    }

    pub(super) fn scroll_by(&mut self, delta: isize) {
        if delta < 0 {
            self.offset = self
                .offset
                .saturating_sub((-delta) as usize * APPROVAL_SCROLL_ROWS);
        } else {
            self.offset = self
                .offset
                .saturating_add(delta as usize * APPROVAL_SCROLL_ROWS)
                .min(
                    self.total_lines
                        .saturating_sub(usize::from(self.body.height)),
                );
        }
    }
}

/// Human gates are drawn above permission pickers and receive their keys first.
pub(super) fn handle_key(app: &mut App, key: KeyEvent) -> bool {
    if app.question.is_some() {
        app.prompt_history = None;
        app.handle_question_key(key);
    } else if app.has_open_overlay()
        || app.permission_picker.is_some()
        || app.attachment_panel.is_some()
        || app.prompt_queue.is_some()
    {
        return false;
    } else if app.approval.is_some() && key.code == KeyCode::F(6) && key.modifiers.is_empty() {
        app.approval_view.focused = !app.approval_view.focused;
        app.focus = FocusPane::Prompt;
    } else if app.approval.is_some() && app.approval_view.focused {
        if key.code == KeyCode::F(7) && key.modifiers.is_empty() {
            app.approval_view.expanded = !app.approval_view.expanded;
            app.approval_view.offset = 0;
            return true;
        }
        app.prompt_history = None;
        app.handle_approval_key(key);
    } else {
        return false;
    }
    true
}

/// Questions are modal; an approval only owns hits inside its reserved strip.
pub(super) fn handle_mouse(app: &mut App, mouse: MouseEvent) -> bool {
    if app.question.is_some() {
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => question_click(app, mouse.column, mouse.row),
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                let view = &mut app.question_view;
                if view.body.contains((mouse.column, mouse.row).into()) {
                    view.offset = if mouse.kind == MouseEventKind::ScrollUp {
                        view.offset.saturating_sub(QUESTION_SCROLL_ROWS)
                    } else {
                        view.offset.saturating_add(QUESTION_SCROLL_ROWS)
                    }
                    .min(
                        view.total_lines
                            .saturating_sub(usize::from(view.body.height)),
                    );
                    // Never dispatch a body hit painted at the previous offset.
                    view.hits.retain(|(_, action)| {
                        matches!(action, QuestionAction::Send | QuestionAction::Skip)
                    });
                    app.question_hits.clear();
                    view.reveal = false;
                }
            }
            _ => {}
        }
        return true;
    }
    if app.approval.is_some() {
        if app.has_open_overlay()
            || app.permission_picker.is_some()
            || app.attachment_panel.is_some()
            || app.prompt_queue.is_some()
        {
            return false;
        }
        let point = (mouse.column, mouse.row).into();
        if !app.approval_rect.contains(point) {
            if mouse.kind == MouseEventKind::Down(MouseButton::Left) {
                app.approval_view.focused = false;
            }
            return false;
        }
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                app.approval_view.focused = true;
                if app.approval_view.details_hit.contains(point) {
                    app.approval_view.expanded = !app.approval_view.expanded;
                    app.approval_view.offset = 0;
                    return true;
                }
                if let Some((_, decision)) = app
                    .approval_action_hits
                    .iter()
                    .find(|(rect, _)| rect.contains(point))
                    .copied()
                {
                    if approval_decision_blocked(decision, &app.approval_view) {
                        return true;
                    }
                    app.resolve_approval(|_| decision);
                    app.approval_action_hits.clear();
                }
            }
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                let view = &mut app.approval_view;
                if view.body.contains((mouse.column, mouse.row).into()) {
                    view.scroll_by(if mouse.kind == MouseEventKind::ScrollUp {
                        -1
                    } else {
                        1
                    });
                }
            }
            _ => {}
        }
        return true;
    }
    false
}

fn question_click(app: &mut App, x: u16, y: u16) {
    let point = (x, y).into();
    let action = app
        .question_view
        .hits
        .iter()
        .find(|(rect, _)| rect.contains(point))
        .map(|(_, action)| *action);
    match action {
        Some(QuestionAction::Option(selected)) => {
            let Some(dialog) = app.question.as_mut() else {
                return;
            };
            if selected >= dialog.request.options.len() {
                return;
            }
            if dialog.request.multi_select {
                dialog.selected = selected;
                if let Some(checked) = dialog.checked.get_mut(selected) {
                    *checked = !*checked;
                }
                app.question_view.focus = QuestionFocus::Option;
            } else if let Some(dialog) = app.question.take() {
                let answer = dialog.request.options.get(selected).cloned();
                let _ = dialog.sender.send(answer);
                app.promote_next_question();
            }
        }
        Some(QuestionAction::Answer(row)) => {
            let view = &mut app.question_view;
            if let Some(dialog) = &mut app.question {
                question_view::position_answer(
                    &mut dialog.answer,
                    &view.answer_prefix,
                    row,
                    usize::from(x.saturating_sub(view.body.x)),
                    view.content_width,
                );
                view.focus = QuestionFocus::Answer;
                view.reveal = true;
            }
        }
        Some(QuestionAction::Send) => {
            app.handle_question_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
        }
        Some(QuestionAction::Skip) => {
            app.handle_question_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE))
        }
        None => {}
    }
}

/// Reserve rows before rendering; even in a short terminal the composer has priority.
pub(super) fn approval_rows(app: &App, height: u16, composer_and_footer: u16) -> u16 {
    if app.approval.is_none() || app.question.is_some() {
        return 0;
    }
    let desired = if app.approval_view.expanded { 12 } else { 6 };
    desired.min(height.saturating_sub(composer_and_footer))
}

/// In the full layout, yield optional activity rows before shrinking the editor.
pub(super) fn fit_approval_strip(
    app: &App,
    height: u16,
    activity: u16,
    attachments: u16,
    wanted_composer: u16,
) -> (u16, u16, u16, u16) {
    if app.approval.is_none() || app.question.is_some() {
        return (activity, attachments, wanted_composer, 0);
    }
    if app.composer_expanded {
        return (0, 0, wanted_composer, approval_rows(app, height, 4));
    }
    let composer = wanted_composer.min(height.saturating_sub(5).max(3));
    let approval = approval_rows(app, height, composer.saturating_add(1));
    let spare = height.saturating_sub(composer.saturating_add(approval).saturating_add(2));
    let attachments = if spare >= attachments { attachments } else { 0 };
    (
        activity.min(spare.saturating_sub(attachments)),
        attachments,
        composer,
        approval,
    )
}

#[cfg(test)]
pub(super) fn render_for_test(f: &mut ratatui::Frame<'_>, app: &mut App) {
    let area = f.area();
    let height = approval_rows(app, area.height, 4);
    app.approval_rect = Rect::new(
        area.x,
        area.bottom().saturating_sub(height + 4),
        area.width,
        height,
    );
    render(f, app);
}

pub(super) fn render(f: &mut ratatui::Frame<'_>, app: &mut App) {
    let strip = std::mem::take(&mut app.approval_rect);
    app.approval_action_hits.clear();
    if let Some((description, always, _)) = &app.approval {
        if strip.height >= 3
            && strip.width >= 8
            && !app.has_open_overlay()
            && app.permission_picker.is_none()
            && app.attachment_panel.is_none()
            && app.prompt_queue.is_none()
        {
            let always = *always;
            let title = format!(
                "{} · {}",
                approval_title(app.language, app.approval_queue.len()),
                app.language.text(
                    "F6 焦点 · F7 详情 · Ctrl+X 停止当前轮次",
                    "F6 focus · F7 details · Ctrl+X Stop current turn",
                    "F6 フォーカス · F7 詳細 · Ctrl+X 現在のターンを停止",
                )
            );
            let block = Block::default()
                .title(title)
                .borders(Borders::ALL)
                .border_style(Style::default().fg(if app.approval_view.focused {
                    Color::Cyan
                } else {
                    Color::LightYellow
                }));
            let inner = block.inner(strip);
            app.approval_rect = strip;
            f.render_widget(block, strip);
            let view = &mut app.approval_view;
            view.details_hit = Rect::default();
            if strip.width >= 42 {
                let label = if view.expanded {
                    app.language.text("收起详情", "Collapse", "詳細を閉じる")
                } else {
                    app.language.text("查看命令", "Details", "詳細を見る")
                };
                let width = 14;
                view.details_hit = Rect::new(strip.right() - width - 1, strip.y, width, 1);
                f.render_widget(
                    Paragraph::new(label).style(Style::default().fg(Color::LightCyan)),
                    view.details_hit,
                );
            }
            let hint_height = u16::from(inner.height > 2);
            let body = Rect::new(
                inner.x,
                inner.y,
                inner.width,
                inner.height.saturating_sub(1 + hint_height),
            );
            let wrapped = rendering::wrap_styled_text(
                Text::from(description.clone()),
                usize::from(body.width.max(1)),
            );
            view.body = body;
            view.total_lines = wrapped.lines.len();
            view.offset = view
                .offset
                .min(view.total_lines.saturating_sub(usize::from(body.height)));
            if body.height > 0 {
                view.visible_since.get_or_insert_with(Instant::now);
                f.render_widget(
                    Paragraph::new(
                        wrapped
                            .lines
                            .into_iter()
                            .skip(view.offset)
                            .take(usize::from(body.height))
                            .collect::<Vec<_>>(),
                    ),
                    body,
                );
            } else {
                view.visible_since = None;
            }
            if hint_height > 0 {
                let hint = if let Some(deadline) = view
                    .deadline()
                    .filter(|deadline| *deadline > Instant::now())
                {
                    let seconds = deadline.saturating_duration_since(Instant::now()).as_secs() + 1;
                    app.language.pick(
                        format!("低风险 · {seconds} 秒后可允许一次"),
                        format!("Low risk · allow once in {seconds}s"),
                        format!("低リスク · {seconds} 秒後に一度だけ許可"),
                    )
                } else if approval_decision_blocked(ApprovalDecision::AllowOnce, view) {
                    app.language
                        .text(
                            "查看到末尾后允许",
                            "Review to the end to allow",
                            "最後まで確認すると許可できます",
                        )
                        .to_owned()
                } else {
                    app.language
                        .text(
                            "输入框仍可编辑",
                            "Draft remains editable",
                            "入力欄は編集中のまま",
                        )
                        .to_owned()
                };
                f.render_widget(
                    Paragraph::new(hint).style(Style::default().fg(Color::Gray)),
                    Rect::new(inner.x, body.bottom(), inner.width, 1),
                );
            }
            let choices = approval_decisions(always);
            let action_line = Rect::new(inner.x, inner.bottom().saturating_sub(1), inner.width, 1);
            let slots = Layout::horizontal(vec![
                Constraint::Ratio(1, choices.len() as u32);
                choices.len()
            ])
            .split(action_line);
            for (index, decision) in choices.iter().copied().enumerate() {
                let row = slots[index];
                if row.width == 0 {
                    continue;
                }
                let selected = view.focused && app.approval_selected == index;
                let mut style = approval_action_style(decision, selected);
                if approval_decision_blocked(decision, view) {
                    style = style.fg(Color::DarkGray).remove_modifier(Modifier::BOLD);
                }
                let label = approval_action_text(decision, app.language, selected);
                let hit = Rect {
                    width: row
                        .width
                        .min(unicode_width::UnicodeWidthStr::width(label.as_str()) as u16),
                    ..row
                };
                f.render_widget(Paragraph::new(label).style(style), row);
                app.approval_action_hits.push((hit, decision));
            }
        } else {
            app.approval_view.body = Rect::default();
            app.approval_view.visible_since = None;
        }
    }
    app.question_rect = Rect::default();
    app.question_hits.clear();
    if app.question.is_some() {
        question_view::render(f, app);
    } else {
        app.question_view = QuestionViewport::default();
    }
}
