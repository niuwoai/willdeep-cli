use super::*;
use std::path::Path;

/// 打开历史会话面板所需的初始状态：关键词进输入框，其余过滤器随每次刷新一起发。
#[derive(Default)]
pub(super) struct SessionPickerRequest {
    pub(super) query: String,
    pub(super) filters: Vec<(String, String)>,
}

/// `/history` 与 `/session search` 都落到同一个面板：前者列当前工作区最近的会话，
/// 后者把关键词和过滤器带进面板。返回 `Ok(None)` 表示这条提示词不归它管。
pub(super) fn parse_session_picker_command(prompt: &str) -> Result<Option<SessionPickerRequest>> {
    // 按词切，不按字节前缀切：`/session  search` 和 `/session search` 是同一条命令。
    let mut tokens = prompt.split_whitespace();
    let arguments = match tokens.next() {
        Some("/history") => tokens.collect::<Vec<_>>(),
        Some("/session") => match tokens.next() {
            Some("search") => tokens.collect::<Vec<_>>(),
            _ => return Ok(None),
        },
        _ => return Ok(None),
    };
    if arguments.is_empty() {
        return Ok(Some(SessionPickerRequest::default()));
    }
    let mut filters = parse_search_options(&arguments.join(" "))?;
    // 关键词单独抽出来放进面板输入框，用户可以直接接着改。
    let query = filters
        .iter()
        .position(|(key, _)| key == "q")
        .map(|position| filters.remove(position).1)
        .unwrap_or_default();
    Ok(Some(SessionPickerRequest { query, filters }))
}

/// `/new`：在当前工作区开一条空会话。
///
/// 和 `/clear` 不是一回事——`/clear` 只是把屏幕上的记录擦掉，会话与上下文
/// 原封不动地留在后面，下一句话仍然带着全部历史。这里换的是会话本身。
pub(super) async fn handle_new_session_command(
    prompt: &str,
    app: &mut App,
    session: &mut Session,
    store: &SessionStore,
    runtime: &mut TuiRuntime,
) -> Result<bool> {
    if prompt.trim() != "/new" {
        return Ok(false);
    }
    let message = start_new(app, session, store, runtime).await?;
    app.append_transcript(format!("System: {message}"));
    Ok(true)
}

pub(super) async fn start_new(
    app: &mut App,
    session: &mut Session,
    store: &SessionStore,
    runtime: &mut TuiRuntime,
) -> Result<String> {
    if app.running {
        bail!("cannot start a new Session while a turn is running");
    }
    session.attention_read = app.attention_read.clone();
    session.runtime_event_cursor = app.runtime_event_cursor;
    store.save(session)?;
    // Explicit choices carry forward; an implicit new-session default is read
    // again so a running TUI sees Magpie A -> B and disconnects immediately.
    let mut cli = <crate::Cli as clap::Parser>::try_parse_from(["willdeep"])?;
    if session.provider_selection_explicit {
        cli.profile = session.profile.clone();
        cli.model = session.model.clone();
        cli.config = session.config.clone();
    } else {
        cli.config = session
            .config
            .as_deref()
            .and_then(crate::magpie_integration::custom_config);
    }
    let loaded = crate::config::LoadedConfig::load(cli.config.as_deref())?;
    let selection = crate::magpie_integration::resolve(&cli, &loaded, None).await?;
    let mut target = Session::new(session.workspace.clone(), selection.name, "");
    target.provider_selection_explicit = session.provider_selection_explicit;
    target.magpie_integration = selection.config.magpie_integration;
    target.model = Some(selection.config.model.clone());
    target.config = session.config.clone();
    runtime.provider_config = selection.config;
    runtime.runtime_submit.profile = target.profile.clone();
    runtime.runtime_submit.model = target.model.clone();
    target.runtime_managed = true;
    // 从事件流的当前位置起读，否则新会话一开就把上一条会话的事件重放一遍。
    target.runtime_event_cursor = crate::daemon::runtime_event_head(&runtime.home)
        .await
        .unwrap_or(app.runtime_event_cursor);
    store.save(&mut target)?;
    crate::daemon::ensure_runtime_session(
        &runtime.home,
        target.id,
        &target.workspace,
        target.profile.clone(),
        target.model.clone(),
    )
    .await?;
    app.load_session(&target);
    let workspace =
        crate::daemon::ensure_remote_workspace(&runtime.home, &target.workspace).await?;
    let session_override =
        crate::workspace_approval_startup::session_override(&runtime.home, Some(&target)).await?;
    let configured_mode = workspace_approval::configured_mode(cli.config.as_deref())?;
    let explicit_mode = workspace_approval::explicit_mode(session_override, configured_mode);
    app.set_effective_approval(workspace_approval::effective_mode(
        &workspace,
        explicit_mode,
    ));
    refresh_session_lineage(app, &target, store);
    app.runtime_event_cursor = target.runtime_event_cursor;
    // 这三份都是上一条会话的运行产物，留着只会让新会话看起来像在干活。
    app.runtime_agents.clear();
    app.runtime_tools.clear();
    app.runtime_artifacts.clear();
    *session = target;
    Ok(format!(
        "{}: {}",
        app.language.text(
            "已开始新会话（历史留在原会话里，/history 可以回去）",
            "New Session started (the old one is still there; /history goes back)",
            "新しいセッションを開始しました（前のセッションは /history から戻れます）"
        ),
        session.id
    ))
}

pub(super) async fn handle_session_command(
    prompt: &str,
    app: &mut App,
    session: &mut Session,
    store: &SessionStore,
    runtime: &mut TuiRuntime,
) -> Result<bool> {
    let value = prompt.trim();
    if value != "/session" && !value.starts_with("/session ") {
        return Ok(false);
    }
    let arguments = value.strip_prefix("/session").unwrap_or_default().trim();
    let (action, rest) = arguments.split_once(' ').unwrap_or((arguments, ""));
    let usage = app.language.text(
        "用法：/session new（开新会话，等同 /new） | children | switch <会话ID> | rename <名称> | retitle（让标题模型重算一次） | fork [--through 轮次ID] [--profile Provider] [--model 模型] [名称] | fork-turn <轮次ID> [名称] | archive | unarchive | search [关键词]（打开历史会话面板，等同 /history） | export <路径> | delete <其他会话ID>",
        "Usage: /session new (start a fresh Session, same as /new) | children | switch <session-id> | rename <title> | retitle (recompute with the title model) | fork [--through turn-id] [--profile provider] [--model model] [title] | fork-turn <turn-id> [title] | archive | unarchive | search [query] (opens the Session history panel, same as /history) | export <path> | delete <other-session-id>",
        "使用法：/session new（新しいセッション。/new と同じ） | children | switch <セッションID> | rename <名前> | retitle（タイトルモデルで再計算） | fork [--through ターンID] [--profile Provider] [--model モデル] [名前] | fork-turn <ターンID> [名前] | archive | unarchive | search [検索語]（履歴セッションパネルを開く。/history と同じ） | export <パス> | delete <別セッションID>",
    );
    if action == "children" {
        let result = child_session_commands::handle(rest, app, session, store, runtime).await?;
        app.append_transcript(format!("System: {result}"));
        return Ok(true);
    }
    let result = match action {
        "maintenance" => session_maintenance::handle(rest, app, session, runtime).await?,
        "new" if rest.trim().is_empty() => start_new(app, session, store, runtime).await?,
        "switch" if !rest.trim().is_empty() => switch(app, session, store, runtime, rest).await?,
        "rename" if !rest.trim().is_empty() => rename(app, session, store, runtime, rest).await?,
        "fork" => fork(app, session, runtime, rest).await?,
        "fork-turn" if !rest.trim().is_empty() => fork_turn(app, session, runtime, rest).await?,
        "archive" if rest.trim().is_empty() => archive(app, session, runtime, true).await?,
        "unarchive" if rest.trim().is_empty() => archive(app, session, runtime, false).await?,
        "export" if !rest.trim().is_empty() => export(app, session, runtime, rest.trim()).await?,
        "delete" if !rest.trim().is_empty() => delete(app, session, runtime, rest.trim()).await?,
        _ => usage.to_owned(),
    };
    app.append_transcript(format!("System: {result}"));
    Ok(true)
}

async fn rename(
    app: &App,
    session: &mut Session,
    store: &SessionStore,
    runtime: &TuiRuntime,
    title: &str,
) -> Result<String> {
    crate::daemon::rename_remote_session(&runtime.home, session.id, title.trim().to_owned())
        .await?;
    // 带基线加载：重命名之后这份快照还要继续被写回。
    *session = store.load_baselined(session.id)?;
    Ok(format!(
        "{}: {}",
        app.language.text(
            "会话已重命名",
            "Session renamed",
            "セッション名を変更しました"
        ),
        session.title
    ))
}

async fn fork(app: &App, session: &Session, runtime: &TuiRuntime, title: &str) -> Result<String> {
    let options = parse_fork_options(title)?;
    let id = crate::daemon::fork_remote_session(
        &runtime.home,
        session.id,
        options.title,
        options.through_turn_id,
        options.provider_profile,
        options.model,
        None,
    )
    .await?;
    Ok(format!(
        "{}: {id}",
        app.language.text(
            "已创建分叉会话",
            "Forked Session created",
            "フォークセッションを作成しました"
        )
    ))
}

async fn fork_turn(
    app: &App,
    session: &Session,
    runtime: &TuiRuntime,
    arguments: &str,
) -> Result<String> {
    let (turn_id, title) = arguments
        .trim()
        .split_once(' ')
        .unwrap_or((arguments.trim(), ""));
    let turn_id = uuid::Uuid::parse_str(turn_id).context("invalid Runtime Turn ID")?;
    let title = (!title.trim().is_empty()).then(|| title.trim().to_owned());
    let id = crate::daemon::fork_remote_session(
        &runtime.home,
        session.id,
        title,
        Some(turn_id),
        None,
        None,
        None,
    )
    .await?;
    Ok(format!(
        "{}: {id}",
        app.language.text(
            "已从指定轮次创建分叉会话",
            "Forked Session created through the selected Turn",
            "指定ターンまでの分岐セッションを作成しました"
        )
    ))
}

#[derive(Default)]
pub(super) struct ForkOptions {
    pub(super) title: Option<String>,
    pub(super) through_turn_id: Option<uuid::Uuid>,
    pub(super) provider_profile: Option<String>,
    pub(super) model: Option<String>,
}

pub(super) fn parse_fork_options(arguments: &str) -> Result<ForkOptions> {
    let mut options = ForkOptions::default();
    let mut title = Vec::new();
    let mut values = arguments.split_whitespace();
    while let Some(value) = values.next() {
        match value {
            "--through" => {
                let value = values
                    .next()
                    .context("--through requires a Runtime Turn ID")?;
                options.through_turn_id =
                    Some(uuid::Uuid::parse_str(value).context("invalid Runtime Turn ID")?);
            }
            "--profile" => {
                options.provider_profile = Some(
                    values
                        .next()
                        .context("--profile requires a Provider profile")?
                        .to_owned(),
                );
            }
            "--model" => {
                options.model = Some(
                    values
                        .next()
                        .context("--model requires a model")?
                        .to_owned(),
                );
            }
            value if value.starts_with("--") => bail!("unknown Fork option: {value}"),
            value => title.push(value),
        }
    }
    options.title = (!title.is_empty()).then(|| title.join(" "));
    Ok(options)
}

pub(super) async fn switch(
    app: &mut App,
    session: &mut Session,
    store: &SessionStore,
    runtime: &mut TuiRuntime,
    id: &str,
) -> Result<String> {
    switch_impl(app, session, store, runtime, id, false, false).await
}

pub(super) async fn switch_from_picker(
    app: &mut App,
    session: &mut Session,
    store: &SessionStore,
    runtime: &mut TuiRuntime,
    target: PendingSessionSwitch,
) -> Result<String> {
    switch_impl(
        app,
        session,
        store,
        runtime,
        &target.id,
        false,
        target.archived,
    )
    .await
}

/// 打开子会话或返回父会话时允许跨越 Workspace。
///
/// worktree 子会话的 workspace 是独立目录，不在全局 Workspace 列表里；只读子
/// 会话通常与父会话同目录。普通 `/session` 仍保持同 Workspace 限制，避免一次
/// 手滑把当前工作上下文换到另一棵树。
pub(super) async fn switch_related(
    app: &mut App,
    session: &mut Session,
    store: &SessionStore,
    runtime: &mut TuiRuntime,
    id: &str,
) -> Result<String> {
    switch_impl(app, session, store, runtime, id, true, false).await
}

async fn switch_impl(
    app: &mut App,
    session: &mut Session,
    store: &SessionStore,
    runtime: &mut TuiRuntime,
    id: &str,
    allow_workspace_change: bool,
    archived_hint: bool,
) -> Result<String> {
    if app.running {
        bail!("cannot switch Session while a local turn is running");
    }
    let id = uuid::Uuid::parse_str(id.trim()).context("invalid Session ID")?;
    if id == session.id {
        return Ok(app
            .language
            .text(
                "当前已是该会话",
                "Session is already open",
                "このセッションは既に開いています",
            )
            .to_owned());
    }
    // Load and obtain approval before changing the current or target Session.
    let mut target = store.load_baselined(id).context("load target Session")?;
    let same_family = session.parent_session_id.unwrap_or(session.id)
        == target.parent_session_id.unwrap_or(target.id);
    if !allow_workspace_change
        && !same_family
        && target.parent_session_id.is_none()
        && target.workspace.canonicalize()? != session.workspace.canonicalize()?
    {
        bail!("TUI in-place switching currently requires the same Workspace");
    }
    let Some(approval_mode) = workspace_approval::prepare_session(
        app,
        &target,
        runtime,
        &session.workspace,
        allow_workspace_change,
    )
    .await?
    else {
        return Ok(workspace_approval::pending_message(app.language));
    };
    session.attention_read = app.attention_read.clone();
    session.runtime_event_cursor = app.runtime_event_cursor;
    store.save(session)?;
    let archived = target.runtime_managed
        && (archived_hint
            || crate::daemon::remote_session_states(&runtime.home)
                .await?
                .into_iter()
                .any(|state| state.id == id && state.archived));
    if archived {
        crate::daemon::set_remote_session_archived(&runtime.home, id, false).await?;
        target = store
            .load_baselined(id)
            .context("reload unarchived target Session")?;
    }
    let user_prepared = prepare_child_workspace_for_open(
        &runtime.home,
        session,
        &target,
        allow_workspace_change,
        app.language,
    )
    .await?;
    let cross_workspace = target.workspace.canonicalize()? != session.workspace.canonicalize()?;
    let resolved_profile = if cross_workspace {
        let user_family = same_family
            && (session.delegation_detached || target.delegation_detached || user_prepared);
        if !allow_workspace_change && !user_family {
            bail!("TUI in-place switching currently requires the same Workspace");
        }
        activate_target_workspace(app, &mut target, runtime).await?
    } else {
        target.runtime_event_cursor = app.runtime_event_cursor;
        target.profile.clone()
    };
    target.runtime_managed = true;
    store.save(&mut target)?;
    runtime.runtime_submit.profile = resolved_profile;
    runtime.runtime_submit.model = target.model.clone();
    runtime.runtime_submit.config = target.config.clone();
    let _ = runtime.refresh_provider_config().await;
    app.load_session(&target);
    app.set_effective_approval(approval_mode);
    refresh_session_lineage(app, &target, store);
    *session = target;
    if cross_workspace {
        // `load_session` 会清空跟随点；换工作区后必须用目标会话自己的游标重开
        // 事件流，否则子聊天收不到 Runtime 事件。
        app.runtime_follow_after = Some(app.runtime_event_cursor);
    }
    Ok(format!(
        "{}: {} · {}",
        app.language.text(
            "已切换会话",
            "Session switched",
            "セッションを切り替えました"
        ),
        session.id,
        session.title
    ))
}

async fn prepare_child_workspace_for_open(
    home: &Path,
    current: &Session,
    target: &Session,
    allow_workspace_change: bool,
    language: Language,
) -> Result<bool> {
    let Some(parent) = target.parent_session_id else {
        return Ok(false);
    };
    let same_family = current.parent_session_id.unwrap_or(current.id) == parent;
    if target.workspace.exists() && !allow_workspace_change && !same_family {
        return Ok(false);
    }
    anyhow::ensure!(
        allow_workspace_change || same_family,
        "{}",
        language.text(
            "目标子会话不属于当前会话来源",
            "The target child belongs to another source",
            "対象の子セッションは別の依頼元に属しています",
        )
    );
    crate::daemon::prepare_child_workspace_for_user_open(home, parent, target.id, &target.workspace)
        .await
        .with_context(|| {
            language.text(
                "准备子会话工作区失败",
                "Could not prepare the child workspace",
                "子セッションの作業領域を準備できません",
            )
        })
}

async fn activate_target_workspace(
    app: &mut App,
    target: &mut Session,
    runtime: &mut TuiRuntime,
) -> Result<Option<String>> {
    let workspace_root = target.workspace.canonicalize()?;
    // worktree 子会话不是全局 Workspace，找不到注册项时仍以路径驱动 Runtime
    // 事件流；父会话这类已注册工作区则顺带激活，保持 `/workspace` 面板一致。
    let registration = crate::daemon::remote_workspaces(&runtime.home)
        .await?
        .into_iter()
        .find(|workspace| {
            workspace
                .root
                .canonicalize()
                .is_ok_and(|root| root == workspace_root)
        });
    let profile = target.profile.clone().or_else(|| {
        registration
            .as_ref()
            .and_then(|workspace| workspace.provider_profile.clone())
    });
    crate::daemon::ensure_runtime_session(
        &runtime.home,
        target.id,
        &workspace_root,
        profile.clone(),
        target.model.clone(),
    )
    .await?;
    if let Some(workspace) = &registration {
        crate::daemon::activate_remote_workspace(&runtime.home, workspace.id).await?;
    }
    runtime.runtime_submit.workspace = workspace_root;
    if target.runtime_event_cursor == 0 {
        target.runtime_event_cursor = crate::daemon::runtime_event_head(&runtime.home)
            .await
            .unwrap_or_default();
    }
    app.runtime_event_cursor = target.runtime_event_cursor;
    app.runtime_attention.clear();
    app.runtime_gates.clear();
    app.runtime_agents.clear();
    app.runtime_tools.clear();
    app.runtime_artifacts.clear();
    Ok(profile)
}

async fn archive(
    app: &App,
    session: &Session,
    runtime: &TuiRuntime,
    archived: bool,
) -> Result<String> {
    crate::daemon::set_remote_session_archived(&runtime.home, session.id, archived).await?;
    Ok(if archived {
        app.language.text(
            "当前会话已归档",
            "Current Session archived",
            "現在のセッションをアーカイブしました",
        )
    } else {
        app.language.text(
            "当前会话已取消归档",
            "Current Session unarchived",
            "現在のセッションのアーカイブを解除しました",
        )
    }
    .to_owned())
}

pub(super) fn parse_search_options(arguments: &str) -> Result<Vec<(String, String)>> {
    let mut parameters = Vec::new();
    let mut query = Vec::new();
    let mut values = arguments.split_whitespace();
    while let Some(value) = values.next() {
        let key = match value {
            "--workspace" => Some("workspace"),
            "--status" => Some("status"),
            "--profile" => Some("profile"),
            "--model" => Some("model"),
            "--after" => Some("updated_after"),
            "--before" => Some("updated_before"),
            value if value.starts_with("--") => bail!("unknown Search option: {value}"),
            _ => None,
        };
        if let Some(key) = key {
            parameters.push((
                key.to_owned(),
                values
                    .next()
                    .with_context(|| format!("{value} requires a value"))?
                    .to_owned(),
            ));
        } else {
            query.push(value);
        }
    }
    if !query.is_empty() {
        parameters.push(("q".to_owned(), query.join(" ")));
    }
    if parameters.is_empty() {
        bail!("Session search requires text or at least one filter");
    }
    Ok(parameters)
}

async fn export(app: &App, session: &Session, runtime: &TuiRuntime, path: &str) -> Result<String> {
    let path = PathBuf::from(path);
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        std::fs::create_dir_all(parent)?;
    }
    let export = crate::daemon::export_remote_session(&runtime.home, session.id).await?;
    std::fs::write(&path, serde_json::to_vec_pretty(&export)?)?;
    Ok(format!(
        "{}: {}",
        app.language.text(
            "会话已导出",
            "Session exported",
            "セッションをエクスポートしました"
        ),
        path.display()
    ))
}

async fn delete(app: &App, session: &Session, runtime: &TuiRuntime, id: &str) -> Result<String> {
    let id = uuid::Uuid::parse_str(id).context("invalid Session ID")?;
    if id == session.id {
        bail!("cannot delete the Session currently open in TUI");
    }
    crate::daemon::delete_remote_session(&runtime.home, id).await?;
    Ok(format!(
        "{}: {id}",
        app.language
            .text("会话已删除", "Session deleted", "セッションを削除しました")
    ))
}
