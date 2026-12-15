use super::*;
use ratatui::backend::TestBackend;

const FIXTURE: &str = "fixture-credential-48ST";
const ORIGIN: &str = "https://fixture.example.test";

fn controller() -> Controller {
    let home = std::env::temp_dir().join(format!("willdeep-ui-{}", Uuid::new_v4()));
    Controller {
        config: home.join("config.toml"),
        home,
        active: None,
        worker: None,
    }
}

fn request() -> Pending {
    Pending {
        id: Uuid::new_v4(),
        service: "fixture".into(),
        origin: ORIGIN.into(),
        purpose: "Private fixture operation".into(),
        can_remember: true,
    }
}

fn manager(configured: bool, persistent: bool) -> Dialog {
    Dialog::Manager {
        status: Status {
            persistent,
            services: vec![Service {
                service: "fixture".into(),
                origin: ORIGIN.into(),
                configured,
                inline: false,
            }],
            pending: vec![],
        },
        selected: 0,
    }
}

fn key(code: KeyCode) -> Event {
    Event::Key(KeyEvent::new(code, KeyModifiers::NONE))
}

fn ctrl(c: char) -> Event {
    Event::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL))
}

fn rendered(dialog: &Dialog, language: Language) -> String {
    let mut terminal = Terminal::new(TestBackend::new(92, 24)).unwrap();
    terminal.draw(|f| dialog.render(f, language)).unwrap();
    terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|cell| cell.symbol())
        .collect()
}

#[test]
fn automatic_prompt_waits_for_drafts_and_overlays_then_requires_explicit_entry() {
    let mut app = App::new(Vec::new(), Language::En);
    let mut controller = controller();
    app.input.insert("pending draft");
    controller.receive(&mut app, Response::Poll(Some(request())));
    assert!(app.credentials.is_none());
    assert_eq!(app.input.take(), "pending draft");
    app.help_visible = true;
    controller.receive(&mut app, Response::Poll(Some(request())));
    assert!(app.credentials.is_none());
    app.help_visible = false;
    controller.receive(&mut app, Response::Poll(Some(request())));
    assert!(app.has_open_overlay());
    controller.handle(
        &mut app,
        Event::Paste("paste meant for the chat".to_owned()),
    );
    controller.handle(&mut app, key(KeyCode::Enter));
    let Some(Dialog::Input(input)) = &app.credentials else {
        panic!()
    };
    assert!(input.value.is_empty());
    assert!(!input.remember);
    assert!(app.input.text().is_empty());
    assert!(controller.active.take().is_some());
}

#[test]
fn masked_input_never_touches_composer_approval_history_or_transcript() {
    let mut app = App::new(vec!["unchanged".into()], Language::En);
    let mut controller = controller();
    let pending = request();
    let id = pending.id;
    app.credentials = Some(Dialog::input(Target::Request(pending)));
    app.input.insert("preserved draft");
    app.approval_intent.draft_gate = Some(42);
    controller.handle(&mut app, Event::Paste(FIXTURE.into()));
    controller.handle(&mut app, key(KeyCode::Char('X')));
    controller.handle(&mut app, ctrl('e'));
    controller.handle(&mut app, ctrl('v'));
    controller.handle(&mut app, key(KeyCode::Backspace));
    controller.handle(&mut app, Event::Resize(80, 24));
    let dialog = app.credentials.as_mut().unwrap();
    for language in [Language::En, Language::ZhCn, Language::Ja] {
        let text = rendered(dialog, language);
        assert!(text.contains("••••••••"));
        assert!(text.contains(ORIGIN) && text.contains("Private fixture operation"));
        assert!(!text.contains(FIXTURE));
    }
    assert!(matches!(
        dialog.handle(key(KeyCode::Enter)),
        Step::Submit(Action::Provide { id: target, remember: false, value }) if target == id && value == FIXTURE
    ));
    assert_eq!(app.input.text(), "preserved draft");
    assert!(!app.pending_external_editor);
    assert_eq!(app.approval_intent.draft_gate, Some(42));
    assert_eq!(app.transcript, ["unchanged"]);
    assert!(app.prompt_history_pending.is_empty());
    assert!(app.queued_prompts.is_empty());
    assert!(app.notice.is_none());
}

#[test]
fn invalid_paste_discards_the_entire_buffer_and_never_submits_a_prefix() {
    for invalid in [
        "a\nb".into(),
        "key with spaces".into(),
        "k\t".into(),
        "abc中".into(),
        "x".repeat(MAX_SECRET_BYTES + 1),
    ] {
        let mut dialog = Dialog::input(Target::Request(request()));
        dialog.handle(key(KeyCode::Char('a')));
        dialog.handle(Event::Paste(invalid));
        assert!(matches!(dialog.handle(key(KeyCode::Enter)), Step::Stay));
        assert!(matches!(dialog, Dialog::Input(ref i) if i.invalid && i.value.is_empty()));
    }
    let mut dialog = Dialog::input(Target::Request(request()));
    dialog.handle(Event::Paste("x".repeat(MAX_SECRET_BYTES)));
    dialog.handle(key(KeyCode::Tab));
    assert!(
        matches!(dialog.handle(key(KeyCode::Enter)), Step::Submit(Action::Provide { value, remember, .. }) if remember == CAN_REMEMBER && value.len() == MAX_SECRET_BYTES)
    );
}

#[test]
fn unavailable_store_keeps_service_and_origin_without_guessing_saved_state() {
    for configured in [false, true] {
        let mut dialog = manager(configured, false);
        let text = rendered(&dialog, Language::En);
        assert!(text.contains("fixture") && text.contains(ORIGIN));
        assert!(text.contains("Credential storage unavailable") && text.contains("Use once"));
        assert!(!text.contains("Saved") && !text.contains("Not saved"));
        // The terminal buffer reserves a blank trailing cell for each wide glyph.
        let text = rendered(&dialog, Language::ZhCn).replace(' ', "");
        assert!(text.contains("密钥存储当前不可用") && text.contains("单次使用"));
        assert!(!text.contains("已保存") && !text.contains("未保存"));
        dialog.handle(key(KeyCode::Enter));
        dialog.handle(key(KeyCode::Delete));
        assert!(matches!(dialog, Dialog::Manager { .. }));
    }
}

#[test]
fn one_time_only_request_ignores_tab_and_cannot_submit_a_saved_choice() {
    let mut pending = request();
    pending.can_remember = false;
    let mut dialog = Dialog::input(Target::Request(pending));
    dialog.handle(key(KeyCode::Tab));
    let text = rendered(&dialog, Language::En);
    assert!(text.contains("Use once") && !text.contains("Tab"));
    let Dialog::Input(input) = &mut dialog else {
        panic!()
    };
    assert!(!input.remember);
    input.remember = true;
    dialog.handle(Event::Paste(FIXTURE.into()));
    assert!(matches!(dialog.handle(key(KeyCode::Enter)),
        Step::Submit(Action::Provide { remember: false, value, .. }) if value == FIXTURE));
}

#[test]
fn manual_management_supports_save_update_and_confirmed_delete_only() {
    for configured in [false, true] {
        let mut dialog = manager(configured, true);
        let state = if configured { "Saved" } else { "Not saved" };
        assert!(rendered(&dialog, Language::En).contains(state));
        dialog.handle(key(KeyCode::Enter));
        dialog.handle(Event::Paste(FIXTURE.into()));
        assert!(
            matches!(dialog.handle(key(KeyCode::Enter)), Step::Submit(Action::Save { service, origin, value }) if service == "fixture" && origin == ORIGIN && value == FIXTURE)
        );
    }
    let mut dialog = manager(true, true);
    dialog.handle(key(KeyCode::Delete));
    assert!(matches!(dialog.handle(key(KeyCode::Enter)), Step::Stay));
    assert!(
        matches!(dialog.handle(key(KeyCode::Char('y'))), Step::Submit(Action::Delete { service, origin }) if service == "fixture" && origin == ORIGIN)
    );
    let mut dialog = manager(true, false);
    dialog.handle(key(KeyCode::Enter));
    dialog.handle(key(KeyCode::Delete));
    assert!(matches!(dialog, Dialog::Manager { .. }));
}

#[test]
fn failed_and_expired_dialogs_keep_input_private_until_dismissed() {
    let mut controller = controller();
    let mut app = App::new(Vec::new(), Language::En);
    for fail in [true, false] {
        app.credentials = Some(Dialog::input(Target::Request(request())));
        assert_eq!(
            paste::route(&mut app, FIXTURE.into()),
            paste::PasteAction::Done
        );
        if fail {
            controller.receive(&mut app, Response::Failed);
            assert!(matches!(app.credentials, Some(Dialog::Failed)));
        } else {
            let Some(Dialog::Input(ref mut input)) = app.credentials else {
                panic!()
            };
            input.started = Instant::now() - INPUT_TIMEOUT;
            controller.poll(&mut app);
            assert!(matches!(app.credentials, Some(Dialog::Expired)));
        }
        controller.handle(&mut app, Event::Paste(FIXTURE.into()));
        assert!(!rendered(app.credentials.as_ref().unwrap(), Language::En).contains(FIXTURE));
        controller.handle(&mut app, key(KeyCode::Esc));
        assert!(app.credentials.is_none());
        assert!(app.input.text().is_empty());
        assert!(app.transcript.is_empty());
    }
}

#[test]
fn credentials_is_local_and_rejects_inline_values_without_echo() {
    assert!(is_command("/credentials"));
    assert!(is_command("  /credentials bad-argument"));
    assert!(!is_command("/credentials/test"));
    assert_eq!(busy_input("/credentials"), BusyInput::RunNow);
    for language in [Language::En, Language::ZhCn, Language::Ja] {
        assert!(command_catalog::help_text(language).contains("/credentials"));
        let mut app = App::new(Vec::new(), language);
        app.input.insert(&format!("/credentials {FIXTURE}"));
        controller().open(&mut app);
        assert!(app.input.text().is_empty());
        assert!(!app.notice.unwrap().contains(FIXTURE));
        assert!(app.transcript.is_empty());
        assert!(app.prompt_history_pending.is_empty());
    }
}

#[tokio::test]
async fn real_host_broker_receives_one_use_or_cancellation_on_escape_interrupt_and_exit() {
    for outcome in [
        Some(key(KeyCode::Enter)),
        Some(key(KeyCode::Esc)),
        Some(ctrl('c')),
        None,
    ] {
        let mut controller = controller();
        let mut app = App::new(Vec::new(), Language::En);
        let home = controller.home.clone();
        let job = tokio::spawn(async move {
            crate::credentials::request(&home, "fixture", ORIGIN, "test purpose").await
        });
        let pending = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Some(pending) = crate::credentials::pending(&controller.home).pop() {
                    break pending;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        controller.poll(&mut app);
        let response = controller.next().await;
        controller.receive(&mut app, response);
        assert_eq!(controller.active, Some(pending.id));
        controller.handle(&mut app, key(KeyCode::Enter));
        controller.handle(&mut app, Event::Paste(FIXTURE.into()));
        let submit = outcome == Some(key(KeyCode::Enter));
        if let Some(event) = outcome {
            controller.handle(&mut app, event);
            assert!(matches!(app.credentials, Some(Dialog::Sending)));
            let response = controller.next().await;
            controller.receive(&mut app, response);
        } else {
            controller.shutdown(&mut app).await;
        }
        let result = tokio::time::timeout(Duration::from_secs(5), job)
            .await
            .unwrap()
            .unwrap();
        if submit {
            assert!(result.is_ok_and(|secret| secret.expose() == FIXTURE));
        } else {
            assert!(result.is_err());
        }
        assert!(app.credentials.is_none());
        assert!(app.transcript.is_empty() && app.input.text().is_empty());
        assert!(crate::credentials::pending(&controller.home).is_empty());
        assert!(
            !crate::credentials::configured(&controller.home, "fixture", ORIGIN)
                .await
                .unwrap()
        );
    }
}

#[test]
fn inline_keys_are_migrated_only_after_explicit_confirmation() {
    let mut dialog = manager(false, true);
    if let Dialog::Manager { status, .. } = &mut dialog {
        status.services[0].inline = true;
    }
    assert!(matches!(dialog.handle(key(KeyCode::Enter)), Step::Stay));
    assert!(matches!(dialog, Dialog::ConfirmMigrate(_)));
    assert!(matches!(dialog.handle(key(KeyCode::Char('y'))),
        Step::Submit(Action::Migrate { service, origin }) if service == "fixture" && origin == ORIGIN));
}
