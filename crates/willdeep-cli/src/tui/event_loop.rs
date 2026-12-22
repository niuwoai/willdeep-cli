use super::*;

mod responsiveness;
mod verification_notice;

/// `/mcp` 面板的选择：OAuth 服务交给后台登录，其他行只解释为什么不需要授权。
fn apply_mcp_picker_action(
    app: &mut App,
    action: mcp_ui::McpPickerAction,
    mcp: &Arc<willdeep_core::McpRegistry>,
    runtime: &TuiRuntime,
    language: Language,
    session_id: uuid::Uuid,
) {
    match action {
        mcp_ui::McpPickerAction::None => {}
        mcp_ui::McpPickerAction::Close => app.mcp_picker = None,
        mcp_ui::McpPickerAction::Reload => {
            app.mcp_picker = None;
            mcp_commands::reload(
                app,
                mcp.clone(),
                runtime.home.clone(),
                runtime.runtime_submit.config.clone(),
                language,
                runtime.tx.clone(),
                session_id,
            );
        }
        mcp_ui::McpPickerAction::Authorize(name) => {
            app.mcp_picker = None;
            mcp_commands::authorize(
                app,
                mcp.clone(),
                name,
                runtime.home.clone(),
                runtime.runtime_submit.config.clone(),
                language,
                runtime.tx.clone(),
                session_id,
            );
        }
        mcp_ui::McpPickerAction::EnableOauth(name) => {
            app.mcp_picker = None;
            mcp_commands::enable_oauth_and_authorize(
                app,
                mcp.clone(),
                name,
                runtime.home.clone(),
                runtime.runtime_submit.config.clone(),
                language,
                runtime.tx.clone(),
                session_id,
            );
        }
        mcp_ui::McpPickerAction::Notice(message) => {
            app.mcp_picker = None;
            app.append_transcript(format!("System: {message}"));
        }
    }
}

/// 群列表面板的选择在这里落地。打开会话本身要动 Runtime，不在按键分支里做，
/// 只把目标记下来交给主循环。
fn apply_group_picker_action(app: &mut App, action: GroupPickerAction, language: Language) {
    match action {
        GroupPickerAction::None => {}
        GroupPickerAction::Close => app.group_picker = None,
        GroupPickerAction::Open(session_id) => {
            app.group_picker = None;
            app.pending_group_switch = Some(session_id);
        }
        GroupPickerAction::Unavailable(name) => {
            app.group_picker = None;
            app.notice = Some(format!(
                "{}: #{name}",
                language.text(
                    "这个群还没有会话，等第一条消息到来后才能进入",
                    "This group has no conversation yet; it opens once the first message arrives",
                    "このグループにはまだ会話がありません。最初のメッセージが届いてから開けます",
                )
            ));
        }
    }
}

async fn handle_queue_action(
    key: KeyEvent,
    app: &mut App,
    session: &Session,
    runtime: &TuiRuntime,
    agent: &Arc<Agent>,
) {
    if runtime_queue::handle_key(key, app, session, &runtime.home).await {
        return;
    }
    let language = app.language;
    if key.code == KeyCode::Char('a')
        && app
            .prompt_queue
            .as_ref()
            .is_some_and(|panel| panel.editor.is_none())
    {
        let index = app.prompt_queue.as_ref().unwrap().selected;
        app.open_attachments(attachment_panel::Target::Queued(index));
        return;
    }
    if app.handle_queue_key(key) {
        app.prompt_queue.as_mut().unwrap().set_status(None);
        let index = app.prompt_queue.as_ref().unwrap().selected;
        let text = app.queued_prompts[index].text.clone();
        if app.running
            && !app.compression_in_progress()
            && app.queued_prompts[index].attachments.is_empty()
            && !command_catalog::is_command(&text)
            && steer_running_turn(app, session, runtime, agent, &text).await
        {
            app.finish_queue_steer(index, &text);
        } else {
            app.prompt_queue.as_mut().unwrap().set_status(Some(language.text("暂不能插话，消息仍保留在队列中（附件和命令需等待下一轮）","Cannot steer now; message remains queued (attachments and commands wait for the next turn)","今は送達できません。添付やコマンドは次のターンを待ちます").to_owned()));
        }
    }
}

/// 滚轮事件不带位移量，一格按这么多行算。侧栏、弹层和聊天记录原来都是这个数。
pub(super) const SCROLL_LINES_PER_TICK: usize = 3;

/// 一次滚轮手势里已经到达的全部滚动事件，合成一份偏移。
///
/// `first` 是循环刚取到的那一格，`pending` 里是此刻已经在输入缓冲里排队的事件。
/// 只吞滚轮：方向相反的互相抵消，碰到鼠标移动、按键等任何别的事件就停下来，
/// 原样交还给调用方——那一格还得按它自己的语义处理。滚轮没有像素位移，
/// 一格固定算 `SCROLL_LINES_PER_TICK` 行，所以这里数的是格数。
fn coalesce_scroll(
    region: Rect,
    first: MouseEvent,
    pending: impl IntoIterator<Item = io::Result<Event>>,
) -> (ScrollBurst, Vec<Event>) {
    let mut scrolled = ScrollBurst::from_tick(first);
    let mut pending = pending.into_iter();
    let mut held_back = Vec::new();
    for event in pending.by_ref() {
        let Ok(event) = event else {
            break;
        };
        let Event::Mouse(mouse) = event else {
            held_back.push(event);
            break;
        };
        if !region.contains((mouse.column, mouse.row).into()) || !scrolled.push(mouse) {
            held_back.push(Event::Mouse(mouse));
            break;
        }
    }
    held_back.extend(pending.filter_map(Result::ok));
    (scrolled, held_back)
}

/// 一次滚轮手势合成出来的偏移：落点、方向和格数。
struct ScrollBurst {
    column: u16,
    row: u16,
    /// 向上为正。方向相反的格互相抵消，所以一份手势只剩一个方向。
    ticks_up: i32,
}

impl ScrollBurst {
    fn from_tick(mouse: MouseEvent) -> Self {
        Self {
            column: mouse.column,
            row: mouse.row,
            ticks_up: scroll_tick_direction(mouse.kind).unwrap_or(0),
        }
    }

    /// 同一轮滚动里的下一格。不是滚轮就拒绝，调用方要把它交还给正常的事件处理。
    fn push(&mut self, mouse: MouseEvent) -> bool {
        let Some(direction) = scroll_tick_direction(mouse.kind) else {
            return false;
        };
        self.column = mouse.column;
        self.row = mouse.row;
        self.ticks_up += direction;
        true
    }

    fn lines(&self) -> usize {
        self.ticks_up.unsigned_abs() as usize * SCROLL_LINES_PER_TICK
    }
}

fn scroll_tick_direction(kind: MouseEventKind) -> Option<i32> {
    match kind {
        MouseEventKind::ScrollUp => Some(1),
        MouseEventKind::ScrollDown => Some(-1),
        _ => None,
    }
}

/// Resolve ownership before coalescing: crossing into another region must
/// preserve that event for the next dispatch instead of moving the whole burst.
fn scroll_region(app: &App, mouse: MouseEvent) -> Option<Rect> {
    let modal = if app.agent_detail.is_some() {
        Some(app.agent_detail_rect)
    } else if app.task_detail.is_some() {
        Some(app.task_detail_rect)
    } else if app.attention_detail.is_some() {
        Some(app.attention_detail_rect)
    } else {
        None
    };
    let point = (mouse.column, mouse.row).into();
    if let Some(rect) = modal {
        return rect.contains(point).then_some(rect);
    }
    if app.has_open_overlay() || app.permission_picker.is_some() {
        return None;
    }
    [app.sidebar_rect, app.transcript_rect]
        .into_iter()
        .find(|rect| rect.contains(point))
}

/// 把合成好的一次滚动应用到界面上。落点决定滚动的是哪一块：
/// 弹层和侧栏优先于聊天记录，跟原来逐格处理时的判断顺序一致。
fn apply_scroll(app: &mut App, scrolled: ScrollBurst) {
    let lines = scrolled.lines();
    if lines == 0 {
        return;
    }
    let up = scrolled.ticks_up > 0;
    if app.agent_detail.is_some() {
        app.agent_detail_scroll = if up {
            app.agent_detail_scroll.saturating_sub(lines)
        } else {
            app.agent_detail_scroll.saturating_add(lines)
        };
    } else if app.task_detail.is_some() {
        app.task_detail_scroll = if up {
            app.task_detail_scroll.saturating_sub(lines)
        } else {
            app.task_detail_scroll.saturating_add(lines)
        };
    } else if app.attention_detail.is_some() {
        let lines = lines.min(u16::MAX as usize) as u16;
        app.attention_detail_scroll = if up {
            app.attention_detail_scroll.saturating_sub(lines)
        } else {
            app.attention_detail_scroll.saturating_add(lines)
        };
    } else if app
        .sidebar_rect
        .contains((scrolled.column, scrolled.row).into())
    {
        let lines = lines.min(isize::MAX as usize) as isize;
        app.sidebar_scroll_by(if up { -lines } else { lines });
    } else if app
        .transcript_rect
        .contains((scrolled.column, scrolled.row).into())
    {
        app.focus = FocusPane::Chat;
        if up {
            app.scroll_up(lines);
        } else {
            app.scroll_down(lines);
        }
    }
}

/// 下一格要处理的终端事件：先消化滚轮合并时被打断出来的，再读新输入。
///
/// 被打断的事件发生得更早，排在后面会让按键看起来像丢了。
async fn next_terminal_event(
    events: &mut EventStream,
    deferred: &mut VecDeque<Event>,
) -> Option<Event> {
    if let Some(event) = deferred.pop_front() {
        return Some(event);
    }
    events.next().await?.ok()
}

/// 读出这一格之后已经到达、还没被取走的事件。
///
/// 事件流的内部读取是非阻塞的：没有事件就立刻返回，不会把循环卡住。
/// 上限只是防止一次手势把循环留在这里太久，剩下的下一圈再合。
async fn drain_pending_events(
    events: &mut (impl futures_util::Stream<Item = io::Result<Event>> + Unpin),
    deferred: &mut VecDeque<Event>,
) -> Vec<io::Result<Event>> {
    // Older deferred input is a boundary: never merge a newer wheel past it.
    if !deferred.is_empty() {
        return deferred.drain(..).map(Ok).collect();
    }
    const PENDING_EVENT_LIMIT: usize = 256;
    let mut pending = Vec::new();
    while pending.len() < PENDING_EVENT_LIMIT {
        let Some(event) = futures_util::FutureExt::now_or_never(events.next()) else {
            break;
        };
        let Some(event) = event else {
            break;
        };
        pending.push(event);
    }
    pending
}

/// 落一轮已经跑完的结果；撞上并发执行冲突时，重载最新快照再写一次。
///
/// 为什么这里可以「重载后照写」，而 `SessionStore::save` 的冲突判定又必须留着：
/// 本轮的执行所有权由本进程持有（调用方在保存之后才 drop `ownership`），手里这
/// 份消息就是这条会话的权威续写。磁盘上那点变化不是另一轮对话——实测是会话被
/// 运行时接管时守护进程把 `runtime_managed` 置了位，而这个字段恰好算在执行指纹
/// 里（见 `session/execution_state.rs`），于是一次纯标志位的写入被判成了执行状态
/// 冲突。
///
/// 此前这里直接 `?`：用户敲完提示词、模型跑完一整轮，**结果刚要显示的那一刻**
/// TUI 退出，而那一轮的输出连同 token 一起丢掉。为一个标志位赔上一整轮，怎么算
/// 都不划算。
///
/// 取舍说明：如果磁盘上真有另一轮对话（两个执行者同时写一条会话），这里会用本轮
/// 结果覆盖它。那种情况本身已经是坏的，而原先的行为是两边都保不住——至少这样能
/// 保住用户刚刚等来的这一轮。
fn persist_turn_result(session: &mut Session, store: &SessionStore) -> Result<()> {
    match store.save(session) {
        Ok(()) => Ok(()),
        Err(willdeep_core::session::SessionError::ConcurrentUpdate(_)) => {
            // `update` 在锁内保留磁盘上的最新元数据；消息、摘要、压缩边界和
            // 检查点属于同一份执行快照，必须一起替换。
            let latest = store.update(session.id, |latest| {
                latest.adopt_execution_snapshot(session);
            })?;
            *session = latest;
            Ok(())
        }
        Err(error) => Err(error.into()),
    }
}

/// 本地提示与通知共用 Finished 成功回调的保存边界。
/// 调用方仍持有执行所有权；先接回检查点，再用 outcome 的消息与摘要一起收尾。
fn persist_finished_outcome(
    session: &mut Session,
    store: &SessionStore,
    outcome: willdeep_core::AgentOutcome,
) -> Result<()> {
    store.refresh_execution(session)?;
    session.messages = outcome.messages;
    session.context_summary = outcome.context_summary;
    persist_turn_result(session, store)
}

#[cfg(test)]
#[path = "test_suite/local_summary_persistence.rs"]
mod local_summary_persistence;

/// 开屏提示：没有配置文件时说明凭据来自哪里、怎么固化；配置里有旧写法时点名。
fn startup_notices(
    runtime: &TuiRuntime,
    language: Language,
    loaded: &crate::config::LoadedConfig,
) -> Vec<String> {
    let explicit = runtime.runtime_submit.config.as_deref();
    let mut notices = Vec::new();
    if explicit.is_none() && crate::config::default_config_path().is_ok_and(|path| !path.exists()) {
        notices.push(format!(
            "System: {}",
            language.text(
                "还没有配置文件：本次使用环境变量或命令行提供的凭据；运行 `willdeep config init` 可固化为 ~/.willdeep/config.toml",
                "No config file yet: this run uses credentials from the environment or command line; `willdeep config init` writes them into ~/.willdeep/config.toml",
                "設定ファイルはまだありません。今回は環境変数またはコマンドラインの認証情報を使います。`willdeep config init` で ~/.willdeep/config.toml に保存できます",
            )
        ));
    }
    // 围栏是默认开的；开不了得说一声，不然用户以为自己有围栏。
    if loaded.file.agent.sandbox.is_none() && !willdeep_core::sandbox::available() {
        notices.push(format!(
            "System: {}",
            language.text(
                "这台机器没有 OS 级写入围栏后端（macOS sandbox-exec / Linux bubblewrap），命令不受围栏保护；配置 agent.sandbox = false 可关掉本提示",
                "No OS write fence backend on this machine (macOS sandbox-exec / Linux bubblewrap): commands run unfenced; set agent.sandbox = false to silence this notice",
                "このマシンには OS 書き込み囲いのバックエンド（macOS sandbox-exec / Linux bubblewrap）がなく、コマンドは囲いなしで実行されます。agent.sandbox = false でこの通知を消せます",
            )
        ));
    }
    for note in crate::config::deprecations(&loaded.file) {
        let text = match note {
                crate::config::Deprecation::LegacyApproval { spelled } => language
                    .text(
                        "配置里 agent.approval = \"{spelled}\" 是旧写法，等同 strict（写文件、跑命令、联网都先问）；推荐 workspace-write，输入 /permissions default workspace-write 可写回",
                        "agent.approval = \"{spelled}\" in the config is a legacy spelling of strict (every write, command and network call asks); workspace-write is recommended — /permissions default workspace-write writes it back",
                        "設定の agent.approval = \"{spelled}\" は古い書き方で strict と同じ（書き込み・コマンド・通信のたびに確認）。workspace-write を推奨、/permissions default workspace-write で保存できます",
                    )
                    .replace("{spelled}", &spelled),
            };
        notices.push(format!("System: {text}"));
    }
    if !loaded.unknown_fields.is_empty() {
        let mut fields = loaded
            .unknown_fields
            .iter()
            .take(5)
            .cloned()
            .collect::<Vec<_>>()
            .join(", ");
        if loaded.unknown_fields.len() > 5 {
            fields.push_str(&format!(" (+{} more)", loaded.unknown_fields.len() - 5));
        }
        let text = language
                .text(
                    "配置里有本版本不认识的字段：{fields}；已忽略。它们来自更新的客户端时，升级后才会生效；如果是拼写错误，请改正",
                    "Ignored config fields this build does not know: {fields}. Fields written by a newer client take effect after upgrading; fix them if they are typos",
                    "このビルドが知らない設定フィールドを無視しました: {fields}。新しいクライアントが書いた項目は、対応版へ更新すると有効になります。タイプミスなら修正してください",
                )
                .replace("{fields}", &fields);
        notices.push(format!("System: {text}"));
    }
    notices
}

/// 本轮在跑时把用户的话直接送进正在跑的那一轮：Runtime 轮次走 `turn.steer`，
/// 进程内轮次直接进 Agent 收件箱，都是在下一次调模型前注入，不打断手上的活。
/// 送不进去（没有在途任务、Runtime 不可达）返回 false，由调用方排队。
async fn steer_running_turn(
    app: &App,
    session: &Session,
    runtime: &TuiRuntime,
    agent: &Arc<Agent>,
    text: &str,
) -> bool {
    if app.runtime_turn {
        matches!(
            crate::daemon::steer_remote_turn(&runtime.home, session.id, text.to_owned()).await,
            Ok(true)
        )
    } else {
        agent
            .instruction_inbox()
            .is_some_and(|inbox| inbox.push_operator(text.to_owned()))
    }
}

/// 进程内轮次结束时，收件箱里还没送出的插话交回队列，本轮结束后照常发出。
/// 手动压缩和失败收尾也走这里：那两条路没有下一轮去消化收件箱。
pub(super) fn requeue_undelivered_steering(app: &mut App, agent: &Arc<Agent>) {
    let Some(inbox) = agent.instruction_inbox() else {
        return;
    };
    for instruction in inbox.drain() {
        if let willdeep_core::AgentInstruction::Operator(text) = instruction {
            app.requeue_steering(text);
        }
    }
}

/// 把输入框交给外部编辑器，读回来只填不发。
async fn open_external_editor(
    term: &mut Terminal<CrosstermBackend<io::Stdout>>,
    events: &mut EventStream,
    app: &mut App,
    language: Language,
) -> Result<()> {
    use external_editor::EditorOutcome;
    let editor = external_editor::resolve_editor(|name| std::env::var(name).ok());
    let original = app.input.text().to_owned();
    let workspace = app.workspace.clone();
    let session =
        external_editor::edit(term, events, &editor, &original, workspace.as_deref()).await;
    let notice = match session {
        Err(error) => format!(
            "{}: {error:#}",
            language.text(
                "外部编辑器出错",
                "External editor failed",
                "外部エディタでエラー"
            )
        ),
        Ok(session) => {
            let mut notice = match session.outcome {
                EditorOutcome::Replaced(text) => {
                    app.edit_input(|input| {
                        input.take();
                        input.insert(&text);
                    });
                    language
                        .text(
                            "已从编辑器读回 · Enter 发送",
                            "Loaded from the editor · Enter to send",
                            "エディタから読み込みました · Enter で送信",
                        )
                        .to_owned()
                }
                EditorOutcome::Unchanged => language
                    .text("编辑器里没有改动", "No changes in the editor", "エディタで変更なし")
                    .to_owned(),
                EditorOutcome::Emptied => language
                    .text(
                        "编辑器里清空了内容，按放弃处理，保留原输入",
                        "The draft was emptied in the editor; kept the original prompt",
                        "エディタで空にされたため破棄し、元の入力を残しました",
                    )
                    .to_owned(),
                EditorOutcome::Cancelled(code) => format!(
                    "{}{}",
                    language.text(
                        "编辑已放弃，保留原输入",
                        "Edit cancelled; kept the original prompt",
                        "編集を破棄し、元の入力を残しました",
                    ),
                    code.map(|code| format!(" (exit {code})")).unwrap_or_default()
                ),
                EditorOutcome::NotFound => format!(
                    "{} `{editor}` · {}",
                    language.text("找不到编辑器", "Editor not found", "エディタが見つかりません"),
                    language.text(
                        "设置 WILLDEEP_EDITOR、VISUAL 或 EDITOR；GUI 编辑器要用阻塞写法，如 mate -w",
                        "set WILLDEEP_EDITOR, VISUAL or EDITOR; GUI editors need a waiting form such as mate -w",
                        "WILLDEEP_EDITOR / VISUAL / EDITOR を設定してください。GUI エディタは mate -w など待機する形で",
                    )
                ),
            };
            if let Some(leftover) = session.leftover {
                notice.push_str(&format!(
                    " · {}: {leftover}",
                    language.text(
                        "临时草稿未删除",
                        "Draft file not removed",
                        "一時ファイルを削除できません"
                    )
                ));
            }
            notice
        }
    };
    app.notice = Some(notice);
    Ok(())
}

/// Applies one request from the terminal's image column and tells the column what changed.
/// Requests only arrive through the filtered pty.
#[cfg(unix)]
fn handle_gallery(
    app: &mut App,
    request: crate::gallery::GalleryRequest,
    out: &mut impl std::io::Write,
) {
    if app.credentials.is_some() {
        if let crate::gallery::GalleryRequest::Paste { nonce, .. } = request {
            let _ = crate::gallery::reject(out, &nonce, "private input");
            let _ = out.flush();
        }
        return;
    }
    match request {
        crate::gallery::GalleryRequest::Paste { nonce, png } => {
            let Some(attachment) = crate::gallery::attachment_from_png(&png) else {
                let _ = crate::gallery::reject(out, &nonce, "not a png");
                let _ = out.flush();
                return;
            };
            let id = attachment.id;
            // 终端从粘贴板拿到的图片它自己有像素，list 之后不必再回传。
            app.gallery_staged.insert(id);
            if app.append_draft_attachment(attachment) {
                let _ = crate::gallery::acknowledge(out, &nonce, id);
            } else {
                app.gallery_staged.remove(&id);
                let _ = crate::gallery::reject(out, &nonce, "limit");
            }
        }
        crate::gallery::GalleryRequest::Delete { id } => {
            let Ok(uuid) = uuid::Uuid::parse_str(&id) else {
                return;
            };
            // 只读结果图不允许经由终端 delete 帧删除，也不回发 remove，同时保留草稿与结果。
            if app.result_images.iter().any(|item| item.id == uuid) {
                return;
            }
            if let Some(index) = app.attachments.iter().position(|item| item.id == uuid) {
                app.attachments.remove(index);
                app.gallery_staged.remove(&uuid);
                app.gallery_blobbed.remove(&uuid);
                app.selected_attachment = app
                    .selected_attachment
                    .min(app.attachments.len().saturating_sub(1));
                app.publish_gallery_to(out);
            }
            // 草稿里已经没有这张图也要回 `remove`：终端那一列可能挂着上一个进程留下的
            // 缩略图，不回它就一直留着，点删除看起来毫无反应。
            let _ = crate::gallery::confirm_removed(out, &id);
        }
    }
    let _ = out.flush();
}

pub(super) async fn event_loop(
    term: &mut Terminal<CrosstermBackend<io::Stdout>>,
    agent: Arc<Agent>,
    session: &mut Session,
    store: &SessionStore,
    runtime: &mut TuiRuntime,
    language: Language,
    startup: (TuiStartup<'_>, splash::StartupInput),
) -> Result<()> {
    let (TuiStartup { config, mcp }, startup_input) = startup;
    let first_frame = willdeep_core::preparation::PreparationTrace::new("tui_first_frame");
    // 先跟运行时对齐，再渲染。`runtime_event_head` 会在 CLI 版本变化时停掉旧
    // 守护进程、起一个新的，而新守护在恢复阶段会重写会话文件；把这一步放在
    // 组装 transcript 之后，屏幕上就是一份守护进程刚刚改过的过期记录。
    if session.runtime_event_cursor == 0 {
        let head = crate::daemon::runtime_event_head(&runtime.home)
            .await
            .unwrap_or_default();
        session.runtime_event_cursor = head;
        // 一条还没说过话的会话不该为了记一个事件游标就落盘。此前每开一次 TUI
        // 不敲字就关，磁盘上就多一条 0 消息会话，历史列表被它们挤满——而它们
        // 什么都没记录。游标会在第一条提示词落盘时一起写下去；在那之前丢掉它
        // 的唯一后果是下次从事件流头部重读，而空会话没有任何东西要重放。
        if !session.messages.is_empty() {
            // 用 `update` 而不是 `save`：这里写的只是事件游标这一个书签，而上面
            // 那次 `runtime_event_head` 可能刚好发生过守护进程换版重启——它在恢复
            // 阶段写过这个会话，于是 `save` 手上的基线在这一刻已经过期，冲突会以
            // `concurrent session update conflicts on execution` 把整个 TUI 打死
            // （升级后第一次启动必现）。`update` 从磁盘最新快照起改，书签重放上去
            // 无损，顺带把守护进程刚恢复出来的内容接回内存。
            match store.update(session.id, |latest| latest.runtime_event_cursor = head) {
                Ok(latest) => *session = latest,
                // 还没落过盘的会话没有「最新快照」可改，按原路首次写入。
                Err(willdeep_core::session::SessionError::Io(error))
                    if error.kind() == io::ErrorKind::NotFound =>
                {
                    store.save(session)?;
                }
                Err(error) => return Err(error.into()),
            }
        }
    }

    let mut app = App::new(Vec::new(), language);
    app.load_message_times(&runtime.home, session.id);
    // Reuse the startup snapshot for UI settings and notices. Reloading it
    // here would rescan the entire MCP directory twice before the first frame.
    app.ui = config.file.ui;
    if let Some(show_thinking) = crate::config::load_thinking_visibility(&runtime.home)? {
        app.ui.show_thinking = show_thinking;
    }
    if let Some(spacing) = crate::config::load_line_spacing(&runtime.home)? {
        app.ui.line_spacing = spacing;
    }
    if let Some(breathing) = crate::config::load_input_breathing(&runtime.home)? {
        app.ui.input_breathing = breathing;
    }
    // 顺序有讲究：装载聊天记录是整体替换，必须排在 startup_notices 之前，
    // 否则「首次使用 / 旧配置写法」那几条 System 提示会被覆盖掉。
    // daemon 的 display session 带上了各代历史的正文，比磁盘上的会话更全，
    // 有就用它。判断首屏要不要补欢迎语也在这条路径里，读 [ui] 之后才算得准。
    app.display_home = Some(runtime.home.clone());
    app.load_transcript(session);
    app.input = startup_input.draft;
    // 首次使用与旧写法都在开屏说清楚，不让配置静默改变行为。
    app.transcript
        .extend(startup_notices(runtime, language, config));
    app.transcript_attachments
        .resize_with(app.transcript.len(), Vec::new);
    app.transcript_models
        .resize_with(app.transcript.len(), || None);
    app.feedback = agent
        .feedback()
        .cloned()
        .unwrap_or_else(willdeep_core::feedback::FeedbackRecorder::disabled);
    app.approval_mode = agent.approval_mode_handle().get();
    app.approval_handle = Some(agent.approval_mode_handle());
    let (media_resize_tx, mut media_resize_rx) =
        mpsc::unbounded_channel::<ratatui_image::thread::ResizeRequest>();
    app.media = MediaState::detect(media_resize_tx);
    app.goal = session.goal.clone();
    app.display_model = session.model.clone().filter(|model| !model.is_empty());
    app.runtime_event_cursor = session.runtime_event_cursor;
    app.workspace = Some(session.workspace.clone());
    app.workspace_status = workspace_status_placeholder(&session.workspace, language);
    app.attention_read = session.attention_read.clone();
    app.load_assistant_name();
    app.context_window = runtime.context_window.max(1);
    app.background_tasks = runtime.background_tasks.snapshots();
    refresh_session_lineage(&mut app, session, store);
    // 先把首帧（含蓝鲸欢迎面与可交互输入区）画上屏，再在后台补齐 Git 侧栏状态、
    // 升级检查、事件跟随器与已持久化会话的思考等级同步。
    redraw::redraw(term, &mut app, &runtime.skills, session)?;
    drop(first_frame);
    // Start only after the real input area is on screen. Dropping the set on
    // exit cancels pending discovery instead of detaching a task with stdio children.
    let mut startup_tasks = tokio::task::JoinSet::new();
    let startup_mcp = mcp.clone();
    startup_tasks.spawn(async move { startup_mcp.ensure_connected().await });
    let mut git_refresh = responsiveness::GitRefresh::default();
    app.workspace_git_pending = true;
    if reasoning_commands::should_sync_on_startup(session, store)
        && let Err(error) = reasoning_commands::sync_session(session, runtime, &agent).await
    {
        app.append_transcript(format!(
            "Error: {}: {error:#}",
            language.text(
                "同步思考等级失败",
                "Sync reasoning level failed",
                "思考レベルの同期に失敗"
            )
        ));
    }
    let (_update_worker, mut update_rx) =
        update_notice::spawn(runtime.home.clone(), app.ui.check_updates);
    let mut background_rx = runtime.background_tasks.subscribe();
    let mut events = startup_input.events.unwrap_or_else(EventStream::new);
    // The terminal sends gallery bytes only after it has seen this hello. The filtered pty that
    // answers them was installed in `main`, before anything read stdin; without it there is no
    // hello, so a build that cannot filter never receives a frame.
    if crate::gallery::active() {
        let _ = crate::gallery::announce(
            &mut io::stdout(),
            "hello",
            &format!("willdeep {}", env!("CARGO_PKG_VERSION")),
        );
        // 新进程的草稿是空的：紧跟 hello 报一次列表，把上一个进程留在终端里的缩略图清掉。
        // 终端只在收到 `bye` 或新的 `list` 时才重画这一列，进程被杀掉时只剩这条路。
        app.publish_gallery();
    }
    let mut terminal_input = terminal_input::TerminalInput::default();
    let mut credentials = credential_ui::Controller::new(runtime);
    let mut refresh = tokio::time::interval(Duration::from_secs(1));
    refresh.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut deferred_ui = None;
    // Status sweep refresh only; deliberately separate from `refresh`, whose tick
    // performs Runtime snapshots, disk writes and notification work.
    let mut animation = tokio::time::interval(status_shimmer::FRAME_PERIOD);
    animation.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    // Set by the animation branch; the next pass redraws the footer and nothing
    // else, so 100ms frames never repeat disk writes or Runtime snapshots.
    let mut animation_frame = false;
    let mut interrupt_esc_deadline: Option<Instant> = None;
    // 滚轮合并时被打断出来的非滚轮事件。下一圈先消化完，再画帧。
    let mut deferred_events: VecDeque<Event> = VecDeque::new();
    let (runtime_snapshot_tx, mut runtime_snapshot_rx) = mpsc::unbounded_channel::<(
        uuid::Uuid,
        Result<crate::daemon::RuntimeSnapshot, String>,
        Result<Vec<willdeep_runtime_protocol::RuntimeTurn>, String>,
        Result<BTreeMap<uuid::Uuid, String>, String>,
    )>();
    let snapshot_in_flight = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (runtime_event_tx, mut runtime_event_rx) = responsiveness::RuntimeEvents::channel();
    let mut _runtime_event_follower = crate::daemon::start_runtime_event_follower(
        runtime.home.clone(),
        app.runtime_event_cursor,
        runtime.runtime_submit.workspace.clone(),
        runtime_event_tx,
    );
    // 桌面通知靠这份登记判断「这个会话有没有 TUI 在看」。拿不到锁只是少一次
    // 去重，响铃本身不依赖它。会话在三种切换里都会换，响铃之前更新一次。
    let mut presence = crate::daemon::tui_presence::TuiPresence::acquire(&runtime.home, session.id)
        .inspect_err(|error| eprintln!("TUI presence record unavailable: {error:#}"))
        .ok();
    let mut museterm = crate::museterm::ViewState::from_env();
    loop {
        if std::mem::take(&mut animation_frame) {
            if app.animation_allowed() {
                app.request_animation_frame();
                terminal_input.redraw(term, &mut app, &runtime.skills, session)?;
            }
            continue;
        }
        museterm.observe(
            session.id,
            session.title.as_str(),
            crate::museterm::ObserveInputs {
                running: app.running,
                runtime_turn: app.runtime_turn,
                approval: app.approval.is_some(),
                question: app.question.is_some(),
                generation: app.museterm_gate_generation,
            },
        );
        if museterm.reporter.take_error() && !app.museterm_link_warned {
            app.museterm_link_warned = true;
            app.append_transcript(format!(
                "System: {}",
                language.text(
                    "MuseTerm 状态连接已断开；任务继续运行",
                    "MuseTerm status link dropped; the task keeps running",
                    "MuseTerm の状態接続が切れました。タスクは継続します",
                )
            ));
        }
        if let Some(after) = app.runtime_follow_after.take() {
            _runtime_event_follower = crate::daemon::start_runtime_event_follower(
                runtime.home.clone(),
                after,
                runtime.runtime_submit.workspace.clone(),
                runtime_event_rx.reconnect(),
            );
        }
        update_notice::show_when_idle(&mut app, &runtime.home);
        // Ctrl+E / Ctrl+G：终端和事件流都在这一层，按键分支里交不出去。
        if app.credentials.is_none() && std::mem::take(&mut app.pending_external_editor) {
            open_external_editor(term, &mut events, &mut app, language).await?;
            terminal_input.external_editor_resumed(&mut app);
        }
        // 面板里选中的工作区在这里才真正切：切换要动会话、Runtime 与事件跟随器，
        // 按键分支里做不完，也不该在一次按键里做。
        if let Some(id) = app.pending_workspace_switch.take() {
            let previous_workspace = runtime.runtime_submit.workspace.clone();
            match workspace_commands::switch(&mut app, session, store, runtime, &id.to_string())
                .await
            {
                Ok(message) => {
                    app.append_transcript(format!("System: {message}"));
                    if runtime.runtime_submit.workspace != previous_workspace {
                        _runtime_event_follower = crate::daemon::start_runtime_event_follower(
                            runtime.home.clone(),
                            app.runtime_event_cursor,
                            runtime.runtime_submit.workspace.clone(),
                            runtime_event_rx.reconnect(),
                        );
                    }
                }
                Err(error) => {
                    app.notice = Some(format!(
                        "{}: {error}",
                        language.text(
                            "切换工作区失败",
                            "Workspace switch failed",
                            "ワークスペースの切り替えに失敗"
                        )
                    ));
                }
            }
        }
        if let Some(id) = app.pending_group_switch.take() {
            if app.running {
                app.notice = Some(
                    language
                        .text(
                            "当前会话正在运行，结束后才能进入群聊",
                            "Wait for the current turn to finish before opening a group",
                            "現在のターンが完了してからグループを開いてください",
                        )
                        .to_owned(),
                );
                continue;
            }
            match session_commands::switch_related(
                &mut app,
                session,
                store,
                runtime,
                &id.to_string(),
            )
            .await
            {
                Ok(message) => app.notice = Some(message),
                Err(error) => {
                    app.notice = Some(format!(
                        "{}: {error}",
                        language.text(
                            "进入群聊失败",
                            "Opening the group failed",
                            "グループを開けませんでした"
                        )
                    ));
                }
            }
        }
        if let Some(target) = app.pending_session_switch.take() {
            if app.running {
                app.notice = Some(
                    language
                        .text(
                            "当前会话正在运行，结束后才能切换历史会话",
                            "Wait for the current turn to finish before switching Sessions",
                            "現在のターンが完了してから履歴セッションを切り替えてください",
                        )
                        .to_owned(),
                );
                continue;
            }
            let _target_id = match uuid::Uuid::parse_str(&target.id) {
                Ok(id) => id,
                Err(error) => {
                    app.notice = Some(format!(
                        "{}: {error}",
                        language.text(
                            "历史会话 ID 无效",
                            "Historical Session ID is invalid",
                            "履歴セッション ID が無効です"
                        )
                    ));
                    continue;
                }
            };
            // Approval preflight happens inside switch, before unarchiving.
            let switched =
                session_commands::switch_from_picker(&mut app, session, store, runtime, target)
                    .await;
            match switched {
                Ok(message) => {
                    app.notice = Some(message);
                    if let Err(error) =
                        reasoning_commands::sync_session(session, runtime, &agent).await
                    {
                        app.notice = Some(format!(
                            "{}: {error:#}",
                            language.text(
                                "同步思考等级失败",
                                "Sync reasoning level failed",
                                "思考レベルの同期に失敗"
                            )
                        ));
                    }
                }
                Err(error) => {
                    app.notice = Some(format!(
                        "{}: {error}",
                        language.text(
                            "切换历史会话失败",
                            "Switch historical Session failed",
                            "履歴セッションの切り替えに失敗"
                        )
                    ));
                }
            }
        }
        // 本轮里收下的 `/model` 在这里真正切：放在排队提示词之前，它们用的就是新模型。
        if !app.running
            && let Some(model) = app.pending_model.take()
        {
            let result = if let Some(profile) = app.pending_provider.take() {
                model_provider::switch(&profile, &model, &mut app, session, store, runtime, &agent)
                    .await
            } else {
                switch_model(&model, &mut app, session, store, runtime, &agent).await
            };
            // 「本轮结束后切换到 X」那行到此完成使命，换成结果，不两行并排。
            let row = match result {
                Ok(message) => format!("System: {message}"),
                Err(error) => format!(
                    "Error: {}: {error:#}",
                    language.text("切换模型失败", "Model switch failed", "モデル切替に失敗")
                ),
            };
            app.note_switch_settled(narration::PendingNotice::ModelSwitch, row);
        }
        if !app.running && app.pending_reasoning_level.take().is_some() {
            let row =
                match reasoning_commands::sync_pending(session, runtime, &agent, language).await {
                    Ok(message) => format!("System: {message}"),
                    Err(error) => format!(
                        "Error: {}: {error:#}",
                        language.text(
                            "切换思考等级失败",
                            "Set reasoning level failed",
                            "思考レベルの設定に失敗"
                        )
                    ),
                };
            app.note_switch_settled(narration::PendingNotice::ReasoningLevel, row);
        }
        // 用户已提交的队列本身就是启动下一轮的理由。待处理内核事件会在模型
        // 边界投递，不能要求它们先被另一个自动唤醒消费；Runtime 终态、恢复的
        // 事件或被限流的唤醒都可能没有后续回调，否则会永久饿死用户队列。
        if app.permission_picker.is_none() && app.queued_steering_ready() {
            let text = app.queued_prompts.front().unwrap().text.clone();
            if steer_running_turn(&app, session, runtime, &agent, &text).await {
                let submission_order = app.queued_prompts[0].submission_order;
                app.note_steering_delivered_with_order(
                    &text,
                    app.queued_submission_time(0),
                    submission_order,
                );
                app.remove_queued_prompt_row(0);
                app.queued_prompts.pop_front();
                app.waiting_background = false;
            } else {
                app.open_prompt_queue();
                app.prompt_queue.as_mut().unwrap().set_status(Some(
                    language
                        .text(
                            "自动发送失败，消息已保留；关闭列表后重试",
                            "Auto-send failed; message retained. Close to retry",
                            "自動送信失敗。メッセージを保持。閉じると再試行",
                        )
                        .to_owned(),
                ));
            }
            continue;
        }
        if app.permission_picker.is_none()
            && app.queued_prompt_ready()
            && let Some(queued) = app.queued_prompts.pop_front()
        {
            let draft = runtime_ui::SubmissionDraft::take(&mut app);
            let draft_attachments = std::mem::replace(
                &mut app.attachments,
                queued
                    .attachments
                    .iter()
                    .map(|item| DraftAttachment {
                        id: item.id,
                        message: item.message.clone(),
                    })
                    .collect(),
            );
            let draft_selected_attachment = app.selected_attachment;
            app.selected_attachment = 0;
            let mut runtime_dispatch = false;
            let result = async {
                match app.queued_prompt_execution(&queued.text, session, store)? {
                    PromptExecution::Local(prompt) if !prompt.is_empty() => dispatch_prompt(
                        &mut app,
                        session,
                        store,
                        runtime,
                        &agent,
                        &runtime.tx,
                        prompt,
                    ),
                    PromptExecution::Local(_) => Ok(()),
                    PromptExecution::Runtime(prompt) => {
                        runtime_dispatch = true;
                        runtime_ui::submit_turn(
                            &mut app,
                            session,
                            store,
                            runtime,
                            prompt,
                            queued.transcript_row,
                        )
                        .await
                    }
                }
            }
            .await;
            app.attachments = draft_attachments;
            app.selected_attachment = draft_selected_attachment;
            draft.restore(&mut app);
            match result {
                Ok(()) if runtime_dispatch => {}
                Ok(()) => {
                    app.mark_queued_prompt_sent_at(&queued.text, queued.transcript_row);
                    app.attach_to_latest_user_row(
                        queued
                            .attachments
                            .iter()
                            .map(|item| item.message.clone())
                            .collect(),
                    );
                }
                Err(error) => {
                    app.queued_prompts.push_front(queued);
                    app.open_prompt_queue();
                    app.prompt_queue.as_mut().unwrap().set_status(Some(format!(
                        "{}: {error}",
                        language.text(
                            "发送失败，消息与附件已保留；关闭列表后重试",
                            "Send failed; message and attachments retained. Close to retry",
                            "送信失敗。メッセージと添付を保持。閉じると再試行"
                        )
                    )));
                }
            }
            continue;
        }
        // 三种切换都在这一圈的前半段换掉会话，响铃之前把在场记录跟上，
        // 桌面端才不会在 TUI 已经响过之后再补一条通知。
        if let Some(presence) = presence.as_mut() {
            presence.set_session(session.id).ok();
        }
        // 本轮刚结束：响一声铃，盯着别处的用户也知道轮到自己了。
        app.ring_turn_bell(term.backend_mut())?;
        if app.input.marker_query('@').is_none() {
            app.references = None;
        } else if app.references.is_none() {
            let config =
                crate::config::LoadedConfig::load(runtime.runtime_submit.config.as_deref())?;
            let root = session.workspace.clone();
            let home = runtime.home.clone();
            let allowed = if app.runtime_version.is_some() {
                match crate::daemon::remote_workspaces(&runtime.home).await {
                    Ok(workspaces) => workspaces
                        .into_iter()
                        .find(|w| w.root == root)
                        .map(|w| w.mcp_servers)
                        .unwrap_or_else(|| vec![String::new()]),
                    Err(_) => {
                        app.notice = Some(language.text("工作区 MCP 列表加载失败，仍可选择智能体和文件", "Workspace MCP list unavailable; agents and files remain available", "MCP 一覧を取得できません。エージェントとファイルは選択できます").to_owned());
                        vec![String::new()]
                    }
                }
            } else {
                Vec::new()
            };
            let session_id = session.id;
            let mut references = tokio::task::spawn_blocking(move || {
                crate::composer_references::collect(&root, &home, &config.file, &allowed, "")
            })
            .await??;
            // 群成员单独算：共用的引用列表不知道当前是哪条会话。插在最前，菜单里排在 MCP 之前。
            let peers = crate::composer_references::group_peers(&runtime.home, Some(session_id));
            references.splice(0..0, peers);
            app.references = Some(references);
        }
        if std::mem::take(&mut app.workspace_git_pending) && git_refresh.begin(&session.workspace) {
            spawn_workspace_git_refresh(session.workspace.clone(), language, runtime.tx.clone());
        }
        load_attention_diagnostics(&mut app, runtime);
        terminal_input.redraw(term, &mut app, &runtime.skills, session)?;
        let queue_feedback_deadline = app.queue_feedback_deadline();
        let approval_deadline = app
            .approval_view
            .deadline()
            .filter(|deadline| *deadline > Instant::now());
        tokio::select! {
            _ = async {
                if let Some(deadline) = approval_deadline {
                    tokio::time::sleep_until(deadline.into()).await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {},
            _ = async {
                if let Some(deadline) = queue_feedback_deadline {
                    tokio::time::sleep_until(deadline.into()).await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => { app.expire_queue_feedback(Instant::now()); },
            Some(release)=update_rx.recv()=>{app.update_available=Some(release);},
            _=animation.tick(), if app.animation_allowed()=>{
                animation_frame = true;
            },
            response=credentials.next()=>credentials.receive(&mut app,response),
            _=refresh.tick()=>{
                credentials.poll(&mut app);
                app.save_message_times();
                if let Err(error)=peer_commands::refresh_badge(&mut app,session.id,&runtime.home) {
                    app.notice=Some(format!("{}: {error}",language.text("读取协作未读失败","Cannot read peer inbox","連携受信箱を取得できません")));
                }
                // Webhook delivery is detached; drain its failures here so a
                // dead endpoint shows up as a notice instead of silence.
                if let Some(error)=runtime.notifier.take_error()
                    && !app.notifier_delivery_warned
                {
                    app.notifier_delivery_warned=true;
                    app.append_transcript(format!("System: {}: {error}",language.text("通知渠道","Notification channels","通知チャネル")));
                }
                app.background_tasks=runtime.background_tasks.snapshots();
                workflow_ui::refresh(&mut app, &runtime.home, session.id);
                if !app.running && app.permission_picker.is_none() { dispatch::wake_for_workflows(&mut app, session, store, &agent, runtime)?; }
                // 事件内核的用户侧投影跟着秒级刷新走：它是观察面，不需要自己
                // 的通知通道。落盘也在这里收口——状态每变一次就写一次盘，
                // 打字的时候会卡在磁盘上。
                app.kernel_attention=runtime.kernel.pending_for_user().iter().map(AttentionItem::from_kernel_event).collect();
                // 脱离作业没有完成回调，只能在这里按秒看记录。发布之后要像进程内
                // 任务那样唤醒空闲会话，否则结论会一直躺在队列里等用户开口。
                let finished_jobs=match crate::detached_delivery::publish_finished_jobs_for_tui(&runtime.kernel,&runtime.detached_jobs,store,&runtime.kernel_store,session.id,app.running,app.runtime_turn) {
                    Ok(count)=>count,
                    Err(error)=>{app.notice=Some(format!("{}: {error:#}",language.text("后台结果保存失败","Background result persistence failed","バックグラウンド結果の保存に失敗")));0},
                };
                willdeep_core::kernel_store::flush(&runtime.kernel,&runtime.kernel_store);
                if finished_jobs>0 {
                    app.notice=Some(format!("{finished_jobs} background job(s) finished · queued as runtime events"));
                    execute!(term.backend_mut(),crossterm::style::Print("\x07"))?;
                    wake_for_kernel_events(&mut app,session,store,&agent,runtime)?;
                }
                // 监视器事件已经直接进了内核。唤醒是否放行由内核判：被节流的事件只
                // 入队（Enqueue），不会把空闲会话拉起来。忙的时候回合收尾会再看一次。
                if runtime.background_tasks.take_monitor_signals()>0 {
                    willdeep_core::kernel_store::flush(&runtime.kernel,&runtime.kernel_store);
                    wake_for_kernel_events(&mut app,session,store,&agent,runtime)?;
                }
                // 上一份快照还没回来就不再叠加一份：几份并行在途的快照回来的
                // 顺序没有保证，越多越容易把一份旧的排到新的后面。
                if !snapshot_in_flight.swap(true,std::sync::atomic::Ordering::AcqRel) {
                    let home=runtime.home.clone();
                    let tx=runtime_snapshot_tx.clone();
                    let workspace=runtime.runtime_submit.workspace.clone();
                    let session_id=session.id;
                    let home_for_diagnostics=home.clone();
                    let in_flight=snapshot_in_flight.clone();
                    let reconcile_deliveries = app.pending_runtime_echoes.iter()
                        .any(delivery_echo::PendingRuntimeEcho::needs_reconciliation);
                    let pending_ids = app.pending_queue_ids();
                    let checkpoint_store = store.clone();
                    tokio::spawn(async move {
                        // Fetch delivery authority off the UI loop alongside the
                        // snapshot. A failed/missing Turn never means "not sent".
                        let (snapshot, turns) = tokio::join!(
                            crate::daemon::runtime_snapshot(&home,&workspace,Some(session_id),crate::Surface::Tui),
                            async {
                                if reconcile_deliveries {
                                    crate::daemon::tui_bridge::remote_turns(&home, session_id).await
                                } else {
                                    Ok(Vec::new())
                                }
                            },
                        );
                        let delivered = match &turns {
                            Ok(turns) if !pending_ids.is_empty() => {
                                delivery_echo::missing_receipts(checkpoint_store, session_id, pending_ids, turns)
                                    .await.map_err(|error| format!("{error:#}").replace(&home_for_diagnostics.display().to_string(), "~"))
                            }
                            _ => Ok(BTreeMap::new()),
                        };
                        let turns = turns.map_err(|error| format!("{error:#}"));
                        let result=snapshot.map_err(|error| {
                                let home = home_for_diagnostics.display().to_string();
                                format!("{error:#}").replace(&home, "~")
                            });
                        in_flight.store(false,std::sync::atomic::Ordering::Release);
                        let _=tx.send((session_id, result, turns, delivered));
                    });
                }
            },
            Some((snapshot_session, snapshot_result, turns, delivered))=runtime_snapshot_rx.recv()=>{
                if snapshot_session != session.id {
                    continue;
                }
                let snapshot = match snapshot_result {
                    Ok(snapshot) => snapshot,
                    Err(error) => {
                        // Health may have succeeded while a later snapshot endpoint
                        // failed. Keep the last confirmed Runtime version and expose
                        // the partial-snapshot error instead of silently dropping it.
                        app.runtime_reachable = true;
                        app.runtime_diagnostic = Some(format!(
                            "Runtime 已响应，但读取快照失败：{error}"
                        ));
                        continue;
                    }
                };
                museterm.runtime_snapshot(&snapshot, session.id, app.runtime_event_cursor, app.running);
                if let Some((id, items)) = snapshot.queue
                    && id == session.id {
                    app.sync_queue_snapshot(items, turns.as_deref().unwrap_or_default(), snapshot.event_sequence);
                }
                if let Ok(turns) = turns {
                    app.reconcile_runtime_deliveries(&turns);
                }
                runtime.notifier.attention_snapshot(&snapshot.attention);
                if app.observe_runtime_tasks(&snapshot.tasks,session.id,snapshot.event_sequence) {
                    runtime_ui::reconcile_stale_runtime_turn(&mut app,session,runtime).await;
                }
                app.runtime_attention=snapshot.attention;
                app.runtime_gates=snapshot.gates;
                app.runtime_agents=snapshot.agents;
                app.runtime_tools=snapshot.tools;
                app.runtime_artifacts=snapshot.artifacts;
                app.mobile_status=snapshot.mobile;
                app.observe_runtime_version(snapshot.runtime_version);
                app.runtime_reachable = app.runtime_version.is_some();
                app.runtime_diagnostic = snapshot.runtime_diagnostic;
                if app.runtime_version.is_some() {
                    app.runtime_auto_start_tried = false;
                }
                if app.runtime_version.is_none()
                    && app.runtime_diagnostic.is_some()
                    && !app.runtime_auto_start_tried
                {
                    app.runtime_auto_start_tried = true;
                    daemon_commands::dispatch(
                        daemon_commands::DaemonCommand::Start,
                        runtime.home.clone(),
                        language,
                        runtime.tx.clone(),
                    );
                }
                match delivered {
                    Ok(ids) => app.reconcile_in_turn(&ids),
                    Err(error) => {
                        app.runtime_diagnostic.get_or_insert_with(|| format!("{}: {error}", language.text(
                            "暂时无法核对消息送达记录", "Cannot verify message delivery yet", "メッセージの送達を確認できません"
                        )));
                    }
                }
                if app.runtime_auto_upgrade_pending && !app.running {
                    app.runtime_auto_upgrade_pending=false;
                    app.runtime_auto_upgrade_tried=true;
                    daemon_commands::auto_upgrade(runtime.home.clone(),language,runtime.tx.clone());
                }
                if runtime_ui::surface_pending_gates(&mut app,&runtime.home,&runtime.tx){
                    execute!(term.backend_mut(),crossterm::style::Print("\x07"))?;
                }
            },
            Some(events)=runtime_event_rx.recv()=>{
                let failures: Vec<uuid::Uuid> = events.iter().filter(|event| event.sequence > app.runtime_event_cursor && event.visible && event.session_id == Some(session.id) && event.kind == "task.failed")
                    .filter_map(|event| event.message.split_whitespace().find_map(|part| part.strip_prefix("task_id=")).and_then(|id| id.parse().ok())).collect();
                let refresh_proposals = events.iter().any(|event| {
                    event.sequence > app.runtime_event_cursor
                        && event.visible
                        && event.session_id == Some(session.id)
                        && child_session_proposals::proposal_may_have_arrived(event)
                });
                runtime_ui::apply_runtime_events(&mut app,events,session,store)?;
                if refresh_proposals
                    && let Err(error) = child_session_proposals::refresh(&mut app, runtime, session.id, false).await
                {
                    app.notice = Some(format!("{}: {error}", language.text(
                        "无法读取子会话提议", "Could not load child conversation proposals", "子セッションの提案を取得できません",
                    )));
                }
                task_diagnostics::surface_failures(
                    runtime.tx.clone(),
                    runtime.home.clone(),
                    language,
                    failures,
                );
                // Runtime 轮次正常收尾后会话已从磁盘刷新，此时的消息就是预测要看的那份。
                if app.take_runtime_turn_settled() { dispatch_input_suggestion(&app,session,&agent,&runtime.tx); }
            },
            Some(request)=media_resize_rx.recv()=>{
                let tx=runtime.tx.clone();
                tokio::spawn(async move {
                    let result=tokio::task::spawn_blocking(move || request.resize_encode().map_err(|error|error.to_string()))
                        .await
                        .unwrap_or_else(|error|Err(format!("image resize worker failed: {error}")));
                    let _=tx.send(UiMessage::MediaResized(result));
                });
            },
            // 滚轮合并时被打断出来的事件排在真正的输入前面：它们发生得更早，
            // 晚一圈处理会让按键看起来像丢了。
            event=next_terminal_event(&mut events, &mut deferred_events)=>{
                let Some(event)=event else {
                    if app.credentials.is_some() { break; }
                    continue;
                };
                // A private dialog owns the entire event, including paste, before
                // the composer, history, approvals or global shortcuts see it.
                if app.credentials.is_some() {
                    interrupt_esc_deadline=None;
                    credentials.handle(&mut app,event);
                    continue;
                }
                match event {
                Event::Paste(value)=>{
                    if paste::route(&mut app, value) == paste::PasteAction::RefreshSessionPicker {
                        refresh_session_picker(&mut app,runtime,session).await;
                    }
                },
                Event::Mouse(mouse)=>{
                    app.prompt_history = None;
                    interrupt_esc_deadline = None;
                    if human_gate_ui::handle_mouse(&mut app, mouse) { continue; }
                    if app.permission_picker.is_some() { continue; }
                    if app.attachment_panel.is_some() { continue; }
                    if app.prompt_queue.is_some() {
                        if let Some(key) = app.queue_mouse_key(mouse) {
                            handle_queue_action(key, &mut app, session, runtime, &agent).await;
                        }
                        continue;
                    }
                    // 点在弹层边界外 == 按 Esc。放在所有弹层各自的鼠标处理之前，
                    // 否则「点外面」会先被下面那些 `continue` 吃掉。
                    if mouse.kind==MouseEventKind::Down(MouseButton::Left)
                        && (app.dismiss_overlay_on_close_click(mouse.column,mouse.row)
                            || app.dismiss_overlay_on_outside_click(mouse.column,mouse.row))
                    {
                        continue;
                    }
                    if app.media.is_open() {
                        let action=app.media.handle_mouse(mouse);
                        dispatch_media_action(action,&mut app,runtime);
                        continue;
                    }
                    if app.routing_settings.is_some() {
                        continue;
                    }
                    if app.model_picker.is_some() {
                        match mouse.kind {
                            MouseEventKind::ScrollUp|MouseEventKind::ScrollDown=>{
                                let delta=if mouse.kind==MouseEventKind::ScrollUp{-1}else{1};
                                let action=app.model_picker_scroll_at(delta,mouse.column,mouse.row);
                                model_provider::handle(action,&mut app,session,store,runtime,&agent,term).await?;
                            },
                            MouseEventKind::Down(MouseButton::Left)=>{
                                if let Some(action)=app.activate_model_picker_at(mouse.column,mouse.row) {
                                    model_provider::handle(action, &mut app, session, store, runtime, &agent, term).await?;
                                }
                            },
                            _=>{},
                        }
                        continue;
                    }
                    if app.workspace_picker.is_some() {
                        match mouse.kind {
                            MouseEventKind::ScrollUp=>app.workspace_picker_scroll(-1),
                            MouseEventKind::ScrollDown=>app.workspace_picker_scroll(1),
                            MouseEventKind::Down(MouseButton::Left)=>{
                                if let Some(id)=app.activate_workspace_picker_at(mouse.column,mouse.row) {
                                    app.workspace_picker=None;
                                    app.pending_workspace_switch=Some(id);
                                }
                            },
                            _=>{},
                        }
                        continue;
                    }
                    if app.group_picker.is_some() {
                        match mouse.kind {
                            MouseEventKind::ScrollUp=>app.group_picker_scroll(-1),
                            MouseEventKind::ScrollDown=>app.group_picker_scroll(1),
                            MouseEventKind::Down(MouseButton::Left)=>match app.activate_group_picker_at(mouse.column,mouse.row) {
                                GroupPickerAction::None=>{},
                                action=>apply_group_picker_action(&mut app,action,language),
                            },
                            _=>{},
                        }
                        continue;
                    }
                    if app.mcp_picker.is_some() {
                        match mouse.kind {
                            MouseEventKind::ScrollUp => app.mcp_picker_scroll(-1),
                            MouseEventKind::ScrollDown => app.mcp_picker_scroll(1),
                            MouseEventKind::Down(MouseButton::Left) => {
                                let action = app.activate_mcp_picker_at(mouse.column, mouse.row);
                                apply_mcp_picker_action(&mut app, action, &mcp, runtime, language, session.id);
                            }
                            _ => {}
                        }
                        continue;
                    }
                    if app.session_picker.is_some() {
                        if mouse.kind==MouseEventKind::Down(MouseButton::Left) {
                            app.activate_session_picker_at(mouse.column,mouse.row);
                        }
                        continue;
                    }
                    if let Some(action)=diff_review_mouse_action(app.diff_review.is_some(),mouse.kind) {
                        if let Some(review)=app.diff_review.as_mut()
                            && review.preview_draft.is_none()
                        {
                            match action {
                                DiffReviewMouseAction::ScrollUp=>review.scroll=review.scroll.saturating_sub(3),
                                DiffReviewMouseAction::ScrollDown=>review.scroll=review.scroll.saturating_add(3),
                                DiffReviewMouseAction::Consume=>{},
                            }
                        }
                        continue;
                    }
                    if mouse.kind==MouseEventKind::Down(MouseButton::Left)
                        && let Some(action)=app.diff_attention_action_at(mouse.column,mouse.row)
                    {
                        if let Err(error)=handle_diff_attention_action(action,&mut app,session,store,runtime,language).await {
                            app.notice=Some(format!("{}: {error}",language.text("Diff 操作失败","Diff action failed","Diff 操作に失敗")));
                        }
                        continue;
                    }
                    if mouse.kind==MouseEventKind::Down(MouseButton::Left)
                        && let Some(action)=app.agent_detail_action_at(mouse.column,mouse.row)
                    {
                        handle_agent_detail_action(action,&mut app,runtime,language).await;
                        continue;
                    }
                    if app.diff_review.is_none()
                        && app.agent_detail.is_none()
                        && app.task_detail.is_none()
                        && app.attention_detail.is_none()
                        && app.worktree_review.is_none()
                    {
                        if app.handle_prompt_selection_mouse(mouse) {
                            continue;
                        }
                        if let Some(action) = app.handle_link_open_mouse(mouse) {
                            if let link_open::LinkOpenAction::Open(url) = action {
                                dispatch_media_action(MediaAction::OpenUrl(url), &mut app, runtime);
                            }
                            continue;
                        }
                        // 代码块徽标比聊天选区先接鼠标：点右上角是复制，不是起手拖选。
                        if let Some(action) = app.handle_code_copy_mouse(mouse, Instant::now()) {
                            match action {
                                code_copy::CodeCopyAction::Copy(block) => {
                                    app.copy_code_block(block);
                                }
                                code_copy::CodeCopyAction::Consume => {}
                            }
                            continue;
                        }
                        if app.handle_chat_selection_mouse(mouse) {
                            if let Some(action) = app.pending_media_action.take() {
                                dispatch_media_action(action, &mut app, runtime);
                            }
                            continue;
                        }
                    }
                    match mouse.kind {
                    MouseEventKind::Down(_)=>{
                        app.handle_mouse(mouse.column,mouse.row,&runtime.background_tasks,&runtime.skills);
                        if app.attention_detail.is_some()
                            && let Some(gate)=app.selected_remote_gate()
                        {
                            app.attention_detail=None;
                            open_remote_gate(&mut app,gate,runtime.home.clone(),runtime.tx.clone());
                        }
                    },
                    // 滚轮事件没有位移量，一格就是固定 3 行，而触控板一划会连续送出几十格。
                    // 每格都让循环画一整帧，聊天区就会一格一格地整片重写进终端——那就是滚动时的屏闪。
                    // 先把已经到达的同一轮滚动排空，合成一次偏移，再画一帧。
                    MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                        if let Some(region) = scroll_region(&app, mouse) {
                            let (scrolled, rest) =
                                coalesce_scroll(region, mouse, drain_pending_events(&mut events, &mut deferred_events).await);
                            apply_scroll(&mut app, scrolled);
                            deferred_events.extend(rest);
                        }
                    }
                    _=>{}
                }},
                Event::Key(key) if key.kind==KeyEventKind::Press=>{
                    if key.code != KeyCode::Esc {
                        interrupt_esc_deadline = None;
                    } else {
                        // Esc 也收起代码块徽标；选区模式下面还会再清一次，幂等。
                        app.code_copy.clear();
                    }
                    // A human gate consumes Esc as deny/dismiss. Keep a distinct
                    // stop action reachable before every modal and selection.
                    if app.running && key.code == KeyCode::Char('x')
                        && key.modifiers == KeyModifiers::CONTROL
                    {
                        interrupt_esc_deadline = None;
                        match interrupt_turn(&mut app,session,runtime,&agent).await {
                            Ok(message)=>app.notice=Some(message),
                            Err(error)=>app.notice=Some(format!("{}: {error}",language.text("中断失败","Interrupt failed","中断に失敗"))),
                        }
                        continue;
                    }
                    if app.handle_attachment_shortcut(key) { continue; }
                    if human_gate_ui::handle_key(&mut app, key) { continue; }
                    if child_session_proposals::handle_key(&mut app, runtime, session.id, key).await { continue; }
                    if app.handle_prompt_selection_key(key) {
                        continue;
                    }
                    if app.native_selection_mode {
                        // 复制键留给终端自己的选区：放行的话 Ctrl+C 会直接退出程序。
                        if is_selection_copy_key(key)||(key.code==KeyCode::Char('c')&&key.modifiers.contains(KeyModifiers::CONTROL)) {
                            continue;
                        }
                        if selection_mode_exit_key(key) {
                            app.exit_selection_mode();
                            app.notice=Some(language.text("已恢复 WillDeep 鼠标操作","WillDeep mouse controls restored","WillDeep のマウス操作を復元しました").to_owned());
                            continue;
                        }
                        // 其它键：退出原生选区，这个键照常处理（打字就进输入框）。
                        app.release_selection_for_key(key);
                    } else if app.selection_mode {
                        if is_selection_copy_key(key) {
                            app.copy_chat_selection();
                            continue;
                        } else if key.code==KeyCode::Char('q')&&!key.modifiers.intersects(KeyModifiers::CONTROL|KeyModifiers::SUPER|KeyModifiers::ALT) {
                            app.quote_chat_selection();
                            continue;
                        } else if selection_mode_exit_key(key) {
                            app.exit_selection_mode();
                            app.notice=Some(language.text("已恢复鼠标滚动和点击","Mouse scrolling and clicks restored","マウス操作を復元しました").to_owned());
                            continue;
                        }
                        // 以前这里把其余按键一律吞掉，选过字就打不了字、也没有任何提示。
                        app.release_selection_for_key(key);
                    }
                    if terminal_input::native_selection_allowed(&app)&&key.modifiers.contains(KeyModifiers::CONTROL)&&key.code==KeyCode::Char('s'){
                        app.enter_native_selection_mode();
                        continue;
                    }
                    if key.modifiers.contains(KeyModifiers::CONTROL)&&key.code==KeyCode::Char('c'){break;}
                    if app.permission_picker.is_some() {
                        workspace_approval::handle_key(key,&mut app,session,store,runtime,&agent).await;
                        continue;
                    }
                    if key.code==KeyCode::Esc&&app.mobile_qr.take().is_some(){continue;}
                    if app.prompt_history.is_some() && app.handle_prompt_history_key(key, &session.messages) { continue; }
                    if app.media.is_open() { let action=app.media.handle_key(key); dispatch_media_action(action,&mut app,runtime); continue; }
                    if app.attachment_panel.is_some() { let action=app.handle_attachment_key(key); dispatch_media_action(action,&mut app,runtime); continue; }
                    if app.prompt_queue.is_some() {
                        handle_queue_action(key, &mut app, session, runtime, &agent).await;
                        continue;
                    }
                    if key.modifiers.contains(KeyModifiers::CONTROL)&&key.code==KeyCode::Char('q') {
                        app.open_prompt_queue();
                        continue;
                    }
                    if app.media.is_open(){
                        let action=app.media.handle_key(key);
                        dispatch_media_action(action,&mut app,runtime);
                        continue;
                    }
                    if key.modifiers.contains(KeyModifiers::CONTROL)&&key.code==KeyCode::Char('l'){
                        if !app.media.open(&app.transcript){
                            app.notice=Some(language.text("当前会话里没有链接或图片","No links or images in this Session","現在のセッションにリンクや画像はありません").to_owned());
                        }
                        continue;
                    }
                    if let Some(detail)=app.attention_detail.clone(){
                        if detail.source==AttentionSource::DiffReview {
                            let action=diff_attention_action_for_key(key.code);
                            if let Some(action)=action {
                                if let Err(error)=handle_diff_attention_action(action,&mut app,session,store,runtime,language).await {
                                    app.notice=Some(format!("{}: {error}",language.text("Diff 操作失败","Diff action failed","Diff 操作に失敗")));
                                }
                            } else if key.code==KeyCode::Esc {
                                app.attention_detail=None;
                            }
                        } else {
                            match key.code {
                                KeyCode::Esc => app.attention_detail=None,
                                KeyCode::Enter => {
                                    app.attention_diagnostics = None;
                                    app.attention_diagnostics_loading = None;
                                }
                                KeyCode::Up => app.attention_detail_scroll=app.attention_detail_scroll.saturating_sub(1),
                                KeyCode::Down => app.attention_detail_scroll=app.attention_detail_scroll.saturating_add(1),
                                KeyCode::PageUp => app.attention_detail_scroll=app.attention_detail_scroll.saturating_sub(10),
                                KeyCode::PageDown => app.attention_detail_scroll=app.attention_detail_scroll.saturating_add(10),
                                KeyCode::Home => app.attention_detail_scroll=0,
                                _ => {},
                            }
                        }
                        if detail.source != AttentionSource::DiffReview && matches!(key.code,KeyCode::Char('m')|KeyCode::Char('M')) {
                            // Dismiss from the detail popup itself. Until now
                            // `M` only worked with the sidebar focused on the
                            // Inbox section, so an item whose only sane action
                            // was "stop showing me this" had no exit here.
                            if app.attention_dismiss(&detail.id) {
                                session.attention_read=app.attention_read.clone();
                                store.save(session)?;
                                app.notice=Some(language.text("已从 Inbox 移除该条目","Item dismissed from the Inbox","この項目を Inbox から削除しました").to_owned());
                            } else {
                                app.notice=Some(language.text("运行中的条目不能忽略","A running item cannot be dismissed","実行中の項目は削除できません").to_owned());
                            }
                        }
                        else if key.code==KeyCode::Enter
                            && let Some(gate)=app.selected_remote_gate()
                        {
                            app.attention_detail=None;
                            open_remote_gate(&mut app,gate,runtime.home.clone(),runtime.tx.clone());
                        }
                        continue;
                    }
                    if app.task_detail.is_some(){app.handle_task_detail_key(key,&runtime.background_tasks);continue;}
                    if let Some(review)=app.worktree_review.clone(){
                        match key.code {
                            KeyCode::Esc=>app.worktree_review=None,
                            KeyCode::Char('m')|KeyCode::Char('M') if review.can_merge=>{
                                match crate::daemon::remote_merge(&runtime.home,review.agent_id,review.id).await {
                                    Ok(result)=>{app.notice=Some(format!("{} · {}",language.text("Worktree 已合并","Worktree merged","Worktree をマージしました"),result.root_snapshot_id));app.worktree_review=None;app.agent_detail=None;},
                                    Err(error)=>app.notice=Some(format!("{}: {error}",language.text("合并失败","Merge failed","マージ失敗"))),
                                }
                            }
                            _=>{}
                        }
                        continue;
                    }
                    if let Some(agent)=app.agent_detail.clone(){
                        match key.code {
                            KeyCode::Esc=>{app.agent_detail=None;app.agent_detail_scroll=0;},
                            KeyCode::Up=>app.agent_detail_scroll=app.agent_detail_scroll.saturating_sub(1),
                            KeyCode::Down=>app.agent_detail_scroll=app.agent_detail_scroll.saturating_add(1),
                            KeyCode::PageUp=>app.agent_detail_scroll=app.agent_detail_scroll.saturating_sub(8),
                            KeyCode::PageDown=>app.agent_detail_scroll=app.agent_detail_scroll.saturating_add(8),
                            KeyCode::Home=>app.agent_detail_scroll=0,
                            KeyCode::End=>app.agent_detail_scroll=usize::MAX,
                            KeyCode::Char('i')|KeyCode::Char('I') if agent.background&&agent.status==willdeep_core::RuntimeStatus::Working=>handle_agent_detail_action(AgentDetailAction::Instruct,&mut app,runtime,language).await,
                            KeyCode::Char('k')|KeyCode::Char('K') if agent.background&&matches!(agent.status,willdeep_core::RuntimeStatus::Working|willdeep_core::RuntimeStatus::Queued)=>handle_agent_detail_action(AgentDetailAction::Stop,&mut app,runtime,language).await,
                            KeyCode::Char('r')|KeyCode::Char('R') if agent.background&&matches!(agent.status,willdeep_core::RuntimeStatus::Blocked|willdeep_core::RuntimeStatus::Failed|willdeep_core::RuntimeStatus::Interrupted|willdeep_core::RuntimeStatus::Done|willdeep_core::RuntimeStatus::Partial|willdeep_core::RuntimeStatus::Cancelled)=>handle_agent_detail_action(AgentDetailAction::Retry,&mut app,runtime,language).await,
                            KeyCode::Char('m')|KeyCode::Char('M') if agent.background&&matches!(agent.status,willdeep_core::RuntimeStatus::Blocked|willdeep_core::RuntimeStatus::Failed|willdeep_core::RuntimeStatus::Interrupted|willdeep_core::RuntimeStatus::Done|willdeep_core::RuntimeStatus::Partial|willdeep_core::RuntimeStatus::Cancelled)=>handle_agent_detail_action(AgentDetailAction::RetryWithModel,&mut app,runtime,language).await,
                            KeyCode::Char('w')|KeyCode::Char('W') if agent.dedicated_worktree=>handle_agent_detail_action(AgentDetailAction::ReviewWorktree,&mut app,runtime,language).await,
                            _=>{}
                        }
                        continue;
                    }
                    if app.diff_review.is_some(){
                        let mut close=false;
                        let mut force_full_redraw=false;
                        let mut open_file=None;
                        let mut review_action=None;
                        let mut revert_action=None;
                        let mut commit_preview_action=None;
                        let mut preview_draft_handled=false;
                        if let Some(review)=app.diff_review.as_mut(){
                            if review.commit_preview.is_some() {
                                if key.code==KeyCode::Esc{review.commit_preview=None;}
                                continue;
                            } else if let Some(draft)=review.preview_draft.as_mut() {
                                preview_draft_handled=true;
                                match key.code {
                                    KeyCode::Esc=>review.preview_draft=None,
                                    KeyCode::Tab=>draft.field=(draft.field+1)%3,
                                    KeyCode::BackTab=>draft.field=draft.field.checked_sub(1).unwrap_or(2),
                                    KeyCode::Enter if !draft.message.text().trim().is_empty()=>{
                                        commit_preview_action=Some((review.snapshot.id.clone(),draft.message.text().to_owned(),draft.remote.text().to_owned(),draft.tag.text().to_owned()));
                                        review.preview_draft=None;
                                    },
                                    KeyCode::Left=>draft.editor_mut().left(),
                                    KeyCode::Right=>draft.editor_mut().right(),
                                    KeyCode::Home=>draft.editor_mut().home(),
                                    KeyCode::End=>draft.editor_mut().end(),
                                    KeyCode::Backspace=>draft.editor_mut().backspace(),
                                    KeyCode::Delete=>draft.editor_mut().delete(),
                                    KeyCode::Char(value) if !key.modifiers.intersects(KeyModifiers::CONTROL|KeyModifiers::SUPER)=>draft.editor_mut().insert(&value.to_string()),
                                    _=>{},
                                }
                            } else if review.confirm_revert {
                                if matches!(key.code,KeyCode::Char('y')|KeyCode::Char('Y')) {
                                    revert_action=review.content.as_ref().map(|(path,_)|(review.snapshot.id.clone(),path.clone(),review.area));
                                }
                                review.confirm_revert=false;
                                if revert_action.is_none(){app.notice=Some(language.text("已取消撤销","Revert cancelled","取り消しをキャンセルしました").to_owned());}
                            } else if review.search.is_some() {
                                match key.code {
                                    KeyCode::Esc => review.search = None,
                                    KeyCode::Enter if !review.search_matches.is_empty() => {
                                        review.search_selected = if key.modifiers.contains(KeyModifiers::SHIFT) {
                                            review.search_selected.checked_sub(1).unwrap_or(review.search_matches.len() - 1)
                                        } else {
                                            (review.search_selected + 1) % review.search_matches.len()
                                        };
                                        review.scroll = review.search_matches[review.search_selected];
                                    }
                                    KeyCode::Left => review.search.as_mut().unwrap().left(),
                                    KeyCode::Right => review.search.as_mut().unwrap().right(),
                                    KeyCode::Home => review.search.as_mut().unwrap().home(),
                                    KeyCode::End => review.search.as_mut().unwrap().end(),
                                    KeyCode::Backspace => { review.search.as_mut().unwrap().backspace(); refresh_diff_search(review); }
                                    KeyCode::Delete => { review.search.as_mut().unwrap().delete(); refresh_diff_search(review); }
                                    KeyCode::Char(value) if !key.modifiers.intersects(KeyModifiers::CONTROL|KeyModifiers::SUPER) => {
                                        review.search.as_mut().unwrap().insert(&value.to_string());
                                        refresh_diff_search(review);
                                    }
                                    _ => {}
                                }
                                continue;
                            } else {match key.code {
                                KeyCode::Esc if review.content.is_some()=>{review.content=None;review.scroll=0;force_full_redraw=true;},
                                KeyCode::Esc=>{close=true;force_full_redraw=true;},
                                KeyCode::Up if review.content.is_none()=>review.selected=review.selected.checked_sub(1).unwrap_or(review.snapshot.files.len().saturating_sub(1)),
                                KeyCode::Down if review.content.is_none()&&!review.snapshot.files.is_empty()=>review.selected=(review.selected+1)%review.snapshot.files.len(),
                                KeyCode::Enter if review.content.is_none()=>open_file=review.snapshot.files.get(review.selected).map(|file|(review.snapshot.id.clone(),file.path.clone(),review.area)),
                                KeyCode::Char('v')|KeyCode::Char('V') if review.content.is_some()=>{
                                    review.view=match review.view {DiffViewMode::Unified=>DiffViewMode::SideBySide,DiffViewMode::SideBySide=>DiffViewMode::Unified};
                                    refresh_diff_search(review);
                                },
                                KeyCode::Char('s')|KeyCode::Char('S') if review.content.is_some()=>{
                                    review.area=next_diff_area(review.area);
                                    open_file=review.content.as_ref().map(|(path,_)|(review.snapshot.id.clone(),path.clone(),review.area));
                                },
                                KeyCode::Char('/') if review.content.is_some()=>review.search=Some(PromptEditor::default()),
                                KeyCode::Char('n') if !review.search_matches.is_empty()=>{
                                    review.search_selected=(review.search_selected+1)%review.search_matches.len();
                                    review.scroll=review.search_matches[review.search_selected];
                                },
                                KeyCode::Char('N') if !review.search_matches.is_empty()=>{
                                    review.search_selected=review.search_selected.checked_sub(1).unwrap_or(review.search_matches.len()-1);
                                    review.scroll=review.search_matches[review.search_selected];
                                },
                                KeyCode::Char('a')|KeyCode::Char('A') if review.content.is_some()=>review_action=review.content.as_ref().map(|(path,_)|(review.snapshot.id.clone(),path.clone(),crate::daemon::diff_review::ReviewDecision::Accepted)),
                                KeyCode::Char('d')|KeyCode::Char('D') if review.content.is_some()=>review_action=review.content.as_ref().map(|(path,_)|(review.snapshot.id.clone(),path.clone(),crate::daemon::diff_review::ReviewDecision::Rejected)),
                                KeyCode::Char('c')|KeyCode::Char('C') if review.content.is_some()=>review_action=review.content.as_ref().map(|(path,_)|(review.snapshot.id.clone(),path.clone(),crate::daemon::diff_review::ReviewDecision::ChangesRequested)),
                                KeyCode::Char('m')|KeyCode::Char('M') if review.content.is_some()=>review_action=review.content.as_ref().map(|(path,_)|(review.snapshot.id.clone(),path.clone(),crate::daemon::diff_review::ReviewDecision::Reviewed)),
                                KeyCode::Char('r')|KeyCode::Char('R') if review.content.is_some()=>review.confirm_revert=true,
                                KeyCode::Char('p')|KeyCode::Char('P')=>review.preview_draft=Some(CommitPreviewDraft::default()),
                                KeyCode::Up=>review.scroll=review.scroll.saturating_sub(1),
                                KeyCode::Down=>review.scroll=review.scroll.saturating_add(1),
                                KeyCode::PageUp=>review.scroll=review.scroll.saturating_sub(10),
                                KeyCode::PageDown=>review.scroll=review.scroll.saturating_add(10),
                                KeyCode::Home=>review.scroll=0,
                                _=>{}
                            }}
                        }
                        if preview_draft_handled&&commit_preview_action.is_none(){continue;}
                        if force_full_redraw{term.clear()?;}
                        if close{app.diff_review=None;continue;}
                        if let Some((snapshot_id,path,area))=open_file{
                            match crate::daemon::diff_review::remote_content(&runtime.home,&session.workspace,&snapshot_id,&path,area).await{
                                Ok(content)=>if let Some(review)=app.diff_review.as_mut(){review.content=Some((path,content));review.scroll=0;review.search_matches.clear();review.search_selected=0;},
                                Err(error)=>app.notice=Some(format!("{}: {error}",language.text("打开 Diff 失败","Open Diff failed","Diff を開けませんでした"))),
                            }
                        }
                        if let Some((snapshot_id,path,decision))=review_action{
                            let request=crate::daemon::diff_review::ReviewRequest{workspace:session.workspace.clone(),path:path.clone(),decision,note:None};
                            match crate::daemon::diff_review::remote_review(&runtime.home,&snapshot_id,&request).await{
                                Ok(record)=>{if let Some(review)=app.diff_review.as_mut(){review.reviews.insert(path,record.decision);}app.notice=Some(language.text("审查决定已保存","Review decision saved","レビュー結果を保存しました").to_owned());},
                                Err(error)=>app.notice=Some(format!("{}: {error}",language.text("保存审查决定失败","Save review decision failed","レビュー結果を保存できませんでした"))),
                            }
                        }
                        if let Some((snapshot_id,path,area))=revert_action{
                            let request=crate::daemon::diff_review::RevertRequest{workspace:session.workspace.clone(),path,area};
                            match crate::daemon::diff_review::remote_revert(&runtime.home,&snapshot_id,&request).await{
                                Ok(result)=>match crate::daemon::diff_review::remote_snapshot(&runtime.home,&session.workspace).await{
                                    Ok(snapshot)=>{if let Some(review)=app.diff_review.as_mut(){review.snapshot=snapshot;review.content=None;review.scroll=0;review.search_matches.clear();review.reviews.clear();review.verifications.clear();review.attributions.clear();}app.notice=Some(if let Some(path)=result.recovery_path{format!("{}: {}",language.text("已安全撤销，可从回收区恢复","Safely reverted; recovery copy","安全に戻しました。復元先"),path.display())}else{language.text("已安全撤销文件变更","File changes safely reverted","ファイル変更を安全に戻しました").to_owned()});},
                                    Err(error)=>app.notice=Some(format!("{}: {error}",language.text("撤销成功，但刷新 Diff 失败","Reverted, but refresh failed","取り消しましたが更新に失敗しました"))),
                                },
                                Err(error)=>app.notice=Some(format!("{}: {error}",language.text("安全撤销失败","Safe revert failed","安全な取り消しに失敗しました"))),
                            }
                        }
                        if let Some((snapshot_id,message,remote,tag))=commit_preview_action{
                            let tag=(!tag.trim().is_empty()).then_some(tag);
                            match crate::daemon::diff_review::remote_commit_preview(&runtime.home,&session.workspace,&snapshot_id,&message,&remote,tag.as_deref()).await{
                                Ok(preview)=>if let Some(review)=app.diff_review.as_mut(){review.commit_preview=Some(preview);},
                                Err(error)=>app.notice=Some(format!("{}: {error}",language.text("生成 Commit Preview 失败","Commit Preview failed","Commit Preview に失敗しました"))),
                            }
                        }
                        continue;
                    }
                    if app.routing_settings.is_some(){
                        match app.handle_routing_settings_key(key) {
                            RoutingSettingsAction::None=>{},
                            RoutingSettingsAction::Close=>app.routing_settings=None,
                            RoutingSettingsAction::Save(update)=>{
                                let config_path=runtime.runtime_submit.config.clone().map(Ok).unwrap_or_else(crate::config::default_config_path);
                                match config_path.and_then(|path|crate::model_routing::save(&path,runtime.runtime_submit.profile.as_deref(),&update)) {
                                    Ok(settings)=>{
                                        app.set_routing_settings_saved(settings);
                                        app.notice=Some(language.text("模型与路由设置已保存","Models and routing saved","モデルとルーティングを保存しました").to_owned());
                                    },
                                    Err(error)=>app.set_routing_settings_error(error.to_string()),
                                }
                            },
                        }
                        continue;
                    }
                    if app.reasoning_picker.is_some(){
                        match app.handle_reasoning_picker_key(key) {
                            reasoning_picker::ReasoningPickerAction::None=>{},
                            reasoning_picker::ReasoningPickerAction::Close=>app.reasoning_picker=None,
                            reasoning_picker::ReasoningPickerAction::Apply(level)=>{
                                app.reasoning_picker=None;
                                let result = reasoning_commands::set(level, &mut app, session, store, runtime, &agent).await;
                                reasoning_commands::record_outcome(&mut app, result, language.text("切换思考等级失败", "Set reasoning level failed", "思考レベルの設定に失敗"));
                            },
                        }
                        continue;
                    }
                    if app.model_picker.is_some(){
                        let action = app.handle_model_picker_key(key);
                        model_provider::handle(action, &mut app, session, store, runtime, &agent, term).await?;
                        continue;
                    }
                    if app.workspace_picker.is_some(){
                        match app.handle_workspace_picker_key(key) {
                            WorkspacePickerAction::None=>{},
                            WorkspacePickerAction::Close=>app.workspace_picker=None,
                            WorkspacePickerAction::Select(id)=>{
                                app.workspace_picker=None;
                                app.pending_workspace_switch=Some(id);
                            },
                        }
                        continue;
                    }
                    if app.group_picker.is_some(){
                        let action=app.handle_group_picker_key(key);
                        apply_group_picker_action(&mut app,action,language);
                        continue;
                    }
                    if app.mcp_picker.is_some() {
                        let action = app.handle_mcp_picker_key(key);
                        apply_mcp_picker_action(&mut app, action, &mcp, runtime, language, session.id);
                        continue;
                    }
                    if app.session_picker.is_some(){
                        match app.handle_session_picker_key(key) {
                            SessionPickerAction::None=>{},
                            SessionPickerAction::Close=>app.session_picker=None,
                            SessionPickerAction::Switch(target)=>{
                                app.pending_session_switch=Some(target);
                                app.session_picker=None;
                            },
                            SessionPickerAction::Refresh=>refresh_session_picker(&mut app,runtime,session).await,
                        }
                        continue;
                    }
                    if app.rewind_picker.is_some(){
                        match app.handle_rewind_picker_key(key) {
                            RewindPickerAction::None=>{},
                            RewindPickerAction::Close=>app.rewind_picker=None,
                            RewindPickerAction::Rewind{step,through_turn_id,restore_workspace}=>{
                                app.rewind_picker=None;
                                match crate::daemon::rewind_remote_session(&runtime.home,session.id,through_turn_id,restore_workspace).await {
                                    Ok(result)=>{
                                        // Runtime 已经把会话截断落盘；本地这份是旧的，整份重读再重画。
                                        match store.load_baselined(session.id) {
                                            Ok(loaded)=>{*session=loaded;app.load_session(session);refresh_session_lineage(&mut app,session,store);},
                                            Err(error)=>app.notice=Some(format!("{}: {error}",language.text("重新读取会话失败","Reload Session failed","セッションの再読込に失敗"))),
                                        }
                                        app.append_transcript(rewind_summary(&result,step,language));
                                    },
                                    Err(error)=>app.notice=Some(format!("{}: {error}",language.text("回退失败","Rewind failed","巻き戻しに失敗"))),
                                }
                            },
                        }
                        continue;
                    }
                    if app.palette.is_some(){app.handle_palette_key(key,&runtime.background_tasks);continue;}
                    if app.search.is_some(){app.handle_search_key(key);continue;}
                    if app.handle_help_key(key) {continue;}
                    if key.code == KeyCode::F(2) {
                        app.toggle_composer_expanded();
                        continue;
                    }
                    if key.modifiers.contains(KeyModifiers::CONTROL)&&key.code==KeyCode::Char('p'){
                        app.open_palette(&runtime.skills,store,session);
                        continue;
                    }
                    if key.modifiers.contains(KeyModifiers::CONTROL)&&key.code==KeyCode::Char('r'){
                        if app.running {
                            app.notice=Some(language.text(
                                "当前会话正在运行，结束后才能切换历史会话",
                                "Wait for the current turn to finish before switching Sessions",
                                "現在のターンが完了してから履歴セッションを切り替えてください"
                            ).to_owned());
                        } else {
                            app.open_session_picker(session.id,SessionPickerRequest::default());
                            refresh_session_picker(&mut app,runtime,session).await;
                        }
                        continue;
                    }
                    if key.modifiers.contains(KeyModifiers::CONTROL)&&key.code==KeyCode::Char('f'){
                        app.search=Some(SearchState::default());
                        continue;
                    }
                    if key.modifiers.contains(KeyModifiers::CONTROL)&&key.code==KeyCode::Char('b'){
                        if app.sidebar_wide {
                            app.sidebar_visible = !app.sidebar_visible;
                            if !app.sidebar_visible {app.focus=FocusPane::Prompt;}
                        } else if app.focus==FocusPane::Sidebar {
                            app.focus=FocusPane::Prompt;
                        } else {
                            app.sidebar_visible=true;
                            app.focus=FocusPane::Sidebar;
                        }
                        continue;
                    }
                    if key.modifiers.contains(KeyModifiers::CONTROL)&&key.code==KeyCode::Char('w'){
                        app.sidebar_visible=true;
                        app.cycle_focus();
                        continue;
                    }
                    if app.focus==FocusPane::Chat {
                        match key.code {
                            KeyCode::Esc=>app.focus=FocusPane::Prompt,
                            KeyCode::Up=>app.scroll_up(1),
                            KeyCode::Down=>app.scroll_down(1),
                            KeyCode::Home=>app.scroll_to_top(),
                            KeyCode::End=>app.scroll_to_bottom(),
                            _=>{}
                        }
                        continue;
                    }
                    if app.focus==FocusPane::Activity {
                        match key.code {
                            KeyCode::Esc=>app.focus=FocusPane::Prompt,
                            KeyCode::Enter|KeyCode::Char(' ')=>app.tools_expanded = !app.tools_expanded,
                            KeyCode::Char('o') if key.modifiers.contains(KeyModifiers::CONTROL)=>app.tools_expanded = !app.tools_expanded,
                            _=>{}
                        }
                        continue;
                    }
                    if app.focus==FocusPane::Sidebar {
                        match key.code {
                            KeyCode::Esc=>app.focus=FocusPane::Prompt,
                            KeyCode::Up if app.sidebar_selected==1&&app.sidebar_expanded[1]=>app.attention_move(-1),
                            KeyCode::Down if app.sidebar_selected==1&&app.sidebar_expanded[1]=>app.attention_move(1),
                            KeyCode::Up if app.sidebar_selected==2&&app.sidebar_expanded[2]=>app.runtime_agent_move(-1),
                            KeyCode::Down if app.sidebar_selected==2&&app.sidebar_expanded[2]=>app.runtime_agent_move(1),
                            KeyCode::Up=>app.sidebar_move(-1),
                            KeyCode::Down=>app.sidebar_move(1),
                            KeyCode::Tab if key.modifiers.contains(KeyModifiers::SHIFT)=>app.sidebar_move(-1),
                            KeyCode::Tab=>app.sidebar_move(1),
                            KeyCode::Enter=>{
                                if let Some(gate)=app.selected_remote_gate(){
                                    open_remote_gate(&mut app,gate,runtime.home.clone(),runtime.tx.clone());
                                }else if app.sidebar_selected==2 {
                                    if let Some(agent)=app.selected_runtime_agent(){
                                        match crate::daemon::remote_agent_detail(&runtime.home,agent.id).await {
                                            Ok(detail)=>app.agent_detail=Some(detail),
                                            Err(error)=>app.notice=Some(format!("{}: {error}",language.text("加载 Agent 详情失败","Failed to load Agent details","Agent 詳細の読み込みに失敗"))),
                                        }
                                        app.agent_detail_scroll=0;
                                    }
                                }else{
                                    app.sidebar_activate(&runtime.background_tasks);
                                    // 打开的是 Runtime 任务详情时，把「哪条命令、为什么挂」一并取回来。
                                    load_attention_diagnostics(&mut app,runtime);
                                }
                            },
                            KeyCode::Char(' ')=>app.sidebar_toggle(),
                            KeyCode::Char('n')|KeyCode::Char('N') if app.sidebar_selected==2=>app.prefill_new_agent(),
                            KeyCode::Char('k')|KeyCode::Char('K') if app.sidebar_selected==1=>{
                                if let Some(id)=app.selected_runtime_task_id(){
                                    match crate::daemon::cancel_remote_task(&runtime.home,id).await {
                                        Ok(())=>app.notice=Some(language.text("已请求停止 Runtime 任务","Runtime task stop requested","Runtime タスクの停止を要求しました").to_owned()),
                                        Err(error)=>app.notice=Some(format!("{}: {error}",language.text("停止失败","Stop failed","停止に失敗"))),
                                    }
                                }else{app.attention_stop(&runtime.background_tasks);}
                            },
                            KeyCode::Char('r')|KeyCode::Char('R') if app.sidebar_selected==1=>{
                                if app.attention_retry(&runtime.background_tasks){
                                    session.attention_read=app.attention_read.clone();
                                    store.save(session)?;
                                }
                            },
                            KeyCode::Char('k')|KeyCode::Char('K') if app.sidebar_selected==2=>{
                                if let Some(agent)=app.selected_runtime_agent(){
                                    match crate::daemon::stop_remote_agent(&runtime.home,agent.id).await {
                                        Ok(())=>app.notice=Some(language.text("已请求停止子 Agent","Child Agent stop requested","子 Agent の停止を要求しました").to_owned()),
                                        Err(error)=>app.notice=Some(format!("{}: {error}",language.text("停止失败","Stop failed","停止に失敗"))),
                                    }
                                }
                            },
                            KeyCode::Char('r')|KeyCode::Char('R') if app.sidebar_selected==2=>{
                                if let Some(agent)=app.selected_runtime_agent(){
                                    match crate::daemon::retry_remote_agent(&runtime.home,agent.id).await {
                                        Ok(())=>app.notice=Some(language.text("已请求重试子 Agent","Child Agent retry requested","子 Agent の再試行を要求しました").to_owned()),
                                        Err(error)=>app.notice=Some(format!("{}: {error}",language.text("重试失败","Retry failed","再試行に失敗"))),
                                    }
                                }
                            },
                            KeyCode::Char('m')|KeyCode::Char('M') if app.sidebar_selected==1=>{
                                if app.attention_mark_read(){
                                    session.attention_read=app.attention_read.clone();
                                    store.save(session)?;
                                }
                            },
                            _=>{}
                        }
                        continue;
                    }
                    // Shift+Tab 只在「严格 → 智能 → 工作区可写」间循环；完全访问必须走
                    // /permissions 的确认页。
                    if key.code==KeyCode::BackTab||(key.code==KeyCode::Tab&&key.modifiers.contains(KeyModifiers::SHIFT)) {
                        let next=app.approval_mode.next_in_cycle();
                        match permission_commands::apply(next,&mut app,session,runtime,&agent).await {
                            Ok(_)=>app.notice=Some(format!("{}：{} · Shift+Tab",language.text("审批模式","Approval mode","承認モード"),permission_commands::label(next,language))),
                            Err(error)=>app.notice=Some(format!("{}: {error:#}",language.text("切换审批模式失败","Approval mode switch failed","承認モードの切替に失敗"))),
                        }
                        continue;
                    }
                    if app.handle_prompt_history_key(key, &session.messages) { continue; }
                    // 空输入框里的灰字预测：Tab 采用（只填入不发送），Esc 放弃。
                    // 命令 / 技能候选层的 Tab 与这里互不相干——那两层只在输入框非空时存在。
                    if key.code==KeyCode::Tab&&key.modifiers.is_empty()&&app.accept_input_suggestion() { continue; }
                    if key.code==KeyCode::Esc&&app.dismiss_input_suggestion() { continue; }
                    if let Some(action) = prompt_line_navigation_for_key(key) {
                        match action {
                            PromptLineNavigation::Start => app.edit_input(|input| input.home()),
                            PromptLineNavigation::End => app.edit_input(|input| input.end()),
                        }
                        continue;
                    }
                    if key.code==KeyCode::Enter && credential_ui::is_command(app.input.text()) {
                        credentials.open(&mut app);
                        continue;
                    }
                    if app.handle_command_key(key) || app.handle_skill_key(key, &runtime.skills) || app.handle_reference_key(key) { continue; }
                    if is_clipboard_image_paste_key(key) {
                        app.paste_clipboard_image();
                        continue;
                    }
                    match key.code {
                        KeyCode::PageUp=>app.scroll_up(app.viewport_height.saturating_sub(1).max(1)),KeyCode::PageDown=>app.scroll_down(app.viewport_height.saturating_sub(1).max(1)),
                        KeyCode::Up if key.modifiers.contains(KeyModifiers::ALT)=>app.scroll_up(1),KeyCode::Down if key.modifiers.contains(KeyModifiers::ALT)=>app.scroll_down(1),
                        KeyCode::Home if key.modifiers.contains(KeyModifiers::CONTROL)=>app.scroll_to_top(),KeyCode::End if key.modifiers.contains(KeyModifiers::CONTROL)=>app.scroll_to_bottom(),
                        KeyCode::Char('o') if key.modifiers.contains(KeyModifiers::CONTROL)=>app.tools_expanded = !app.tools_expanded,
                        KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL)=>app.stash_input_for_queue(),
                        KeyCode::Char('d') if key.modifiers.contains(KeyModifiers::CONTROL)=>app.delete_selected_attachment(),
                        KeyCode::Enter if key.modifiers.intersects(KeyModifiers::SHIFT|KeyModifiers::ALT)=>app.input.insert("\n"),
                        KeyCode::Enter if is_queue_for_later_key(key)&&(!app.input.is_empty()||!app.attachments.is_empty())=>{
                            // 先入队、以后再发：走服务端队列并暂缓。本地队列不行——
                            // 空闲时 queued_prompt_ready 会立刻把它发出去。
                            if let Err(error) = runtime_queue::submit_input(&mut app,session,runtime,store,true,term).await {
                                app.notice = Some(format!("{}: {error}", language.text("入队失败，输入与附件已保留", "Could not queue; input and attachments retained", "キューへの追加に失敗。入力と添付を保持しました")));
                            }
                        },
                        KeyCode::Char('j') if key.modifiers.contains(KeyModifiers::CONTROL)=>app.input.insert("\n"),
                        KeyCode::Char('g') | KeyCode::Char('e') if key.modifiers.contains(KeyModifiers::CONTROL)=>app.pending_external_editor=true,
                        KeyCode::Enter if !app.input.is_empty()||!app.attachments.is_empty()=>{
                            if app.approval.is_some() && !app.input.text().trim_start().starts_with('/') {
                                approval_intent::submit(&mut app, session.id, &agent, &runtime.tx);
                                continue;
                            }
                            if app.input.text().trim()=="/peers" || app.input.text().trim().starts_with("/peers ") {
                                let command=app.input.take();
                                if let Err(error)=peer_commands::handle(&command,&mut app,session,store,runtime).await {
                                    app.input.insert(&command);
                                    app.notice=Some(format!("{}: {error}",language.text("协作操作失败，输入已保留","Coordination failed; input retained","連携操作に失敗しました。入力は保持されています")));
                                }
                                continue;
                            }
                            if app.input.text().trim()=="/schedule" || app.input.text().trim().starts_with("/schedule ") {
                                let command=app.input.take();
                                let home=runtime.home.clone(); let tx=runtime.tx.clone();
                                tokio::spawn(async move {
                                    let result=match crate::schedule_cmd::slash(&command,&home).await {
                                        Ok(result)=>result,
                                        Err(error)=>format!("{}: {error:#}",language.text("定时任务操作失败","Schedule operation failed","定期タスク操作に失敗")),
                                    };
                                    let _=tx.send(UiMessage::RuntimeResult(result));
                                });
                                continue;
                            }
                            if app.input.text().trim()=="/attachments sent" {
                                app.input.take(); let home=runtime.home.clone(); let id=session.id; let tx=runtime.tx.clone();
                                tokio::task::spawn_blocking(move || {
                                    match SessionStore::new(&home).load(id) {
                                        Ok(saved) => {
                                            let items=saved.messages.into_iter().flat_map(|message| message.attachments.into_iter().map(|message| DraftAttachment { id: uuid::Uuid::new_v4(), message })).collect();
                                            let _=tx.send(UiMessage::SentAttachments { session_id: id, items });
                                        }
                                        Err(error) => { let _=tx.send(UiMessage::RuntimeNotice(format!("{}: {error}", language.text("读取已发送附件失败", "Could not read sent attachments", "送信済み添付を読み込めません")))); }
                                    }
                                });
                                continue;
                            }
                            if app.input.text().trim()=="/attachments" {
                                app.input.take(); app.open_attachments(attachment_panel::Target::Draft); continue;
                            }
                            if app.input.text().trim()=="/queue" {
                                app.take_submitted_input();
                                app.open_prompt_queue();
                                continue;
                            }
                            // 拿不到 Cmd 的终端用这条命令把当前输入先放进队列。
                            // 命令本身不占输入框，带的是上一次暂存的草稿。
                            if app.input.text().trim()=="/queue add" {
                                app.input.take();
                                if app.queue_draft.text().trim().is_empty() && app.queue_draft_attachments.is_empty() {
                                    app.notice = Some(language.text(
                                        "没有可入队的内容；先输入，再按 Ctrl+U 暂存，然后 /queue add",
                                        "Nothing to queue; type it, press Ctrl+U to set it aside, then /queue add",
                                        "追加するものがありません。入力して Ctrl+U で取っておき、/queue add を実行してください",
                                    ).to_owned());
                                    continue;
                                }
                                app.restore_queue_draft();
                                if let Err(error) = runtime_queue::submit_input(&mut app,session,runtime,store,true,term).await {
                                    app.notice = Some(format!("{}: {error}", language.text("入队失败，输入与附件已保留", "Could not queue; input and attachments retained", "キューへの追加に失敗。入力と添付を保持しました")));
                                }
                                continue;
                            }
                            if confirmation_example::try_submit(&mut app, &runtime.tx) {
                                continue;
                            }
                            // 压缩请求正在飞：插话进不了这次请求，改会话的命令也动不了正在
                            // 压缩的那一份。普通输入先排队并清空输入区；只读的本地命令照常执行。
                            if app.compression_in_progress() {
                                match busy_input(app.input.text()) {
                                    BusyInput::RunNow => {}
                                    BusyInput::Queue => {
                                        app.queue_submitted_prompt();
                                        app.hold_notice(
                                            app.notice.clone().unwrap_or_default(),
                                            Duration::from_secs(10),
                                        );
                                        continue;
                                    }
                                    BusyInput::Refuse => {
                                        let notice = language.text(
                                            "正在压缩上下文，该命令会改动会话或 Runtime，压缩结束后才能执行",
                                            "Context is compressing; that command changes Session or Runtime state and runs after compression finishes",
                                            "コンテキスト圧縮中です。このコマンドはセッション/Runtime を変更するため、完了後に実行されます",
                                        ).to_owned();
                                        app.hold_notice(notice, Duration::from_secs(10));
                                        continue;
                                    }
                                }
                            }
                            // 本轮在跑时不再把 Enter 整条封死：本地命令照常执行，
                            // 提示词排队，其余命令说清楚为什么现在不行。
                            if app.running {
                                match busy_input(app.input.text()) {
                                    BusyInput::RunNow=>{},
                                    BusyInput::Queue=>{
                                        if app.runtime_turn {
                                            if !command_catalog::is_command(app.input.text())
                                                && runtime_queue::retain_input_for_pending_gate(&mut app, &runtime.home, &runtime.tx) {
                                                continue;
                                            }
                                            if let Err(error) = runtime_queue::submit_input(&mut app,session,runtime,store,false,term).await {
                                                app.notice = Some(format!("{}: {error}", language.text("提交失败，输入与附件已保留", "Submission failed; input and attachments retained", "送信失敗。入力と添付を保持しました")));
                                            }
                                            continue;
                                        }
                                        app.queue_submitted_prompt();
                                        if let Some(text) = app.queued_prompts.back().map(|item| item.text.clone()) {
                                            app.note_prompt_submitted(&text);
                                        }
                                        continue;
                                    },
                                    BusyInput::Refuse=>{
                                        app.hold_notice(language.text(
                                            "该命令会改动会话或 Runtime，本轮结束后才能执行；Esc 可立即中断",
                                            "That command changes Session or Runtime state; it runs after this turn. Esc interrupts now",
                                            "このコマンドはセッション/Runtime を変更するため、ターン終了後に実行されます。Esc で即中断",
                                        ).to_owned(), Duration::from_secs(10));
                                        continue;
                                    },
                                }
                            }
                            if child_session_commands::dispatch(&mut app, session, store, runtime).await { continue; }
                            let submitted_draft=runtime_ui::SubmissionDraft::capture(&app);
                            let previous_records=app.transcript.len();
                            let prompt=app.take_prompt_for_submission();
                            let submission_record=(app.transcript.len()>previous_records).then_some(previous_records);
                            // You 行与清空的输入框必须在任何慢操作前真正显示到终端。
                            if !narration::is_display_only_command(&prompt){
                                terminal_input.redraw(term, &mut app, &runtime.skills, session)?;
                            }
                            if extension_commands::matches(&prompt) {
                                let home = runtime.home.clone();
                                let tx = runtime.tx.clone();
                                let session_id = session.id;
                                let locale = language.text("zh-CN", "en", "ja");
                                app.append_transcript(format!("System: {}", language.text("插件命令已提交", "Plugin command submitted", "プラグインコマンドを送信しました")));
                                tokio::spawn(async move {
                                    let message = match extension_commands::execute(&home, &prompt, locale).await {
                                        Ok(message) => message,
                                        Err(error) => format!("Error: {error:#}"),
                                    };
                                    let _ = tx.send(UiMessage::ExtensionCommandResult { session_id, message });
                                });
                                continue;
                            }
                            if let Some(reasoning_command) = reasoning_commands::parse(&prompt) {
                                match reasoning_command {
                                    reasoning_commands::ReasoningCommand::Picker => {
                                        reasoning_picker::open(&mut app, runtime);
                                    }
                                    reasoning_commands::ReasoningCommand::Show => {
                                        match reasoning_commands::show(&mut app, session, runtime, &agent).await {
                                            Ok(message) => app.append_transcript(format!("System: {message}")),
                                            Err(error) => app.append_transcript(format!(
                                                "Error: {}: {error:#}",
                                                language.text("读取思考等级失败", "Read reasoning level failed", "思考レベルの取得に失敗")
                                            )),
                                        }
                                    }
                                    reasoning_commands::ReasoningCommand::Default => {
                                        let result = reasoning_commands::set(None, &mut app, session, store, runtime, &agent).await;
                                        reasoning_commands::record_outcome(&mut app, result, language.text("恢复默认思考等级失败", "Restore default reasoning level failed", "既定の思考レベルへの復帰に失敗"));
                                    }
                                    reasoning_commands::ReasoningCommand::Set(level) => {
                                        let result = reasoning_commands::set(Some(level), &mut app, session, store, runtime, &agent).await;
                                        reasoning_commands::record_outcome(&mut app, result, language.text("切换思考等级失败", "Set reasoning level failed", "思考レベルの設定に失敗"));
                                    }
                                    reasoning_commands::ReasoningCommand::Usage => app.append_transcript(
                                        language.text(
                                            "用法：/reasoning [show|等级|set 等级|default|auto|reset]；选择与子命令同名的等级时使用 set",
                                            "Usage: /reasoning [show|level|set level|default|auto|reset]; use set for levels named like subcommands",
                                            "使用法: /reasoning [show|レベル|set レベル|default|auto|reset]。サブコマンドと同名のレベルには set を使用",
                                        ).to_owned(),
                                    ),
                                }
                                continue;
                            }
                            if let Some(model_command)=model_commands::parse(&prompt) {
                                match model_command {
                                    ModelCommand::List=>{
                                        let current=session.model.clone().unwrap_or_else(||runtime.provider_config.model.clone());
                                        request_model_list(&mut app,runtime,current);
                                    },
                                    ModelCommand::Switch(model)=>model_provider::handle(ModelPickerAction::Select(model), &mut app, session, store, runtime, &agent, term).await?,
                                }
                                continue;
                            }
                            if let Some(command)=permission_commands::parse(&prompt) {
                                match command {
                                    PermissionCommand::Open=>app.open_permission_picker(false),
                                    PermissionCommand::Revoke=>match permission_commands::revoke(&app,session,runtime,&agent).await {
                                        Ok(())=>app.append_transcript(language.text("本会话的任务级授权已撤销，审批档位和永久规则保持不变。","Task grants cleared for this session. Approval mode and saved rules are unchanged.","このセッションの一時許可を解除しました。承認モードと保存済みルールは変わりません。").to_owned()),
                                        Err(error)=>app.append_transcript(format!("{} {error:#}",language.text("本地授权已撤销，Runtime 撤销失败。","Local task grants cleared. Runtime revocation failed.","ローカルの一時許可を解除しました。Runtime での解除に失敗しました。"))),
                                    },
                                    PermissionCommand::Switch(willdeep_core::ApprovalMode::FullAccess)=>app.open_permission_picker(true),
                                    PermissionCommand::Switch(mode)=>match permission_commands::apply(mode,&mut app,session,runtime,&agent).await {
                                        Ok(message)=>app.append_transcript(message),
                                        Err(error)=>app.append_transcript(format!("Error: {}: {error:#}",language.text("切换审批模式失败","Approval mode switch failed","承認モードの切替に失敗"))),
                                    },
                                    PermissionCommand::SaveDefault(mode)=>match permission_commands::save_default(mode,runtime) {
                                        Ok(path)=>app.append_transcript(format!("System: {}：{} · {path}",language.text("默认审批模式已写入配置，下次启动生效","Default approval mode saved; applies on next start","既定の承認モードを保存しました（次回起動から有効）"),permission_commands::label(mode,language))),
                                        Err(error)=>app.append_transcript(format!("Error: {}: {error:#}",language.text("写入默认审批模式失败","Save default approval mode failed","既定の承認モードの保存に失敗"))),
                                    },
                                    PermissionCommand::Usage=>app.append_transcript(permission_commands::usage(language)),
                                }
                                continue;
                            }
                            if app.handle_mobile_command(&prompt,&runtime.home,&runtime.tx){continue;}
                            if app.handle_federation_command(&prompt,&runtime.home,runtime.runtime_submit.config.as_deref(),&runtime.tx){continue;}
                            match workflow_ui::handle_command(&prompt,&mut app,session,store,&agent,runtime) {
                                Ok(true)=>continue,
                                Ok(false)=>{},
                                Err(error)=>{app.append_transcript(format!("Error: {}: {error}",language.text("工作流操作失败","Workflow action failed","ワークフロー操作に失敗しました")));continue;},
                            }
                            match handle_agent_command(&prompt,&mut app,runtime,session.id).await {
                                Ok(true)=>continue,
                                Ok(false)=>{},
                                Err(error)=>{app.append_transcript(format!("Error: {}: {error}",language.text("Agent 操作失败","Agent action failed","Agent 操作に失敗しました")));continue;},
                            }
                            // `/groups` 开本机群列表面板，与 `/history` 同一套交互，但进入时允许跨工作区。
                            if prompt.trim()=="/groups" {
                                app.open_group_picker(group_picker_ui::group_picker_rows(&runtime.home),session.id);
                                continue;
                            }
                            // `/history` 与 `/session search` 都开面板，必须排在 handle_session_command 前面。
                            match parse_session_picker_command(&prompt) {
                                // 这条分支本身就要求 !app.running；真正的运行中保护在切换那一步。
                                Ok(Some(request))=>{
                                    app.open_session_picker(session.id,request);
                                    refresh_session_picker(&mut app,runtime,session).await;
                                    continue;
                                },
                                Ok(None)=>{},
                                Err(error)=>{app.append_transcript(format!("Error: {}: {error}",language.text("打开历史会话面板失败","Open Session history panel failed","履歴セッションパネルを開けませんでした")));continue;},
                            }
                            match handle_new_session_command(&prompt,&mut app,session,store,runtime).await {
                                Ok(true)=>continue,
                                Ok(false)=>{},
                                Err(error)=>{app.append_transcript(format!("Error: {}: {error}",language.text("开始新会话失败","Start new Session failed","新しいセッションの開始に失敗しました")));continue;},
                            }
                            // `/session retitle` 要 agent 与 UI 通道，落在这里而不是
                            // handle_session_command 里——摘要是网络往返，必须扔进后台任务。
                            if prompt.trim()=="/session retitle" {
                                if session.title_source==willdeep_core::TitleSource::User {
                                    app.append_transcript(format!("System: {}",language.text("这条会话的标题是你自己起的；先 /session rename 交回控制权再重算","This Session's title was set by you; hand it back with /session rename before recomputing","このセッション名はあなたが付けたものです。再計算する前に /session rename で戻してください")));
                                } else {
                                    dispatch_retitle(session,&agent,&runtime.tx,true);
                                    app.append_transcript(format!("System: {}",language.text("正在整理会话标题…","Retitling the Session…","セッション名を整理しています…")));
                                }
                                continue;
                            }
                            match handle_session_command(&prompt,&mut app,session,store,runtime).await {
                                Ok(true)=>continue,
                                Ok(false)=>{},
                                Err(error)=>{app.append_transcript(format!("Error: {}: {error}",language.text("会话操作失败","Session action failed","セッション操作に失敗しました")));continue;},
                            }
                            let previous_workspace=runtime.runtime_submit.workspace.clone();
                            match handle_workspace_command(&prompt,&mut app,session,store,runtime).await {
                                Ok(true)=>{
                                    if runtime.runtime_submit.workspace!=previous_workspace {
                                        _runtime_event_follower=crate::daemon::start_runtime_event_follower(
                                            runtime.home.clone(),
                                            app.runtime_event_cursor,
                                            runtime.runtime_submit.workspace.clone(),
                                            runtime_event_rx.reconnect(),
                                        );
                                    }
                                    continue;
                                },
                                Ok(false)=>{},
                                Err(error)=>{app.append_transcript(format!("Error: {}: {error}",language.text("工作区操作失败","Workspace action failed","ワークスペース操作に失敗しました")));continue;},
                            }
                            if prompt.trim()=="/routing" {
                                let config_path=runtime.runtime_submit.config.clone().map(Ok).unwrap_or_else(crate::config::default_config_path);
                                match config_path.and_then(|path|crate::model_routing::load(&path,runtime.runtime_submit.profile.as_deref())) {
                                    Ok(settings)=>app.open_routing_settings(settings),
                                    Err(error)=>app.append_transcript(format!("Error: {}: {error}",language.text("读取模型路由设置失败","Load model routing settings failed","モデルルーティング設定の読込に失敗"))),
                                }
                                continue;
                            }
                            if prompt.trim()=="/compress" {
                                if let Err(error)=dispatch_compress(&mut app,session,store,&agent,&runtime.tx,runtime.runtime_submit.config.as_deref(),&runtime.provider_config) {
                                    app.append_transcript(format!("Error: {}: {error:#}",language.text("无法开始上下文压缩","Could not start context compression","コンテキスト圧縮を開始できません")));
                                }
                                continue;
                            }
                            if context_commands::matches(&prompt) {
                                context_commands::run(
                                    &mut app,
                                    agent.as_ref(),
                                    &session.messages,
                                    language,
                                );
                                continue;
                            }
                            if prompt.split_whitespace().next() == Some("/map") {
                                let query = prompt.trim_start()["/map".len()..].trim().to_owned();
                                if query.is_empty() {
                                    app.append_transcript(command_catalog::invalid_command_arguments(language, &prompt));
                                    continue;
                                }
                                let workspace = session.workspace.clone();
                                let session_id = session.id;
                                let tx = runtime.tx.clone();
                                tokio::spawn(async move {
                                    let message = crate::map_cmd::interactive(&workspace, &query, language).await;
                                    let _ = tx.send(UiMessage::ExtensionCommandResult { session_id, message });
                                });
                                continue;
                            }
                            if let Some(parsed)=mcp_commands::parse(&prompt) {
                                match parsed {
                                    Ok(mcp_commands::McpCommand::Open)=>mcp_commands::open(&mut app,&runtime.home,runtime.runtime_submit.config.as_deref(),language),
                                    Ok(mcp_commands::McpCommand::Reload)=>mcp_commands::reload(&mut app,mcp.clone(),runtime.home.clone(),runtime.runtime_submit.config.clone(),language,runtime.tx.clone(),session.id),
                                    Ok(mcp_commands::McpCommand::Oauth(name))=>mcp_commands::authorize(&mut app,mcp.clone(),name,runtime.home.clone(),runtime.runtime_submit.config.clone(),language,runtime.tx.clone(),session.id),
                                    Err(usage)=>app.append_transcript(format!("Error: {usage}")),
                                }
                                continue;
                            }
                            if let Some(parsed)=daemon_commands::parse(&prompt) {
                                match parsed {
                                    Ok(command)=>{
                                        app.append_transcript(format!("System: {} · {}",language.text("Runtime 操作已提交","Runtime action submitted","Runtime 操作を送信しました"),prompt.trim()));
                                        daemon_commands::dispatch(command,runtime.home.clone(),language,runtime.tx.clone());
                                    },
                                    Err(usage)=>app.append_transcript(format!("Error: {usage}")),
                                }
                                continue;
                            }
                            match webapp_commands::handle_webapp_command(&prompt,&runtime.home,&runtime.runtime_submit.workspace,runtime.runtime_submit.config.as_deref(),runtime.runtime_submit.profile.as_deref(),language).await {
                                Ok(Some(message))=>{app.append_transcript(message);continue;},
                                Ok(None)=>{},
                                Err(error)=>{app.append_transcript(format!("Error: {}: {error}",language.text("启动 Web App 失败","Start Web App failed","Web App の起動に失敗しました")));continue;},
                            }
                            if prompt.trim()=="/diff" {
                                match load_diff_review_state(&runtime.home,&session.workspace).await {
                                    Ok(review)=>app.diff_review=Some(review),
                                    Err(error)=>app.append_transcript(format!("Error: {}: {error}",language.text("打开 Diff Review 失败","Open Diff Review failed","Diff Review を開けませんでした"))),
                                }
                                continue;
                            }
                            if prompt.trim()=="/rewind" {
                                match crate::daemon::remote_rewind_points(&runtime.home,session.id).await {
                                    Ok(points) if points.is_empty()=>app.append_transcript(format!("System: {}",language.text("没有可回退的步骤：只有 Runtime 跑完的轮次才能回，最后一步不算","Nothing to rewind to: only completed Runtime turns count, and the last one is where you already are","戻せるステップがありません：Runtime が完了したターンのみ対象で、最後のステップは現在地です"))),
                                    Ok(points)=>app.open_rewind_picker(points),
                                    Err(error)=>app.append_transcript(format!("Error: {}: {error}",language.text("读取可回退步骤失败","Load rewind steps failed","戻せるステップの取得に失敗"))),
                                }
                                continue;
                            }
                            if let PromptExecution::Local(local_prompt)=prompt_execution(&prompt) {
                                if local_prompt.is_empty(){app.append_transcript(format!("System: {}",language.text("用法：/local <任务>","Usage: /local <task>","使用法: /local <タスク>")));continue;}
                                if session.workspace.canonicalize()?!=runtime.local_workspace.canonicalize()?{app.append_transcript(format!("System: {}",language.text("切换工作区后 /local 已禁用；请使用 Runtime，或从目标目录重新启动 TUI","/local is disabled after switching Workspace; use Runtime or restart the TUI from the target directory","ワークスペース切替後は /local を使用できません。Runtime を使うか対象ディレクトリから TUI を再起動してください")));continue;}
                                if let Err(error) = crate::daemon::validate_local_project_root(&runtime.home, &session.workspace) {
                                    submitted_draft.restore(&mut app);
                                    app.append_transcript(format!("Error: {}: {error}", language.text("无法打开工作目录", "Cannot open the working folder", "作業フォルダーを開けません")));
                                    continue;
                                }
                                dispatch_prompt(&mut app,session,store,runtime,&agent,&runtime.tx,local_prompt)?;
                                continue;
                            }
                            let runtime_alias=prompt.trim()=="/runtime"||prompt.trim().starts_with("/runtime ");
                            if !runtime_alias {
                                let previous_goal=app.goal.clone();
                                let previous_style=app.response_style;
                                if app.handle_slash_command(&prompt,&runtime.skills){
                                    if app.goal!=previous_goal{session.goal=app.goal.clone();}
                                    if app.response_style!=previous_style{session.response_style=app.response_style;}
                                    if app.goal!=previous_goal||app.response_style!=previous_style{store.save(session)?;}
                                    if app.quit_requested{break;}
                                    // /goal <目标> 同时是执行请求。此前只保存开关就返回，
                                    // 界面立刻显示「轮到你」，必须再发一句「继续」才会开工。
                                    if let Some(goal)=runtime_ui::goal_command_to_start(&prompt) {
                                        match runtime_ui::submit_turn(&mut app,session,store,runtime,goal.to_owned(),submission_record).await {
                                            Ok(())=>{},
                                            Err(error)=>{submitted_draft.restore(&mut app);app.append_transcript(format!("Error: {}: {}",language.text("提交 Runtime 轮次失败","Submit Runtime turn failed","Runtime ターンの送信に失敗"),runtime_ui::submission_error(&app,&error)));},
                                        }
                                    }
                                    continue;
                                }
                            }
                            // 已知命令即使参数没匹配上专用处理器，也不能被当作提示词发送。
                            if !runtime_alias && command_catalog::is_command(&prompt) {
                                app.append_transcript(command_catalog::invalid_command_arguments(language, &prompt));
                                continue;
                            }
                            let PromptExecution::Runtime(remote_prompt)=prompt_execution(&prompt) else {unreachable!("local prompts were handled above")};
                            match runtime_ui::submit_turn(&mut app,session,store,runtime,remote_prompt,submission_record).await {
                                Ok(())=>{},
                                Err(error)=>{submitted_draft.restore(&mut app);app.append_transcript(format!("Error: {}: {}",language.text("提交 Runtime 轮次失败","Submit Runtime turn failed","Runtime ターンの送信に失敗"),runtime_ui::submission_error(&app,&error)));},
                            }
                        }
                        // 走到这里说明没有任何弹层、焦点在输入框：Esc 就是「停下当前这轮」。
                        // 连续两次按下可避免生成时误触中断。
                        KeyCode::Esc if app.running=>{
                            let now = Instant::now();
                            if interrupt_esc_deadline.is_some_and(|deadline| now <= deadline) {
                                interrupt_esc_deadline = None;
                                match interrupt_turn(&mut app,session,runtime,&agent).await {
                                    Ok(message)=>app.notice=Some(message),
                                    Err(error)=>app.notice=Some(format!("{}: {error}",language.text("中断失败","Interrupt failed","中断に失敗"))),
                                }
                            } else {
                                interrupt_esc_deadline = Some(now + Duration::from_millis(800));
                                app.notice=Some(language.text("再按一次 Esc 可中断当前输出","Press Esc again within 800 ms to interrupt the current response","800 ミリ秒以内に Esc をもう一度押すと応答を中断します").to_owned());
                            }
                        },
                        KeyCode::Left=>app.edit_input(|input| input.left()),KeyCode::Right=>app.edit_input(|input| input.right()),
                        KeyCode::Up=>{let width=app.prompt_rect.width.saturating_sub(2).max(1) as usize;app.edit_input(|input| input.up_visual(width));},
                        KeyCode::Down=>{let width=app.prompt_rect.width.saturating_sub(2).max(1) as usize;app.edit_input(|input| input.down_visual(width));},
                        KeyCode::Home=>app.edit_input(|input| input.home()),KeyCode::End=>app.edit_input(|input| input.end()),KeyCode::Backspace=>app.edit_input(|input| input.backspace()),KeyCode::Delete=>app.edit_input(|input| input.delete()),
                        KeyCode::Char(c) if !key.modifiers.intersects(KeyModifiers::CONTROL|KeyModifiers::SUPER)=>app.edit_input(|input| input.insert(&c.to_string())),_=>{}
                    }
                }
                Event::Resize(_, _) if app.native_selection_mode => app.exit_selection_mode(),
                _=>{}
            }},
            Some(message)=responsiveness::next_local(&mut runtime.rx, &mut deferred_ui)=>match message {
                #[cfg(unix)]
                UiMessage::Gallery(request)=>handle_gallery(&mut app, request, &mut io::stdout()),
                #[cfg(unix)]
                UiMessage::GalleryInputStopped(failure)=>{
                    if app.credentials.is_some() { break; }
                    let message = app.language.text(
                        "终端输入转发已停止。请退出并重新打开这个终端会话；已交给 Runtime 的任务仍在后台。",
                        "Terminal input forwarding stopped. Exit and reopen this terminal session; work already handed to the Runtime stays in the background.",
                        "端末入力の転送が停止しました。この端末セッションを開き直してください。Runtime に渡した作業はバックグラウンドに残ります。",
                    );
                    app.append_transcript(format!("Error: {message} [{}: {}]", failure.stage, failure.error));
                },
                UiMessage::Agent(AgentEvent::ProviderProgress(event))=>match event {
                    willdeep_core::provider::ProviderEvent::RetryStarted{attempt}=>{app.note_turn_phase(turn_status::TurnPhase::Retrying{attempt,delay:None});app.record_progress(format!("{} · {attempt}",language.text("正在重试","Retrying","再試行中")));},
                    willdeep_core::provider::ProviderEvent::TextDelta(text)=>app.stream_transient(StreamKind::Reply,&text),
                    willdeep_core::provider::ProviderEvent::ReasoningDelta(text)=>app.stream_transient(StreamKind::Reasoning,&text),
                    willdeep_core::provider::ProviderEvent::Usage(usage)=>{app.last_progress_at=Some(Instant::now());app.context_tokens=usage.input_tokens.unwrap_or(app.context_tokens);app.latest_usage=usage;},
                    willdeep_core::provider::ProviderEvent::RetryWait{attempt,delay}=>{app.note_turn_phase(turn_status::TurnPhase::Retrying{attempt,delay:Some(delay)});app.record_progress(format!("{} · {attempt} · {}s",language.text("等待后重试","Waiting before provider retry","再試行を待機中"),delay.as_secs_f64()));},
                },
                UiMessage::Agent(AgentEvent::BackgroundWait { waiting })=>{app.set_background_wait(waiting);},
                UiMessage::Agent(AgentEvent::RunScoped { .. })=>{},
                UiMessage::Agent(AgentEvent::AssistantText{text:v,model})=>{app.reply_model.clone_from(&model);app.note_narration(&v)},
                UiMessage::Agent(AgentEvent::RouteDecided{tier,profile,confidence,auto_dispatched,model,..})=>app.record_progress(format!("{} {} · {}{} · {confidence}%{}",language.text("模型路由","Model route","モデルルート"),tier.as_str(),profile.as_deref().unwrap_or("root"),model.map(|model|format!(" · {model}")).unwrap_or_default(),if auto_dispatched{language.text(" · 已自动下发"," · auto-dispatched"," · 自動ディスパッチ済み")}else{""})),
                UiMessage::Agent(AgentEvent::VerificationStateChanged{state})=>{let notice=verification_notice::format_verification_notice(&state,language);app.record_progress(notice.clone());app.notice=Some(notice);},
                UiMessage::Agent(AgentEvent::ModelFallback{purpose,used,reason,..})=>app.record_progress(format!("{} · {purpose} → {} · {reason}",language.text("模型已兜底","Model fallback","モデルをフォールバック"),used.as_deref().unwrap_or("-"))),
                UiMessage::Agent(AgentEvent::TurnStarted{turn})=>{app.note_model_step_started();app.record_progress(format!("{} {turn}",language.text("正在准备轮次","Preparing turn","ターンを準備中")));},
                UiMessage::Agent(AgentEvent::ModelRequestStarted)=>{app.note_turn_phase(turn_status::TurnPhase::WaitingModel);},
                UiMessage::Agent(AgentEvent::TurnPreempted{turn})=>{app.note_turn_phase(turn_status::TurnPhase::Preparing);app.record_progress(format!("{} {turn}",language.text("已被运行时事件打断 · 轮次","Preempted by a runtime event · turn","ランタイムイベントで中断 · ターン")));},
                UiMessage::Agent(AgentEvent::ToolRequested(v))=>{app.record_progress(format!("{} {}",language.text("正在使用","Using","使用中"),v.name));app.tools.requested(&v.name);if v.name=="ask_user" && let Some(ask_user)=willdeep_core::conversation::ask_user_request(&v.arguments){app.note_ask_user_requested(Some(&v.id),&ask_user);}else{app.note_tool_call_requested(Some(&v.id),&v.name,crate::tool_detail(&v.name,&v.arguments).as_deref(),willdeep_core::conversation::tool_expansion(&v.name,&v.arguments));}},
                UiMessage::WorkflowResult { session_id, operation, result } => {
                    if session_id == session.id { workflow_ui::receive(&mut app, &operation, result); }
                },
                UiMessage::Agent(AgentEvent::WorkflowUpdated(run))=>{
                    if run.parent_session_id == session.id { app.last_progress_at=Some(Instant::now());workflow_ui::update(&mut app.transcript, *run, false); app.refresh_transcript_height(); }
                },
                UiMessage::Agent(AgentEvent::PlanUpdated(plan))=>{
                    // 计划卡片是这一轮的第一份可见输出，压缩状态行到此为止。
                    app.last_progress_at=Some(Instant::now());
                    app.flush_held_narration();
                    app.dismiss_compression_notice();
                    app.dismiss_awaiting_reply();
                    append_plan_result(&mut app.transcript,&serde_json::to_string(&willdeep_core::planning::Receipt::new(plan,false))?);
                },
                UiMessage::Agent(AgentEvent::ToolCompleted{call,output,is_error})=>{
                    let is_error = is_error || willdeep_core::agent::command_failed(&call, &output);
                    if !is_error && call.name=="rename_instance" {app.load_assistant_name();}
                    if !is_error && call.name=="update_plan" {append_plan_result(&mut app.transcript, &output);}
                    if !is_error && call.name=="show_image" && let Some(images)=willdeep_core::tools::show_image::extract_delivered_images(&output, is_error) {app.deliver_result_images(images);}
                    if !is_error && call.name=="workflow_control" && let Ok(value)=serde_json::from_str::<serde_json::Value>(&output) && let Some(run)=value.get("workflow").and_then(|run|serde_json::from_value(run.clone()).ok()) {workflow_ui::update(&mut app.transcript,run,false);}
                    if !is_error && call.name=="run_command" && let Some(seconds)=willdeep_core::tools::command_wait::notice_wait_seconds(&output){app.note_delayed_command(seconds);}app.record_progress(format!("{} {}",if is_error{language.text("失败","Failed","失敗")}else{language.text("已完成","Finished","完了")},call.name));app.tools.completed(&call.name,is_error);if call.name=="ask_user" && let Some(ask_user)=willdeep_core::conversation::ask_user_completion(&call.arguments,&output,is_error){app.note_ask_user_completed(Some(&call.id),&ask_user);}else{app.note_tool_call_completed(Some(&call.id),&call.name,crate::tool_detail(&call.name,&call.arguments).as_deref(),willdeep_core::conversation::tool_expansion(&call.name,&call.arguments),is_error,tool_visuals::receipt(&call.name,&output,is_error).as_ref());}
                    if matches!(call.name.as_str(),"create_file"|"edit_file"|"file_changes"|"lsp"|"run_command"|"create_worktree"){app.workspace_git_pending=true;}},
                UiMessage::Agent(AgentEvent::Usage { usage: v, .. })=>{app.last_progress_at=Some(Instant::now());app.context_tokens=v.input_tokens.unwrap_or(app.context_tokens);app.record_turn_usage(&v);app.latest_usage=v;},
                UiMessage::Agent(AgentEvent::CompressionStarted{estimated_tokens})=>{app.context_tokens=estimated_tokens;app.record_progress(language.text("正在压缩上下文","Compressing context","コンテキストを圧縮中").to_owned());app.note_compression_started();},
                UiMessage::Agent(AgentEvent::CompressionCompleted{estimated_tokens,dropped_messages})=>{app.context_tokens=estimated_tokens;let compressed=language.text("上下文已压缩","Context compressed","コンテキストを圧縮しました");app.record_progress(if dropped_messages>0{language.pick(format!("{compressed} · 本轮请求丢弃 {dropped_messages} 条最旧消息（存档不受影响）"),format!("{compressed} · dropped {dropped_messages} oldest message(s) from this request (the archive is untouched)"),format!("{compressed} · 今回のリクエストから最も古い {dropped_messages} 件を破棄（アーカイブは無変更）"))}else{compressed.to_owned()});app.note_compression_completed();},
                UiMessage::Agent(AgentEvent::BackgroundShellStarted{id})=>app.record_progress(format!("{} {id}",language.text("后台命令已启动","Background command started","バックグラウンドコマンド開始"))),
                UiMessage::Agent(AgentEvent::BackgroundShellCompleted{id,status,..})=>app.record_progress(format!("{} {id} · {status:?}",language.text("后台命令已结束","Background command finished","バックグラウンドコマンド完了"))),
                UiMessage::Agent(AgentEvent::SubagentQueued{id,profile,..})=>app.record_worker_progress(format!("{} {} · {profile}",language.text("子 Agent 已排队","Subagent queued","サブエージェント待機中"),id.to_string().get(..8).unwrap_or("agent"))),
                UiMessage::Agent(AgentEvent::SubagentStarted{id,profile,background,..})=>app.record_worker_progress(format!("{} {} · {profile} · {}",language.text("子 Agent 已启动","Subagent started","サブエージェント開始"),id.to_string().get(..8).unwrap_or("agent"),if background{language.text("后台","background","バックグラウンド")}else{language.text("前台","foreground","フォアグラウンド")})),
                UiMessage::Agent(AgentEvent::SubagentCompleted{id,status,..})=>app.record_worker_progress(format!("{} {} · {status:?}",language.text("子 Agent 已结束","Subagent finished","サブエージェント完了"),id.to_string().get(..8).unwrap_or("agent"))),
                UiMessage::Agent(AgentEvent::SubagentTurnStarted{id,turn})=>app.record_worker_progress(format!("{} {} · {} {turn}",language.text("子 Agent","Subagent","サブエージェント"),id.to_string().get(..8).unwrap_or("agent"),language.text("轮次","turn","ターン"))),
                UiMessage::Agent(AgentEvent::SubagentToolRequested{id,name})=>app.record_worker_progress(format!("{} {} · {} {name}",language.text("子 Agent","Subagent","サブエージェント"),id.to_string().get(..8).unwrap_or("agent"),language.text("正在使用","using","使用中"))),
                UiMessage::Agent(AgentEvent::SubagentToolCompleted{id,name,is_error})=>app.record_worker_progress(format!("{} {} · {} {name}",language.text("子 Agent","Subagent","サブエージェント"),id.to_string().get(..8).unwrap_or("agent"),if is_error{language.text("失败","failed","失敗")}else{language.text("已完成","finished","完了")})),
                UiMessage::Agent(AgentEvent::SubagentUsage{..})=>{},
                UiMessage::Agent(AgentEvent::SubagentRetryStarted{id,attempt})=>app.record_progress(format!("{} {} · {} {attempt}",language.text("子 Agent","Subagent","サブエージェント"),&id.to_string()[..8],language.text("正在重试","Retrying","再試行中"))),
                UiMessage::Agent(AgentEvent::SubagentRetryWait{id,attempt,delay})=>app.record_progress(format!("{} {} · {} {attempt} · {}s",language.text("子 Agent","Subagent","サブエージェント"),id.to_string().get(..8).unwrap_or("agent"),language.text("等待重试","Waiting to retry","再試行を待機中"),delay.as_secs_f64())),
                UiMessage::Agent(AgentEvent::SubagentVerdict{id,verifier_passed,attempts,..})=>{if let Some(passed)=verifier_passed{app.record_progress(format!("{} {} · {} · {attempts} {}",language.text("子 Agent","Subagent","サブエージェント"),id.to_string().get(..8).unwrap_or("agent"),if passed{language.text("验证通过","verified","検証通過")}else{language.text("验证未通过","not verified","検証失敗")},language.text("次尝试","attempt(s)","回試行")));}},
                UiMessage::Agent(AgentEvent::GoalContinuationInjected{rung})=>app.record_progress(format!("{} · {rung:?}",language.text("目标未达成 · 继续推进","Goal not met · continuing","目標未達成 · 継続します"))),
                UiMessage::Agent(AgentEvent::GoalBudgetLimited{reason})=>app.record_progress(format!("{} · {reason:?}",language.text("目标预算耗尽 · 转入收尾","Goal budget exhausted · wrapping up","目標の予算を使い切りました · まとめに移ります"))),
                UiMessage::Approval(v,a,s,review,task)=>{let detail=v.clone();if app.enqueue_scoped_approval((v,a,s),approval_state::ApprovalHints{delayed:review,task}){runtime.notifier.attention_required(RuntimeStatus::WaitingApproval,"tool_approval",detail);execute!(term.backend_mut(),crossterm::style::Print("\x07"))?;}},
                UiMessage::ApprovalIntent(reply)=>approval_intent::receive(&mut app, session.id, reply),
                UiMessage::Question(request,sender)=>{let checked=vec![false;request.options.len()];let detail=request.question.clone();if app.enqueue_question(AskDialog{request,selected:0,checked,answer:PromptEditor::default(),sender}){runtime.notifier.attention_required(RuntimeStatus::WaitingAnswer,"ask_user",detail);execute!(term.backend_mut(),crossterm::style::Print("\x07"))?;}},
                UiMessage::Finished(Ok(mut outcome), ownership)=>{app.note_turn_outcome(turn_status::TurnOutcome::from_stop_reason(outcome.stop_reason));museterm.finished(session.id, if outcome.stop_reason.is_complete() { RuntimeStatus::Done } else { RuntimeStatus::Partial });crate::harness::present_partial_outcome(&mut outcome, language);runtime.notifier.task_stopped(&outcome);if let Some(text)=crate::harness::partial_outcome_status_text(outcome.stop_reason,outcome.turns,language){app.append_transcript(format!("System: {text}"));}app.note_reply(&outcome.final_text);if matches!(outcome.stop_reason,willdeep_core::AgentStopReason::GoalComplete){app.note_goal_completed();}app.append_turn_stats(Some(&outcome));persist_finished_outcome(session,store,outcome)?;drop(ownership);dispatch_retitle(session,&agent,&runtime.tx,false);requeue_undelivered_steering(&mut app,&agent);app.finish_turn();wake_for_kernel_events(&mut app,session,store,&agent,runtime)?;dispatch_input_suggestion(&app,session,&agent,&runtime.tx);},
                UiMessage::Finished(Err(e), ownership)=>{app.note_turn_outcome(turn_status::TurnOutcome::Failed);museterm.finished(session.id, RuntimeStatus::Failed);store.refresh_execution(session)?;drop(ownership);app.append_transcript(format!("Error: {e}"));requeue_undelivered_steering(&mut app,&agent);app.finish_turn();},
                UiMessage::Compressed(Ok(messages), ownership)=>{store.refresh_execution(session)?;let changed=session.replace_with_compressed_messages(messages);persist_turn_result(session,store)?;drop(ownership);app.note_turn_outcome(turn_status::TurnOutcome::Completed);app.append_transcript(format!("System: {}",if changed{language.text("上下文已压缩","Context compressed","コンテキストを圧縮しました")}else{language.text("上下文过短，无需压缩","Context is too short to compress","コンテキストが短いため圧縮は不要です")}));requeue_undelivered_steering(&mut app,&agent);app.finish_turn();},
                UiMessage::Compressed(Err(e), ownership)=>{store.refresh_execution(session)?;drop(ownership);app.note_turn_outcome(turn_status::TurnOutcome::Failed);app.append_transcript(format!("Error: {}: {e}",language.text("上下文压缩失败","Context compression failed","コンテキストの圧縮に失敗")));requeue_undelivered_steering(&mut app,&agent);app.finish_turn();},
                UiMessage::RuntimeNotice(notice)=>app.notice=Some(notice),
                UiMessage::SentAttachments { session_id, items }=>{if session.id==session_id { app.sent_attachments=items;app.open_attachments(attachment_panel::Target::Sent); }},
                UiMessage::MobileRelay(update)=>app.apply_mobile_relay(update),
                UiMessage::Federation(message)=>app.append_transcript(message),
                UiMessage::ExtensionCommandResult { session_id, message } => {
                    if session_id == session.id { app.append_transcript(message); }
                },
                UiMessage::RuntimeResult(message)=>{task_diagnostics::record_runtime_result(&mut app,message.clone());app.notice=Some(message);},
                UiMessage::AttentionDiagnosticsLoaded { item_id, text } => {
                    if app.attention_diagnostics_loading.as_deref() == Some(item_id.as_str()) {
                        app.attention_diagnostics_loading = None;
                    }
                    if app.attention_detail.as_ref().is_some_and(|item| item.id == item_id) {
                        app.attention_diagnostics = Some(AttentionDiagnostics { item_id, text });
                    }
                },
                UiMessage::ModelsLoaded { request_id, result } => model_provider::receive_models(&mut app, request_id, result),
                UiMessage::LocalProvidersDiscovered(result) => model_provider::receive_local(&mut app, runtime, result),
                UiMessage::MediaLoaded{target,result}=>app.media.finish_load(target,result),
                UiMessage::MediaResized(result)=>{
                    if let Some(error)=app.media.finish_resize(result){
                        app.notice=Some(format!("{}: {error}",language.text("图片协议已降级","Image protocol downgraded","画像プロトコルをフォールバックしました")));
                    }
                },
                UiMessage::WorkspaceGitLoaded{workspace,status,attention}=>{
                    let dirty = git_refresh.finish(&workspace);
                    if app.workspace.as_deref()==Some(workspace.as_path()){
                        app.workspace_git_pending |= dirty;
                        app.workspace_status=status;
                        app.workspace_attention=attention;
                    }
                },
                // 摘要失败是静默的：列表里还留着 L1 派生的标题，为一行装饰
                // 文字往聊天区塞报错不划算。改成功了才说一句。
                UiMessage::InputSuggested{suggestion,epoch}=>{app.feedback_session=Some(session.id);app.adopt_input_suggestion(suggestion,epoch);},
                UiMessage::Retitled{title,requested}=>{let had_title=title.is_some();if crate::titling::adopt_summarized_title(session,title){store.save(session)?;runtime.notifier.set_session(&session.id.to_string(),Some(session.title.as_str()));app.notice=Some(format!("{}: {}",language.text("会话标题已整理","Session retitled","セッション名を整理しました"),session.title));}else if requested{app.append_transcript(format!("System: {}",if had_title{language.text("标题没有变化","The title is unchanged","タイトルに変更はありません")}else{language.text("标题整理失败：标题模型没有给出可用结果，沿用当前标题","Retitle failed: the title model returned nothing usable; keeping the current title","タイトル整理に失敗しました：タイトルモデルから有効な結果が得られなかったため、現在の名前を維持します")}));}},
            },
            Ok(event)=background_rx.recv()=>{
                let _=runtime.background_tasks.drain_pending();
                app.background_tasks=runtime.background_tasks.snapshots();
                // 进程内任务广播全局；无 owner 的旧任务也不向当前会话冒充。
                if event.snapshot.owner_session_id != Some(session.id) {
                    continue;
                }
                // 报告已经由 await_agents 交给了模型：不再发通知，也不为它唤醒一轮。
                if runtime.background_tasks.is_delivered(&event.snapshot.id) {continue;}
                // 后台结果交给内核，不再自己排一条通知：两条路同时向模型投递
                // 会让同一个结果讲两遍。正文由内核按来源净化后在 turn 边界注入。
                runtime.kernel.publish(
                    willdeep_core::kernel::background_task_event(session.id,&event.snapshot,event.notice),
                    willdeep_core::DedupPolicy::Once,
                );
                willdeep_core::kernel_store::flush(&runtime.kernel,&runtime.kernel_store);
                app.notice=Some(format!("{} finished · queued as a runtime event",event.snapshot.id));
                execute!(term.backend_mut(),crossterm::style::Print("\x07"))?;
                // 忙的时候什么都不做：内核会在当前轮次的边界把它交出去。
                if !app.running {wake_for_kernel_events(&mut app,session,store,&agent,runtime)?;}
            },
        }
    }
    credentials.shutdown(&mut app).await;
    // 干净退出时告诉终端这一轮结束了；没有 `bye`，终端会把草稿缩略图一直挂着。
    if crate::gallery::active() {
        let mut out = io::stdout();
        let _ = crate::gallery::announce_bye(&mut out);
        let _ = std::io::Write::flush(&mut out);
    }
    if app.runtime_event_cursor > session.runtime_event_cursor {
        runtime_ui::sync_runtime_session(&mut app, session, store)?;
    }
    app.save_message_times();
    museterm.reporter.finish(false).await;
    Ok(())
}

#[cfg(test)]
mod scroll_coalesce_tests {
    use super::*;

    fn wheel(kind: MouseEventKind, column: u16, row: u16) -> Event {
        Event::Mouse(MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        })
    }

    fn wheel_event(kind: MouseEventKind, column: u16, row: u16) -> MouseEvent {
        match wheel(kind, column, row) {
            Event::Mouse(mouse) => mouse,
            _ => unreachable!(),
        }
    }

    #[tokio::test]
    async fn deferred_key_stays_before_a_newer_wheel_tick() {
        let region = Rect::new(0, 0, 100, 100);
        let key = Event::Key(KeyEvent::new(KeyCode::End, KeyModifiers::NONE));
        let newer = wheel(MouseEventKind::ScrollUp, 5, 5);
        let mut deferred = VecDeque::from([key.clone()]);
        let mut events = futures_util::stream::iter([Ok(newer.clone())]);
        let pending = drain_pending_events(&mut events, &mut deferred).await;
        let (burst, held) =
            coalesce_scroll(region, wheel_event(MouseEventKind::ScrollUp, 5, 5), pending);
        assert_eq!(burst.ticks_up, 1);
        assert_eq!(held, vec![key]);
        assert!(deferred.is_empty());
        assert_eq!(events.next().await.unwrap().unwrap(), newer);
    }

    /// 一次手势里连续到达的滚轮格合成一份偏移，一格 3 行。
    #[test]
    fn a_burst_of_wheel_ticks_becomes_one_offset() {
        let (scrolled, rest) = coalesce_scroll(
            Rect::new(0, 0, 100, 100),
            wheel_event(MouseEventKind::ScrollUp, 5, 5),
            [
                Ok(wheel(MouseEventKind::ScrollUp, 5, 6)),
                Ok(wheel(MouseEventKind::ScrollUp, 5, 7)),
                Ok(wheel(MouseEventKind::ScrollUp, 6, 8)),
            ],
        );
        assert!(rest.is_empty());
        assert_eq!(scrolled.ticks_up, 4);
        assert_eq!(scrolled.lines(), 12);
        // 落点跟着最后一格走，滚动命中哪一块由它决定。
        assert_eq!((scrolled.column, scrolled.row), (6, 8));
    }

    /// 方向相反的格互相抵消，而不是各滚各的。
    #[test]
    fn opposite_ticks_cancel_out() {
        let (scrolled, _) = coalesce_scroll(
            Rect::new(0, 0, 100, 100),
            wheel_event(MouseEventKind::ScrollUp, 1, 1),
            [
                Ok(wheel(MouseEventKind::ScrollDown, 1, 1)),
                Ok(wheel(MouseEventKind::ScrollDown, 1, 1)),
                Ok(wheel(MouseEventKind::ScrollUp, 1, 1)),
            ],
        );
        assert_eq!(scrolled.ticks_up, 0);
        assert_eq!(scrolled.lines(), 0);
    }

    /// 滚到一半来了按键或鼠标移动：停下来，剩下的事件原样交还，一格不丢。
    #[test]
    fn a_non_wheel_event_ends_the_burst_and_is_kept() {
        let key = Event::Key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE));
        let (scrolled, rest) = coalesce_scroll(
            Rect::new(0, 0, 100, 100),
            wheel_event(MouseEventKind::ScrollDown, 3, 3),
            [
                Ok(wheel(MouseEventKind::ScrollDown, 3, 4)),
                Ok(key),
                Ok(wheel(MouseEventKind::ScrollDown, 3, 5)),
                Ok(wheel(MouseEventKind::Moved, 3, 6)),
            ],
        );
        assert_eq!(scrolled.ticks_up, -2);
        assert_eq!(scrolled.lines(), 6);
        assert_eq!(rest.len(), 3);
        assert!(matches!(rest[0], Event::Key(_)));
        assert!(matches!(
            rest[1],
            Event::Mouse(MouseEvent {
                kind: MouseEventKind::ScrollDown,
                ..
            })
        ));
        assert!(matches!(
            rest[2],
            Event::Mouse(MouseEvent {
                kind: MouseEventKind::Moved,
                ..
            })
        ));
    }

    /// 读事件出错就停，不能把错误后面的事件错当成这一轮滚动。
    #[test]
    fn a_read_error_stops_the_burst() {
        let (scrolled, rest) = coalesce_scroll(
            Rect::new(0, 0, 100, 100),
            wheel_event(MouseEventKind::ScrollUp, 2, 2),
            [
                Err(io::Error::other("terminal gone")),
                Ok(wheel(MouseEventKind::ScrollUp, 2, 3)),
            ],
        );
        assert_eq!(scrolled.ticks_up, 1);
        // 出错的那一格丢掉，但它后面的事件不能跟着丢。
        assert_eq!(rest.len(), 1);
    }

    /// 合成出来的偏移一次滚完，而不是一格一格滚。
    #[test]
    fn the_coalesced_offset_scrolls_the_transcript_once() {
        let mut app = App::new(Vec::new(), Language::En);
        app.transcript_height = 100;
        app.viewport_height = 10;
        app.transcript_rect = Rect {
            x: 0,
            y: 0,
            width: 80,
            height: 10,
        };
        let (scrolled, _) = coalesce_scroll(
            Rect::new(0, 0, 100, 100),
            wheel_event(MouseEventKind::ScrollUp, 4, 4),
            std::iter::repeat_with(|| Ok(wheel(MouseEventKind::ScrollUp, 4, 4))).take(5),
        );
        apply_scroll(&mut app, scrolled);
        assert_eq!(app.scroll_from_bottom, 18);
        assert_eq!(app.focus, FocusPane::Chat);
        assert!(!app.follow_bottom);
    }

    /// 落在侧栏上的滚轮滚的是侧栏，不能把聊天记录带走。
    #[test]
    fn a_burst_over_the_sidebar_scrolls_the_sidebar() {
        let mut app = App::new(Vec::new(), Language::En);
        app.sidebar_rect = Rect {
            x: 60,
            y: 0,
            width: 20,
            height: 40,
        };
        let (scrolled, _) = coalesce_scroll(
            Rect::new(0, 0, 100, 100),
            wheel_event(MouseEventKind::ScrollDown, 65, 10),
            [
                Ok(wheel(MouseEventKind::ScrollDown, 66, 11)),
                Ok(wheel(MouseEventKind::ScrollDown, 67, 12)),
            ],
        );
        apply_scroll(&mut app, scrolled);
        assert_eq!(app.sidebar_scroll, 9);
        assert_eq!(app.focus, FocusPane::Sidebar);
        assert_eq!(app.scroll_from_bottom, 0);
    }

    #[test]
    fn crossing_into_the_sidebar_preserves_the_next_burst() {
        let mut app = App::new(Vec::new(), Language::En);
        app.transcript_rect = Rect::new(0, 0, 60, 30);
        app.sidebar_rect = Rect::new(60, 0, 20, 30);
        app.transcript_height = 100;
        app.viewport_height = 30;
        let first = wheel_event(MouseEventKind::ScrollUp, 10, 10);
        let (scrolled, rest) = coalesce_scroll(
            scroll_region(&app, first).unwrap(),
            first,
            [
                Ok(wheel(MouseEventKind::ScrollUp, 11, 11)),
                Ok(wheel(MouseEventKind::ScrollDown, 65, 10)),
                Ok(wheel(MouseEventKind::ScrollDown, 66, 11)),
            ],
        );
        assert_eq!(scrolled.ticks_up, 2);
        assert_eq!(rest.len(), 2);
        apply_scroll(&mut app, scrolled);
        assert_eq!(app.scroll_from_bottom, 6);
        assert_eq!(app.sidebar_scroll, 0);
        let Event::Mouse(first) = rest[0] else {
            panic!("expected deferred wheel");
        };
        let (scrolled, rest) = coalesce_scroll(
            scroll_region(&app, first).unwrap(),
            first,
            rest.into_iter().skip(1).map(Ok),
        );
        assert!(rest.is_empty());
        apply_scroll(&mut app, scrolled);
        assert_eq!(app.sidebar_scroll, 6);
        assert_eq!(app.scroll_from_bottom, 6);
    }

    #[test]
    fn a_chat_selection_does_not_take_the_sidebars_wheel() {
        let mut app = App::new(Vec::new(), Language::En);
        app.transcript_rect = Rect::new(0, 0, 60, 30);
        app.sidebar_rect = Rect::new(60, 0, 20, 30);
        app.selection_mode = true;
        let wheel = wheel_event(MouseEventKind::ScrollDown, 65, 10);
        assert!(!app.handle_chat_selection_mouse(wheel));
        apply_scroll(&mut app, ScrollBurst::from_tick(wheel));
        assert_eq!(app.sidebar_scroll, 3);
        assert_eq!(app.scroll_from_bottom, 0);
        assert!(app.selection_mode);
    }

    #[test]
    fn wheel_outside_the_transcript_does_not_scroll_chat() {
        let mut app = App::new(Vec::new(), Language::En);
        app.transcript_rect = Rect::new(0, 0, 60, 20);
        app.prompt_rect = Rect::new(0, 25, 60, 5);
        app.transcript_height = 100;
        app.viewport_height = 20;
        let wheel = wheel_event(MouseEventKind::ScrollUp, 10, 27);
        assert!(scroll_region(&app, wheel).is_none());
        apply_scroll(&mut app, ScrollBurst::from_tick(wheel));
        assert_eq!(app.scroll_from_bottom, 0);
        assert!(app.follow_bottom);
    }

    /// 完全抵消的一轮什么都不动，连焦点都不改。
    #[test]
    fn a_cancelled_burst_changes_nothing() {
        let mut app = App::new(Vec::new(), Language::En);
        let focus = app.focus;
        let (scrolled, _) = coalesce_scroll(
            Rect::new(0, 0, 100, 100),
            wheel_event(MouseEventKind::ScrollUp, 4, 4),
            [Ok(wheel(MouseEventKind::ScrollDown, 4, 4))],
        );
        apply_scroll(&mut app, scrolled);
        assert_eq!(app.focus, focus);
        assert!(app.follow_bottom);
    }
}

#[cfg(all(test, unix))]
mod gallery_request_tests {
    use super::*;

    /// 草稿里已经没有这张图（比如上一个进程留下的缩略图）也要回 `remove`，
    /// 否则终端那一列不会消失，点删除看起来毫无反应。
    #[test]
    fn deleting_an_unknown_id_still_confirms_the_removal() {
        let mut app = App::new(Vec::new(), Language::En);
        let mut out = Vec::new();
        handle_gallery(
            &mut app,
            crate::gallery::GalleryRequest::Delete {
                id: "11111111-2222-3333-4444-555555555555".to_owned(),
            },
            &mut out,
        );
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "\x1b]7771;v=1;remove;11111111-2222-3333-4444-555555555555\x07"
        );
    }

    /// 删除存在的草稿：附件消失，终端收到新的空列表和 remove。
    #[test]
    fn deleting_a_draft_clears_it_and_reports_the_list() {
        let mut app = App::new(Vec::new(), Language::En);
        let id = uuid::Uuid::parse_str("11111111-2222-3333-4444-555555555555").unwrap();
        app.attachments.push(crate::editor::DraftAttachment {
            id,
            message: willdeep_core::MessageAttachment::Image {
                name: "clipboard.png".to_owned(),
                media_type: "image/png".to_owned(),
                data: String::new(),
                width: 1,
                height: 1,
            },
        });
        let mut out = Vec::new();
        handle_gallery(
            &mut app,
            crate::gallery::GalleryRequest::Delete { id: id.to_string() },
            &mut out,
        );
        assert!(app.attachments.is_empty());
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("list;[]"), "{text:?}");
        assert!(text.contains(&format!("remove;{id}")), "{text:?}");
    }

    /// 补充回归（#402）：收到针对只读结果 ID 的 delete 帧时，保留结果和草稿，不回发 remove。
    #[test]
    fn deleting_a_readonly_result_id_keeps_results_and_drafts_without_sending_remove() {
        let mut app = App::new(Vec::new(), Language::En);
        let draft_id = uuid::Uuid::parse_str("11111111-2222-3333-4444-555555555555").unwrap();
        let result_id = uuid::Uuid::parse_str("aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee").unwrap();
        app.attachments.push(crate::editor::DraftAttachment {
            id: draft_id,
            message: willdeep_core::MessageAttachment::Image {
                name: "draft.png".to_owned(),
                media_type: "image/png".to_owned(),
                data: String::new(),
                width: 1,
                height: 1,
            },
        });
        app.result_images.push(crate::gallery::GalleryResultImage {
            id: result_id,
            title: "修改后".to_owned(),
            path: std::path::PathBuf::from("/tmp/after.png"),
            media_type: "image/png".to_owned(),
            width: 100,
            height: 80,
            bytes: 1024,
        });
        let mut out = Vec::new();
        handle_gallery(
            &mut app,
            crate::gallery::GalleryRequest::Delete {
                id: result_id.to_string(),
            },
            &mut out,
        );
        assert_eq!(app.attachments.len(), 1);
        assert_eq!(app.attachments[0].id, draft_id);
        assert_eq!(app.result_images.len(), 1);
        assert_eq!(app.result_images[0].id, result_id);
        assert!(
            out.is_empty(),
            "read-only result delete must not emit remove or list frames: {:?}",
            String::from_utf8_lossy(&out)
        );
    }
}
