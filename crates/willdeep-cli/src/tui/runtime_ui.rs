use super::*;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum PromptExecution {
    Runtime(String),
    Local(String),
}

pub(super) fn prompt_execution(prompt: &str) -> PromptExecution {
    let value = prompt.trim();
    if value == "/local" || value.starts_with("/local ") {
        return PromptExecution::Local(
            value
                .strip_prefix("/local")
                .unwrap_or_default()
                .trim()
                .to_owned(),
        );
    }
    if value == "/runtime" || value.starts_with("/runtime ") {
        return PromptExecution::Runtime(
            value
                .strip_prefix("/runtime")
                .unwrap_or_default()
                .trim()
                .to_owned(),
        );
    }
    PromptExecution::Runtime(prompt.to_owned())
}

/// `/goal <目标>` 要保存目标并立刻运行；查询 `/goal` 与关闭 `/goal off` 不启动轮次。
pub(super) fn goal_command_to_start(prompt: &str) -> Option<&str> {
    let (command, argument) = prompt.trim().split_once(char::is_whitespace)?;
    let goal = argument.trim();
    (command == "/goal" && !goal.is_empty() && !goal.eq_ignore_ascii_case("off")).then_some(goal)
}

/// Keep editor coordinates, selection and expansion until submission is confirmed.
pub(super) struct SubmissionDraft {
    editor: PromptEditor,
    expanded: bool,
}

impl SubmissionDraft {
    pub(super) fn capture(app: &App) -> Self {
        Self {
            editor: app.input.clone(),
            expanded: app.composer_expanded,
        }
    }

    pub(super) fn take(app: &mut App) -> Self {
        Self {
            editor: std::mem::take(&mut app.input),
            expanded: std::mem::replace(&mut app.composer_expanded, false),
        }
    }

    pub(super) fn restore(self, app: &mut App) {
        app.input = self.editor;
        app.composer_expanded = self.expanded;
    }
}

pub(super) fn submission_error(app: &App, error: &anyhow::Error) -> String {
    if matches!(
        error.downcast_ref::<willdeep_runtime_client::ClientError>(),
        Some(willdeep_runtime_client::ClientError::PayloadTooLarge)
    ) {
        return app.language.text(
            "消息太大（HTTP 413）。草稿已保留。按 {key} 删除过大的附件，或缩小图片后重发。",
            "Message too large (HTTP 413). Draft kept. Use {key} to remove large attachments, or resize the image and resend.",
            "メッセージが大きすぎます（HTTP 413）。下書きは保存されています。{key} で添付を削除するか、画像を縮小して再送信してください。",
        ).replace("{key}", app.ui.attachment_shortcut.label());
    }
    format!("{error:#}")
}

pub(super) async fn submit_turn(
    app: &mut App,
    session: &mut Session,
    store: &SessionStore,
    runtime: &TuiRuntime,
    prompt: String,
    submission_record: Option<usize>,
) -> Result<()> {
    let submitted_at = Instant::now();
    let attachments: Vec<MessageAttachment> = app
        .attachments
        .iter()
        .map(|value| value.message.clone())
        .collect();
    let visible = prompt.clone();
    let prompt = app.enrich_prompt(&prompt, &runtime.skills);
    let request_id =
        runtime_queue::submission_request_id(app, &prompt, &attachments, session.id, false)?;
    let result = async {
        persist_missing_core_session(session, store)?;
        // 发送本身就是「我还在用这条会话」：它若已经被归档，先解除再提交，
        // 否则服务端会以 Runtime Session is archived 拒绝入队。
        resume_archived_for_send(app, session, runtime).await?;
        let remote_session = crate::daemon::ensure_runtime_session(
            &runtime.home,
            session.id,
            &session.workspace,
            session.profile.clone(),
            session.model.clone(),
        )
        .await?;
        super::permission_commands::sync_session(app, session, runtime).await?;
        // The first submission may have just started a stopped Runtime. Read its
        // durable head now, rather than bookmarking zero before it existed.
        let event_head = crate::daemon::runtime_event_head(&runtime.home)
            .await
            .unwrap_or(app.runtime_event_cursor);
        session.runtime_managed = true;
        initialize_submission_cursor(app, session, event_head);
        // Persist ownership before scheduling the Turn. A very fast Harness must
        // never be overwritten by this client's stale history.
        store.save(session)?;
        let turn = crate::daemon::submit_runtime_turn_with_id(
            &runtime.home,
            remote_session.id,
            prompt,
            attachments.clone(),
            crate::Surface::Tui,
            request_id,
        )
        .await?;
        // Daemon 入队时会同步派生 L1 标题；只读刷新标题字段，让 TUI 与 MuseTerm
        // 立刻拿到最新标题，不碰消息列表也不与后台写锁竞争。
        if let Ok(latest) = store.load(session.id) {
            session.title = latest.title;
            session.title_source = latest.title_source;
        }
        Ok::<_, anyhow::Error>((event_head, turn))
    }
    .await;
    let (event_head, turn) = match result {
        Ok(receipt) => receipt,
        Err(error) => {
            app.note_runtime_submission_unconfirmed(&visible, request_id, false, submission_record);
            if let Some(record) = submission_record {
                app.transcript_attachments[record] = attachments;
            }
            app.dismiss_awaiting_reply();
            app.notice = Some(
                delivery_echo::DeliveryStatus::Unconfirmed
                    .feedback(app.language)
                    .to_owned(),
            );
            return Err(error);
        }
    };
    app.runtime_queue_submission = None;
    let record = app.echo_runtime_submission(&visible, &turn, false, submission_record);
    if let Some(placeholder) = submission_record.filter(|placeholder| Some(*placeholder) != record)
    {
        app.drop_transcript_row(placeholder);
    }
    app.attachments.clear();
    app.selected_attachment = 0;
    app.publish_gallery();
    if let Some(record) = app
        .pending_runtime_echoes
        .iter()
        .find(|echo| echo.turn_id == turn.id)
        .and_then(|echo| echo.record)
    {
        app.transcript_attachments
            .resize_with(app.transcript.len(), Vec::new);
        app.transcript_attachments[record] = attachments;
    }
    let status = app
        .pending_runtime_echoes
        .iter()
        .find(|echo| echo.turn_id == turn.id)
        .expect("submission receipt registered")
        .status;
    if matches!(
        turn.status,
        willdeep_runtime_protocol::TurnStatus::Queued
            | willdeep_runtime_protocol::TurnStatus::Running
            | willdeep_runtime_protocol::TurnStatus::WaitingApproval
            | willdeep_runtime_protocol::TurnStatus::WaitingAnswer
    ) {
        begin_submitted_turn(app, submitted_at, event_head, turn.id, turn.active_task_id);
    } else {
        app.dismiss_awaiting_reply();
        if !app.running {
            app.last_turn_outcome = status.outcome();
        }
    }
    app.notice = Some(status.feedback(app.language).to_owned());
    Ok(())
}

/// 用户正在这条会话里发消息，而 Runtime 侧它是归档状态时，先解除归档。
///
/// 归档是显式动作，服务端也仍拒绝向归档会话入队；但能走到这里说明用户正在
/// 继续用它（启动续上一条会话时并不看归档状态）。只在提交时解除，光是打开
/// 翻历史不会改状态。查不到 Runtime 或解除失败都把错误交回去，由提交路径
/// 统一报告，不在这里吞掉。
pub(super) async fn resume_archived_for_send(
    app: &mut App,
    session: &Session,
    runtime: &TuiRuntime,
) -> Result<()> {
    let archived = crate::daemon::remote_session_states(&runtime.home)
        .await?
        .into_iter()
        .any(|state| state.id == session.id && state.archived);
    if !archived {
        return Ok(());
    }
    crate::daemon::set_remote_session_archived(&runtime.home, session.id, false).await?;
    app.append_transcript(format!(
        "System: {}",
        app.language.text(
            "当前会话已取消归档",
            "Current Session unarchived",
            "現在のセッションのアーカイブを解除しました",
        )
    ));
    Ok(())
}

pub(super) fn begin_submitted_turn(
    app: &mut App,
    submitted_at: Instant,
    event_head: u64,
    turn_id: uuid::Uuid,
    task_id: Option<uuid::Uuid>,
) {
    app.tools.reset();
    app.begin_turn(
        true,
        app.language
            .text(
                "已提交 Runtime · 等待开始处理",
                "Submitted to Runtime · waiting to start",
                "Runtime に送信済み · 開始待ち",
            )
            .to_owned(),
    );
    // The event loop cannot consume output while submission is awaiting its
    // receipt. Keep the original monotonic clock, including that whole wait.
    app.turn_started = Some(submitted_at);
    app.runtime_first_reply_after = event_head;
    app.runtime_submitted_turn = Some(turn_id);
    app.runtime_submitted_task = task_id;
}

pub(super) fn initialize_submission_cursor(app: &mut App, session: &mut Session, head: u64) {
    if app.runtime_event_cursor == 0 && head > 0 {
        app.runtime_event_cursor = head;
        session.runtime_event_cursor = head;
        app.runtime_follow_after = Some(head);
    }
}

/// 快照连续几次都说本会话没有活动任务，而界面还显示 Runtime 轮次在跑：去问
/// Runtime 一句，没有在途轮次就把残留的「工作中」复位——和 Esc 走的是同一个判据，
/// 只是不用人去按。Runtime 说有，或者根本问不到，都按兵不动：宁可多等一秒，
/// 也不复位一条真在跑的轮次。
pub(super) fn reconcile_stale_awaiting_reply(app: &mut App) {
    if app.awaiting_since.is_none() {
        return;
    }
    app.stale_awaiting_reply_snapshots = 0;
    app.dismiss_awaiting_reply();
    app.append_transcript(format!(
        "System: {}",
        app.language.text(
            "Runtime 没有活动轮次，已清除等待动画；可重新发送或检查上一句是否提交失败",
            "Runtime has no active turn; cleared the waiting indicator. Resend or check whether the last message failed to submit",
            "Runtime に進行中のターンはありません。待機表示を消しました。再送するか、直前の送信失敗を確認してください",
        )
    ));
}

pub(super) async fn reconcile_stale_runtime_turn(
    app: &mut App,
    session: &Session,
    runtime: &TuiRuntime,
) {
    match crate::daemon::remote_active_turn(&runtime.home, session.id).await {
        Ok(None) => {
            // 快照可能已经在途；复位后它们仍会逐个抵达。锁住本次恢复，
            // 避免同一故障反复输出提示。新轮次或重新发现活动任务会解锁。
            // 标志要在输出之前看：连续几份快照都会走到这里，不拦就会把同一句
            // 「已无活动轮次」往聊天区里追加好几遍。
            if app.stale_runtime_turn_recovery_reported {
                app.dismiss_awaiting_reply();
                app.finish_turn();
                return;
            }
            app.stale_runtime_turn_recovery_reported = true;
            app.dismiss_awaiting_reply();
            app.finish_turn();
            app.append_transcript(format!(
                "System: {}",
                app.language.text(
                    "Runtime 已无活动轮次，已清除残留的「工作中」显示；这不代表任务成功。已有改动不会回滚；仅继续发送待发提示词，失败轮次不会自动重跑",
                    "Runtime has no active turn; the stale busy display was cleared. This does not mean success. Existing changes are not rolled back; only queued prompts continue, failed turns are not replayed",
                    "Runtime に進行中のターンはありません。実行中表示を解除しましたが、成功を意味しません。既存の変更は戻さず、送信待ちのみ続行し、失敗したターンは再実行しません",
                )
            ));
        }
        Ok(Some(_)) => app.stale_runtime_turn_snapshots = 0,
        Err(_) => {}
    }
}

/// Runtime 的 `session.create { id: Some(..) }` 是领养，不是凭空创建：对应 Core
/// Session 必须先存在。空白 TUI 会话为了不污染历史列表而有意不在启动时落盘，所以
/// 第一次真正提交恰好是补写它的最晚安全时机。
///
/// 已存在的会话只做可读性校验，绝不把 TUI 手里的旧副本写回去；否则另一个 Runtime
/// 客户端刚落下的消息可能被覆盖。Xedit 桥接会话也会由 `load` 找到，不会生成本地影子。
pub(super) fn persist_missing_core_session(
    session: &mut Session,
    store: &SessionStore,
) -> Result<()> {
    match store.load(session.id) {
        Ok(_) => Ok(()),
        Err(willdeep_core::session::SessionError::Io(error))
            if error.kind() == std::io::ErrorKind::NotFound =>
        {
            store
                .save(session)
                .context("persist Core Session before Runtime adoption")
        }
        Err(error) => Err(error).context("validate Core Session before Runtime adoption"),
    }
}

pub(super) fn apply_runtime_events(
    app: &mut App,
    mut events: Vec<crate::daemon::RemoteRuntimeEvent>,
    session: &mut Session,
    store: &SessionStore,
) -> Result<()> {
    events.sort_by_key(|event| event.sequence);
    let mut sync_needed = false;
    for event in events {
        if event.sequence <= app.runtime_event_cursor {
            continue;
        }
        if app
            .runtime_queue_cursor
            .is_none_or(|(id, _)| id != session.id)
        {
            app.runtime_queue_cursor = Some((session.id, app.runtime_event_cursor));
        }
        if event.visible && event.session_id == Some(session.id) {
            app.runtime_queue_cursor = Some((session.id, event.sequence));
            if event.kind == "session.renamed" {
                // 后台 L1/L2 标题落盘后只读刷新内存里的标题字段，即使轮次还在跑也不与
                // Runtime 检查点争写锁，并让 MuseTerm 在下一拍立即收到新标题。
                if let Ok(latest) = store.load(session.id) {
                    session.title = latest.title;
                    session.title_source = latest.title_source;
                }
                app.runtime_event_cursor = event.sequence;
                continue;
            }
            // Preview deltas only change the live row. Rewriting the complete
            // Session here serializes rendering behind disk I/O and competes
            // with the Runtime's checkpoint writer for the same Session lock.
            // Other Sessions' traffic must not trigger a local rewrite either.
            sync_needed |= !is_preview_delta(&event);
            let previous_time = app.message_times.event_time.replace(event.timestamp);
            let message = apply_runtime_event(app, &event);
            app.message_times.event_time = previous_time;
            if let Some(message) = message
                && !session.runtime_managed
            {
                session.messages.push(message);
            }
        }
        app.runtime_event_cursor = event.sequence;
    }
    // Runtime owns checkpoints while its turn is active. Even a startup or
    // tool boundary must not make the UI contend for that Session file.
    if sync_needed && !(session.runtime_managed && app.running && app.runtime_turn) {
        sync_runtime_session(app, session, store)?;
    }
    Ok(())
}

fn is_preview_delta(event: &crate::daemon::RemoteRuntimeEvent) -> bool {
    if event.kind != "task.output" {
        return false;
    }
    let Some((_, payload)) = event.message.split_once(' ') else {
        return false;
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(payload) else {
        return false;
    };
    matches!(
        value.get("type").and_then(serde_json::Value::as_str),
        Some("assistant_text_delta" | "reasoning_delta")
    )
}

/// Sync after Runtime turns settle and on graceful exit. The Runtime
/// independently checkpoints partial answers while streaming.
pub(super) fn sync_runtime_session(
    app: &mut App,
    session: &mut Session,
    store: &SessionStore,
) -> Result<()> {
    if session.runtime_managed {
        let attention_read = session.attention_read.clone();
        let cursor = app.runtime_event_cursor;
        // Runtime owns the messages. Merge our bookmark under the Session
        // lock so a newer checkpoint is never replaced by a stale TUI copy.
        let apply = |latest: &mut Session| {
            latest.attention_read.extend(attention_read);
            latest.runtime_managed = true;
            latest.runtime_event_cursor = latest.runtime_event_cursor.max(cursor);
        };
        match store.load(session.id) {
            // 空会话不为游标落盘，与 `tui::run` 的启动写入同一条规则：
            // 别的工作区的事件照样会推进游标，光坐着不说话不该因此多出
            // 一条空会话。只在内存里对齐，游标随第一条消息一起写下去。
            Ok(mut latest) if latest.messages.is_empty() => {
                apply(&mut latest);
                *session = latest;
            }
            Ok(_) => *session = store.update(session.id, apply)?,
            // 托管会话理应已经落过盘；真没有就让它保持内存态，
            // 下一次事件或提交时再写。
            Err(willdeep_core::session::SessionError::Io(error))
                if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        if let Some(plan) = &session.current_plan {
            sync_persisted_plan(&mut app.transcript, plan);
            app.refresh_transcript_height();
            app.scroll_from_bottom = app.scroll_from_bottom.min(app.max_scroll());
        }
        app.reconcile_checkpoint(session);
        // 会话文件已经记下的输入，向上箭头直接从消息里读。
        app.note_prompt_history_persisted(&session.messages);
    } else {
        session.runtime_event_cursor = app.runtime_event_cursor;
        // 同上：空会话不为游标落盘。托管分支不走这里——那边已经在锁内
        // 写过了，再存一次又会开一个新的竞态窗口。
        if !session.messages.is_empty() {
            store.save(session)?;
        }
    }
    Ok(())
}

/// A submission can be queued behind another client's turn. The event head
/// rejects already queued replay; the durable turn identity rejects later
/// traffic from that other turn. queued_user_message precedes Harness output,
/// so it can bind the Task even when the submit receipt had no active_task_id.
fn belongs_to_submission(app: &mut App, event: &crate::daemon::RemoteRuntimeEvent) -> bool {
    if event.sequence <= app.runtime_first_reply_after {
        return false;
    }
    let task_id = event
        .message
        .split_whitespace()
        .find_map(|part| part.strip_prefix("task_id="))
        .and_then(|id| id.parse::<uuid::Uuid>().ok());
    if task_id.is_some() && task_id == app.runtime_submitted_task {
        return true;
    }
    let Some(turn_id) = app.runtime_submitted_turn else {
        return app.runtime_submitted_task.is_none();
    };
    let event_turn = if event.kind == "task.output" {
        event
            .message
            .split_once(' ')
            .and_then(|(_, payload)| serde_json::from_str::<serde_json::Value>(payload).ok())
            .and_then(|value| {
                if value.get("type").and_then(|value| value.as_str()) != Some("queued_user_message")
                {
                    return None;
                }
                value
                    .get("turn_id")
                    .and_then(|value| value.as_str())
                    .and_then(|id| id.parse::<uuid::Uuid>().ok())
            })
    } else {
        event
            .message
            .split_whitespace()
            .find_map(|part| part.strip_prefix("turn_id="))
            .and_then(|id| id.parse::<uuid::Uuid>().ok())
    };
    if let Some(event_turn) = event_turn {
        if event_turn != turn_id {
            return false;
        }
        if task_id.is_some() {
            app.runtime_submitted_task = task_id;
        }
        return true;
    }
    false
}

fn is_queued_input_event(event: &crate::daemon::RemoteRuntimeEvent) -> bool {
    event.kind == "task.output"
        && event
            .message
            .split_once(' ')
            .and_then(|(_, payload)| serde_json::from_str::<serde_json::Value>(payload).ok())
            .is_some_and(|value| {
                value.get("type").and_then(|kind| kind.as_str()) == Some("queued_user_message")
            })
}

fn apply_runtime_event(
    app: &mut App,
    event: &crate::daemon::RemoteRuntimeEvent,
) -> Option<Message> {
    // An older completion must not finish the newly submitted turn, clear its
    // clock, or let subsequent replay lower the submission's event boundary.
    if app.running
        && app.runtime_turn
        && (app.runtime_first_reply_eligible || app.runtime_submitted_task.is_some())
        && !belongs_to_submission(app, event)
    {
        // Filtering another Turn's progress must not discard its user input.
        // Input ownership is reconciled by Turn ID independently of the active
        // turn's first-reply clock and terminal-state filter.
        if is_queued_input_event(event) {
            return apply_runtime_output(app, &event.message);
        }
        return None;
    }
    match event.kind.as_str() {
        "task.output" => return apply_runtime_output(app, &event.message),
        "task.queued" | "task.started" => {
            app.ensure_runtime_turn();
            app.note_turn_phase(turn_status::TurnPhase::Preparing);
            app.record_progress(
                app.language
                    .text(
                        "Runtime 已接收 · 正在启动",
                        "Runtime accepted · starting",
                        "Runtime が受信 · 起動中",
                    )
                    .to_owned(),
            );
        }
        "task.waiting_approval" => {
            app.ensure_runtime_turn();
            app.record_progress(
                app.language
                    .text("等待你的审批", "Waiting for your approval", "承認待ち")
                    .to_owned(),
            );
            app.notice = Some(
                app.language
                    .text(
                        "Runtime 任务正在等待审批",
                        "Runtime task is waiting for approval",
                        "Runtime タスクが承認待ちです",
                    )
                    .to_owned(),
            );
        }
        "task.waiting_answer" => {
            app.ensure_runtime_turn();
            app.record_progress(
                app.language
                    .text("等待你的回答", "Waiting for your answer", "回答待ち")
                    .to_owned(),
            );
            app.notice = Some(
                app.language
                    .text(
                        "Runtime 任务正在等待回答",
                        "Runtime task is waiting for an answer",
                        "Runtime タスクが回答待ちです",
                    )
                    .to_owned(),
            );
        }
        // 撞轮次上限、预算耗尽这类「没收敛」的收尾走 partial，不是 completed。
        // 漏了它界面就一直挂着「工作中」，直到快照对账强行复位。
        "task.completed" | "turn.completed" | "task.partial" | "turn.partial" => {
            app.note_turn_outcome(if event.kind.ends_with("partial") {
                turn_status::TurnOutcome::Partial
            } else {
                turn_status::TurnOutcome::Completed
            });
            app.finish_turn();
            // 正常收尾（含没收敛的 partial）才值得预测下一句；失败与中断不预测。
            app.runtime_turn_settled = true;
        }
        "task.failed" | "turn.failed" => {
            app.note_turn_outcome(turn_status::TurnOutcome::Failed);
            // 事件里带着 `exit_code=…` 这类活下来的线索，此前被整条丢掉，
            // 只打印一句固定文案。完整命令与错误在侧栏详情里（`task.diagnostics`）。
            app.append_transcript(format!(
                "Error: {}{}{}",
                app.language.text(
                    "Runtime 任务失败",
                    "Runtime task failed",
                    "Runtime タスクが失敗しました"
                ),
                failure_reason_text(&event.message, app.language)
                    .map(|reason| format!(" · {reason}"))
                    .unwrap_or_default(),
                event_details(&event.message)
            ));
            app.record_progress(
                app.language
                    .text(
                        "任务失败 · 侧栏 Inbox 里按 Enter 看失败命令",
                        "Task failed · Enter on the sidebar Inbox item shows the failing command",
                        "タスク失敗 · サイドバー Inbox で Enter を押すと失敗コマンドを表示",
                    )
                    .to_owned(),
            );
            app.finish_turn();
        }
        "task.interrupted" | "turn.interrupted" => {
            app.note_turn_outcome(turn_status::TurnOutcome::Interrupted);
            app.append_transcript(format!(
                "Error: {}",
                app.language.text(
                    "Runtime 任务已中断",
                    "Runtime task was interrupted",
                    "Runtime タスクが中断しました"
                )
            ));
            app.finish_turn();
        }
        "task.cancelled" | "turn.cancelled" => {
            app.note_turn_outcome(turn_status::TurnOutcome::Cancelled);
            app.append_transcript(format!(
                "System: {}",
                app.language.text(
                    "Runtime 任务已取消",
                    "Runtime task cancelled",
                    "Runtime タスクをキャンセルしました"
                )
            ));
            app.finish_turn();
        }
        _ => {}
    }
    None
}

/// 事件消息形如 `task_id=… exit_code=1`。task_id 对用户没意义，剩下的有。
/// 公共事件流只放行一个闭集合里的失败分类（见 `daemon::event_stream::failure_reason`）。
/// 这里把那个标签翻成一句人话——一串 `failure_domain=provider` 谁也看不出是自己
/// 的上下文炸了还是机房掉线。
fn failure_reason_text(message: &str, language: Language) -> Option<&'static str> {
    let reason = message
        .split_whitespace()
        .find_map(|part| part.strip_prefix("reason="))?;
    Some(match reason {
        "execution_owner_conflict" => language.text(
            "执行归属冲突：这支 Agent 团队已被另一个执行宿主持有，无法保存检查点；请确认原执行端的任务状态",
            "Execution ownership conflict: another host owns this Agent team, so its checkpoint cannot be saved; check the original execution host",
            "実行所有権の競合：別のホストがこの Agent チームを保持しているためチェックポイントを保存できません。元の実行状態を確認してください",
        ),
        "context_overflow" => language.text(
            "上下文超出模型窗口，先 /compress 或开新会话",
            "Context exceeds the model window — run /compress or start a new session",
            "コンテキストがモデルの上限を超過 — /compress か新しいセッションを",
        ),
        "rate_limited" => language.text(
            "provider 限流，稍后重试",
            "Rate limited by the provider — retry later",
            "provider のレート制限 — 後で再試行",
        ),
        "auth" => language.text(
            "provider 认证失败，检查 API Key",
            "Provider authentication failed — check the API key",
            "provider 認証失敗 — API キーを確認",
        ),
        "quota" => language.text(
            "provider 额度或余额不足",
            "Provider quota or balance exhausted",
            "provider のクォータ・残高不足",
        ),
        "timeout" => language.text(
            "模型请求超时（可能与休眠或网络中断有关）；已有改动不会回滚。网络恢复后发送「继续刚才的任务，先检查已有改动并补完校验」；侧栏 Inbox 可查看详情",
            "Model request timed out (sleep or a network interruption may contribute). Existing changes are not rolled back. Once online, ask to continue after checking existing changes and remaining validation; see Inbox for details",
            "モデルリクエストがタイムアウト（スリープや通信断の可能性）。既存の変更は戻しません。復旧後、変更と残りの検証を確認して続行するよう依頼してください。詳細は Inbox",
        ),
        "stream_timeout" => language.text(
            "模型响应流读取超时（可能与休眠或网络中断有关）；为避免重复生成，未自动重放请求。已有改动不会回滚。网络恢复后发送「继续刚才的任务，先检查已有改动并补完校验」；侧栏 Inbox 可查看详情",
            "Model response stream timed out (sleep or a network interruption may contribute); the request was not replayed to avoid duplicate generation. Existing changes are not rolled back. Once online, ask to continue after checking existing changes and remaining validation; see Inbox for details",
            "モデル応答ストリームがタイムアウト（スリープや通信断の可能性）。重複生成を避けるため再送していません。既存の変更は戻しません。復旧後、変更と残りの検証を確認して続行するよう依頼してください。詳細は Inbox",
        ),
        "network" => language.text(
            "网络或 TLS 中断",
            "Network or TLS failure",
            "ネットワーク／TLS 障害",
        ),
        "provider_unavailable" => language.text(
            "provider 暂时不可用",
            "The provider is temporarily unavailable",
            "provider が一時的に利用不可",
        ),
        _ => language.text(
            "失败原因尚未分类，打开 Inbox 查看诊断",
            "Unclassified failure — open Inbox for diagnostics",
            "未分類の失敗 — Inbox で診断を確認してください",
        ),
    })
}

fn event_details(message: &str) -> String {
    let details = message
        .split_whitespace()
        // 聊天区只显示有意义的命令退出码；轮次标识和故障域留在 Inbox。
        .filter(|part| part.starts_with("exit_code=") && *part != "exit_code=none")
        .collect::<Vec<_>>()
        .join(" ");
    if details.is_empty() {
        String::new()
    } else {
        format!(" · {details}")
    }
}

/// Only an explicit submission owns a first-reply clock. Replayed output and
/// task snapshots may restore the running UI, but never start a new measurement.
fn is_current_turn_output(app: &App) -> bool {
    app.running && app.runtime_turn && app.runtime_first_reply_eligible
}

pub(super) fn apply_runtime_output(app: &mut App, message: &str) -> Option<Message> {
    let (_task, payload) = message.split_once(' ')?;
    let Ok(value) = serde_json::from_str::<serde_json::Value>(payload) else {
        return None;
    };
    let output_type = value.get("type").and_then(|value| value.as_str());
    if output_type == Some("queued_user_message") {
        if let (Some(id), Some(text)) = (
            value.get("turn_id").and_then(|v| v.as_str()),
            value.get("text").and_then(|v| v.as_str()),
        ) && let Ok(turn_id) = id.parse::<uuid::Uuid>()
        {
            let first_seen = app.seen_runtime_inputs.insert(turn_id.to_string());
            if first_seen
                || app
                    .pending_runtime_echoes
                    .iter()
                    .any(|echo| echo.turn_id == turn_id)
            {
                app.note_runtime_input_started(turn_id, text);
            }
        }
        // A repeated start input must not restart an already finished UI turn.
        return None;
    }
    // 必须先于 ensure_runtime_turn：回放会恢复界面运行态，但不能从回放时刻
    // 捏造首答。tool_requested 只在完整模型响应后发出，也为不报 usage 的纯工具
    // 响应兜底。与 /local 一致，空字符串不算正文，非空空白增量仍属于正文流。
    if app.turn_first_reply.is_none()
        && (matches!(output_type, Some("usage" | "tool_requested"))
            || (matches!(
                output_type,
                Some("assistant_text_delta" | "assistant_text" | "completed" | "partial")
            ) && value
                .get("text")
                .and_then(|text| text.as_str())
                .is_some_and(|text| !text.is_empty())))
        && is_current_turn_output(app)
    {
        app.record_turn_first_reply();
    }
    if !matches!(output_type, Some("completed" | "partial")) {
        app.ensure_runtime_turn();
    }
    match output_type {
        Some("background_wait") => {
            app.set_background_wait(
                value
                    .get("waiting")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false),
            );
        }
        // 与进程内轮次一致：定稿的一段话直接落进聊天区，流式增量仍走下面的
        // 临时预览行。非托管会话的镜像也同步记一条。
        Some("assistant_text") => {
            if let Some(text) = value
                .get("text")
                .and_then(|value| value.as_str())
                .map(willdeep_core::conversation::visible_assistant_text)
                .map(str::trim)
                .filter(|text| !text.is_empty())
            {
                // 事件里带的是产出这段文字的模型。旧 Runtime 不带这个字段，
                // 留空就是不知道，不拿会话当前模型补。
                app.reply_model = value
                    .get("model")
                    .and_then(|model| model.as_str())
                    .map(str::trim)
                    .filter(|model| !model.is_empty())
                    .map(str::to_owned);
                app.note_narration(text);
                return Some(
                    Message::assistant(text, Vec::new()).with_model(app.reply_model.clone()),
                );
            }
        }
        Some("assistant_text_delta") => {
            if let Some(text) = value.get("text").and_then(|value| value.as_str()) {
                app.stream_transient(StreamKind::Reply, text);
            }
        }
        // 思考型模型的思维链：正文往往为空，这行是用户唯一能看到的「它在干嘛」。
        Some("reasoning_delta") => {
            if let Some(text) = value.get("text").and_then(|value| value.as_str()) {
                app.stream_transient(StreamKind::Reasoning, text);
            }
        }
        Some("model_request_started") => {
            app.note_turn_phase(turn_status::TurnPhase::WaitingModel);
        }
        Some("turn_started") => {
            app.waiting_background = false;
            app.note_model_step_started();
            if let Some(turn) = value.get("turn").and_then(|value| value.as_u64()) {
                app.record_progress(format!(
                    "Runtime · {} {turn}",
                    app.language.text("轮次", "turn", "ターン")
                ));
            }
        }
        Some("tool_requested") => {
            if let Some(name) = value.get("name").and_then(|value| value.as_str()) {
                app.tools.requested(name);
                app.record_progress(format!(
                    "Runtime · {} {name}",
                    app.language.text("正在使用", "using", "使用中")
                ));
                if name == "ask_user"
                    && let Some(ask_user) = value.get("ask_user").and_then(|raw| {
                        serde_json::from_value::<willdeep_core::conversation::AskUserTrace>(
                            raw.clone(),
                        )
                        .ok()
                    })
                {
                    app.note_ask_user_requested(
                        value.get("id").and_then(|value| value.as_str()),
                        &ask_user,
                    );
                } else {
                    app.note_tool_call_requested(
                        value.get("id").and_then(|value| value.as_str()),
                        name,
                        value.get("detail").and_then(|value| value.as_str()),
                        value
                            .get("expansion")
                            .and_then(|value| value.as_str())
                            .map(str::to_owned),
                    );
                }
            }
        }
        Some("workflow_updated") => {
            if let Some(run) = value
                .get("workflow")
                .and_then(|run| serde_json::from_value(run.clone()).ok())
            {
                workflow_ui::update(&mut app.transcript, run, false);
                app.refresh_transcript_height();
            }
        }
        Some("plan_updated") => {
            if let Some(receipt) = value.get("plan_update") {
                // 计划卡片是这一轮的第一份可见输出，压缩状态行到此为止。
                app.dismiss_compression_notice();
                append_plan_result(&mut app.transcript, &receipt.to_string());
            }
        }
        Some("tool_completed") => {
            if let Some(name) = value.get("name").and_then(|value| value.as_str()) {
                let is_error = value
                    .get("is_error")
                    .and_then(|value| value.as_bool())
                    .unwrap_or(false);
                app.tools.completed(name, is_error);
                if !is_error && name == "rename_instance" {
                    app.load_assistant_name();
                }
                if !is_error && name == "propose_session_maintenance" {
                    app.append_transcript(format!(
                        "System: {}",
                        session_maintenance::proposed_hint(app.language)
                    ));
                }
                if !is_error
                    && name == "update_plan"
                    && let Some(receipt) = value.get("plan_update")
                {
                    append_plan_result(&mut app.transcript, &receipt.to_string());
                }
                if !is_error
                    && name == "workflow_control"
                    && let Some(run) = value
                        .get("workflow")
                        .and_then(|run| serde_json::from_value(run.clone()).ok())
                {
                    workflow_ui::update(&mut app.transcript, run, false);
                }
                if !is_error
                    && name == "show_image"
                    && let Some(images) = value.get("delivered_images").and_then(|raw| {
                        serde_json::from_value::<
                            Vec<willdeep_core::tools::show_image::DeliveredImage>,
                        >(raw.clone())
                        .ok()
                    })
                {
                    app.deliver_result_images(images);
                }
                app.record_progress(format!(
                    "Runtime · {} {name}",
                    if is_error {
                        app.language.text("失败", "failed", "失敗")
                    } else {
                        app.language.text("已完成", "finished", "完了")
                    }
                ));
                if name == "ask_user"
                    && let Some(ask_user) = value.get("ask_user").and_then(|raw| {
                        serde_json::from_value::<willdeep_core::conversation::AskUserTrace>(
                            raw.clone(),
                        )
                        .ok()
                    })
                {
                    app.note_ask_user_completed(
                        value.get("id").and_then(|value| value.as_str()),
                        &ask_user,
                    );
                } else {
                    app.note_tool_call_completed(
                        value.get("id").and_then(|value| value.as_str()),
                        name,
                        value.get("detail").and_then(|value| value.as_str()),
                        value
                            .get("expansion")
                            .and_then(|value| value.as_str())
                            .map(str::to_owned),
                        is_error,
                        value.get("edit_display"),
                    );
                }
                if !is_error
                    && name == "start_session"
                    && let Some(proposal_id) = value
                        .get("child_proposal_id")
                        .and_then(|v| v.as_str())
                        .and_then(|id| id.parse::<uuid::Uuid>().ok())
                    && let Some(call_id) = value.get("id").and_then(|v| v.as_str())
                    && let Some(anchor) = app.tool_call_anchor(call_id)
                {
                    app.child_proposals.remember_anchor(proposal_id, anchor);
                }
                if !is_error
                    && name == "run_command"
                    && let Some(seconds) = value
                        .get("background_delay_seconds")
                        .and_then(|v| v.as_u64())
                {
                    app.note_delayed_command(seconds);
                }
            }
        }
        Some("usage") => {
            let usage = Usage {
                input_tokens: value.get("input_tokens").and_then(|value| value.as_u64()),
                output_tokens: value.get("output_tokens").and_then(|value| value.as_u64()),
                total_tokens: value.get("total_tokens").and_then(|value| value.as_u64()),
                cache_read_tokens: value
                    .get("cache_read_tokens")
                    .and_then(|value| value.as_u64()),
                ..Usage::default()
            };
            // 本轮账目要累计，状态栏要最后一次，两者不能互相顶替。
            // 首答已在恢复运行态前处理，回放 usage 只累计用量。
            app.accumulate_turn_usage(&usage);
            app.latest_usage = usage;
            app.context_tokens = app.latest_usage.input_tokens.unwrap_or(app.context_tokens);
        }
        // 压缩的两条反馈此前只有进程内轮次认，Runtime 托管会话整条丢掉：状态栏
        // 的占用只跟着 `usage` 走，而 usage 是请求成功才回来的——压缩前的真实
        // 体量（一次真实故障里是 94 万 token）从来没上过屏，用户盯着一个压缩后
        // 的 36% 一头撞进模型上限。两条路径的反馈必须一致。
        Some("compression_started") => {
            if let Some(tokens) = value
                .get("estimated_tokens")
                .and_then(|value| value.as_u64())
            {
                app.context_tokens = tokens;
            }
            app.record_progress(
                app.language
                    .text(
                        "正在压缩上下文",
                        "Compressing context",
                        "コンテキストを圧縮中",
                    )
                    .to_owned(),
            );
            // 活动区那行在底部，压缩要持续一会儿，用户盯着自己刚发的消息看不到任何
            // 变化。聊天区在那句正下方另挂一行，读秒直到压完。
            app.note_compression_started();
        }
        Some("compression_completed") => {
            if let Some(tokens) = value
                .get("estimated_tokens")
                .and_then(|value| value.as_u64())
            {
                app.context_tokens = tokens;
            }
            let compressed = app.language.text(
                "上下文已压缩",
                "Context compressed",
                "コンテキストを圧縮しました",
            );
            let dropped = value
                .get("dropped_messages")
                .and_then(|value| value.as_u64())
                .unwrap_or_default();
            app.record_progress(if dropped > 0 {
                app.language.pick(
                    format!("{compressed} · 本轮请求丢弃 {dropped} 条最旧消息（存档不受影响）"),
                    format!(
                        "{compressed} · dropped {dropped} oldest message(s) from this request (the archive is untouched)"
                    ),
                    format!("{compressed} · 今回のリクエストから最も古い {dropped} 件を破棄（アーカイブは無変更）"),
                )
            } else {
                compressed.to_owned()
            });
            // 同一行整行换成「上下文已压缩」；正文或工具一开始就撤掉。
            app.note_compression_completed();
        }
        Some("subagent_queued" | "subagent_started") => {
            let id = short_event_agent(&value);
            let profile = value
                .get("profile")
                .and_then(|value| value.as_str())
                .unwrap_or("agent");
            let status = if output_type == Some("subagent_queued") {
                app.language
                    .text("子 Agent 已排队", "subagent queued", "サブエージェント待機")
            } else if value.get("background").and_then(|item| item.as_bool()) == Some(true) {
                app.language.text(
                    "子 Agent 后台运行",
                    "subagent running in background",
                    "サブエージェントがバックグラウンドで実行中",
                )
            } else {
                app.language
                    .text("子 Agent 启动", "subagent started", "サブエージェント開始")
            };
            app.record_worker_progress(format!("{status} {id} · {profile}"));
        }
        Some("subagent_turn_started") => {
            let id = short_event_agent(&value);
            let turn = value
                .get("turn")
                .and_then(|value| value.as_u64())
                .unwrap_or(0);
            app.record_worker_progress(format!(
                "{} {id} · {} {turn}",
                app.language
                    .text("子 Agent", "subagent", "サブエージェント"),
                app.language.text("轮次", "turn", "ターン")
            ));
        }
        Some("subagent_tool_requested") => {
            let id = short_event_agent(&value);
            if let Some(name) = value.get("name").and_then(|value| value.as_str()) {
                app.tools.requested(name);
                app.record_worker_progress(format!(
                    "{id} · {} {name}",
                    app.language.text("正在使用", "using", "使用中")
                ));
            }
        }
        Some("provider_retry_started" | "subagent_retry_started") => {
            if output_type == Some("provider_retry_started") {
                app.note_turn_phase(turn_status::TurnPhase::Retrying {
                    attempt: value.get("attempt").and_then(|v| v.as_u64()).unwrap_or(0) as u32,
                    delay: None,
                });
            }
            app.record_progress(format!(
                "Runtime · {} · {}",
                short_event_agent(&value),
                app.language.text("正在重试", "Retrying", "再試行中")
            ));
        }
        Some("subagent_retry_wait" | "provider_retry_wait") => {
            let id = short_event_agent(&value);
            let attempt = value
                .get("attempt")
                .and_then(|v| v.as_u64())
                .unwrap_or_default();
            let delay = value
                .get("delay_ms")
                .and_then(|v| v.as_u64())
                .unwrap_or_default();
            if output_type == Some("provider_retry_wait") {
                app.note_turn_phase(turn_status::TurnPhase::Retrying {
                    attempt: attempt as u32,
                    delay: Some(Duration::from_millis(delay)),
                });
            }
            app.record_progress(format!(
                "Runtime · {} {id} · {} {attempt} · {}s",
                app.language
                    .text("子 Agent", "subagent", "サブエージェント"),
                app.language
                    .text("等待重试", "Waiting to retry", "再試行を待機中"),
                delay.div_ceil(1000)
            ));
        }
        Some("subagent_tool_completed") => {
            let id = short_event_agent(&value);
            if let Some(name) = value.get("name").and_then(|value| value.as_str()) {
                let is_error = value
                    .get("is_error")
                    .and_then(|value| value.as_bool())
                    .unwrap_or(false);
                app.tools.completed(name, is_error);
                app.record_worker_progress(format!(
                    "{id} · {} {name}",
                    if is_error {
                        app.language.text("失败", "failed", "失敗")
                    } else {
                        app.language.text("已完成", "finished", "完了")
                    }
                ));
            }
        }
        Some("subagent_completed") => {
            let id = short_event_agent(&value);
            let status = value
                .get("status")
                .and_then(|value| value.as_str())
                .unwrap_or("unknown");
            app.record_worker_progress(format!(
                "{} {id} · {status}",
                app.language
                    .text("子 Agent 结束", "subagent finished", "サブエージェント完了")
            ));
        }
        // partial 的 text 里带着「轮次上限已用尽」这类提示，和 completed 一样要落进记录。
        // 用户插话送进了任务却没赶上下一次调模型：Runtime 交回来，排队等本轮结束。
        Some("steer_undelivered") => {
            if let Some(text) = value.get("text").and_then(|value| value.as_str()) {
                app.requeue_steering(text.to_owned());
            }
        }
        Some("completed" | "partial") => {
            let goal_complete =
                value.get("stop_reason").and_then(|value| value.as_str()) == Some("goal_complete");
            let partial = value.get("type").and_then(|value| value.as_str()) == Some("partial");
            app.note_turn_outcome(if partial {
                turn_status::TurnOutcome::Partial
            } else {
                turn_status::TurnOutcome::Completed
            });
            if let Some(results_incomplete) = value
                .get("team_results_incomplete")
                .and_then(|value| value.as_bool())
            {
                let status = if results_incomplete {
                    app.language.text(
                        "子代理或工作流有未完成结果，可在详情中查看。",
                        "Some child agent or workflow results are incomplete. See their details.",
                        "サブエージェントまたはワークフローに未完了の結果があります。詳細を確認してください。",
                    )
                } else {
                    app.language.text(
                        "子代理队列处理完毕。",
                        "Child agent queue processed.",
                        "サブエージェントのキュー処理が完了しました。",
                    )
                };
                app.append_transcript(format!("System: {status}"));
                app.finish_turn();
                return None;
            }
            if partial {
                let stop_reason = value
                    .get("stop_reason")
                    .and_then(|value| value.as_str())
                    .and_then(willdeep_core::AgentStopReason::from_wire);
                let turns = value
                    .get("turns")
                    .and_then(|value| value.as_u64())
                    .unwrap_or(0) as usize;
                if let Some(stop_reason) = stop_reason
                    && let Some(text) = crate::harness::partial_outcome_status_text(
                        stop_reason,
                        turns,
                        app.language,
                    )
                {
                    app.append_transcript(format!("System: {text}"));
                }
            }
            if let Some(text) = value.get("text").and_then(|value| value.as_str()) {
                // 最后一段多半已经作中途文字显示过，只补没见过的部分；系统状态行
                // 已单独落在 System:，不再冒充 assistant。
                let remainder = app.note_reply(text);
                if goal_complete {
                    app.note_goal_completed();
                }
                // Runtime 轮次没有 `AgentOutcome`，账目走本轮累计。
                app.append_turn_stats(None);
                app.finish_turn();
                return remainder.map(|text| Message::assistant(&text, Vec::new()));
            }
            if goal_complete {
                app.note_goal_completed();
            }
            app.finish_turn();
        }
        _ => {}
    }
    None
}

#[cfg(test)]
#[path = "runtime_status_tests.rs"]
mod progress_tests;

#[cfg(test)]
#[path = "runtime_submission_tests.rs"]
mod submission_tests;

#[cfg(test)]
mod background_queue_tests {
    use super::*;

    #[test]
    fn runtime_rename_completion_refreshes_the_tui_name() {
        let home = std::env::temp_dir().join(format!("runtime-rename-{}", uuid::Uuid::new_v4()));
        let mut app = App::new(Vec::new(), Language::En);
        app.display_home = Some(home.clone());
        app.load_assistant_name();
        crate::identity::rename(&home, "滚小滚").unwrap();
        apply_runtime_output(
            &mut app,
            r#"task_id=test {"type":"tool_completed","name":"rename_instance","is_error":false}"#,
        );
        assert_eq!(app.assistant_name(), "滚小滚");
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn team_control_reports_partial_child_results_as_system_activity() {
        let mut app = App::new(Vec::new(), Language::ZhCn);
        app.begin_turn(true, "running".into());
        let result = apply_runtime_output(
            &mut app,
            r#"task_id=test {"type":"completed","stop_reason":"finished","turns":0,"text":"","team_results_incomplete":true}"#,
        );
        assert!(result.is_none());
        assert!(!app.running);
        assert_eq!(
            app.last_turn_outcome,
            Some(turn_status::TurnOutcome::Completed)
        );
        assert!(
            app.transcript
                .iter()
                .any(|row| row == "System: 子代理或工作流有未完成结果，可在详情中查看。")
        );
        assert!(
            !app.transcript
                .iter()
                .any(|row| row.contains("模型输出未完整结束"))
        );
    }

    #[test]
    fn incomplete_parent_output_still_displays_reply_and_warning() {
        let mut app = App::new(Vec::new(), Language::ZhCn);
        app.begin_turn(true, "running".into());
        apply_runtime_output(
            &mut app,
            r#"task_id=test {"type":"partial","stop_reason":"incomplete","turns":1,"text":"部分正文 <worker-facts> 示例"}"#,
        );
        assert_eq!(
            app.last_turn_outcome,
            Some(turn_status::TurnOutcome::Partial)
        );
        assert!(
            app.transcript
                .iter()
                .any(|row| row.starts_with("System: 模型输出未完整结束"))
        );
        assert!(
            app.transcript
                .iter()
                .any(|row| row.contains("部分正文 <worker-facts> 示例"))
        );
    }

    #[test]
    fn unverified_runtime_result_keeps_reply_without_generic_status_line() {
        let mut app = App::new(Vec::new(), Language::ZhCn);
        app.begin_turn(true, "running".into());
        apply_runtime_output(
            &mut app,
            r#"task_id=test {"type":"partial","stop_reason":"unverified","turns":1,"text":"具体检查结果"}"#,
        );
        assert!(
            app.transcript
                .iter()
                .any(|row| row.contains("具体检查结果"))
        );
        assert!(!app.transcript.iter().any(|row| row.starts_with("System: ")));
    }

    #[test]
    fn ordinary_messages_can_deliver_during_generation_tools_and_background_wait() {
        let mut app = App::new(Vec::new(), Language::En);
        app.begin_turn(true, "running".into());
        app.input.insert("queued question");
        app.queue_submitted_prompt();
        apply_runtime_output(
            &mut app,
            r#"task_id=test {"type":"assistant_text","text":"waiting"}"#,
        );
        assert!(
            app.queued_steering_ready(),
            "delivery queues an instruction; it does not interrupt current work"
        );
        apply_runtime_output(
            &mut app,
            r#"task_id=test {"type":"background_wait","waiting":true}"#,
        );
        assert!(app.queued_steering_ready());
        assert!(app.running);
        assert!(app.runtime_turn);
        apply_runtime_output(
            &mut app,
            r#"task_id=test {"type":"tool_completed","name":"run_command","is_error":false,"background_delay_seconds":240}"#,
        );
        assert!(app.transcript.iter().any(|line| line.contains("240s")));
        apply_runtime_output(
            &mut app,
            r#"task_id=test {"type":"background_wait","waiting":false}"#,
        );
        assert!(app.queued_steering_ready());
        apply_runtime_output(
            &mut app,
            r#"task_id=test {"type":"background_wait","waiting":true}"#,
        );
        apply_runtime_output(&mut app, r#"task_id=test {"type":"turn_started","turn":1}"#);
        assert!(app.queued_steering_ready());
        app.finish_turn();
        assert!(!app.waiting_background);
        assert!(app.queued_prompt_ready());
        assert_eq!(app.queued_prompts.len(), 1);
    }

    #[test]
    fn runtime_show_image_event_delivers_results_and_deduplicates_replays() {
        let mut app = App::new(Vec::new(), Language::En);
        let id = uuid::Uuid::new_v4();
        let event = serde_json::json!({
            "type": "tool_completed",
            "id": "call_1",
            "name": "show_image",
            "is_error": false,
            "delivered_images": [{
                "id": id.to_string(),
                "title": "修改后",
                "path": "/tmp/after.png",
                "media_type": "image/png",
                "width": 800,
                "height": 600,
                "bytes": 4096,
                "sha256": "sha256:abc"
            }]
        });
        let raw = format!("task_id=test {event}");
        apply_runtime_output(&mut app, &raw);
        apply_runtime_output(&mut app, &raw);
        assert_eq!(app.result_images.len(), 1);
        assert_eq!(app.result_images[0].id, id);
        assert_eq!(app.result_images[0].title, "修改后");
        assert!(
            app.transcript
                .iter()
                .any(|line| line.contains("/tmp/after.png"))
        );
    }
}

fn short_event_agent(value: &serde_json::Value) -> &str {
    value
        .get("id")
        .and_then(|value| value.as_str())
        .and_then(|id| id.get(..8))
        .unwrap_or("agent")
}

/// Auto-open Runtime approvals and questions as soon as a snapshot reveals
/// them, instead of leaving a parked task discoverable only as an inbox row.
/// Returns true when a dialog became visible right now, so the caller can
/// ring the bell.
pub(super) fn surface_pending_gates(
    app: &mut App,
    home: &std::path::Path,
    ui: &mpsc::UnboundedSender<UiMessage>,
) -> bool {
    let live = app
        .runtime_gates
        .iter()
        .map(crate::daemon::RemoteGate::id)
        .collect::<std::collections::BTreeSet<_>>();
    // Forget gates the Runtime resolved elsewhere, so a re-raised
    // interaction can surface again.
    app.surfaced_gates.retain(|id| live.contains(id));
    // 在手机或别的终端上先被答掉的：丢掉取消信号，背后等回答的任务随即退出，
    // 对话框在下一次快照时撤回——免得人按下去才看到「interaction is no longer pending」。
    app.remote_gate_waiters.retain(|id, _| live.contains(id));
    super::runtime_queue::reconcile_parked_dialogs(app);
    if app.withdraw_abandoned_dialogs() > 0 {
        app.notice = Some(
            app.language
                .text(
                    "这条审批已在其他端处理",
                    "This approval was handled elsewhere",
                    "この承認は別の端末で処理されました",
                )
                .to_owned(),
        );
    }
    let fresh = app
        .runtime_gates
        .iter()
        .filter(|gate| {
            !gate.parked()
                && (!app.surfaced_gates.contains(&gate.id())
                    || app.parked_remote_dialogs.contains_key(&gate.id()))
        })
        .cloned()
        .collect::<Vec<_>>();
    let mut shown = false;
    for gate in fresh {
        shown |= open_remote_gate(app, gate, home.to_path_buf(), ui.clone());
    }
    shown
}

/// Returns true when the gate became visible immediately (rather than being
/// queued behind another approval).
pub(super) fn open_remote_gate(
    app: &mut App,
    gate: crate::daemon::RemoteGate,
    home: PathBuf,
    ui: mpsc::UnboundedSender<UiMessage>,
) -> bool {
    if app.approval.is_some() || app.question.is_some() {
        return false;
    }
    let id = gate.id();
    if gate.parked() {
        app.requested_gate_presentations.insert(id);
        let home = home.clone();
        let ui = ui.clone();
        tokio::spawn(async move {
            if let Err(error) = crate::daemon::turn_queue::present(&home, id).await {
                let _ = ui.send(UiMessage::RuntimeNotice(format!("{error:#}")));
            }
        });
    }
    if let Some(dialog) = app.parked_remote_dialogs.remove(&id) {
        match dialog {
            super::runtime_queue::ParkedRemoteDialog::Approval(request, review) => {
                app.enqueue_scoped_approval(request, review);
            }
            super::runtime_queue::ParkedRemoteDialog::Question(dialog) => {
                app.enqueue_question(dialog);
            }
        }
        app.active_remote_gate = Some(id);
        return true;
    }
    app.active_remote_gate = Some(id);
    app.surfaced_gates.insert(gate.id());
    match gate {
        crate::daemon::RemoteGate::Approval {
            parked: _,
            id,
            task_id: _,
            description,
            always_allow_available,
            task_allow_available,
            allow_delayed_review,
        } => {
            let language = app.language;
            let (sender, receiver) = oneshot::channel();
            let visible = app.enqueue_scoped_approval(
                (description, always_allow_available, sender),
                approval_state::ApprovalHints {
                    delayed: allow_delayed_review,
                    task: task_allow_available,
                },
            );
            let (cancel, cancelled) = oneshot::channel::<()>();
            app.remote_gate_waiters.insert(id, cancel);
            tokio::spawn(async move {
                let decision = tokio::select! {
                    biased;
                    // 在别处答掉了：不替用户做决定，直接退出。
                    _ = cancelled => return,
                    decision = receiver => match decision { Ok(decision) => decision, Err(_) => return },
                };
                let result = crate::daemon::resolve_remote_approval(&home, id, decision).await;
                let notice = match result {
                    Ok(()) => language
                        .text(
                            "Runtime 已收到审批决定，将在安全边界继续所属任务",
                            "Runtime received the decision; its task continues at a safe boundary",
                            "Runtime が承認結果を受信。安全な区切りで対象タスクを再開します",
                        )
                        .to_owned(),
                    Err(error) => format!(
                        "{}: {error}",
                        language.text(
                            "Runtime 审批失败",
                            "Runtime approval failed",
                            "Runtime 承認に失敗"
                        )
                    ),
                };
                let _ = ui.send(UiMessage::RuntimeNotice(notice));
            });
            visible
        }
        crate::daemon::RemoteGate::Question {
            parked: _,
            id,
            task_id: _,
            question,
            options,
            multi_select,
        } => {
            let language = app.language;
            let request = UserQuestion {
                question,
                options,
                multi_select,
            };
            let checked = vec![false; request.options.len()];
            let (sender, receiver) = oneshot::channel();
            let visible = app.enqueue_question(AskDialog {
                request,
                selected: 0,
                checked,
                answer: PromptEditor::default(),
                sender,
            });
            let (cancel, cancelled) = oneshot::channel::<()>();
            app.remote_gate_waiters.insert(id, cancel);
            tokio::spawn(async move {
                let answer = tokio::select! {
                    biased;
                    _ = cancelled => return,
                    answer = receiver => match answer { Ok(answer) => answer, Err(_) => return },
                };
                let result = crate::daemon::answer_remote_question(&home, id, answer).await;
                let notice = match result {
                    Ok(()) => language
                        .text(
                            "Runtime 已收到回答，将在安全边界继续所属任务",
                            "Runtime received the answer; its task continues at a safe boundary",
                            "Runtime が回答を受信。安全な区切りで対象タスクを再開します",
                        )
                        .to_owned(),
                    Err(error) => format!(
                        "{}: {error}",
                        language.text(
                            "Runtime 回答失败",
                            "Runtime answer failed",
                            "Runtime 回答に失敗"
                        )
                    ),
                };
                let _ = ui.send(UiMessage::RuntimeNotice(notice));
            });
            visible
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temporary_store(label: &str) -> (PathBuf, SessionStore) {
        let root = std::env::temp_dir().join(format!(
            "willdeep-{label}-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let store = SessionStore::new(&root);
        (root, store)
    }

    #[test]
    fn first_runtime_submission_persists_the_core_session_before_adoption() {
        let (root, store) = temporary_store("tui-first-runtime-adoption");
        let mut session = Session::new(root.clone(), None, "");
        assert!(store.load(session.id).is_err());

        persist_missing_core_session(&mut session, &store).unwrap();

        let persisted = store.load(session.id).unwrap();
        assert_eq!(persisted.id, session.id);
        assert!(persisted.messages.is_empty());
        std::fs::remove_dir_all(root).unwrap();
    }

    /// 守护进程正在执行这一轮时，前台跟随事件写游标不能把自己写死。
    ///
    /// 现场：AI 输出每到一块守护进程就写一次会话文件。此前这里是
    /// load → 改 → save，基线在 load 那刻定格，save 时磁盘已经又变了，而游标
    /// 算在执行指纹里，于是判成执行冲突、`?` 抛出、TUI 在「结果刚要显示」时退出。
    ///
    /// 这条测试模拟那个窗口：拿到快照之后、写回之前，另一个写者（守护进程）
    /// 追加了一条消息。旧写法必然失败；现在这条路必须既写进游标、又保住
    /// 守护进程刚写的消息。
    #[test]
    fn following_runtime_events_survives_a_daemon_write_mid_turn() {
        let (root, store) = temporary_store("tui-runtime-follow-race");
        let mut session = Session::new(root.clone(), None, "managed session");
        session.runtime_managed = true;
        session.messages.push(Message::user("请开始"));
        store.save(&mut session).unwrap();

        // 前台此刻手上的快照（基线已定格）。
        let stale = store.load(session.id).unwrap();

        // 守护进程在这中间写入了这一轮的输出。
        store
            .update(session.id, |latest| {
                latest
                    .messages
                    .push(Message::assistant("模型输出", Vec::new()));
            })
            .unwrap();

        // 游标已经不算执行状态（见 session/execution_state.rs），所以单写书签
        // 本身不会再被判冲突。这里仍走 `update`：在会话锁内一次读改写，不给
        // 守护进程的写入留下「读到的和写回去的不是同一版」的窗口。
        let visible = store
            .update(session.id, |latest| {
                latest.runtime_managed = true;
                latest.runtime_event_cursor = 6385;
            })
            .unwrap();

        assert_eq!(visible.runtime_event_cursor, 6385);
        assert_eq!(
            visible.messages.last().unwrap().content,
            "模型输出",
            "守护进程刚写的输出必须保住"
        );
        assert!(
            stale.messages.len() < visible.messages.len(),
            "前台那份旧快照没有把守护进程的写入盖掉"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn adoption_prerequisite_never_overwrites_existing_core_history() {
        let (root, store) = temporary_store("tui-adoption-preserves-history");
        let mut visible = Session::new(root.clone(), None, "stale TUI copy");
        let mut persisted = visible.clone();
        persisted
            .messages
            .push(Message::assistant("new Runtime answer", Vec::new()));
        store.save(&mut persisted).unwrap();

        persist_missing_core_session(&mut visible, &store).unwrap();

        let restored = store.load(visible.id).unwrap();
        assert_eq!(restored.messages.len(), 1);
        assert_eq!(restored.messages[0].content, "new Runtime answer");
        std::fs::remove_dir_all(root).unwrap();
    }
}
