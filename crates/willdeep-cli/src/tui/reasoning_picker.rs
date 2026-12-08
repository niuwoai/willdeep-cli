//! Keyboard-driven reasoning-effort picker: a slider whose track shows every
//! level the current Provider accepts. The choice goes through the same
//! `reasoning_commands::set` path as `/reasoning <level>`, including runtime
//! persistence and the "next task only" rule for a running turn.

use super::*;

#[derive(Clone, Debug, Default)]
pub(super) struct ReasoningPickerState {
    /// `None` is the Provider default, then each accepted level in UI order.
    pub(super) choices: Vec<Option<String>>,
    pub(super) selected: usize,
    pub(super) current: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum ReasoningPickerAction {
    None,
    Close,
    Apply(Option<String>),
}

pub(super) fn open(app: &mut App, runtime: &TuiRuntime) {
    let levels =
        willdeep_core::provider::reasoning_levels(runtime.provider_config.reasoning.as_ref());
    let current = runtime.reasoning_level.clone();
    let mut choices = vec![None];
    choices.extend(levels.into_iter().map(Some));
    let selected = choices
        .iter()
        .position(|choice| choice.as_deref() == current.as_deref())
        .unwrap_or(0);
    app.reasoning_picker = Some(ReasoningPickerState {
        choices,
        selected,
        current,
    });
}

fn level_label(choice: Option<&str>, language: Language) -> String {
    match choice {
        Some(level) => level.to_owned(),
        None => language
            .text("Provider 默认", "Provider default", "Provider の既定")
            .to_owned(),
    }
}

fn level_description(choice: Option<&str>, language: Language) -> &'static str {
    match choice {
        None => language.text(
            "不额外指定档位，交给 Provider 自己的默认值",
            "Leave the level unset and let the Provider decide",
            "レベルを指定せず Provider の既定値に任せます",
        ),
        Some("low") => language.text(
            "更快、更省，推理深度最少",
            "Fastest and cheapest, with the least reasoning",
            "最速・低コスト。推論は最小限です",
        ),
        Some("medium") => language.text(
            "速度与推理质量平衡，适合大多数任务",
            "Balanced speed and reasoning quality for most tasks",
            "速度と推論品質のバランス重視。多くのタスク向け",
        ),
        Some("high") => language.text(
            "更深入的推理，等待时间更长",
            "Deeper reasoning with a longer wait",
            "より深い推論。待ち時間は長くなります",
        ),
        Some("xhigh") => language.text(
            "极致推理，最慢也最贵",
            "Maximum reasoning; slowest and most expensive",
            "最大の推論。最も遅く高コストです",
        ),
        Some(_) => language.text(
            "当前 Provider 配置的自定义档位",
            "A custom level configured for this Provider",
            "この Provider に設定されたカスタムレベル",
        ),
    }
}

impl App {
    pub(super) fn handle_reasoning_picker_key(&mut self, key: KeyEvent) -> ReasoningPickerAction {
        let Some(picker) = self.reasoning_picker.as_mut() else {
            return ReasoningPickerAction::None;
        };
        let last = picker.choices.len().saturating_sub(1);
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => ReasoningPickerAction::Close,
            KeyCode::Enter => {
                ReasoningPickerAction::Apply(picker.choices.get(picker.selected).cloned().flatten())
            }
            KeyCode::Left | KeyCode::Char('h') => {
                picker.selected = picker.selected.saturating_sub(1);
                ReasoningPickerAction::None
            }
            KeyCode::Right | KeyCode::Char('l') => {
                picker.selected = (picker.selected + 1).min(last);
                ReasoningPickerAction::None
            }
            KeyCode::Home => {
                picker.selected = 0;
                ReasoningPickerAction::None
            }
            KeyCode::End => {
                picker.selected = last;
                ReasoningPickerAction::None
            }
            KeyCode::Char(digit @ '1'..='9') => {
                if let Some(index) = digit.to_digit(10).map(|digit| digit as usize - 1)
                    && index <= last
                {
                    picker.selected = index;
                }
                ReasoningPickerAction::None
            }
            _ => ReasoningPickerAction::None,
        }
    }
}

pub(super) fn render(f: &mut ratatui::Frame<'_>, app: &mut App) {
    app.reasoning_picker_rect = Rect::default();
    let Some(picker) = app.reasoning_picker.as_ref() else {
        return;
    };
    let language = app.language;
    let width = f.area().width.saturating_sub(4).clamp(28, 72);
    let height = 9.min(f.area().height);
    let popup = centered_rect(width, height, f.area());
    app.reasoning_picker_rect = popup;
    let title = language.text("思考等级", "Reasoning effort", "思考レベル");
    let block = Block::default()
        .borders(Borders::ALL)
        .title(title)
        .border_style(Style::default().fg(Color::LightCyan));
    let inner = block.inner(popup);
    f.render_widget(Clear, popup);
    f.render_widget(block, popup);
    if inner.height < 6 || inner.width < 12 {
        return;
    }
    let current = level_label(picker.current.as_deref(), language);
    f.render_widget(
        Paragraph::new(format!(
            "{}: {current}",
            language.text("当前", "Current", "現在")
        ))
        .style(Style::default().fg(Color::Gray)),
        Rect { height: 1, ..inner },
    );
    let track = Rect {
        y: inner.y + 2,
        height: 1,
        ..inner
    };
    render_track(f, picker, language, track);
    let labels = Rect {
        y: track.y + 1,
        height: 1,
        ..inner
    };
    render_labels(f, picker, language, labels);
    let description = Rect {
        y: labels.y + 2,
        height: 1,
        width: inner.width,
        x: inner.x,
    };
    f.render_widget(
        Paragraph::new(level_description(
            picker
                .choices
                .get(picker.selected)
                .cloned()
                .flatten()
                .as_deref(),
            language,
        ))
        .style(Style::default().fg(Color::LightYellow)),
        description,
    );
    let help = Rect {
        y: inner.bottom() - 1,
        height: 1,
        ..inner
    };
    f.render_widget(
        Paragraph::new(language.text(
            "←→ 调整 · 数字直选 · Enter 应用 · Esc 取消",
            "←→ adjust · digits jump · Enter apply · Esc cancel",
            "←→ 調整 · 数字で移動 · Enter 適用 · Esc 取消",
        ))
        .style(Style::default().fg(Color::Gray)),
        help,
    );
}

/// Evenly spaced markers joined by a track; the selected one is filled.
fn marker_columns(picker: &ReasoningPickerState, width: u16) -> Vec<u16> {
    let count = picker.choices.len() as u16;
    if count <= 1 || width < 4 {
        return vec![width / 2];
    }
    (0..count)
        .map(|index| (index * (width - 1)) / (count - 1))
        .collect()
}

fn render_track(
    f: &mut ratatui::Frame<'_>,
    picker: &ReasoningPickerState,
    _language: Language,
    area: Rect,
) {
    if area.width == 0 {
        return;
    }
    let columns = marker_columns(picker, area.width);
    let mut line = vec!['─'; area.width as usize];
    let mut spans = Vec::<(usize, Color)>::new();
    for (index, column) in columns.iter().enumerate() {
        let selected = index == picker.selected;
        let start = column.saturating_sub(1) as usize;
        let symbol = if selected {
            line[start] = '●';
            Color::LightYellow
        } else {
            line[start] = '○';
            Color::DarkGray
        };
        spans.push((start, symbol));
    }
    let mut cells = line
        .into_iter()
        .map(|character| (character, Color::DarkGray))
        .collect::<Vec<_>>();
    for (start, color) in spans {
        cells[start].1 = color;
    }
    let mut pieces: Vec<(Color, String)> = Vec::new();
    for (character, color) in cells {
        match pieces.last_mut() {
            Some((last, text)) if *last == color => text.push(character),
            _ => pieces.push((color, character.to_string())),
        }
    }
    let spans = pieces
        .into_iter()
        .map(|(color, text)| {
            let mut style = Style::default().fg(color);
            if color == Color::LightYellow {
                style = style.add_modifier(Modifier::BOLD);
            }
            Span::styled(text, style)
        })
        .collect::<Vec<_>>();
    f.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn render_labels(
    f: &mut ratatui::Frame<'_>,
    picker: &ReasoningPickerState,
    language: Language,
    area: Rect,
) {
    if area.width == 0 {
        return;
    }
    let columns = marker_columns(picker, area.width);
    let mut line = vec![(' ', Color::Gray); area.width as usize];
    let mut cursor = 0u16;
    for (index, column) in columns.iter().enumerate() {
        let label = level_label(
            picker.choices.get(index).cloned().flatten().as_deref(),
            language,
        );
        let width = UnicodeWidthStr::width(label.as_str()) as u16;
        let start = column.saturating_sub(width / 2).max(cursor);
        if start + width > area.width {
            break;
        }
        for (offset, character) in label.chars().enumerate() {
            if let Some(cell) = line.get_mut((start + offset as u16) as usize) {
                *cell = (
                    character,
                    if index == picker.selected {
                        Color::LightYellow
                    } else {
                        Color::Gray
                    },
                );
            }
        }
        cursor = start + width + 1;
    }
    let mut pieces: Vec<(Color, String)> = Vec::new();
    for (character, color) in line {
        match pieces.last_mut() {
            Some((last, text)) if *last == color => text.push(character),
            _ => pieces.push((color, character.to_string())),
        }
    }
    let spans = pieces
        .into_iter()
        .map(|(color, text)| {
            let mut style = Style::default().fg(color);
            if color == Color::LightYellow {
                style = style.add_modifier(Modifier::BOLD);
            }
            Span::styled(text, style)
        })
        .collect::<Vec<_>>();
    f.render_widget(Paragraph::new(Line::from(spans)), area);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(levels: &[&str], current: Option<&str>) -> ReasoningPickerState {
        let mut choices = vec![None];
        choices.extend(levels.iter().map(|level| Some((*level).to_owned())));
        ReasoningPickerState {
            selected: choices
                .iter()
                .position(|choice| choice.as_deref() == current)
                .unwrap_or(0),
            choices,
            current: current.map(str::to_owned),
        }
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    #[test]
    fn moves_clamps_jumps_and_applies_the_marked_level() {
        let mut app = App::new(Vec::new(), Language::En);
        app.reasoning_picker = Some(state(&["low", "medium", "high"], Some("medium")));
        assert_eq!(app.reasoning_picker.as_ref().unwrap().selected, 2);
        assert_eq!(
            app.handle_reasoning_picker_key(key(KeyCode::Left)),
            ReasoningPickerAction::None
        );
        assert_eq!(app.reasoning_picker.as_ref().unwrap().selected, 1);
        assert_eq!(
            app.handle_reasoning_picker_key(key(KeyCode::Enter)),
            ReasoningPickerAction::Apply(Some("low".to_owned()))
        );
        app.handle_reasoning_picker_key(key(KeyCode::End));
        assert_eq!(
            app.handle_reasoning_picker_key(key(KeyCode::Enter)),
            ReasoningPickerAction::Apply(Some("high".to_owned()))
        );
        app.handle_reasoning_picker_key(key(KeyCode::Right));
        assert_eq!(app.reasoning_picker.as_ref().unwrap().selected, 3);
        app.handle_reasoning_picker_key(key(KeyCode::Home));
        assert_eq!(
            app.handle_reasoning_picker_key(key(KeyCode::Enter)),
            ReasoningPickerAction::Apply(None)
        );
        app.handle_reasoning_picker_key(key(KeyCode::Char('9')));
        assert_eq!(app.reasoning_picker.as_ref().unwrap().selected, 0);
        assert_eq!(
            app.handle_reasoning_picker_key(key(KeyCode::Esc)),
            ReasoningPickerAction::Close
        );
    }

    #[test]
    fn markers_span_the_track_without_overlapping() {
        let picker = state(&["low", "medium", "high", "xhigh"], None);
        let columns = marker_columns(&picker, 40);
        assert_eq!(columns.first(), Some(&0));
        assert_eq!(columns.last(), Some(&39));
        assert!(columns.windows(2).all(|pair| pair[0] < pair[1]));
    }
}
