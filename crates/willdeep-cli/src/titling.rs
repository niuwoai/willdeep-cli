//! 会话标题的接管点：谁在什么时候把标题从占位符换成人话。
//!
//! 判定规则全在 [`willdeep_core::session_title`]，这里只负责「在哪一刻调用它」。
//! 三个前端（TUI 本地轮次、Runtime Harness、headless run）各有自己的轮次循环，
//! 但都必须落在同一对钩子上，否则同一个会话在不同入口下会得到不同的标题策略：
//!
//! * [`apply_derived_title`] —— 提交提示词那一刻，同步、不花模型调用。
//! * [`apply_summarized_title`] —— 第一轮助手回复落地之后，一次性摘要。
//!
//! 两个函数都返回「标题是否变了」，让调用方决定要不要落盘、要不要发事件。
//! 它们自己不写存储：TUI 与 Harness 的保存时机不同，多写一次 `save` 会把
//! `updated_at` 顶掉，进而打乱历史列表按最近使用的排序。

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use willdeep_core::session_title::{self, TitleSource};
use willdeep_core::types::MessageSource;
use willdeep_core::{Agent, Message, Role, Session, SessionStore};

const BACKGROUND_TITLE_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_FAILED_ATTEMPTS_PER_TARGET: u32 = 3;

#[derive(Clone, Debug, Default)]
struct AttemptState {
    in_flight: bool,
    target: String,
    failures: u32,
}

/// 本进程内已经试过摘要的会话及其目标模型状态。
///
/// 摘要成功会落 [`TitleSource::Summarized`]，那是持久的终态；**失败没有终态**。
/// 当首轮或早期轮次因模型不可用导致摘要失败时，后续轮次模型恢复或切换 Provider /
/// 模型后应当继续尝试生成标题；但为了避免某个永久配错的标题模型在长会话里每轮都
/// 白花一次调用，同一个目标最多重试 [`MAX_FAILED_ATTEMPTS_PER_TARGET`] 次，且
/// 同一时刻不并发重复发起。切换模型/Provider 时目标签名变化，立即重新给机会。
fn attempted() -> &'static Mutex<HashMap<uuid::Uuid, AttemptState>> {
    static ATTEMPTED: OnceLock<Mutex<HashMap<uuid::Uuid, AttemptState>>> = OnceLock::new();
    ATTEMPTED.get_or_init(Mutex::default)
}

/// 持有一次 L2 摘要尝试的占位权；任务结束或被取消时自动释放 `in_flight`，
/// 失败时记一次失败计数以便后续在模型恢复或切换时重试。
pub(crate) struct SummaryAttemptGuard {
    session_id: uuid::Uuid,
    target: String,
    succeeded: bool,
}

impl SummaryAttemptGuard {
    pub(crate) fn mark_succeeded(mut self) {
        self.succeeded = true;
    }
}

impl Drop for SummaryAttemptGuard {
    fn drop(&mut self) {
        let mut map = attempted()
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if self.succeeded {
            map.remove(&self.session_id);
        } else if let Some(entry) = map.get_mut(&self.session_id) {
            entry.in_flight = false;
            if entry.target == self.target {
                entry.failures = entry.failures.saturating_add(1);
            }
        }
    }
}

pub(crate) fn summary_target(agent: &Agent, session: &Session) -> String {
    let titlers = agent.titler_signature();
    let profile = session.profile.as_deref().unwrap_or_default();
    let model = session.model.as_deref().unwrap_or_default();
    format!("{titlers}::{profile}::{model}")
}

/// L1：会话还挂着占位标题时，用第一条用户输入把它换掉。
///
/// 优先用**历史里第一条**用户消息而不是当前这轮的提示词。老会话补标题时，
/// 当前这轮多半是「继续」「嗯」这种没有信息量的话，而第一条消息才是这段
/// 对话真正在说的事。
pub(crate) fn apply_derived_title(
    session: &mut Session,
    prompt: &str,
    has_attachments: bool,
) -> bool {
    if !session.title_source.allows_auto_title(&session.title)
        || !session_title::is_placeholder(&session.title)
    {
        return false;
    }
    let derived = session_title::derive_from_messages(&session.messages)
        .unwrap_or_else(|| session_title::derive_from_prompt(prompt, has_attachments));
    if session_title::is_placeholder(&derived) || derived == session.title {
        return false;
    }
    session.title = derived;
    session.title_source = TitleSource::Derived;
    true
}

/// 这条会话现在该不该跑 L2。返回 `Some(guard)` 时已占住 `in_flight`，
/// 调用方结束时调用 `guard.mark_succeeded()` 或直接丢弃（视为本次失败，允许后续重试）。
pub(crate) fn claim_summary_attempt_for(
    session: &Session,
    target: &str,
) -> Option<SummaryAttemptGuard> {
    if !session.title_source.allows_auto_title(&session.title) {
        return None;
    }
    if !has_summarizable_exchange(session) {
        return None;
    }
    let mut map = attempted()
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let entry = map.entry(session.id).or_default();
    if entry.in_flight {
        return None;
    }
    if entry.target != target {
        entry.target = target.to_owned();
        entry.failures = 0;
    }
    if entry.failures >= MAX_FAILED_ATTEMPTS_PER_TARGET {
        return None;
    }
    entry.in_flight = true;
    Some(SummaryAttemptGuard {
        session_id: session.id,
        target: target.to_owned(),
        succeeded: false,
    })
}

/// 跑摘要本身。纯计算 + 一次网络往返，不碰会话。
///
/// TUI 需要它单独存在：摘要在事件循环里 `await` 会让界面在每轮收尾时僵住，
/// 所以那边把这一步扔进后台任务，只把结果送回主循环。
pub(crate) async fn summarized_title(agent: &Agent, messages: &[Message]) -> Option<String> {
    let (first_user, last_assistant) = summarizable_exchange(messages)?;
    agent.summarize_title(first_user, last_assistant).await
}

/// 把摘要结果写回会话并落锁。`None`（失败）不落锁：这条会话在模型恢复或切换
/// 后还能再试一次，而 `Summarized` 是「真的摘要过」的意思，不能拿失败冒充。
pub(crate) fn adopt_summarized_title(session: &mut Session, title: Option<String>) -> bool {
    let Some(title) = title else {
        return false;
    };
    session.title_source = TitleSource::Summarized;
    if title == session.title {
        return false;
    }
    session.title = title;
    true
}

/// Harness 侧的合并写法：判定、摘要、写回一步到位。
pub(crate) async fn apply_summarized_title(agent: &Agent, session: &mut Session) -> bool {
    let target = summary_target(agent, session);
    let Some(guard) = claim_summary_attempt_for(session, &target) else {
        return false;
    };
    let title = summarized_title(agent, &session.messages).await;
    if title.is_some() {
        guard.mark_succeeded();
    }
    adopt_summarized_title(session, title)
}

/// Claim the attempt before the next turn can run. The spawned work owns no execution lock.
pub(crate) fn spawn_runtime_summary(
    agent: &Agent,
    store: &SessionStore,
    session: &Session,
    on_title_updated: Option<Arc<dyn Fn(uuid::Uuid) + Send + Sync>>,
) {
    let target = summary_target(agent, session);
    let Some(guard) = claim_summary_attempt_for(session, &target) else {
        return;
    };
    let Some((user, assistant)) = summarizable_exchange(&session.messages) else {
        return;
    };
    let summary = agent.background_title_summary(user.to_owned(), assistant.to_owned());
    let store = store.clone();
    let id = session.id;
    let expected = session.title.clone();
    tokio::spawn(async move {
        let guard = guard;
        let Ok(Some(title)) = tokio::time::timeout(BACKGROUND_TITLE_TIMEOUT, summary).await else {
            return;
        };
        let saved =
            tokio::task::spawn_blocking(move || store.set_summarized_title(id, &expected, title))
                .await;
        match saved {
            Ok(Ok(changed)) => {
                guard.mark_succeeded();
                if changed && let Some(notify) = on_title_updated {
                    notify(id);
                }
            }
            Ok(Err(error)) => eprintln!("save background title for Session {id}: {error}"),
            Err(error) => eprintln!("join background title write for Session {id}: {error}"),
        }
    });
}

fn has_summarizable_exchange(session: &Session) -> bool {
    summarizable_exchange(&session.messages).is_some()
}

/// 摘要要的一问一答。
///
/// 用户侧取**第一条**（这段对话在说什么由它定调），助手侧取**最后一条**非空
/// 回复——一轮里模型常常先发几条只带工具调用、正文为空的消息，取第一条会拿到
/// 空字符串，摘要就失去了对照面。
fn summarizable_exchange(messages: &[Message]) -> Option<(&str, &str)> {
    let first_user = messages.iter().find(|message| {
        message.role == Role::User
            && message.source != Some(MessageSource::HostInstruction)
            && !message.content.trim().is_empty()
    })?;
    let last_assistant = messages
        .iter()
        .rfind(|message| message.role == Role::Assistant && !message.content.trim().is_empty())?;
    Some((&first_user.content, &last_assistant.content))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn session_with(title: &str, source: TitleSource) -> Session {
        let mut session = Session::new(PathBuf::from("/tmp"), None, "");
        session.title = title.to_owned();
        session.title_source = source;
        session
    }

    fn exchanged(title: &str, source: TitleSource) -> Session {
        let mut session = session_with(title, source);
        session.messages.push(Message::user("修复登录 bug"));
        session
            .messages
            .push(Message::assistant("已定位到会话中间件", Vec::new()));
        session
    }

    #[test]
    fn placeholder_session_takes_the_prompt() {
        let mut session = session_with("New session", TitleSource::Legacy);
        assert!(apply_derived_title(&mut session, "修复登录 bug", false));
        assert_eq!(session.title, "修复登录 bug");
        assert_eq!(session.title_source, TitleSource::Derived);
    }

    /// 老会话补标题时，当前这轮多半是「继续」。第一条消息才有信息量。
    #[test]
    fn existing_history_wins_over_the_current_prompt() {
        let mut session = session_with("New session", TitleSource::Legacy);
        session.messages.push(Message::user("重构订单模块"));
        session
            .messages
            .push(Message::assistant("好的", Vec::new()));
        assert!(apply_derived_title(&mut session, "继续", false));
        assert_eq!(session.title, "重构订单模块");
    }

    #[test]
    fn a_human_named_session_is_left_alone() {
        let mut session = session_with("发布 0.43 的检查清单", TitleSource::User);
        assert!(!apply_derived_title(&mut session, "随便什么提示词", false));
        assert_eq!(session.title, "发布 0.43 的检查清单");
    }

    /// 摘要过一次就到终点，不能每轮都重算——那是每轮一次额外调用。
    #[test]
    fn a_locked_title_never_claims_another_attempt() {
        assert!(
            claim_summary_attempt_for(&exchanged("排查 CPU 负载", TitleSource::Summarized), "m1")
                .is_none()
        );
        assert!(
            claim_summary_attempt_for(&exchanged("发布检查清单", TitleSource::User), "m1")
                .is_none()
        );
    }

    /// 还没有助手回复时不开火：拿半轮对话摘出来的标题是猜的。
    #[test]
    fn an_unanswered_turn_is_not_summarizable_yet() {
        let mut session = session_with("修复登录 bug", TitleSource::Derived);
        session.messages.push(Message::user("修复登录 bug"));
        assert!(claim_summary_attempt_for(&session, "m1").is_none());
    }

    /// 占位标题的 Legacy 会话（例如首轮模型不可用或敏感提示词未能派生 L1）在有问答后也可跑 L2。
    #[test]
    fn legacy_placeholder_session_can_claim_summary_attempt() {
        let session = exchanged("New session", TitleSource::Legacy);
        let guard = claim_summary_attempt_for(&session, "m1");
        assert!(guard.is_some());
    }

    /// 进行中的摘要阻止同一会话并发重复发起；失败后允许后续轮次重试（有上限），
    /// 切换模型/Provider 时立即清零计数再给机会。
    #[test]
    fn failed_attempts_retry_and_reset_when_model_changes() {
        let session = exchanged("修复登录 bug", TitleSource::Derived);
        let first = claim_summary_attempt_for(&session, "model-a").expect("first claim");
        // 进行中时不得并发发起第二条摘要请求。
        assert!(claim_summary_attempt_for(&session, "model-a").is_none());
        drop(first);

        // 首轮失败后，模型恢复时同一目标允许在上限内重试。
        for _ in 1..MAX_FAILED_ATTEMPTS_PER_TARGET {
            let retry = claim_summary_attempt_for(&session, "model-a").expect("retry claim");
            drop(retry);
        }
        // 同一个坏目标耗尽重试上限后停手，避免长会话每轮白花调用。
        assert!(claim_summary_attempt_for(&session, "model-a").is_none());

        // 切换可用模型/Provider 后立即获得新的重试机会。
        let switched =
            claim_summary_attempt_for(&session, "model-b").expect("claim after model switch");
        switched.mark_succeeded();
    }

    /// 摘要失败不能冒充成「摘要过」，否则一次网络抖动就永久剥夺了这条会话
    /// 的标题——重启后本该还有一次机会。
    #[test]
    fn a_failed_summary_does_not_lock_the_title() {
        let mut session = exchanged("修复登录 bug", TitleSource::Derived);
        assert!(!adopt_summarized_title(&mut session, None));
        assert_eq!(session.title_source, TitleSource::Derived);
        assert_eq!(session.title, "修复登录 bug");
    }

    /// 摘出来和原来一样也要落锁，否则下一轮为同一个结果再花一次调用。
    #[test]
    fn an_identical_summary_still_locks() {
        let mut session = exchanged("修复登录 bug", TitleSource::Derived);
        assert!(!adopt_summarized_title(
            &mut session,
            Some("修复登录 bug".to_owned())
        ));
        assert_eq!(session.title_source, TitleSource::Summarized);
    }

    /// 助手那侧要取最后一条**非空**回复：只带工具调用的空消息不是回复。
    #[test]
    fn tool_only_assistant_messages_are_not_the_exchange() {
        let messages = vec![
            Message::user("修复登录 bug"),
            Message::assistant("", Vec::new()),
            Message::assistant("已定位到会话中间件", Vec::new()),
        ];
        let (user, assistant) = summarizable_exchange(&messages).expect("exchange");
        assert_eq!(user, "修复登录 bug");
        assert_eq!(assistant, "已定位到会话中间件");
    }
}
