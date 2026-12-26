//! Soft per-character highlight for the footer while a turn is actually working.
//!
//! Uses the terminal's own ANSI palette so the animation stays legible on both
//! light and dark themes instead of hard-coding one RGB color. Only the phase
//! label animates; the spinner, timers and counters keep their normal color.

use super::*;
use std::sync::OnceLock;

const CYCLE: Duration = Duration::from_millis(2_400);
const CYCLE_MS: u128 = CYCLE.as_millis();
/// Width of the moving highlight, in ordinary ASCII columns.
const HALO: f64 = 6.0;
const PEAK: Style = Style::new()
    .fg(Color::LightYellow)
    .add_modifier(Modifier::BOLD);
const NEAR: Style = Style::new().fg(Color::LightCyan);

/// How often a pure visual frame redraws the footer highlight.
pub(super) const FRAME_PERIOD: Duration = Duration::from_millis(100);

/// Start every process at the same phase so a freshly opened footer already
/// shows the sweep rather than a stalled label.
pub(super) fn elapsed() -> Duration {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    EPOCH.get_or_init(Instant::now).elapsed()
}

fn enabled() -> bool {
    std::env::var_os("NO_COLOR").is_none()
        && !matches!(std::env::var("TERM").as_deref(), Ok("dumb"))
}

/// A soft band around a moving head. `span` is the label width in ASCII columns;
/// the head travels from just off the left edge to just past the right one.
fn style_at(column: f64, span: f64, phase: Duration) -> Style {
    let travel = span + 16.0;
    let head = (phase.as_millis() % CYCLE_MS) as f64 / CYCLE_MS as f64 * travel - 8.0;
    let delta = (head - column).abs();
    if delta < 1.0 {
        PEAK
    } else if delta < HALO {
        NEAR
    } else {
        Style::new()
    }
}

/// The phase label rendered with a moving highlight. The rest of the status
/// line is returned untouched; without animation support this is one plain span.
pub(super) fn line(app: &App, text: &str, base: Style) -> Text<'static> {
    render_line(app, text, base, enabled())
}

fn render_line(app: &App, text: &str, base: Style, animate: bool) -> Text<'static> {
    let Some(activity) = app
        .working_activity()
        .filter(|_| animate && app.status_shimmer_epoch.is_some())
    else {
        return Text::from(Line::styled(text.to_owned(), base));
    };
    let Some(start) = text.find(activity.as_str()) else {
        return Text::from(Line::styled(text.to_owned(), base));
    };
    let end = start + activity.len();
    let span: f64 = activity
        .chars()
        .map(|character| UnicodeWidthChar::width(character).unwrap_or(0).max(1) as f64)
        .sum();
    let phase = elapsed();
    let mut spans = Vec::new();
    if start > 0 {
        spans.push(Span::styled(text[..start].to_owned(), base));
    }
    // Advance by display width so wide CJK characters step at the same visual
    // speed as ASCII instead of doubling the sweep.
    let mut column = 0.0;
    for character in activity.chars() {
        let mut glyph = [0u8; 4];
        spans.push(Span::styled(
            character.encode_utf8(&mut glyph).to_owned(),
            base.patch(style_at(column, span, phase)),
        ));
        column += UnicodeWidthChar::width(character).unwrap_or(0).max(1) as f64;
    }
    if end < text.len() {
        spans.push(Span::styled(text[end..].to_owned(), base));
    }
    Text::from(Line::from(spans))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn working_app() -> App {
        let mut app = App::new(Vec::new(), Language::En);
        app.status_shimmer_epoch = Some(Instant::now());
        app.begin_turn(false, "working".to_owned());
        app.note_turn_phase(turn_status::TurnPhase::WaitingModel);
        app
    }

    fn joined(text: &Text<'static>) -> String {
        text.lines[0]
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect()
    }

    #[test]
    fn animation_preserves_the_exact_status_text() {
        let mut app = working_app();
        let plain = app.status_line();
        let base = Style::new().fg(Color::Gray);
        let rendered = render_line(&app, &plain, base, true);
        assert_eq!(joined(&rendered), plain);
        assert!(rendered.lines[0].spans.len() > 3);
        let static_line = render_line(&app, &plain, base, false);
        assert_eq!(joined(&static_line), plain);
        assert_eq!(static_line.lines[0].spans.len(), 1);
    }

    #[test]
    fn only_the_phase_label_changes_color_in_a_drawn_footer() {
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(160, 30)).unwrap();
        let mut app = working_app();
        let session = quiet_test_session();
        crate::tui::draw(&mut terminal, &mut app, &SkillCatalog::default(), &session).unwrap();
        let buffer = terminal.backend().buffer();
        let status_y = (0..buffer.area.height)
            .find(|y| {
                let row = (0..buffer.area.width)
                    .map(|x| buffer[(x, *y)].symbol())
                    .collect::<String>();
                row.contains(&app.status_line())
            })
            .expect("working footer is drawn");
        let highlighted = (0..buffer.area.width)
            .filter(|x| {
                let cell = &buffer[(*x, status_y)];
                cell.fg != Color::Gray && !cell.symbol().trim().is_empty()
            })
            .count();
        assert!(highlighted > 0, "phase label keeps a moving highlight");
        let elapsed = (0..buffer.area.width)
            .filter(|x| buffer[(*x, status_y)].symbol() == "·")
            .count();
        assert!(elapsed > 0);
    }

    #[test]
    fn animation_never_covers_human_gates_background_or_finished_turns() {
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(160, 30)).unwrap();
        let mut app = working_app();
        let session = quiet_test_session();
        app.waiting_background = true;
        crate::tui::draw(&mut terminal, &mut app, &SkillCatalog::default(), &session).unwrap();
        let buffer = terminal.backend().buffer();
        let colored = (0..buffer.area.height)
            .flat_map(|y| (0..buffer.area.width).map(move |x| (x, y)))
            .filter(|(x, y)| {
                let cell = &buffer[(*x, *y)];
                matches!(cell.fg, Color::LightBlue | Color::LightCyan)
            })
            .count();
        assert_eq!(colored, 0, "background wait must stay static");
    }

    #[test]
    fn human_gates_background_and_finished_turns_stay_static() {
        let mut app = working_app();
        let plain = app.status_line();
        assert!(app.working_activity().is_some());
        app.waiting_background = true;
        assert!(app.working_activity().is_none());
        app.waiting_background = false;
        let (answer_tx, _answer_rx) = oneshot::channel();
        app.enqueue_question(AskDialog {
            request: UserQuestion {
                question: "choose".to_owned(),
                options: Vec::new(),
                multi_select: false,
            },
            selected: 0,
            checked: Vec::new(),
            answer: PromptEditor::default(),
            sender: answer_tx,
        });
        assert!(app.working_activity().is_none());
        app.question = None;
        app.finish_turn();
        assert!(app.working_activity().is_none());
        assert_eq!(joined(&line(&app, &plain, Style::default())), plain);
    }
}
