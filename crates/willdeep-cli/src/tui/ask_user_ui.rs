//! TUI 里的 `ask_user` 问答轻样式展示：不画重卡片框，用左侧竖线与色差把问题和用户回答清晰区分开。
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use willdeep_core::conversation::{AskUserStatus, AskUserTrace};

use crate::i18n::Language;

pub(super) const ASK_USER_PREFIX: &str = "AskUser: ";

pub(super) fn entry(trace: &AskUserTrace) -> String {
    format!(
        "{ASK_USER_PREFIX}{}",
        serde_json::to_string(trace).expect("AskUserTrace serializes")
    )
}

pub(super) fn decode(raw: &str) -> Option<AskUserTrace> {
    let payload = raw.strip_prefix(ASK_USER_PREFIX)?;
    serde_json::from_str(payload).ok()
}

pub(super) fn render(trace: &AskUserTrace, language: Language) -> Vec<Line<'static>> {
    let bar_style = Style::default().fg(Color::Cyan);
    let q_label_style = Style::default()
        .fg(Color::Cyan)
        .add_modifier(Modifier::BOLD);
    let q_text_style = Style::default().add_modifier(Modifier::BOLD);
    let a_label_style = Style::default().fg(Color::Green);
    let a_text_style = Style::default().fg(Color::Gray);
    let muted_style = Style::default().fg(Color::DarkGray);
    let failed_style = Style::default().fg(Color::Red);

    let q_label = language.text("问: ", "Q: ", "質問: ");
    let a_label = language.text("答: ", "A: ", "回答: ");

    let mut lines = Vec::new();
    let mut question_lines = trace.question.lines();
    if let Some(first) = question_lines.next() {
        lines.push(Line::from(vec![
            Span::styled("▎ ", bar_style),
            Span::styled(q_label.to_owned(), q_label_style),
            Span::styled(first.to_owned(), q_text_style),
        ]));
        for continuation in question_lines {
            lines.push(Line::from(vec![
                Span::styled("▎   ", bar_style),
                Span::styled(continuation.to_owned(), q_text_style),
            ]));
        }
    }

    match trace.status {
        AskUserStatus::Answered => {
            let answer = trace.answer.as_deref().unwrap_or("").trim();
            if answer.is_empty() {
                lines.push(Line::from(vec![
                    Span::styled("▎ ", bar_style),
                    Span::styled(a_label.to_owned(), a_label_style),
                    Span::styled(
                        language
                            .text("已提交（空）", "Submitted (empty)", "送信済み（空）")
                            .to_owned(),
                        muted_style,
                    ),
                ]));
            } else {
                let mut answer_lines = answer.lines();
                if let Some(first) = answer_lines.next() {
                    lines.push(Line::from(vec![
                        Span::styled("▎ ", bar_style),
                        Span::styled(a_label.to_owned(), a_label_style),
                        Span::styled(first.to_owned(), a_text_style),
                    ]));
                    for continuation in answer_lines {
                        lines.push(Line::from(vec![
                            Span::styled("▎   ", bar_style),
                            Span::styled(continuation.to_owned(), a_text_style),
                        ]));
                    }
                }
            }
        }
        AskUserStatus::Pending => {
            lines.push(Line::from(vec![
                Span::styled("▎ ", bar_style),
                Span::styled(
                    language
                        .text("等待你的回答…", "Waiting for your answer…", "回答待ち…")
                        .to_owned(),
                    muted_style,
                ),
            ]));
        }
        AskUserStatus::Skipped => {
            lines.push(Line::from(vec![
                Span::styled("▎ ", bar_style),
                Span::styled(
                    language
                        .text("已跳过", "Skipped", "スキップしました")
                        .to_owned(),
                    muted_style,
                ),
            ]));
        }
        AskUserStatus::Failed => {
            lines.push(Line::from(vec![
                Span::styled("▎ ", bar_style),
                Span::styled(
                    language
                        .text("未能完成提问", "Question failed", "質問に失敗しました")
                        .to_owned(),
                    failed_style,
                ),
            ]));
        }
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_decodes_and_renders_question_and_answer_with_distinct_styles() {
        let trace = AskUserTrace {
            question: "版本区块怎么处理？".to_owned(),
            options: vec!["版本进关于".to_owned()],
            multi_select: false,
            status: AskUserStatus::Answered,
            answer: Some("版本进关于".to_owned()),
        };
        let raw = entry(&trace);
        assert!(raw.starts_with(ASK_USER_PREFIX));
        assert_eq!(decode(&raw), Some(trace.clone()));

        let lines = render(&trace, Language::ZhCn);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].to_string(), "▎ 问: 版本区块怎么处理？");
        assert_eq!(lines[1].to_string(), "▎ 答: 版本进关于");
        assert_eq!(lines[0].spans[1].style.fg, Some(Color::Cyan));
        assert_eq!(lines[1].spans[1].style.fg, Some(Color::Green));
    }

    #[test]
    fn renders_pending_and_skipped_states() {
        let pending = AskUserTrace {
            question: "Pick one?".to_owned(),
            options: Vec::new(),
            multi_select: false,
            status: AskUserStatus::Pending,
            answer: None,
        };
        let lines = render(&pending, Language::En);
        assert_eq!(lines[0].to_string(), "▎ Q: Pick one?");
        assert_eq!(lines[1].to_string(), "▎ Waiting for your answer…");

        let skipped = AskUserTrace {
            status: AskUserStatus::Skipped,
            ..pending
        };
        let lines = render(&skipped, Language::En);
        assert_eq!(lines[1].to_string(), "▎ Skipped");
    }
}
