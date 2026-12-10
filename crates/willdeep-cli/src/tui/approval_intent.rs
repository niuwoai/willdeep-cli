//! Classify only a deliberate composer submission bound to the visible approval.
use super::*;
use willdeep_core::agent::ApprovalIntent;

#[derive(Default)]
pub(super) struct IntentState {
    pub(super) draft_gate: Option<u64>,
    pub(super) queued_draft_gate: Option<u64>,
    pending: Option<Submission>,
    awaiting_delivery: Option<(uuid::Uuid, u64, String)>,
}

struct Submission {
    id: uuid::Uuid,
    session: uuid::Uuid,
    generation: u64,
    remote_gate: Option<uuid::Uuid>,
    text: String,
    allow_at_submit: bool,
}

pub struct IntentReply {
    id: uuid::Uuid,
    intent: ApprovalIntent,
}

impl App {
    pub(super) fn note_approval_draft(&mut self) {
        if self.input.is_empty() {
            self.approval_intent.draft_gate = None;
        } else if self.approval.is_some() {
            self.approval_intent
                .draft_gate
                .get_or_insert(self.qterm_gate_generation);
        }
    }

    fn sole_approval(&self) -> bool {
        self.approval.is_some()
            && self.question.is_none()
            && self.approval_queue.is_empty()
            && self.runtime_gates.iter().all(|gate| {
                !matches!(gate, crate::daemon::RemoteGate::Approval { .. })
                    || Some(gate.id()) == self.active_remote_gate
            })
    }
}

pub(super) fn submit(app: &mut App, session: uuid::Uuid, agent: &Agent, ui: &TuiSender) {
    let language = app.language;
    if !app.sole_approval()
        || app.approval_view.local_example
        || app.approval_view.body.height == 0
        || !app.attachments.is_empty()
        || app
            .approval_intent
            .draft_gate
            .is_some_and(|gate| gate != app.qterm_gate_generation)
    {
        app.notice = Some(language.text(
            "草稿已保留。请用审批条确认当前请求，或明确入队。",
            "Draft retained. Use the approval strip for the current request, or explicitly queue the draft.",
            "下書きを保持しました。現在の依頼は承認バーで処理するか、明示的にキューへ追加してください。",
        ).to_owned());
        return;
    }
    if app.approval_intent.pending.is_some() {
        return;
    }
    app.note_approval_draft();
    let id = uuid::Uuid::new_v4();
    let text = app.input.text().to_owned();
    let request = agent.background_approval_intent(text.clone());
    app.approval_intent.pending = Some(Submission {
        id,
        session,
        generation: app.qterm_gate_generation,
        remote_gate: app.active_remote_gate,
        text,
        allow_at_submit: !human_gate_ui::approval_decision_blocked(
            ApprovalDecision::AllowOnce,
            &app.approval_view,
        ),
    });
    app.notice = Some(
        language
            .text(
                "正在判断审批意图…",
                "Checking approval intent…",
                "承認の意図を確認中…",
            )
            .to_owned(),
    );
    let ui = ui.clone();
    tokio::spawn(async move {
        let _ = ui.send(UiMessage::ApprovalIntent(IntentReply {
            id,
            intent: request.await,
        }));
    });
}

pub(super) fn receive(app: &mut App, session: uuid::Uuid, reply: IntentReply) {
    if !app
        .approval_intent
        .pending
        .as_ref()
        .is_some_and(|pending| pending.id == reply.id)
    {
        return;
    }
    let Some(pending) = app.approval_intent.pending.take() else {
        return;
    };
    let language = app.language;
    if pending.session != session
        || pending.generation != app.qterm_gate_generation
        || pending.remote_gate != app.active_remote_gate
        || !app.sole_approval()
        || pending.text != app.input.text()
        || !app.attachments.is_empty()
        || app
            .approval
            .as_ref()
            .is_none_or(|(_, _, sender)| sender.is_closed())
    {
        app.notice = Some(
            language
                .text(
                    "审批或草稿已变化；未执行审批，输入已保留。",
                    "Approval or draft changed; no decision applied. Input retained.",
                    "承認依頼または下書きが変わったため、承認せず入力を保持しました。",
                )
                .to_owned(),
        );
        return;
    }

    let decision = match reply.intent {
        ApprovalIntent::Deny => Some(ApprovalDecision::Deny),
        ApprovalIntent::AllowOnce
            if pending.allow_at_submit
                && app.approval_view.allow_delayed_review
                && !human_gate_ui::approval_decision_blocked(
                    ApprovalDecision::AllowOnce,
                    &app.approval_view,
                ) =>
        {
            Some(ApprovalDecision::AllowOnce)
        }
        _ => None,
    };
    if let Some(decision) = decision {
        if let Some(gate) = pending.remote_gate {
            app.approval_intent.awaiting_delivery = Some((gate, pending.generation, pending.text));
            app.resolve_approval(|_| decision);
            app.notice = Some(
                language
                    .text(
                        "审批决定已提交，等待 Runtime 确认。",
                        "Decision sent; waiting for Runtime confirmation.",
                        "承認結果を送信しました。Runtime の確認を待っています。",
                    )
                    .to_owned(),
            );
            return;
        }
        app.take_submitted_input();
        app.approval_intent.draft_gate = None;
        app.resolve_approval(|_| decision);
        app.notice = Some(
            match decision {
                ApprovalDecision::Deny => language.text(
                    "已拒绝当前请求",
                    "Request denied",
                    "現在の依頼を拒否しました",
                ),
                _ => language.text(
                    "已允许当前请求一次",
                    "Request allowed once",
                    "現在の依頼を一度だけ許可しました",
                ),
            }
            .to_owned(),
        );
        return;
    }
    let notice = match reply.intent {
        ApprovalIntent::AllowOnce => language.text(
            "未放行；请按审批条要求复核后明确确认，或重新发送。",
            "Not allowed yet; review and confirm in the approval strip, or submit again when ready.",
            "まだ許可していません。承認バーで確認するか、準備ができたら再送してください。",
        ),
        ApprovalIntent::Message => language.text(
            "普通消息已保留；可用 Cmd/Ctrl+Enter 明确入队。",
            "Message retained; use Cmd/Ctrl+Enter to queue it explicitly.",
            "通常のメッセージを保持しました。Cmd/Ctrl+Enter で明示的にキューへ追加できます。",
        ),
        _ => language.text(
            "审批意图不明确，未采取动作；草稿已保留。",
            "Approval intent is unclear; no action taken. Draft retained.",
            "承認の意図が不明なため、操作せず下書きを保持しました。",
        ),
    };
    app.notice = Some(notice.to_owned());
}

pub(super) fn delivery(app: &mut App, gate: uuid::Uuid, applied: bool, notice: String) {
    if app
        .approval_intent
        .awaiting_delivery
        .as_ref()
        .is_some_and(|(id, _, _)| *id == gate)
        && let Some((_, generation, text)) = app.approval_intent.awaiting_delivery.take()
        && applied
        && app.approval_intent.draft_gate == Some(generation)
        && app.input.text() == text
        && app.attachments.is_empty()
    {
        app.take_submitted_input();
        app.approval_intent.draft_gate = None;
    }
    app.notice = Some(notice);
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::oneshot::error::TryRecvError;

    fn pending(
        viewed: bool,
    ) -> (
        App,
        uuid::Uuid,
        uuid::Uuid,
        oneshot::Receiver<ApprovalDecision>,
    ) {
        let (tx, rx) = oneshot::channel();
        let mut app = App::new(Vec::new(), Language::En);
        app.enqueue_approval_with_review(("Read only".to_owned(), false, tx), true);
        app.approval_view.body = Rect::new(1, 1, 40, 1);
        app.approval_view.total_lines = 20;
        app.approval_view.visible_since = Some(Instant::now() - Duration::from_secs(6));
        app.edit_input(|editor| editor.insert("可以，执行这条吧"));
        let session = uuid::Uuid::new_v4();
        let id = uuid::Uuid::new_v4();
        app.approval_intent.pending = Some(Submission {
            id,
            session,
            generation: app.qterm_gate_generation,
            remote_gate: None,
            text: app.input.text().to_owned(),
            allow_at_submit: viewed,
        });
        (app, session, id, rx)
    }

    #[test]
    fn restoring_stashed_draft_does_not_rebind_it_to_another_request() {
        let (mut app, _, _, _) = pending(true);
        let original = app.qterm_gate_generation;
        app.stash_input_for_queue();
        app.resolve_approval(|_| ApprovalDecision::Deny);
        let (sender, _receiver) = oneshot::channel();
        app.enqueue_approval_with_review(("Different request".to_owned(), false, sender), true);
        app.restore_queue_draft();
        app.note_approval_draft();
        assert_eq!(app.approval_intent.draft_gate, Some(original));
        assert_ne!(app.qterm_gate_generation, original);
        assert_eq!(app.input.text(), "可以，执行这条吧");
    }

    #[test]
    fn remote_delivery_failure_keeps_the_original_draft() {
        let (mut app, session, id, mut rx) = pending(true);
        let gate = uuid::Uuid::new_v4();
        app.active_remote_gate = Some(gate);
        app.approval_intent.pending.as_mut().unwrap().remote_gate = Some(gate);
        receive(
            &mut app,
            session,
            IntentReply {
                id,
                intent: ApprovalIntent::AllowOnce,
            },
        );
        assert_eq!(rx.try_recv(), Ok(ApprovalDecision::AllowOnce));
        assert!(!app.input.is_empty());
        delivery(
            &mut app,
            gate,
            false,
            "Runtime rejected stale request".to_owned(),
        );
        assert_eq!(app.input.text(), "可以，执行这条吧");
    }

    #[test]
    fn classification_allows_only_the_current_vetted_request() {
        let (mut app, session, id, mut rx) = pending(true);
        receive(
            &mut app,
            session,
            IntentReply {
                id,
                intent: ApprovalIntent::AllowOnce,
            },
        );
        assert_eq!(rx.try_recv(), Ok(ApprovalDecision::AllowOnce));
        assert!(app.input.is_empty());
    }

    #[test]
    fn late_model_reply_does_not_bypass_an_early_submit_or_new_request() {
        let (mut app, session, id, mut rx) = pending(false);
        receive(
            &mut app,
            session,
            IntentReply {
                id,
                intent: ApprovalIntent::AllowOnce,
            },
        );
        assert_eq!(rx.try_recv(), Err(TryRecvError::Empty));
        assert!(!app.input.is_empty());

        let (mut app, session, id, mut first) = pending(true);
        let (sender, mut next) = oneshot::channel();
        app.enqueue_approval_with_review(("Next request".to_owned(), false, sender), true);
        app.resolve_approval(|_| ApprovalDecision::Deny);
        assert_eq!(first.try_recv(), Ok(ApprovalDecision::Deny));
        receive(
            &mut app,
            session,
            IntentReply {
                id,
                intent: ApprovalIntent::AllowOnce,
            },
        );
        assert_eq!(next.try_recv(), Err(TryRecvError::Empty));
        assert!(!app.input.is_empty());
    }

    #[test]
    fn untrusted_risk_and_edits_fail_closed_but_rejection_needs_no_wait() {
        let (mut app, session, id, mut rx) = pending(true);
        app.approval_view.allow_delayed_review = false;
        receive(
            &mut app,
            session,
            IntentReply {
                id,
                intent: ApprovalIntent::AllowOnce,
            },
        );
        assert_eq!(rx.try_recv(), Err(TryRecvError::Empty));

        let (mut app, session, id, mut rx) = pending(true);
        app.edit_input(|editor| editor.insert(" 等等"));
        receive(
            &mut app,
            session,
            IntentReply {
                id,
                intent: ApprovalIntent::AllowOnce,
            },
        );
        assert_eq!(rx.try_recv(), Err(TryRecvError::Empty));
        assert!(app.input.text().ends_with(" 等等"));

        let (mut app, session, id, mut rx) = pending(false);
        receive(
            &mut app,
            session,
            IntentReply {
                id,
                intent: ApprovalIntent::Deny,
            },
        );
        assert_eq!(rx.try_recv(), Ok(ApprovalDecision::Deny));
    }
}
