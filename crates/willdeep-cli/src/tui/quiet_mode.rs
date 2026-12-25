use super::*;
use std::sync::OnceLock;

const INPUT_BREATH_PERIOD: Duration = Duration::from_secs(8);
const INPUT_BREATH_PEAK_START: Duration = Duration::from_secs(5);
const INPUT_BREATH_PEAK_END: Duration = Duration::from_millis(6_500);

fn idle_input_background(app: &App, elapsed: Duration) -> Color {
    if !app.ui.input_breathing {
        return COMPOSER_BACKGROUND;
    }
    let can_breathe = app.composer_ready()
        && app.input.is_empty()
        && app.visible_input_suggestion().is_none()
        && !app.has_open_overlay();
    if !can_breathe {
        return COMPOSER_BACKGROUND;
    }

    let phase_ms = elapsed.as_millis() % INPUT_BREATH_PERIOD.as_millis();
    if (INPUT_BREATH_PEAK_START.as_millis()..INPUT_BREATH_PEAK_END.as_millis()).contains(&phase_ms)
    {
        Color::DarkGray
    } else {
        COMPOSER_BACKGROUND
    }
}

fn current_idle_input_background(app: &App) -> Color {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    idle_input_background(app, EPOCH.get_or_init(Instant::now).elapsed())
}

/// 简洁 UI 运行中的单行滚动动态条：放在输入框/状态栏附近，把当前步骤数与最新
/// 思考/工具/旁白收成一行滚动尾巴，避免多轮中间态文字占据主聊天区视线。
fn compact_live_ticker(app: &App, width: usize) -> Option<String> {
    if !app.running
        || !app.concise_turn()
        || app.composer_expanded
        || app.approval.is_some()
        || app.question.is_some()
        || app.compression.is_some()
    {
        return None;
    }
    let tool_steps = app.turn_projection.start.map_or(0, |start| {
        app.transcript
            .iter()
            .skip(start)
            .filter(|row| narration::tool_row_marker(row).is_some())
            .count()
    });
    let step_badge = if tool_steps > 0 {
        app.language.pick(
            format!("▸ 进度({tool_steps}步) · "),
            format!("▸ Progress ({tool_steps}) · "),
            format!("▸ 進捗({tool_steps}件) · "),
        )
    } else {
        app.language
            .text("▸ 动态 · ", "▸ Activity · ", "▸ 状況 · ")
            .to_owned()
    };
    let (prefix, raw_body) = if app.transient_kind == StreamKind::Reasoning
        && let Some(thought) = app
            .transient_thought
            .as_deref()
            .map(str::trim)
            .filter(|text| !text.is_empty())
    {
        (
            format!(
                "{}{} · ",
                step_badge,
                app.language.text("思考中", "Thinking", "思考中")
            ),
            thought.to_owned(),
        )
    } else if let Some(index) = app.latest_step() {
        let row = app.transcript[index].as_str();
        let cleaned = row
            .strip_prefix(ASSISTANT_ROW_PREFIX)
            .or_else(|| row.strip_prefix("· "))
            .unwrap_or(row)
            .trim();
        if cleaned.is_empty() {
            return None;
        }
        (step_badge, cleaned.to_owned())
    } else if app.transient_thought.is_none()
        && let Some(held) = app
            .held_narration
            .as_deref()
            .map(str::trim)
            .filter(|text| !text.is_empty())
    {
        (step_badge, held.to_owned())
    } else if let Some(progress) = app
        .progress_log
        .back()
        .map(String::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
    {
        (step_badge, progress.to_owned())
    } else {
        return None;
    };
    let tail = narration::tail_within_rows(&prefix, &raw_body, width.max(1), 1);
    (!tail.is_empty()).then(|| format!("{prefix}{tail}"))
}

/// Fixed compact UI. Dialogs and the sidebar are rendered by the common layer.
/// The composer and optional footer always span the whole terminal, including padding.
pub(super) fn render(
    frame: &mut ratatui::Frame<'_>,
    app: &mut App,
    chat_canvas: Rect,
) -> std::rc::Rc<[Rect]> {
    let canvas = frame.area();
    // Hiding routine statistics must not hide ongoing work or an action result.
    let show_status = app.ui.compact_status_line
        || app.notice.is_some()
        || app.running
        || app.awaiting_since.is_some()
        || app.human_turn_wait().is_some()
        || matches!(
            app.last_turn_outcome,
            Some(
                turn_status::TurnOutcome::Partial
                    | turn_status::TurnOutcome::Failed
                    | turn_status::TurnOutcome::Interrupted
                    | turn_status::TurnOutcome::Cancelled
            )
        );
    let width = canvas.width.saturating_sub(2).max(1) as usize;
    let live_ticker = compact_live_ticker(app, width);
    let usage_tip = usage_tips::current_line(app, width, canvas.height);
    let preferred = app.input.visual_line_count(width).clamp(3, 6) as u16;
    let approval_rows = human_gate_ui::approval_rows(
        app,
        canvas.width,
        canvas.height,
        if app.composer_expanded {
            4
        } else {
            preferred + 3 + u16::from(live_ticker.is_some()) + u16::from(usage_tip.is_some())
        },
    );
    let lines = if app.composer_expanded {
        canvas.height.saturating_sub(3 + approval_rows)
    } else {
        preferred
    };
    let layout = Layout::vertical([
        Constraint::Min(1),
        Constraint::Length(u16::from(live_ticker.is_some())),
        Constraint::Length(u16::from(!app.attachments.is_empty())),
        Constraint::Length(approval_rows),
        Constraint::Length(u16::from(usage_tip.is_some())),
        Constraint::Length(lines + 1),
        Constraint::Length(u16::from(show_status)),
    ])
    .split(canvas);
    app.approval_rect = layout[3];
    let tip_rect = layout[4];
    let areas: std::rc::Rc<[Rect]> =
        vec![layout[0], layout[1], layout[2], layout[5], layout[6]].into();
    app.transcript_rect = Rect {
        width: chat_canvas.width,
        ..areas[0]
    };
    app.transcript_width = app.transcript_rect.width.saturating_sub(2).max(1) as usize;
    // 简洁 UI 没有边框，只有左右各一列内边距；正文从矩形左上角往里一列、第一行就
    // 是内容。选区与点击都按这个矩形落点。
    app.transcript_content = Rect {
        x: app.transcript_rect.x.saturating_add(1),
        y: app.transcript_rect.y,
        width: app.transcript_rect.width.saturating_sub(2),
        height: app.transcript_rect.height,
    };
    app.viewport_height = app.transcript_rect.height.max(1) as usize;
    let (transient, notice, waiting) = app.prepare_transcript_frame();
    let max = app.max_scroll();
    app.scroll_from_bottom = app.scroll_from_bottom.min(max);
    let offset = max.saturating_sub(app.scroll_from_bottom);
    let mut colored =
        app.transcript_viewport(&transient, notice.as_ref(), waiting.as_ref(), offset);
    app.transcript_render_offset = offset;
    // 简洁 UI 同样画出选区：拖选时没有高亮，用户根本看不出选中了哪几行，
    // 只能靠松手后剪贴板里是不是真有字来猜。
    app.highlight_chat_selection(&mut colored, offset);
    app.update_user_message_hits(offset, app.transcript_rect.y);
    frame.render_widget(
        Paragraph::new(colored).block(Block::default().padding(Padding::horizontal(1))),
        app.transcript_rect,
    );
    if let Some(ticker) = live_ticker {
        app.activity_rect = areas[1];
        frame.render_widget(
            Paragraph::new(Line::styled(ticker, Style::default().fg(Color::DarkGray)))
                .block(Block::default().padding(Padding::horizontal(1))),
            areas[1],
        );
    } else {
        app.activity_rect = Rect::default();
    }
    if let Some(tip_line) = usage_tip {
        frame.render_widget(
            Paragraph::new(tip_line).block(Block::default().padding(Padding::horizontal(1))),
            tip_rect,
        );
    }
    app.prompt_rect = areas[3];
    let (row, col) = app.input.cursor_visual(width);
    let visible = areas[3].height.saturating_sub(1).max(1) as usize;
    app.update_prompt_scroll(row, visible);
    let suggestion = app.composer_suggestion_text();
    let suggestion_visible = suggestion.is_some();
    let show_placeholder = !suggestion_visible
        && app.composer_ready()
        && app.input.is_empty()
        && !app.composer_placeholder_dismissed;
    let body = match suggestion {
        Some(text) => text,
        None if show_placeholder => Text::from(Span::styled(
            match app.language {
                Language::ZhCn => "请说出你的需求",
                Language::Ja => "ご要望を入力してください",
                Language::En => "Tell me what you need",
            },
            Style::default()
                .fg(Color::Gray)
                .add_modifier(Modifier::ITALIC),
        )),
        None => Text::from(app.input.wrapped_text(width)),
    };
    let bang_mode = shell_command::is_bang_input(app.input.text());
    let style = if bang_mode {
        Style::default()
            .fg(Color::Yellow)
            .bg(if app.composer_ready() {
                current_idle_input_background(app)
            } else {
                COMPOSER_BACKGROUND
            })
    } else if app.composer_ready() {
        app.composer_style().bg(current_idle_input_background(app))
    } else {
        Style::default().fg(Color::Cyan).bg(COMPOSER_BACKGROUND)
    };
    // Paint the complete rectangle first: text length and line wrapping must not
    // determine background coverage at the right edge or on empty rows.
    let bottom = Rect {
        y: areas[2].y,
        height: canvas.bottom().saturating_sub(areas[2].y),
        ..canvas
    };
    frame.render_widget(Block::default().style(style), bottom);
    if !app.attachments.is_empty() {
        let items = app
            .attachments
            .iter()
            .map(|item| item.summary())
            .collect::<Vec<_>>()
            .join("  ");
        frame.render_widget(
            Paragraph::new(format!("{} · {items}", app.ui.attachment_shortcut.label()))
                .style(style),
            areas[2],
        );
    }
    let input = Paragraph::new(body)
        .style(style)
        .block(
            Block::default()
                .borders(Borders::TOP)
                // Ratatui renders line-drawing glyphs through the cell center.
                // The upper eighth block keeps this thin divider at the top edge.
                .border_set(ratatui::symbols::border::Set {
                    top_left: "▔",
                    horizontal_top: "▔",
                    top_right: "▔",
                    ..ratatui::symbols::border::PLAIN
                })
                .padding(Padding::horizontal(1))
                .border_style(Style::default().fg(Color::DarkGray)),
        )
        .scroll((app.prompt_scroll.min(u16::MAX as usize) as u16, 0));
    let input = if suggestion_visible || show_placeholder {
        input.wrap(Wrap { trim: false })
    } else {
        input
    };
    frame.render_widget(input, areas[3]);
    app.render_reading_indicator(frame);
    app.render_prompt_selection(frame);
    if show_status {
        let status = app.status_line();
        frame.render_widget(
            Paragraph::new(status_shimmer::line(app, &status, style.fg(Color::Gray)))
                .style(style.fg(Color::Gray)),
            areas[4],
        );
    }
    if app.focus == FocusPane::Prompt
        && !app.input.selection_active()
        && !app.has_open_overlay()
        && areas[3].height > 1
        && canvas.width > 2
    {
        frame.set_cursor_position((
            areas[3].x + 1 + col.min(width - 1) as u16,
            areas[3].y + 1 + row.saturating_sub(app.prompt_scroll) as u16,
        ));
    }
    areas
}

#[cfg(test)]
mod tests {
    use super::*;

    fn compact_app() -> App {
        let mut app = App::new(vec!["WillDeep: retained answer".into()], Language::En);
        app.ui.mode = crate::config::UiMode::Compact;
        app
    }

    /// 模拟一次完整的单击：事件循环里按下与松手都会走选区处理，点开在松手时生效。
    fn click_transcript(app: &mut App, x: u16, y: u16) {
        use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
        for kind in [
            MouseEventKind::Down(MouseButton::Left),
            MouseEventKind::Up(MouseButton::Left),
        ] {
            let mouse = MouseEvent {
                kind,
                column: x,
                row: y,
                modifiers: crossterm::event::KeyModifiers::NONE,
            };
            if app.handle_chat_selection_mouse(mouse) {
                continue;
            }
            if matches!(kind, MouseEventKind::Down(_)) {
                app.handle_mouse(
                    x,
                    y,
                    &BackgroundTaskRegistry::default(),
                    &SkillCatalog::default(),
                );
            }
        }
    }

    fn screen(terminal: &Terminal<ratatui::backend::TestBackend>) -> String {
        terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect()
    }

    #[test]
    fn full_ui_is_default_and_compact_does_not_change_on_input() {
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(120, 30)).unwrap();
        let mut app = App::new(vec![], Language::En);
        draw(
            &mut terminal,
            &mut app,
            &SkillCatalog::default(),
            &quiet_test_session(),
        )
        .unwrap();
        assert!(!app.quiet_drawn);
        assert!(screen(&terminal).contains("Activity"));
        app.ui.mode = crate::config::UiMode::Compact;
        draw(
            &mut terminal,
            &mut app,
            &SkillCatalog::default(),
            &quiet_test_session(),
        )
        .unwrap();
        assert!(app.quiet_drawn);
        app.handle_paste("first character".into());
        draw(
            &mut terminal,
            &mut app,
            &SkillCatalog::default(),
            &quiet_test_session(),
        )
        .unwrap();
        assert!(app.quiet_drawn);
        assert_eq!(app.input.text(), "first character");
        assert!(!screen(&terminal).contains("Activity"));
    }

    #[test]
    fn hidden_routine_footer_keeps_active_work_and_failure_visible() {
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(120, 30)).unwrap();
        let mut app = compact_app();
        app.ui.compact_status_line = false;
        app.begin_turn(false, "Preparing".into());
        app.note_turn_phase(turn_status::TurnPhase::WaitingModel);
        draw(
            &mut terminal,
            &mut app,
            &SkillCatalog::default(),
            &quiet_test_session(),
        )
        .unwrap();
        assert!(screen(&terminal).contains("Waiting for model"));

        app.note_turn_outcome(turn_status::TurnOutcome::Failed);
        app.finish_turn();
        draw(
            &mut terminal,
            &mut app,
            &SkillCatalog::default(),
            &quiet_test_session(),
        )
        .unwrap();
        assert!(screen(&terminal).to_lowercase().contains("failed"));
        assert!(screen(&terminal).contains("retained answer"));
    }

    #[test]
    fn input_separator_sits_on_the_top_edge_of_the_background() {
        for running in [false, true] {
            for footer in [false, true] {
                let mut app = compact_app();
                app.running = running;
                app.ui.compact_status_line = footer;
                let mut terminal =
                    Terminal::new(ratatui::backend::TestBackend::new(120, 30)).unwrap();
                for (width, height) in [(120, 30), (45, 18), (160, 40)] {
                    terminal.backend_mut().resize(width, height);
                    terminal.resize(Rect::new(0, 0, width, height)).unwrap();
                    draw(
                        &mut terminal,
                        &mut app,
                        &SkillCatalog::default(),
                        &quiet_test_session(),
                    )
                    .unwrap();
                    let buffer = terminal.backend().buffer();
                    let top = app.prompt_rect.y;
                    for x in 0..width {
                        let separator = &buffer[(x, top)];
                        assert_eq!(separator.symbol(), "▔");
                        assert_eq!(separator.fg, Color::DarkGray);
                        assert_eq!(separator.bg, buffer[(x, top + 1)].bg);
                        assert_ne!(separator.bg, buffer[(x, top - 1)].bg);
                    }
                }
            }
        }
    }

    #[test]
    fn idle_input_background_breathes_slowly_and_stops_for_interaction() {
        let mut app = compact_app();
        app.ui.input_breathing = true;
        assert_eq!(
            idle_input_background(&app, Duration::from_secs(1)),
            COMPOSER_BACKGROUND
        );
        assert_eq!(
            idle_input_background(&app, Duration::from_secs(5)),
            Color::DarkGray
        );
        assert_eq!(
            idle_input_background(&app, Duration::from_secs(7)),
            COMPOSER_BACKGROUND
        );

        app.input.insert("draft");
        assert_eq!(
            idle_input_background(&app, Duration::from_secs(5)),
            COMPOSER_BACKGROUND
        );
        app.input.take();
        app.begin_turn(false, "working".into());
        assert_eq!(
            idle_input_background(&app, Duration::from_secs(5)),
            COMPOSER_BACKGROUND
        );
    }

    #[test]
    fn bottom_background_covers_all_columns_after_resize_with_or_without_footer() {
        for running in [false, true] {
            for footer in [false, true] {
                let mut app = compact_app();
                app.running = running;
                app.ui.compact_status_line = footer;
                app.input.insert("unsent draft");
                let mut terminal =
                    Terminal::new(ratatui::backend::TestBackend::new(120, 30)).unwrap();
                for (width, height) in [(120, 30), (45, 18), (160, 40), (8, 4)] {
                    terminal.backend_mut().resize(width, height);
                    terminal.resize(Rect::new(0, 0, width, height)).unwrap();
                    draw(
                        &mut terminal,
                        &mut app,
                        &SkillCatalog::default(),
                        &quiet_test_session(),
                    )
                    .unwrap();
                    let buffer = terminal.backend().buffer();
                    let bg = buffer[(0, height - 1)].bg;
                    assert_eq!(bg, COMPOSER_BACKGROUND);
                    for y in app.prompt_rect.y..height {
                        for x in 0..width {
                            assert_eq!(
                                buffer[(x, y)].bg,
                                bg,
                                "unpainted ({x}, {y}), {width}x{height}"
                            );
                        }
                    }
                    assert_eq!(app.prompt_rect.width, width);
                    assert_eq!(app.input.text(), "unsent draft");
                }
            }
        }
    }

    #[test]
    fn placeholder_shows_only_when_idle_and_hides_after_click_or_typing() {
        let mut app = compact_app();
        app.language = Language::ZhCn;
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(100, 24)).unwrap();
        draw(
            &mut terminal,
            &mut app,
            &SkillCatalog::default(),
            &quiet_test_session(),
        )
        .unwrap();
        let rendered = screen(&terminal).replace(' ', "");
        assert!(
            rendered.contains("请说出你的需求"),
            "rendered screen: {rendered}"
        );

        app.handle_mouse(
            app.prompt_rect.x + 5,
            app.prompt_rect.y + 1,
            &BackgroundTaskRegistry::default(),
            &SkillCatalog::default(),
        );
        draw(
            &mut terminal,
            &mut app,
            &SkillCatalog::default(),
            &quiet_test_session(),
        )
        .unwrap();
        assert!(
            !screen(&terminal)
                .replace(' ', "")
                .contains("请说出你的需求")
        );

        app.handle_paste("帮我修复这个问题".into());
        draw(
            &mut terminal,
            &mut app,
            &SkillCatalog::default(),
            &quiet_test_session(),
        )
        .unwrap();
        let rendered = screen(&terminal).replace(' ', "");
        assert!(rendered.contains("帮我修复这个问题"));
        assert!(!rendered.contains("请说出你的需求"));
    }

    #[test]
    fn optional_footer_uses_the_full_ui_information_and_stays_on_the_last_row() {
        let mut app = compact_app();
        app.context_tokens = 34560;
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(180, 30)).unwrap();
        for language in [Language::ZhCn, Language::En, Language::Ja] {
            app.language = language;
            app.ui.mode = crate::config::UiMode::Full;
            draw(
                &mut terminal,
                &mut app,
                &SkillCatalog::default(),
                &quiet_test_session(),
            )
            .unwrap();
            let expected: Vec<_> = (0..180)
                .map(|x| terminal.backend().buffer()[(x, 29)].symbol().to_owned())
                .collect();
            app.ui.mode = crate::config::UiMode::Compact;
            draw(
                &mut terminal,
                &mut app,
                &SkillCatalog::default(),
                &quiet_test_session(),
            )
            .unwrap();
            let buffer = terminal.backend().buffer();
            let last: Vec<_> = (0..180)
                .map(|x| buffer[(x, 29)].symbol().to_owned())
                .collect();
            assert_eq!(last, expected);
            app.ui.compact_status_line = false;
            draw(
                &mut terminal,
                &mut app,
                &SkillCatalog::default(),
                &quiet_test_session(),
            )
            .unwrap();
            assert!(!screen(&terminal).contains("27%"));
            app.ui.compact_status_line = true;
        }
    }

    #[test]
    fn compact_ui_keeps_sidebar_queue_and_approval_operable_without_switching_mode() {
        let mut app = compact_app();
        app.input.insert("unsent draft");
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(160, 30)).unwrap();
        app.sidebar_visible = true;
        draw(
            &mut terminal,
            &mut app,
            &SkillCatalog::default(),
            &quiet_test_session(),
        )
        .unwrap();
        assert!(app.quiet_drawn);
        assert!(app.sidebar_rect.width > 0);
        assert_eq!(app.prompt_rect.width, 160);
        assert!(app.sidebar_rect.bottom() <= app.prompt_rect.y);
        app.open_prompt_queue();
        draw(
            &mut terminal,
            &mut app,
            &SkillCatalog::default(),
            &quiet_test_session(),
        )
        .unwrap();
        assert!(app.quiet_drawn);
        assert!(screen(&terminal).to_lowercase().contains("queue"));
        app.prompt_queue = None;
        let (sender, _receiver) = oneshot::channel();
        app.approval = Some(("approval remains visible".into(), false, sender));
        draw(
            &mut terminal,
            &mut app,
            &SkillCatalog::default(),
            &quiet_test_session(),
        )
        .unwrap();
        assert!(screen(&terminal).contains("approval remains visible"));
        assert_eq!(app.input.text(), "unsent draft");
        assert!(app.quiet_drawn);
    }

    #[test]
    fn hidden_statistics_do_not_hide_important_notices() {
        let mut app = compact_app();
        app.ui.compact_status_line = false;
        app.notice = Some("Important action result".into());
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
        draw(
            &mut terminal,
            &mut app,
            &SkillCatalog::default(),
            &quiet_test_session(),
        )
        .unwrap();
        assert!(app.quiet_drawn);
        assert!(screen(&terminal).contains("Important action result"));
        assert!(app.notice.is_none());
        draw(
            &mut terminal,
            &mut app,
            &SkillCatalog::default(),
            &quiet_test_session(),
        )
        .unwrap();
        assert!(!screen(&terminal).contains("Important action result"));
    }

    #[test]
    fn compact_ui_expands_and_collapses_thought_on_click() {
        let mut app = compact_app();
        app.stream_transient(StreamKind::Reasoning, "hidden chain of thought");
        let row = app.transient_row().unwrap();
        assert!(row.starts_with("· + Thought: "), "{row}");
        assert!(
            row.ends_with('s'),
            "thought elapsed must be in seconds: {row}"
        );
        assert!(
            !row.ends_with("ms"),
            "thought elapsed must not be in ms: {row}"
        );
        app.finish_thought();

        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(100, 24)).unwrap();
        draw(
            &mut terminal,
            &mut app,
            &SkillCatalog::default(),
            &quiet_test_session(),
        )
        .unwrap();
        assert!(!screen(&terminal).contains("hidden chain of thought"));
        assert_eq!(app.thought_hit_rows.len(), 1);
        let (thought_row, _) = app.thought_hit_rows[0];

        // 真实的点开是「按下 → 松手」两步：按下只记下行号，松手才展开。
        let x = app.transcript_rect.x + 2;
        click_transcript(&mut app, x, thought_row);
        draw(
            &mut terminal,
            &mut app,
            &SkillCatalog::default(),
            &quiet_test_session(),
        )
        .unwrap();
        assert!(screen(&terminal).contains("hidden chain of thought"));

        // 真实的点开是「按下 → 松手」两步：按下只记下行号，松手才展开。
        let x = app.transcript_rect.x + 2;
        click_transcript(&mut app, x, thought_row);
        draw(
            &mut terminal,
            &mut app,
            &SkillCatalog::default(),
            &quiet_test_session(),
        )
        .unwrap();
        assert!(!screen(&terminal).contains("hidden chain of thought"));
    }

    #[test]
    fn compact_ui_renders_single_line_rolling_ticker_above_composer_while_running() {
        let mut app = compact_app();
        app.language = Language::ZhCn;
        app.begin_turn(true, "工作中".into());
        app.note_narration(
            "I'll wait for the verification I just launched to reach its terminal result.",
        );
        app.note_tool_requested("get_job_output", Some("job_123"), None);
        app.note_tool_completed("get_job_output", None, None, false);

        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(100, 24)).unwrap();
        draw(
            &mut terminal,
            &mut app,
            &SkillCatalog::default(),
            &quiet_test_session(),
        )
        .unwrap();
        assert_eq!(app.activity_rect.height, 1);
        assert_eq!(app.activity_rect.y + 1, app.prompt_rect.y);
        let ticker_row: String = (0..100)
            .map(|x| {
                terminal.backend().buffer()[(x, app.activity_rect.y)]
                    .symbol()
                    .to_owned()
            })
            .collect();
        assert!(
            ticker_row.replace(' ', "").contains("进度(1步)"),
            "{ticker_row}"
        );
        assert!(ticker_row.contains("get_job_output"), "{ticker_row}");

        app.note_turn_outcome(turn_status::TurnOutcome::Completed);
        app.note_reply("验证通过。");
        app.finish_turn();
        draw(
            &mut terminal,
            &mut app,
            &SkillCatalog::default(),
            &quiet_test_session(),
        )
        .unwrap();
        assert_eq!(app.activity_rect.height, 0);
    }
}
