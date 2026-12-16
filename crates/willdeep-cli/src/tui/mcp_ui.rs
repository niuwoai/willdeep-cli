//! `/mcp` 面板：列出 MCP 服务、鉴权与登录状态，`Enter` 为 OAuth 服务打开授权。
//!
//! 数据来自 `$WILLDEEP_HOME/.mcp/*.toml` 与本机 token 文件，打开面板时读一次；
//! 登录本身在后台跑，进度和结果经运行时的 transcript 通道回来，不阻塞 TUI。

use super::*;
use crate::mcp_cmd::McpServerRow;

#[derive(Default)]
pub(super) struct McpPickerState {
    pub(super) editor: PromptEditor,
    pub(super) rows: Vec<McpServerRow>,
    pub(super) filtered: Vec<usize>,
    pub(super) selected: usize,
}

pub(super) enum McpPickerAction {
    None,
    Close,
    /// Run the OAuth login flow for this server.
    Authorize(String),
    /// Add `[oauth]` to a remote HTTP server that never declared it, then
    /// start the authorization flow.
    EnableOauth(String),
    /// Reload all MCP servers from disk immediately.
    Reload,
    /// The row does not need OAuth; show why instead of starting a login.
    Notice(String),
}

impl App {
    pub(super) fn open_mcp_picker(&mut self, rows: Vec<McpServerRow>) {
        self.palette = None;
        self.search = None;
        self.session_picker = None;
        self.workspace_picker = None;
        self.model_picker = None;
        self.group_picker = None;
        let mut picker = McpPickerState {
            rows,
            ..McpPickerState::default()
        };
        picker.filtered = (0..picker.rows.len()).collect();
        // 需要授权且还没登录的服务排在前面，用户一打开就知道该点谁。
        picker.filtered.sort_by_key(|index| {
            let row = &picker.rows[*index];
            (!row.oauth || row.signed_in, row.name.clone())
        });
        self.mcp_picker = Some(picker);
    }

    fn refresh_mcp_picker_matches(&mut self) {
        let Some(picker) = self.mcp_picker.as_mut() else {
            return;
        };
        let query = picker.editor.text().trim().to_lowercase();
        let mut ranked = picker
            .rows
            .iter()
            .enumerate()
            .filter_map(|(index, row)| {
                let haystack =
                    format!("{} {} {} {}", row.name, row.transport, row.auth, row.target)
                        .to_lowercase();
                fuzzy_score(&query, &haystack).map(|score| (score, index))
            })
            .collect::<Vec<_>>();
        ranked.sort_by_key(|(score, index)| (*score, *index));
        picker.filtered = ranked.into_iter().map(|(_, index)| index).collect();
        picker.selected = 0;
    }

    pub(super) fn handle_mcp_picker_key(&mut self, key: KeyEvent) -> McpPickerAction {
        let Some(picker) = self.mcp_picker.as_mut() else {
            return McpPickerAction::None;
        };
        if key.code == KeyCode::Esc {
            return McpPickerAction::Close;
        }
        let mut query_changed = false;
        match key.code {
            KeyCode::Up | KeyCode::BackTab if !picker.filtered.is_empty() => {
                picker.selected = picker
                    .selected
                    .checked_sub(1)
                    .unwrap_or(picker.filtered.len() - 1);
            }
            KeyCode::Down | KeyCode::Tab if !picker.filtered.is_empty() => {
                picker.selected = (picker.selected + 1) % picker.filtered.len();
            }
            KeyCode::PageUp if !picker.filtered.is_empty() => {
                picker.selected = picker.selected.saturating_sub(10);
            }
            KeyCode::PageDown if !picker.filtered.is_empty() => {
                picker.selected = (picker.selected + 10).min(picker.filtered.len() - 1);
            }
            KeyCode::Enter if !picker.filtered.is_empty() => {
                let index = picker.filtered[picker.selected.min(picker.filtered.len() - 1)];
                return mcp_picker_choice(&picker.rows[index], self.language);
            }
            KeyCode::Left => picker.editor.left(),
            KeyCode::Right => picker.editor.right(),
            KeyCode::Home => picker.editor.home(),
            KeyCode::End => picker.editor.end(),
            KeyCode::Backspace => {
                picker.editor.backspace();
                query_changed = true;
            }
            KeyCode::Delete => {
                picker.editor.delete();
                query_changed = true;
            }
            KeyCode::Char('r') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                return McpPickerAction::Reload;
            }
            KeyCode::Char('o')
                if key.modifiers.contains(KeyModifiers::CONTROL) && !picker.filtered.is_empty() =>
            {
                let index = picker.filtered[picker.selected.min(picker.filtered.len() - 1)];
                return mcp_oauth_shortcut(&picker.rows[index], self.language);
            }
            KeyCode::Char(character)
                if !key.modifiers.intersects(
                    KeyModifiers::CONTROL | KeyModifiers::SUPER | KeyModifiers::ALT,
                ) =>
            {
                picker.editor.insert(&character.to_string());
                query_changed = true;
            }
            _ => {}
        }
        if query_changed {
            self.refresh_mcp_picker_matches();
        }
        McpPickerAction::None
    }

    pub(super) fn mcp_picker_scroll(&mut self, delta: isize) {
        let Some(picker) = self.mcp_picker.as_mut() else {
            return;
        };
        if picker.filtered.is_empty() {
            return;
        }
        if delta < 0 {
            picker.selected = picker.selected.saturating_sub(1);
        } else {
            picker.selected = (picker.selected + 1).min(picker.filtered.len() - 1);
        }
    }

    pub(super) fn activate_mcp_picker_at(&mut self, x: u16, y: u16) -> McpPickerAction {
        if !self.mcp_picker_rect.contains((x, y).into()) {
            return McpPickerAction::None;
        }
        if y == self.mcp_picker_rect.y.saturating_add(1) {
            if let Some(picker) = self.mcp_picker.as_mut() {
                picker.editor.set_cursor_visual(
                    0,
                    x.saturating_sub(self.mcp_picker_rect.x + 3) as usize,
                    self.mcp_picker_rect.width.saturating_sub(4).max(1) as usize,
                );
            }
            return McpPickerAction::None;
        }
        let Some(position) = self
            .mcp_picker_hits
            .iter()
            .find_map(|(row, position)| (*row == y).then_some(*position))
        else {
            return McpPickerAction::None;
        };
        let Some(picker) = self.mcp_picker.as_mut() else {
            return McpPickerAction::None;
        };
        picker.selected = position.min(picker.filtered.len().saturating_sub(1));
        let Some(index) = picker.filtered.get(picker.selected).copied() else {
            return McpPickerAction::None;
        };
        picker
            .rows
            .get(index)
            .map(|row| mcp_picker_choice(row, self.language))
            .unwrap_or(McpPickerAction::None)
    }
}

fn mcp_picker_choice(row: &McpServerRow, language: Language) -> McpPickerAction {
    if row.oauth {
        McpPickerAction::Authorize(row.name.clone())
    } else {
        McpPickerAction::Notice(language.pick(
            format!(
                "{} 使用静态 token 或无需鉴权，不需要 OAuth 授权。",
                row.name
            ),
            format!(
                "{} uses a static token or no auth; there is nothing to authorize.",
                row.name
            ),
            format!(
                "{} は静的トークンまたは認証なしのため、OAuth 認証は不要です。",
                row.name
            ),
        ))
    }
}

fn mcp_oauth_shortcut(row: &McpServerRow, language: Language) -> McpPickerAction {
    if row.transport != "http" {
        McpPickerAction::Notice(language.pick(
            format!("{} 是 stdio 服务，没有 OAuth 授权。", row.name),
            format!("{} is a stdio server; OAuth does not apply.", row.name),
            format!(
                "{} は stdio サーバーのため、OAuth 認証はありません。",
                row.name
            ),
        ))
    } else {
        McpPickerAction::EnableOauth(row.name.clone())
    }
}

pub(super) fn render_mcp_picker(f: &mut ratatui::Frame<'_>, app: &mut App) {
    app.mcp_picker_rect = Rect::default();
    app.mcp_picker_hits.clear();
    let Some(picker) = &app.mcp_picker else {
        return;
    };
    let width = f.area().width.min(110);
    let desired_rows = if picker.filtered.is_empty() {
        7
    } else {
        picker.filtered.len().min(18) as u16 + 3
    };
    let height = f.area().height.min(desired_rows.max(7));
    let popup = centered_rect(width, height, f.area());
    app.mcp_picker_rect = popup;
    let visible = popup.height.saturating_sub(3).max(1) as usize;
    let start = picker.selected.saturating_sub(visible - 1);
    let mut lines = vec![Line::styled(
        format!("› {}", picker.editor.text()),
        Style::default().fg(Color::Yellow),
    )];
    if picker.filtered.is_empty() {
        lines.push(Line::styled(
            app.language.text(
                "没有匹配的 MCP 服务",
                "No MCP servers match",
                "一致する MCP サーバーはありません",
            ),
            Style::default().fg(Color::DarkGray),
        ));
    } else {
        for (position, index) in picker.filtered.iter().enumerate().skip(start).take(visible) {
            let row = &picker.rows[*index];
            let selected = position == picker.selected;
            let style = if selected {
                Style::default()
                    .fg(Color::Black)
                    .bg(Color::LightCyan)
                    .add_modifier(Modifier::BOLD)
            } else if row.oauth && !row.signed_in {
                Style::default()
                    .fg(Color::LightYellow)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default()
            };
            lines.push(Line::styled(
                mcp_picker_line(row, selected, app.language),
                style,
            ));
            app.mcp_picker_hits
                .push((popup.y + 2 + (position - start) as u16, position));
        }
    }
    f.render_widget(Clear, popup);
    f.render_widget(
        Paragraph::new(lines).block(
            Block::default()
                .title(format!(
                    "{} · {}/{} · ↑/↓/PgUp/PgDn · {} · Ctrl+O OAuth · {} · Esc",
                    app.language.text("MCP 服务", "MCP servers", "MCP サーバー"),
                    if picker.filtered.is_empty() {
                        0
                    } else {
                        picker.selected + 1
                    },
                    picker.filtered.len(),
                    app.language
                        .text("Enter 授权", "Enter to authorize", "Enter で認証"),
                    app.language
                        .text("Ctrl+R 刷新", "Ctrl+R Reload", "Ctrl+R 更新"),
                ))
                .borders(Borders::ALL)
                .border_style(Style::default().fg(Color::LightCyan)),
        ),
        popup,
    );
    if popup.width > 4 && popup.height > 2 {
        let (_, column) = picker.editor.cursor_visual(usize::MAX);
        let cursor = column.min(popup.width.saturating_sub(5) as usize) as u16;
        f.set_cursor_position((popup.x + 3 + cursor, popup.y + 1));
    }
}

pub(super) fn mcp_picker_line(row: &McpServerRow, selected: bool, language: Language) -> String {
    let marker = if selected { "▶" } else { " " };
    let state = if !row.valid {
        language.text("配置无效", "invalid", "無効な設定")
    } else if row.enabled {
        language.text("启用", "enabled", "有効")
    } else {
        language.text("停用", "disabled", "無効")
    };
    let hint = if row.oauth {
        if row.signed_in && !row.expired {
            language.text(
                " · Enter 重新授权",
                " · Enter to re-authorize",
                " · Enter で再認証",
            )
        } else if row.expired {
            language.text(
                " · 已过期，Enter 授权",
                " · expired, Enter to authorize",
                " · 期限切れ、Enter で認証",
            )
        } else {
            language.text(" · Enter 授权", " · Enter to authorize", " · Enter で認証")
        }
    } else if row.transport == "http" {
        language.text(
            " · Ctrl+O 启用 OAuth",
            " · Ctrl+O to enable OAuth",
            " · Ctrl+O で OAuth を有効化",
        )
    } else {
        ""
    };
    let target = truncate_chars(&row.target, 52);
    format!(
        "{marker} {} · {} · {state} · {}{hint} · {target}",
        row.name, row.transport, row.auth
    )
}

fn truncate_chars(value: &str, limit: usize) -> String {
    let mut result: String = value.chars().take(limit).collect();
    if value.chars().count() > limit {
        result.push('…');
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(name: &str, oauth: bool, signed_in: bool) -> McpServerRow {
        McpServerRow {
            name: name.to_owned(),
            transport: "http",
            enabled: true,
            valid: true,
            target: format!("https://{name}.example/mcp"),
            auth: if oauth {
                if signed_in {
                    "oauth signed in".to_owned()
                } else {
                    "oauth not signed in".to_owned()
                }
            } else {
                "none".to_owned()
            },
            oauth,
            signed_in,
            expired: false,
        }
    }

    #[test]
    fn enter_authorizes_oauth_and_explains_static_auth() {
        let mut app = App::new(Vec::new(), Language::En);
        app.open_mcp_picker(vec![row("local", false, false), row("docs", true, false)]);
        // OAuth servers that still need a login sort first.
        match app.handle_mcp_picker_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)) {
            McpPickerAction::Authorize(name) => assert_eq!(name, "docs"),
            _ => panic!("expected an OAuth authorization"),
        }

        let mut app = App::new(Vec::new(), Language::En);
        app.open_mcp_picker(vec![row("local", false, false), row("docs", true, false)]);
        app.handle_mcp_picker_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        match app.handle_mcp_picker_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)) {
            McpPickerAction::Notice(message) => assert!(message.contains("local"), "{message}"),
            _ => panic!("expected a notice for static auth"),
        }
    }

    #[test]
    fn ctrl_o_enables_oauth_only_for_http_servers() {
        let mut app = App::new(Vec::new(), Language::En);
        let mut stdio = row("filesystem", false, false);
        stdio.transport = "stdio";
        app.open_mcp_picker(vec![stdio, row("bytebase", false, false)]);
        // Both rows use no OAuth; names sort bytebase first.
        match app.handle_mcp_picker_key(KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL)) {
            McpPickerAction::EnableOauth(name) => assert_eq!(name, "bytebase"),
            _ => panic!("expected the OAuth shortcut on an HTTP row"),
        }

        let mut app = App::new(Vec::new(), Language::En);
        let mut stdio = row("filesystem", false, false);
        stdio.transport = "stdio";
        app.open_mcp_picker(vec![stdio, row("bytebase", false, false)]);
        app.handle_mcp_picker_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        match app.handle_mcp_picker_key(KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL)) {
            McpPickerAction::Notice(message) => assert!(message.contains("stdio"), "{message}"),
            _ => panic!("expected a stdio notice"),
        }
    }

    #[test]
    fn typing_filters_by_name() {
        let mut app = App::new(Vec::new(), Language::En);
        app.open_mcp_picker(vec![row("docs", true, false), row("search", false, false)]);
        for character in "search".chars() {
            app.handle_mcp_picker_key(KeyEvent::new(KeyCode::Char(character), KeyModifiers::NONE));
        }
        let picker = app.mcp_picker.as_ref().expect("picker");
        assert_eq!(picker.filtered.len(), 1);
        assert_eq!(picker.rows[picker.filtered[0]].name, "search");
    }
}
