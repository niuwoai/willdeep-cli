//! 交互式启动桥接屏：在 `session_startup` / 审批引导结束后、`harness::build` 之前
//! 先进入 Alternate Screen 并接收草稿，再将同一份终端、事件流和草稿移交给正式 TUI。

use super::*;

pub struct StartupSplash {
    term: Option<Terminal<CrosstermBackend<io::Stdout>>>,
    app: App,
    session: Session,
    events: Option<EventStream>,
}

impl StartupSplash {
    pub fn show(
        workspace: &std::path::Path,
        ui: crate::config::UiSettings,
        approval_mode: Option<willdeep_core::ApprovalMode>,
        language: Language,
    ) -> Result<Self> {
        terminal::enable_raw_mode()?;
        let mut stdout = io::stdout();
        if let Err(error) = execute!(
            stdout,
            terminal::EnterAlternateScreen,
            EnableBracketedPaste,
            EnableMouseCapture
        ) {
            let _ = terminal::disable_raw_mode();
            return Err(error.into());
        }
        let mut term = match Terminal::new(CrosstermBackend::new(stdout)) {
            Ok(term) => term,
            Err(error) => {
                restore_terminal_state();
                return Err(error.into());
            }
        };
        let (mut app, session) = prepare_splash_state(workspace, ui, approval_mode, language);
        redraw_preparing(&mut term, &mut app, &SkillCatalog::default(), &session);
        Ok(Self {
            term: Some(term),
            app,
            session,
            events: Some(EventStream::new()),
        })
    }

    pub async fn while_preparing<F: std::future::Future>(&mut self, preparation: F) -> F::Output {
        tokio::pin!(preparation);
        let skills = SkillCatalog::default();
        // Show the welcome screen immediately, without flashing a notice for a
        // fast local startup. Never overwrite the Enter/draft hint.
        let notice_delay = tokio::time::sleep(std::time::Duration::from_millis(200));
        tokio::pin!(notice_delay);
        if let Some(events) = self.events.as_mut() {
            loop {
                tokio::select! {
                    result = &mut preparation => return result,
                    _ = &mut notice_delay, if self.app.notice.is_none() => {
                        self.app.notice = Some(self.app.language
                            .text("正在准备会话…", "Preparing Session…", "セッションを準備中…")
                            .to_owned());
                        if let Some(term) = self.term.as_mut() {
                            redraw_preparing(term, &mut self.app, &skills, &self.session);
                        }
                    }
                    event = events.next() => {
                        let Some(Ok(event)) = event else { break; };
                        if edit_startup_draft(&mut self.app, event)
                            && let Some(term) = self.term.as_mut()
                        {
                            redraw_preparing(term, &mut self.app, &skills, &self.session);
                        }
                    }
                }
            }
        }
        self.events = None;
        preparation.await
    }

    pub(super) fn into_parts(
        mut self,
    ) -> Option<(Terminal<CrosstermBackend<io::Stdout>>, StartupInput)> {
        let term = self.term.take()?;
        let input = StartupInput {
            draft: std::mem::take(&mut self.app.input),
            events: self.events.take(),
        };
        Some((term, input))
    }
}

#[derive(Default)]
pub(super) struct StartupInput {
    pub(super) draft: PromptEditor,
    pub(super) events: Option<EventStream>,
}

fn redraw_preparing(
    term: &mut Terminal<CrosstermBackend<io::Stdout>>,
    app: &mut App,
    skills: &SkillCatalog,
    session: &Session,
) {
    // A regular frame consumes one-shot notices; here the state still lasts until handoff.
    let preparing = app.notice.clone();
    let _ = redraw::redraw(term, app, skills, session);
    app.notice = preparing;
}

fn edit_startup_draft(app: &mut App, event: Event) -> bool {
    match event {
        Event::Paste(text) => app.input.insert(&text),
        Event::Resize(_, _) => {}
        Event::Key(key) if matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat) => {
            match key.code {
                KeyCode::Char(ch)
                    if !key.modifiers.intersects(
                        KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER,
                    ) =>
                {
                    app.input.insert(ch.encode_utf8(&mut [0; 4]));
                }
                KeyCode::Backspace => app.input.backspace(),
                KeyCode::Delete => app.input.delete(),
                KeyCode::Left => app.input.left(),
                KeyCode::Right => app.input.right(),
                KeyCode::Home => app.input.home(),
                KeyCode::End => app.input.end(),
                KeyCode::Enter
                    if key
                        .modifiers
                        .intersects(KeyModifiers::SHIFT | KeyModifiers::ALT) =>
                {
                    app.input.insert("\n")
                }
                KeyCode::Enter => {
                    app.notice = Some(
                        app.language
                            .text(
                                "草稿已保留，准备完成后按 Enter 发送。",
                                "Draft kept. Press Enter to send when the session is ready.",
                                "下書きを保持しました。準備完了後に Enter で送信できます。",
                            )
                            .to_owned(),
                    );
                }
                _ => return false,
            }
        }
        _ => return false,
    }
    true
}

fn prepare_splash_state(
    workspace: &std::path::Path,
    ui: crate::config::UiSettings,
    approval_mode: Option<willdeep_core::ApprovalMode>,
    language: Language,
) -> (App, Session) {
    let mut app = App::new(Vec::new(), language);
    app.ui = ui;
    app.workspace = Some(workspace.to_path_buf());
    if let Some(mode) = approval_mode {
        app.approval_mode = mode;
    }
    app.ensure_welcome(workspace, language);
    let session = Session::new(workspace.to_path_buf(), None, "");
    (app, session)
}

impl Drop for StartupSplash {
    fn drop(&mut self) {
        if let Some(mut term) = self.term.take() {
            let _ = execute!(
                term.backend_mut(),
                DisableMouseCapture,
                DisableBracketedPaste,
                terminal::LeaveAlternateScreen
            );
            let _ = term.show_cursor();
            let _ = terminal::disable_raw_mode();
        }
    }
}

fn restore_terminal_state() {
    let _ = execute!(
        io::stdout(),
        DisableMouseCapture,
        DisableBracketedPaste,
        terminal::LeaveAlternateScreen,
        crossterm::cursor::Show
    );
    let _ = terminal::disable_raw_mode();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splash_preloads_welcome_without_flashing_a_preparing_notice() {
        let workspace = std::path::Path::new("/tmp/willdeep-workspace");
        let (app, session) = prepare_splash_state(
            workspace,
            crate::config::UiSettings::default(),
            Some(willdeep_core::ApprovalMode::Smart),
            Language::ZhCn,
        );
        assert_eq!(app.workspace.as_deref(), Some(workspace));
        assert_eq!(app.approval_mode, willdeep_core::ApprovalMode::Smart);
        assert!(app.notice.is_none());
        assert_eq!(app.transcript.len(), 1);
        assert!(app.transcript[0].contains(super::super::banner::NAME));
        assert!(session.messages.is_empty());
    }
}
