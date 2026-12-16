//! Private host input. The event loop routes the whole event here before the
//! composer and approval handlers. Only metadata ever comes back from a worker.
use super::*;
use crate::credential_api::{self, Action, Service, Status};
use crate::credentials::{CAN_REMEMBER, MAX_SECRET_BYTES, Pending};
use uuid::Uuid;
use zeroize::{Zeroize, Zeroizing};

mod render;
#[cfg(test)]
mod tests;

const ACTION_TIMEOUT: Duration = Duration::from_secs(30);
const INPUT_TIMEOUT: Duration = Duration::from_secs(120);

pub(super) fn is_command(text: &str) -> bool {
    text.split_whitespace().next() == Some("/credentials")
}

fn can_prompt(app: &App) -> bool {
    terminal_input::native_selection_allowed(app)
        && app.approval.is_none()
        && app.question.is_none()
        && app.routing_settings.is_none()
        && !app.selection_mode
        && app.chat_selection.is_none()
        && app.input.text().is_empty()
        && app.attachments.is_empty()
        && !app.native_selection_mode
        && !app.pending_external_editor
        && app.pending_workspace_switch.is_none()
        && app.pending_session_switch.is_none()
        && app.pending_group_switch.is_none()
}

pub(super) struct Controller {
    home: PathBuf,
    config: PathBuf,
    worker: Option<tokio::task::JoinHandle<Response>>,
    active: Option<Uuid>,
}

pub(super) enum Response {
    Poll(Option<Pending>),
    Listed(Status),
    Refresh,
    Done,
    Failed,
}

impl Controller {
    pub(super) fn new(runtime: &TuiRuntime) -> Self {
        Self {
            home: runtime.home.clone(),
            config: runtime
                .runtime_submit
                .config
                .clone()
                .unwrap_or_else(|| runtime.home.join("config.toml")),
            worker: None,
            active: None,
        }
    }

    // Called on the existing refresh tick, after the first frame. Polling
    // talks only to the host broker. Local vault access requires an explicit action.
    pub(super) fn poll(&mut self, app: &mut App) {
        if let Some(dialog) = &app.credentials {
            if dialog.expired() {
                app.credentials = Some(Dialog::Expired);
                self.cancel_on_exit();
            }
            return;
        }
        if self.worker.is_some() || !can_prompt(app) {
            return;
        }
        let home = self.home.clone();
        self.worker = Some(tokio::spawn(async move {
            let pending =
                tokio::time::timeout(Duration::from_secs(2), credential_api::pending(&home))
                    .await
                    .unwrap_or_default();
            Response::Poll(pending.into_iter().next())
        }));
    }

    pub(super) async fn next(&mut self) -> Response {
        let Some(worker) = &mut self.worker else {
            return std::future::pending().await;
        };
        let result = worker.await;
        self.worker = None;
        result.unwrap_or(Response::Failed)
    }

    pub(super) fn receive(&mut self, app: &mut App, response: Response) {
        match response {
            // A draft, selection, or another dialog may have appeared during the read.
            Response::Poll(Some(request)) if can_prompt(app) => self.invite(app, request),
            Response::Poll(_) => {}
            Response::Listed(status) => {
                if let Some(mut request) = status.pending.first().cloned() {
                    request.can_remember &= status.persistent;
                    self.invite(app, request);
                } else {
                    app.credentials = Some(Dialog::Manager {
                        status,
                        selected: 0,
                    });
                }
            }
            Response::Refresh => self.load(app),
            Response::Done => {
                self.active = None;
                app.credentials = None;
            }
            Response::Failed if app.credentials.is_some() => {
                self.cancel_on_exit();
                app.credentials = Some(Dialog::Failed);
            }
            Response::Failed => {}
        }
    }

    fn invite(&mut self, app: &mut App, request: Pending) {
        self.active = Some(request.id);
        app.credentials = Some(Dialog::Invite(request, Instant::now()));
    }

    pub(super) fn open(&mut self, app: &mut App) {
        let command = Zeroizing::new(app.input.take());
        if command.trim() != "/credentials" {
            app.notice = Some(
                app.language
                    .text(
                        "请单独输入 /credentials，密钥仅在弹窗中填写",
                        "Run /credentials alone. Enter the credential in the private dialog.",
                        "/credentials のみを実行し、専用画面で入力してください",
                    )
                    .to_owned(),
            );
            return;
        }
        self.load(app);
    }

    fn load(&mut self, app: &mut App) {
        self.abort_read();
        app.credentials = Some(Dialog::Loading);
        let (home, config) = (self.home.clone(), self.config.clone());
        self.worker = Some(tokio::spawn(async move {
            match tokio::time::timeout(ACTION_TIMEOUT, credential_api::status(&home, &config)).await
            {
                Ok(Ok(status)) => Response::Listed(status),
                _ => Response::Failed,
            }
        }));
    }

    pub(super) fn handle(&mut self, app: &mut App, event: Event) {
        let Some(dialog) = app.credentials.as_mut() else {
            return;
        };
        match dialog.handle(event) {
            Step::Stay => {}
            Step::Close => {
                self.abort_read();
                app.credentials = None;
            }
            Step::Refresh => self.load(app),
            Step::Submit(action) => {
                app.credentials = Some(Dialog::Sending);
                let (home, config) = (self.home.clone(), self.config.clone());
                self.worker = Some(tokio::spawn(async move {
                    let refresh = matches!(
                        action,
                        Action::Migrate { .. } | Action::Save { .. } | Action::Delete { .. }
                    );
                    match tokio::time::timeout(
                        ACTION_TIMEOUT,
                        credential_api::submit(&home, &config, action),
                    )
                    .await
                    {
                        Ok(Ok(())) if refresh => Response::Refresh,
                        Ok(Ok(())) => Response::Done,
                        _ => Response::Failed,
                    }
                }));
            }
        }
    }

    fn abort_read(&mut self) {
        if let Some(worker) = self.worker.take() {
            worker.abort();
        }
    }

    fn cancel_on_exit(&mut self) {
        if let Some(id) = self.active.take()
            && let Ok(handle) = tokio::runtime::Handle::try_current()
        {
            let (home, config) = (self.home.clone(), self.config.clone());
            handle.spawn(async move {
                let _ = credential_api::submit(&home, &config, Action::Cancel { id }).await;
            });
        }
    }

    pub(super) async fn shutdown(&mut self, app: &mut App) {
        // Wipe input first, even if the broker is gone.
        app.credentials = None;
        self.abort_read();
        if let Some(id) = self.active.take() {
            let cancel = credential_api::submit(&self.home, &self.config, Action::Cancel { id });
            let _ = tokio::time::timeout(Duration::from_millis(250), cancel).await;
        }
    }
}

impl Drop for Controller {
    fn drop(&mut self) {
        // Drawing and terminal I/O can fail before orderly shutdown.
        self.abort_read();
        self.cancel_on_exit();
    }
}

pub(super) enum Dialog {
    Loading,
    Manager { status: Status, selected: usize },
    Invite(Pending, Instant),
    Input(Input),
    ConfirmDelete(Service),
    ConfirmMigrate(Service),
    Sending,
    Expired,
    Failed,
}

enum Target {
    Request(Pending),
    Save(Service),
}

// Fixed capacity avoids leaving copies behind as the input grows. Neither this
// type nor its owner implements Debug, Clone or Serialize.
pub(super) struct Input {
    target: Target,
    value: Zeroizing<String>,
    remember: bool,
    invalid: bool,
    started: Instant,
}

enum Step {
    Stay,
    Close,
    Refresh,
    Submit(Action),
}

impl Dialog {
    fn input(target: Target) -> Self {
        Self::input_at(target, Instant::now())
    }

    fn input_at(target: Target, started: Instant) -> Self {
        Self::Input(Input {
            target,
            value: Zeroizing::new(String::with_capacity(MAX_SECRET_BYTES)),
            remember: false,
            invalid: false,
            started,
        })
    }

    fn expired(&self) -> bool {
        match self {
            Self::Input(input) => input.started.elapsed() >= INPUT_TIMEOUT,
            Self::Invite(_, started) => started.elapsed() >= INPUT_TIMEOUT,
            _ => false,
        }
    }

    pub(super) fn paste(&mut self, text: String) {
        let text = Zeroizing::new(text);
        if let Self::Input(input) = self {
            input.append(&text);
        }
    }

    fn handle(&mut self, event: Event) -> Step {
        let key = match event {
            Event::Paste(text) => {
                self.paste(text);
                return Step::Stay;
            }
            Event::Key(key) if key.kind != KeyEventKind::Release => key,
            _ => return Step::Stay,
        };
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if key.code == KeyCode::Esc || (ctrl && matches!(key.code, KeyCode::Char('c' | 'C'))) {
            return match self {
                Self::Input(Input {
                    target: Target::Request(request),
                    ..
                })
                | Self::Invite(request, _) => Step::Submit(Action::Cancel { id: request.id }),
                Self::Input(_) | Self::ConfirmDelete(_) | Self::ConfirmMigrate(_) if !ctrl => {
                    Step::Refresh
                }
                Self::Sending => Step::Stay,
                _ => Step::Close,
            };
        }
        if ctrl && key.code == KeyCode::Char('u') {
            if let Self::Input(input) = self {
                input.value.zeroize();
                input.invalid = false;
            }
            return Step::Stay;
        }
        if key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER)
        {
            return Step::Stay;
        }
        match self {
            Self::Manager { status, selected } => {
                let Some(service) = status.services.get(*selected) else {
                    return Step::Stay;
                };
                match key.code {
                    KeyCode::Up => *selected = selected.saturating_sub(1),
                    KeyCode::Down => *selected = (*selected + 1).min(status.services.len() - 1),
                    KeyCode::Enter if status.persistent && service.inline => {
                        *self = Self::ConfirmMigrate(service.clone())
                    }
                    KeyCode::Enter if status.persistent => {
                        *self = Self::input(Target::Save(service.clone()))
                    }
                    KeyCode::Delete | KeyCode::Char('d' | 'D')
                        if status.persistent && service.configured =>
                    {
                        *self = Self::ConfirmDelete(service.clone())
                    }
                    _ => {}
                }
            }
            // Require an explicit key before accepting any paste. A paste
            // already destined for the chat must not become a credential.
            Self::Invite(request, started) if key.code == KeyCode::Enter => {
                *self = Self::input_at(Target::Request(request.clone()), *started);
            }
            Self::ConfirmMigrate(service) if matches!(key.code, KeyCode::Char('y' | 'Y')) => {
                return Step::Submit(Action::Migrate {
                    service: service.service.clone(),
                    origin: service.origin.clone(),
                });
            }
            Self::ConfirmDelete(service) if matches!(key.code, KeyCode::Char('y' | 'Y')) => {
                return Step::Submit(Action::Delete {
                    service: service.service.clone(),
                    origin: service.origin.clone(),
                });
            }
            Self::Input(input) => return input.handle(key.code),
            _ => {}
        }
        Step::Stay
    }
}

impl Input {
    fn can_remember(&self) -> bool {
        CAN_REMEMBER && matches!(&self.target, Target::Request(request) if request.can_remember)
    }

    fn append(&mut self, text: &str) {
        if text.is_empty()
            || text.len() > MAX_SECRET_BYTES - self.value.len()
            || !text.bytes().all(|b| b.is_ascii_graphic())
        {
            // Do not accidentally submit a partial or stale value.
            self.value.zeroize();
            self.invalid = true;
            return;
        }
        self.invalid = false;
        self.value.push_str(text);
    }

    fn handle(&mut self, code: KeyCode) -> Step {
        match code {
            KeyCode::Tab if self.can_remember() => {
                self.remember = !self.remember;
            }
            KeyCode::Backspace => {
                self.value.pop();
                self.invalid = false;
            }
            KeyCode::Char(c) => self.append(c.encode_utf8(&mut [0; 4])),
            KeyCode::Enter if !self.value.is_empty() && !self.invalid => {
                let value = std::mem::take(&mut *self.value);
                return Step::Submit(match &self.target {
                    Target::Request(request) => Action::Provide {
                        id: request.id,
                        value,
                        remember: self.remember && self.can_remember(),
                    },
                    Target::Save(service) => Action::Save {
                        service: service.service.clone(),
                        origin: service.origin.clone(),
                        value,
                    },
                });
            }
            _ => {}
        }
        Step::Stay
    }
}
