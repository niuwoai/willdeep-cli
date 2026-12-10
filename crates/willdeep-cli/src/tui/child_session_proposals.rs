use super::*;
use rendering::source::SourceId;
use serde::Deserialize;
use std::ops::Range;
use uuid::Uuid;
use willdeep_runtime_protocol::child_session::{
    ChildSessionWorkspaceMode, StartChildSessionParams,
};

#[derive(Deserialize)]
struct Proposal {
    id: uuid::Uuid,
    params: StartChildSessionParams,
    error: Option<String>,
    #[serde(default)]
    attachments: Option<AttachmentSummary>,
    /// Present only when the proposal targets another registered project.
    #[serde(default)]
    target: Option<TargetLabel>,
}

#[derive(Default, Deserialize)]
struct AttachmentSummary {
    #[serde(default)]
    count: usize,
    #[serde(default)]
    names: Vec<String>,
    #[serde(default)]
    error: Option<String>,
}

#[derive(Deserialize)]
struct TargetLabel {
    project_name: String,
    display_name: String,
    path_summary: String,
    git_repo: bool,
}

#[derive(Deserialize)]
struct ProposalList {
    proposals: Vec<Proposal>,
}

#[derive(Default)]
pub(super) struct Panel {
    parent: Option<Uuid>,
    pending: Vec<Proposal>,
    anchors: BTreeMap<Uuid, SourceId>,
    snoozed: BTreeSet<Uuid>,
    reopened: bool,
    scroll: usize,
    rendered: Option<RenderedCard>,
}

struct RenderedCard {
    id: Uuid,
    rows: Range<usize>,
    actions: bool,
    max_scroll: usize,
}

pub(super) struct Card {
    pub id: Uuid,
    pub anchor: Option<SourceId>,
    pub text: Text<'static>,
    actions: bool,
    max_scroll: usize,
    control_start: usize,
}

impl Panel {
    pub(super) fn remember_anchor(&mut self, id: Uuid, anchor: SourceId) {
        self.anchors.insert(id, anchor);
    }

    pub(super) fn set_rendered(&mut self, card: &Card, at: usize) {
        self.rendered = Some(RenderedCard {
            id: card.id,
            rows: at + card.control_start..at + card.text.lines.len(),
            actions: card.actions,
            max_scroll: card.max_scroll,
        });
    }

    pub(super) fn reset_rendered(&mut self) {
        self.rendered = None;
    }

    fn advance(&mut self) -> bool {
        self.pending.remove(0);
        self.scroll = 0;
        self.reopened = !self.pending.is_empty();
        self.reset_rendered();
        self.reopened
    }

    fn visible(&self, offset: usize, height: usize) -> Option<&RenderedCard> {
        let rendered = self.rendered.as_ref()?;
        let proposal = self.pending.first()?;
        (proposal.id == rendered.id
            && rendered.rows.start >= offset
            && rendered.rows.end <= offset + height)
            .then_some(rendered)
    }
}

pub(super) fn proposal_may_have_arrived(event: &crate::daemon::RemoteRuntimeEvent) -> bool {
    event.kind == "task.output"
        && event.message.split_once(' ').is_some_and(|(_, payload)| {
            serde_json::from_str::<serde_json::Value>(payload).is_ok_and(|value| {
                value["type"] == "tool_completed"
                    && value["name"] == "start_session"
                    && value["is_error"] == false
            })
        })
}

pub(super) async fn open(app: &mut App, runtime: &TuiRuntime, parent: Uuid) -> Result<bool> {
    let opened = refresh(app, runtime, parent, true).await?;
    if opened {
        app.scroll_to_bottom();
    }
    Ok(opened)
}

pub(super) async fn refresh(
    app: &mut App,
    runtime: &TuiRuntime,
    parent: Uuid,
    reopen: bool,
) -> Result<bool> {
    let result = crate::daemon::child_operation_in_language(
        &runtime.home,
        "session.child.proposal.list",
        serde_json::json!({"parent_session_id": parent}),
        None,
        app.language,
    )
    .await?;
    let list: ProposalList = serde_json::from_value(result)?;
    let panel = &mut app.child_proposals;
    let previous = panel.pending.first().map(|proposal| proposal.id);
    let active = list
        .proposals
        .iter()
        .map(|proposal| proposal.id)
        .collect::<BTreeSet<_>>();
    panel.parent = Some(parent);
    panel.anchors.retain(|id, _| active.contains(id));
    panel.snoozed.retain(|id| active.contains(id));
    if reopen {
        panel.snoozed.clear();
    }
    panel.pending = list
        .proposals
        .into_iter()
        .filter(|proposal| !panel.snoozed.contains(&proposal.id))
        .collect();
    if reopen || panel.pending.first().map(|proposal| proposal.id) != previous {
        panel.reopened = reopen;
        panel.scroll = 0;
        panel.reset_rendered();
    }
    Ok(!panel.pending.is_empty())
}

pub(super) async fn handle_key(
    app: &mut App,
    runtime: &TuiRuntime,
    parent: uuid::Uuid,
    key: KeyEvent,
) -> bool {
    if app.has_open_overlay()
        || app.permission_picker.is_some()
        || app.selection_mode
        || app.native_selection_mode
        || app.focus == FocusPane::Sidebar
    {
        return false;
    }
    let panel = &mut app.child_proposals;
    if panel.parent != Some(parent) {
        return false;
    }
    let Some(rendered) = panel.visible(
        app.transcript_render_offset,
        usize::from(app.transcript_content.height),
    ) else {
        return false;
    };
    let max_scroll = rendered.max_scroll;
    let operation = match (key.code, key.modifiers) {
        (KeyCode::Esc, KeyModifiers::NONE) => {
            panel
                .snoozed
                .extend(panel.pending.drain(..).map(|proposal| proposal.id));
            panel.reset_rendered();
            return true;
        }
        (KeyCode::Up, KeyModifiers::ALT) if max_scroll > 0 => {
            panel.scroll = panel.scroll.min(max_scroll).saturating_sub(1);
            return true;
        }
        (KeyCode::Down, KeyModifiers::ALT) if max_scroll > 0 => {
            panel.scroll = panel.scroll.saturating_add(1).min(max_scroll);
            return true;
        }
        (KeyCode::Char('y'), KeyModifiers::CONTROL) if rendered.actions => {
            "session.child.proposal.start"
        }
        (KeyCode::Char('t' | 'n'), KeyModifiers::CONTROL) if rendered.actions => {
            "session.child.proposal.dismiss"
        }
        _ => return false,
    };
    let proposal = &panel.pending[0];
    let started = key.code == KeyCode::Char('y');
    let continue_here = key.code == KeyCode::Char('t');
    let brief = if continue_here {
        Some((
            proposal.params.title.clone(),
            proposal.params.prompt.clone(),
        ))
    } else {
        None
    };
    let result = crate::daemon::child_operation_in_language(
        &runtime.home,
        operation,
        serde_json::json!({"parent_session_id": parent, "proposal_id": proposal.id}),
        None,
        app.language,
    )
    .await;
    match result {
        Ok(_) => {
            if panel.advance() {
                app.scroll_to_bottom();
            }
            if let Some((title, prompt)) = brief {
                let continuation = match app.language {
                    crate::i18n::Language::ZhCn => {
                        format!("请在当前会话继续处理：{title}。任务说明：{prompt}")
                    }
                    crate::i18n::Language::Ja => {
                        format!("この会話で次のタスクを続けてください：{title}。内容：{prompt}")
                    }
                    _ => format!(
                        "Continue this task in the current session: {title}. Brief: {prompt}"
                    ),
                };
                append_to_draft(&mut app.input, &continuation);
            }
            app.notice = Some(
                if started {
                    app.language.text(
                        "已提交子会话",
                        "Child conversation submitted",
                        "子セッションを送信しました",
                    )
                } else if continue_here {
                    app.language.text(
                        "任务已填入输入框，按 Enter 在这里继续",
                        "The task is in the composer; press Enter to continue here",
                        "タスクを入力欄に入れました。Enter でここから続けます",
                    )
                } else {
                    app.language
                        .text("已拒绝提议", "Proposal declined", "提案を拒否しました")
                }
                .to_owned(),
            );
        }
        Err(error) => panel.pending[0].error = Some(error.to_string()),
    }
    true
}

fn append_to_draft(editor: &mut crate::editor::PromptEditor, continuation: &str) {
    let existing = editor.text();
    let draft = if existing.is_empty() {
        continuation.to_owned()
    } else {
        format!("{existing}\n\n{continuation}")
    };
    *editor = crate::editor::PromptEditor::with_existing_text(draft);
}

impl Panel {
    /// Build presentation rows only. The proposal never becomes a transcript record.
    pub(super) fn card(&self, lang: Language, width: usize, height: usize) -> Option<Card> {
        const MAX_CARD_ROWS: usize = 10;
        const MAX_TITLE_ROWS: usize = 2;
        let proposal = self.pending.first()?;
        let anchor = (!self.reopened)
            .then(|| self.anchors.get(&proposal.id).copied())
            .flatten();
        let height = height.min(MAX_CARD_ROWS);
        let heading = lang.text(
            "子会话提议",
            "Child conversation proposal",
            "子セッションの提案",
        );
        let scope = match proposal.params.workspace_mode {
            ChildSessionWorkspaceMode::SharedReadOnly => {
                lang.text("只读", "Read-only", "読み取り専用")
            }
            ChildSessionWorkspaceMode::Worktree => {
                lang.text("独立工作树", "Separate worktree", "独立作業ツリー")
            }
        };
        let border = Style::default().fg(Color::Cyan);
        let label = border.add_modifier(Modifier::BOLD);
        let wrap = |text: Text<'static>| wrap_styled_text(text, width.max(1)).lines;
        let mut header = wrap(Text::from(Line::styled(format!("╭ {heading}"), label)));
        let mut title = wrap(Text::from(format!(
            "[{scope}] {}",
            terminal_safe_text(&proposal.params.title)
        )));
        if title.len() > MAX_TITLE_ROWS {
            title.truncate(MAX_TITLE_ROWS.saturating_sub(1));
            title.push(Line::styled("…", border));
        }
        header.extend(title);
        if let Some(target) = &proposal.target {
            // Cross-project delegation must be unmistakable on the card: the
            // user is authorizing work in a different registered directory.
            let label = lang.text(
                "跨项目目标目录",
                "CROSS-PROJECT TARGET",
                "クロスプロジェクト対象",
            );
            let repository = if target.git_repo {
                lang.text(" · Git", " · Git", " · Git")
            } else {
                lang.text(" · 非 Git", " · not Git", " · Git 以外")
            };
            header.extend(wrap(Text::from(Line::styled(
                format!(
                    "⚠ {label}：{} / {}（{}）{repository}",
                    terminal_safe_text(&target.project_name),
                    terminal_safe_text(&target.display_name),
                    terminal_safe_text(&target.path_summary),
                ),
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::BOLD),
            ))));
        }
        if let Some(attachments) = &proposal.attachments {
            if attachments.count > 0 {
                let names = attachments.names.join(", ");
                let line = match lang {
                    Language::ZhCn => {
                        format!("图片：将随简报转发 {} 张（{names}）", attachments.count)
                    }
                    Language::En => format!(
                        "Forwards {} image(s) with the brief: {names}",
                        attachments.count
                    ),
                    Language::Ja => format!(
                        "説明と一緒に画像を {} 枚転送します：{names}",
                        attachments.count
                    ),
                };
                header.extend(wrap(Text::from(Line::styled(
                    terminal_safe_text(&line),
                    border,
                ))));
            }
            if let Some(error) = &attachments.error {
                header.extend(wrap(Text::from(Line::styled(
                    terminal_safe_text(error),
                    Style::default().fg(Color::Red),
                ))));
            }
        }
        let choices = [
            lang.text("Ctrl+Y 新会话", "Ctrl+Y New session", "Ctrl+Y 新規"),
            lang.text(
                "Ctrl+T 在这里继续",
                "Ctrl+T Continue here",
                "Ctrl+T ここで続ける",
            ),
            lang.text("Ctrl+N 拒绝", "Ctrl+N Decline", "Ctrl+N 拒否"),
            lang.text("Esc 稍后", "Esc Later", "Esc 後で"),
        ];
        let mut footer = Vec::new();
        let mut line = String::new();
        for choice in choices {
            let combined = format!("{line} · {choice}");
            if !line.is_empty() && unicode_width::UnicodeWidthStr::width(combined.as_str()) <= width
            {
                line = combined;
            } else {
                if !line.is_empty() {
                    footer.extend(wrap(Text::from(Line::styled(line, border))));
                }
                line = choice.to_owned();
            }
        }
        footer.extend(wrap(Text::from(Line::styled(line, border))));
        let mut body = wrap(Text::from(terminal_safe_text(&proposal.params.prompt)));
        if let Some(error) = &proposal.error {
            body.extend(wrap(Text::from(Line::styled(
                terminal_safe_text(error),
                Style::default().fg(Color::Red),
            ))));
        }
        let mut available = height.saturating_sub(header.len() + footer.len());
        let mut has_scroll_hint = false;
        if body.len() > available && available > 1 {
            let scroll_hint = lang.text(
                "Alt+↑↓ 查看全部说明",
                "Alt+↑↓ Read full brief",
                "Alt+↑↓ 詳細を読む",
            );
            let hint = wrap(Text::from(Line::styled(scroll_hint, border)));
            if available > hint.len() {
                available -= hint.len();
                footer.extend(hint);
                has_scroll_hint = true;
            }
        }
        if available == 0 || (body.len() > available && !has_scroll_hint) {
            let compact = lang.text(
                "子会话提议 · 放大终端查看",
                "Child proposal · Enlarge terminal",
                "子セッション提案 · 端末を拡大",
            );
            let mut lines = wrap(Text::from(Line::styled(compact, label)));
            lines.truncate(height);
            return Some(Card {
                id: proposal.id,
                anchor,
                text: Text::from(lines),
                actions: false,
                max_scroll: 0,
                control_start: 0,
            });
        }
        let max_scroll = body.len().saturating_sub(available);
        header.extend(
            body.into_iter()
                .skip(self.scroll.min(max_scroll))
                .take(available),
        );
        let control_start = header.len();
        header.extend(footer);
        Some(Card {
            id: proposal.id,
            anchor,
            text: Text::from(header),
            actions: true,
            max_scroll,
            control_start,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn proposal(prompt: &str) -> Proposal {
        serde_json::from_value(serde_json::json!({"id": Uuid::new_v4(), "params": {
            "parent_session_id": Uuid::new_v4(), "title": "Compare fixture files", "prompt": prompt
        }}))
        .unwrap()
    }

    #[test]
    fn proposal_is_inserted_after_its_tool_record_without_mutating_history() {
        let mut app = App::new(Vec::new(), Language::En);
        app.transcript_width = 70;
        app.viewport_height = 14;
        app.append_transcript("System: START_TOOL".into());
        let anchor = app.viewport_record_at(app.transcript.len() - 1).unwrap();
        app.append_transcript("System: LATER_REPLY".into());
        let before = app.transcript.clone();
        let proposal = proposal("Review fixture evidence");
        app.child_proposals.remember_anchor(proposal.id, anchor);
        app.child_proposals.pending.push(proposal);
        let (transient, proposal, waiting) = app.prepare_transcript_frame();
        let text = app
            .transcript_viewport(&transient, proposal.as_ref(), waiting.as_ref(), 0)
            .to_string();
        assert!(
            text.find("START_TOOL").unwrap() < text.find("Child conversation proposal").unwrap()
        );
        assert!(text.find("Ctrl+T Continue here").unwrap() < text.find("LATER_REPLY").unwrap());
        assert_eq!(app.transcript, before);
        assert!(app.child_proposals.visible(0, 14).unwrap().actions);
        assert!(app.child_proposals.visible(0, 1).is_none());
        let controls = &app.child_proposals.rendered.as_ref().unwrap().rows;
        assert!(controls.start > proposal.unwrap().0);
        assert!(
            app.child_proposals
                .visible(controls.start, controls.len())
                .unwrap()
                .actions
        );
        assert!(app.child_proposals.visible(controls.start, 0).is_none());
    }

    #[test]
    fn resolving_a_proposal_places_the_next_controls_at_the_bottom() {
        let mut panel = Panel {
            pending: vec![proposal("First brief"), proposal("Second brief")],
            ..Panel::default()
        };
        let second = panel.pending[1].id;
        panel.remember_anchor(second, SourceId::Archive);
        let first_card = panel.card(Language::En, 90, 10).unwrap();
        panel.set_rendered(&first_card, 0);
        assert!(panel.visible(0, 10).unwrap().actions);

        assert!(panel.advance());
        assert!(panel.visible(0, 10).is_none());
        let card = panel.card(Language::En, 90, 10).unwrap();
        assert_eq!(card.id, second);
        assert_eq!(card.anchor, None);
        panel.set_rendered(&card, 20);
        assert!(panel.visible(20, 10).unwrap().actions);
        assert!(!panel.advance());
        assert!(panel.card(Language::En, 90, 10).is_none());
    }

    #[test]
    fn narrow_card_wraps_brief_and_pins_the_action_labels() {
        let mut panel = Panel::default();
        panel.pending.push(proposal(&format!(
            "{}LAST_LINE",
            "One line of brief.\n".repeat(20)
        )));
        let first = panel.card(Language::En, 42, 10).unwrap();
        assert!(first.actions);
        assert!(first.max_scroll > 0);
        assert!(!first.text.to_string().contains("LAST_LINE"));
        panel.scroll = first.max_scroll;
        let last = panel.card(Language::En, 42, 10).unwrap();
        assert!(last.text.to_string().contains("LAST_LINE"));
        assert!(last.text.to_string().contains("Ctrl+T Continue here"));
        assert!(last.text.lines.len() <= 10);
        assert!(!panel.card(Language::En, 12, 2).unwrap().actions);
    }

    #[test]
    fn continues_after_existing_draft_without_splicing_at_cursor() {
        let mut editor = crate::editor::PromptEditor::with_existing_text("调查日志".into());
        editor.left();
        append_to_draft(&mut editor, "继续处理任务");
        assert_eq!(editor.text(), "调查日志\n\n继续处理任务");
        editor.insert("！");
        assert_eq!(editor.text(), "调查日志\n\n继续处理任务！");
    }
}
