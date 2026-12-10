use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::session_title::{self, TitleSource};
use crate::types::{Message, Role, ToolCall, sanitize_tool_history};

#[cfg(test)]
mod concurrency_tests;
mod execution_state;
mod metadata;
mod project_lookup;
#[cfg(test)]
mod read_baseline_tests;

/// Only reported manual-compression usage; missing provider usage is not zero.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct CompressionUsage {
    pub reported_calls: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
}

pub(crate) struct ExecutionGuard(std::fs::File);

impl Drop for ExecutionGuard {
    fn drop(&mut self) {
        // A concurrently forked child may briefly inherit this descriptor before
        // exec closes it. Explicit unlock releases ownership at our boundary.
        if let Err(error) = self.0.unlock() {
            eprintln!("failed to release session execution lock: {error}");
        }
    }
}

pub const SESSION_VERSION: u32 = 1;

/// 一条会话的回复风格。缺省（`None`）即简洁：新会话和旧会话文件都按简洁走。
///
/// `Detailed` 是 `/verbose` 选定的详细风格：每个阶段一句正文进度。`Short` 表示
/// 用户显式选过简洁（`/short`），保留它是为了让已经存成 `"short"` 的会话文件
/// 还能原样读回来。风格是这条会话自己的偏好，不改变稳定契约文本。
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ResponseStyle {
    Short,
    Detailed,
}

impl ResponseStyle {
    /// 这条会话要不要简洁风格。没显式选过时按默认（简洁）走。
    pub fn uses_short(style: Option<Self>) -> bool {
        style != Some(Self::Detailed)
    }
}

/// 默认家目录名，`~/<DEFAULT_HOME_DIRECTORY>` 即未设置 `WILLDEEP_HOME` 时 CLI 用的家目录。
/// 只有 macOS 才有桌面 App 会话桥接，其他平台仅测试引用它。
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
const DEFAULT_HOME_DIRECTORY: &str = ".willdeep";

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct CompressionCheckpoint {
    pub generation: u64,
    pub previous_message_count: usize,
    pub compressed_message_count: usize,
    pub created_at: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Session {
    #[serde(skip)]
    metadata_baseline: Option<metadata::Metadata>,
    pub version: u32,
    pub id: Uuid,
    pub title: String,
    /// 标题从哪来的，决定自动流程还能不能改它。缺省 `Legacy`：这个字段出现
    /// 之前的会话文件里没有它，而它们的标题只能靠占位符判定来接管。
    #[serde(default)]
    pub title_source: TitleSource,
    /// 这条会话是从哪条分凉出来的，只记直接来源。缺省表示本来就没有，
    /// 或是这个字段出现之前的会话。不进执行指纹：它是身份，不是对话内容。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_by: Option<Uuid>,
    /// Task origin, independent of the history-copy source in `started_by`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_session_id: Option<Uuid>,
    /// Persistent delegation ceiling, including after a manual history fork.
    #[serde(default)]
    pub delegation_read_only: bool,
    /// Hide the active delegation edge while retaining immutable ancestry and capabilities.
    #[serde(default)]
    pub delegation_detached: bool,
    /// Context window resolved for a delegated model override. `None` keeps the
    /// normal Profile/gateway/default resolution at Harness build time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_context_window: Option<u64>,
    pub workspace: PathBuf,
    /// Host-selected model-policy owner. A delegated worktree keeps the original
    /// project even when its execution directory or control state changes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_policy_workspace: Option<PathBuf>,
    pub profile: Option<String>,
    /// Distinguishes an implicit default pinned at creation from a user choice
    /// when the TUI starts a *new* session. Restoring never reapplies defaults.
    #[serde(default = "legacy_explicit_provider_selection")]
    pub provider_selection_explicit: bool,
    /// External connection provenance survives disconnects and user profile
    /// name reuse; such sessions must never fall back to a disk profile.
    #[serde(default)]
    pub magpie_integration: bool,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub config: Option<PathBuf>,
    pub created_at: u64,
    pub updated_at: u64,
    #[serde(default)]
    pub pinned_at: Option<u64>,
    pub messages: Vec<Message>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_plan: Option<crate::conversation::Plan>,
    #[serde(default)]
    pub attention_read: BTreeSet<String>,
    #[serde(default)]
    pub agent_reports_received: BTreeSet<Uuid>,
    #[serde(default)]
    pub agent_control_requests: BTreeSet<Uuid>,
    #[serde(default)]
    pub runtime_event_cursor: u64,
    #[serde(default)]
    pub runtime_managed: bool,
    #[serde(default)]
    pub goal: Option<String>,
    /// `goal` 的执行状态：验收清单、步骤、已用预算。随检查点与消息一起写，
    /// 所以归在执行快照里。旧会话文件没有它，按 `goal` 重新开始计。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal_state: Option<crate::goal::GoalState>,
    /// 这条会话要哪种回复风格。`None` 是默认：简洁。
    /// 这是界面偏好，不是对话内容，所以跟 `goal` 一样走元数据合并，不进执行
    /// 指纹——否则 TUI 记一次偏好就会和守护进程写这一轮的输出互相判成冲突。
    /// 旧会话文件没有它，缺省即简洁风格。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_style: Option<ResponseStyle>,
    #[serde(default)]
    pub compression_generation: u64,
    #[serde(default)]
    pub compression_checkpoint: Option<CompressionCheckpoint>,
    /// 上一次运行产出的压缩摘要，绑定到 `messages` 的某个前缀。
    ///
    /// 自动压缩只换请求投影、不改写 durable 历史，所以这份摘要是「同一段历史
    /// 不要按轮重摘一遍」的唯一凭据。它只是缓存：前缀指纹对不上就作废，最多
    /// 多花一次摘要的钱，不会把错的历史喂给模型。改写或截断历史时必须清空。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_summary: Option<crate::context_summary::ContextSummary>,
    #[serde(default)]
    pub manual_compression_usage: CompressionUsage,
    #[serde(default)]
    pub execution_checkpoint: Option<crate::checkpoint::CheckpointMetadata>,
    #[serde(skip)]
    pub swift_source: Option<PathBuf>,
}

fn legacy_explicit_provider_selection() -> bool {
    true
}

impl Session {
    // Older team-control runs saved internal evidence as operator input. Verify
    // the durable receipt before reclassifying it and preserve message positions.
    fn restore_subagent_report_sources(&mut self) {
        if self.agent_reports_received.is_empty() {
            return;
        }
        use crate::types::MessageSource;
        let mut receipts = self.agent_reports_received.clone();
        for message in &mut self.messages {
            if message.runtime_turn_id.is_none()
                && let Some(id) = message.subagent_report_run_id()
                && receipts.remove(&id)
                && message.source == Some(MessageSource::OperatorInput)
            {
                message.source = Some(MessageSource::HostInstruction);
            }
        }
    }

    /// Fork the current history under a fresh identity. The source's optimistic
    /// save baseline cannot authorize writes to this new session.
    pub fn fork_snapshot(&self) -> Self {
        let mut fork = self.clone();
        fork.id = Uuid::new_v4();
        fork.agent_reports_received.clear();
        fork.agent_control_requests.clear();
        fork.metadata_baseline = None;
        fork.created_at = now();
        fork.updated_at = fork.created_at;
        fork.swift_source = None;
        // 克隆会把母会话自己的来源一带过来。分凉只该指向刚被复制的那一条，由调用方再写。
        fork.started_by = None;
        fork
    }

    pub fn new(workspace: PathBuf, profile: Option<String>, prompt: &str) -> Self {
        let now = now();
        let derived = session_title::derive_from_prompt(prompt, false);
        Self {
            metadata_baseline: None,
            version: SESSION_VERSION,
            id: Uuid::new_v4(),
            title: derived.clone(),
            // 占位符不算「派生过」：`Session::new` 在 TUI 里是先于任何提示词
            // 建出来的，此时标题只是个名字位，得留给后续轮次接管。
            title_source: if session_title::is_placeholder(&derived) {
                TitleSource::Legacy
            } else {
                TitleSource::Derived
            },
            started_by: None,
            parent_session_id: None,
            delegation_read_only: false,
            delegation_detached: false,
            model_context_window: None,
            model_policy_workspace: Some(workspace.clone()),
            workspace,
            provider_selection_explicit: profile.is_some(),
            profile,
            magpie_integration: false,
            model: None,
            config: None,
            created_at: now,
            updated_at: now,
            pinned_at: None,
            messages: Vec::new(),
            current_plan: None,
            attention_read: BTreeSet::new(),
            agent_reports_received: BTreeSet::new(),
            agent_control_requests: BTreeSet::new(),
            runtime_event_cursor: 0,
            runtime_managed: false,
            goal: None,
            goal_state: None,
            response_style: None,
            compression_generation: 0,
            compression_checkpoint: None,
            context_summary: None,
            manual_compression_usage: CompressionUsage::default(),
            execution_checkpoint: None,
            swift_source: None,
        }
    }

    /// 用另一份会话的执行快照覆盖自己：消息、计划、压缩边界、上下文摘要、
    /// 用量和执行检查点。
    ///
    /// 冲突兜底专用。只写 `messages` 会留下「新消息配旧摘要/旧压缩边界」这对
    /// 对不上的组合：摘要按前缀指纹校验，对不上就只能整段重摘。不可变的身份
    /// 字段（id、workspace、created_at）也照抄，调用方传进来的必须是自己那份。
    pub fn adopt_execution_snapshot(&mut self, source: &Session) {
        execution_state::copy(source, self);
    }

    pub fn replace_with_compressed_messages(&mut self, messages: Vec<Message>) -> bool {
        let previous_message_count = self.messages.len();
        let compressed_message_count = messages.len();
        self.messages = messages;
        // 新历史不再包含被摘掉的那些原文，旧摘要覆盖的前缀已经不存在了。
        self.context_summary = None;
        if compressed_message_count >= previous_message_count {
            return false;
        }
        self.compression_generation = self.compression_generation.saturating_add(1);
        self.compression_checkpoint = Some(CompressionCheckpoint {
            generation: self.compression_generation,
            previous_message_count,
            compressed_message_count,
            created_at: now(),
        });
        true
    }

    /// 回到第 N 步：把 `message_end` 之后的消息全部丢掉。
    ///
    /// 执行检查点一并清空——它记的是被丢掉的那些轮次里没拿到结果的调用，留着
    /// 只会让下一次恢复去「补」一段已经不存在的历史。压缩代数不变：截断不改变
    /// 前面消息的身份，靠代数校验边界的调用方仍然对得上。
    /// 边界不小于现有长度时什么都不做，返回 `false`。
    pub fn rewind_to(&mut self, message_end: usize) -> bool {
        if message_end >= self.messages.len() {
            return false;
        }
        self.messages.truncate(message_end);
        self.execution_checkpoint = None;
        // 截断可能落在摘要覆盖的前缀里；索引对不上的缓存留着只会误导下一次校验。
        self.context_summary = None;
        self.updated_at = now();
        true
    }
}

/// 会话列表视图需要的元数据快照，不携带消息正文。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionDigest {
    pub id: Uuid,
    /// 直接分凉来源。旧文件与 Xedit 桥接会话没有它。
    pub started_by: Option<Uuid>,
    pub parent_session_id: Option<Uuid>,
    pub delegation_read_only: bool,
    /// Hide the active delegation edge while retaining immutable ancestry and capabilities.
    pub delegation_detached: bool,
    pub title: String,
    pub workspace: PathBuf,
    pub created_at: u64,
    pub updated_at: u64,
    pub pinned_at: Option<u64>,
    /// 是否存在非空的用户输入（正文非空或带附件）。
    pub has_user_input: bool,
    /// 消息条数。列表视图靠它区分「聊过的」和「点开就没再回来的」。
    pub message_count: usize,
    /// 第一条用户消息的开头。标题生成没跑成时，列表拿它代替一排
    /// 一模一样的 `New session`。
    pub preview: Option<String>,
    /// 会话文件由 Xedit（macOS 桌面版）写出，rs 这边是只读桥接。
    pub bridged: bool,
}

#[derive(Clone, Debug)]
pub struct SessionStore {
    directory: PathBuf,
}

impl SessionStore {
    pub fn new(home: impl AsRef<Path>) -> Self {
        Self {
            directory: home.as_ref().join("sessions"),
        }
    }
    pub fn load(&self, id: Uuid) -> Result<Session, SessionError> {
        self.read(id, false)
    }

    /// Resolve host-owned model attribution independently of an execution worktree.
    /// Legacy children recover their owner through durable ancestry; missing or
    /// cyclic ancestry never falls back to an unrestricted temporary directory.
    pub fn model_policy_context(
        &self,
        session: &Session,
    ) -> Result<crate::provider::ModelPolicyContext, crate::provider::ProviderError> {
        use crate::provider::{ModelPolicyContext, policy::denied};
        if let Some(root) = &session.model_policy_workspace {
            return ModelPolicyContext::for_workspace(root);
        }
        let mut root = session.workspace.clone();
        let mut parent = session.parent_session_id;
        let mut visited = HashSet::from([session.id]);
        while let Some(id) = parent {
            if !visited.insert(id) {
                return Err(denied("session_policy_ancestry_cycle"));
            }
            let source = self
                .load(id)
                .map_err(|_| denied("session_policy_parent_unavailable"))?;
            if let Some(root) = &source.model_policy_workspace {
                return ModelPolicyContext::for_workspace(root);
            }
            root = source.workspace;
            parent = source.parent_session_id;
        }
        ModelPolicyContext::for_workspace(&root)
    }

    /// 加载并算好执行指纹。
    ///
    /// 指纹要序列化整段对话，长会话上一次几十毫秒。只有拿着返回值去 `save`
    /// 的调用方才需要它：基线记的必须是**改动前**的执行状态，而 `save` 看见的
    /// 快照已经是改完的，那时候再算就晚了。轮询、列表、归属校验这些只读路径
    /// 用 [`SessionStore::load`]，不付这个代价。
    pub fn load_baselined(&self, id: Uuid) -> Result<Session, SessionError> {
        self.read(id, true)
    }

    fn read(&self, id: Uuid, baseline: bool) -> Result<Session, SessionError> {
        let local = self.path(id);
        let mut session: Session = if local.exists() {
            serde_json::from_slice(&std::fs::read(local)?)?
        } else if let Some(path) = swift_session_directory(&self.directory)
            .map(|dir| dir.join(format!("{id}.json")))
            .filter(|path| path.exists())
        {
            swift_session(&path)?
        } else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("session {id} not found"),
            )
            .into());
        };
        if session.version != SESSION_VERSION {
            return Err(SessionError::Version(session.version));
        }
        session.restore_subagent_report_sources();
        session.metadata_baseline = Some(if baseline {
            metadata::Metadata::capture(&session)?
        } else {
            metadata::Metadata::capture_scalars(&session)
        });
        Ok(session)
    }
    pub fn latest(&self) -> Result<Option<Session>, SessionError> {
        match self.digests().into_iter().max_by_key(|s| s.updated_at) {
            // 带基线：`latest` 的调用方拿它去续写。
            Some(digest) => Ok(Some(self.load_baselined(digest.id)?)),
            None => Ok(None),
        }
    }
    /// 列出所有会话的元数据。只解析列表视图需要的字段，不物化消息正文，
    /// 并按 (mtime, size) 缓存解析结果——会话目录动辄上百个文件、几十 MB，
    /// 每次轮询全量反序列化会把 CPU 吃满。需要完整会话请用 [`SessionStore::load`]。
    pub fn digests(&self) -> Vec<SessionDigest> {
        let mut values = Vec::new();
        let mut visited = HashSet::new();
        let mut scanned = HashSet::from([self.directory.clone()]);
        for path in json_files(&self.directory) {
            if let Some(digest) = cached_digest(&path, local_digest) {
                visited.insert(path);
                values.push(digest);
            }
        }
        if let Some(directory) = swift_session_directory(&self.directory) {
            for path in json_files(&directory) {
                let Some(digest) = cached_digest(&path, swift_digest) else {
                    continue;
                };
                visited.insert(path);
                if !values.iter().any(|existing| existing.id == digest.id) {
                    values.push(digest);
                }
            }
            scanned.insert(directory);
        }
        // 只清理本次扫过的目录里已消失的文件；别动其它 SessionStore 的缓存。
        digest_cache()
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .retain(|path, _| {
                visited.contains(path)
                    || !path.parent().is_some_and(|parent| scanned.contains(parent))
            });
        values.sort_by_key(|digest| std::cmp::Reverse(digest.updated_at));
        values
    }
    pub fn list(&self) -> Result<Vec<Session>, SessionError> {
        let mut values = Vec::new();
        if let Ok(entries) = std::fs::read_dir(&self.directory) {
            for entry in entries.flatten() {
                if entry.path().extension().and_then(|v| v.to_str()) != Some("json") {
                    continue;
                }
                if let Ok(data) = std::fs::read(entry.path())
                    && let Ok(session) = serde_json::from_slice::<Session>(&data)
                {
                    values.push(session);
                }
            }
        }
        if let Some(directory) = swift_session_directory(&self.directory)
            && let Ok(entries) = std::fs::read_dir(directory)
        {
            for entry in entries.flatten() {
                if entry.path().extension().and_then(|value| value.to_str()) == Some("json")
                    && let Ok(session) = swift_session(&entry.path())
                    && !values.iter().any(|existing| existing.id == session.id)
                {
                    values.push(session);
                }
            }
        }
        for session in &mut values {
            session.restore_subagent_report_sources();
            session.metadata_baseline = Some(metadata::Metadata::capture_scalars(session));
        }
        values.sort_by_key(|s| std::cmp::Reverse(s.updated_at));
        Ok(values)
    }
    pub fn save(&self, session: &mut Session) -> Result<(), SessionError> {
        let _guard = self.lock_session(session.id)?;
        match (session.metadata_baseline.clone(), self.load(session.id)) {
            (Some(baseline), Ok(latest)) => {
                // 基线的执行指纹必须在调用方改动快照之前就算好（`load_baselined`）。
                // 这里看到的快照已经是改完的，再算就把改动记成了「改动前」。
                // 没有指纹的基线按「没动过执行状态」合并：保留磁盘上的那一份。
                baseline.merge(session, &latest)?;
            }
            (None, Ok(_)) => return Err(SessionError::ConcurrentUpdate("missing baseline")),
            (None, Err(SessionError::Io(error)))
                if error.kind() == std::io::ErrorKind::NotFound => {}
            (_, Err(error)) => return Err(error),
        }
        session.updated_at = now();
        self.write(session)?;
        session.metadata_baseline = Some(metadata::Metadata::capture(session)?);
        Ok(())
    }

    /// Read and change a session under the same cross-process lock.
    /// Callers must only change the fields they own; unlike save, this never
    /// writes a snapshot loaded before another writer's update.
    pub fn update(
        &self,
        id: Uuid,
        change: impl FnOnce(&mut Session),
    ) -> Result<Session, SessionError> {
        let _guard = self.lock_session(id)?;
        self.update_locked(id, change)
    }

    /// Publish a background title only if auto-titling still owns the slot and
    /// the stored title has not changed underneath it. Returns `Ok(true)` when
    /// the persisted title text actually changed.
    /// This metadata-only write preserves both the current execution and last activity time.
    pub fn set_summarized_title(
        &self,
        id: Uuid,
        expected: &str,
        title: String,
    ) -> Result<bool, SessionError> {
        let _guard = self.lock_session(id)?;
        let mut session = self.load(id)?;
        if session.title_source.allows_auto_title(&session.title) && session.title == expected {
            let changed = session.title != title;
            session.title = title;
            session.title_source = TitleSource::Summarized;
            self.write(&session)?;
            return Ok(changed);
        }
        Ok(false)
    }

    /// 同 [`SessionStore::update`]，但先确认没有轮次正在执行。
    ///
    /// 执行中的快照会在落盘时整段替换消息，这时候插进去的内容会被盖掉。
    /// 拿不到执行锁就返回 [`SessionError::ConcurrentUpdate`]，调用方决定重试还是放弃。
    pub fn try_update(
        &self,
        id: Uuid,
        change: impl FnOnce(&mut Session),
    ) -> Result<(), SessionError> {
        let _guard = self.lock_session(id)?;
        let _execution = self.acquire_execution(id)?;
        self.update_locked(id, change)?;
        Ok(())
    }

    fn update_locked(
        &self,
        id: Uuid,
        change: impl FnOnce(&mut Session),
    ) -> Result<Session, SessionError> {
        let mut session = self.load_baselined(id)?;
        change(&mut session);
        session.updated_at = now();
        self.write(&session)?;
        session.metadata_baseline = Some(metadata::Metadata::capture(&session)?);
        Ok(session)
    }

    fn lock_session(&self, id: Uuid) -> Result<std::fs::File, SessionError> {
        let directory = self.directory.join(".locks");
        std::fs::create_dir_all(&directory)?;
        let mut options = std::fs::OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        // Lock files retain their inode. Removing them would let another writer
        // lock a replacement while an existing descriptor still owns the old lock.
        let lock = options.open(directory.join(format!("{id}.lock")))?;
        lock.lock()?;
        Ok(lock)
    }

    pub(crate) fn acquire_execution(&self, id: Uuid) -> Result<ExecutionGuard, SessionError> {
        let directory = self.directory.join(".executions");
        std::fs::create_dir_all(&directory)?;
        let mut options = std::fs::OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        // Keep the inode stable across runs. The OS releases ownership on crash;
        // no PID expiry heuristic can steal a still-live execution.
        let guard = options.open(directory.join(format!("{id}.lock")))?;
        guard.try_lock().map_err(|error| match error {
            std::fs::TryLockError::WouldBlock => SessionError::ConcurrentUpdate("active execution"),
            std::fs::TryLockError::Error(error) => SessionError::Io(error),
        })?;
        let guard = ExecutionGuard(guard);
        self.load(id)?;
        Ok(guard)
    }
    /// Refresh execution state after cancellation without overwriting local UI preferences.
    pub fn refresh_execution(&self, session: &mut Session) -> Result<(), SessionError> {
        match self.load(session.id) {
            Ok(saved)
                if saved.execution_checkpoint.is_some()
                    || saved.manual_compression_usage.reported_calls > 0 =>
            {
                if let Some(baseline) = &mut session.metadata_baseline {
                    baseline.refresh_execution(&saved)?;
                }
                execution_state::copy(&saved, session);
            }
            Ok(_) => {}
            Err(SessionError::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        Ok(())
    }
    pub fn record_compression_usage(
        &self,
        id: Uuid,
        usage: &crate::types::Usage,
    ) -> Result<(), SessionError> {
        self.update(id, |session| {
            let total = &mut session.manual_compression_usage;
            total.reported_calls = total.reported_calls.saturating_add(1);
            total.input_tokens = total
                .input_tokens
                .saturating_add(usage.input_tokens.unwrap_or(0));
            total.output_tokens = total
                .output_tokens
                .saturating_add(usage.output_tokens.unwrap_or(0));
        })?;
        Ok(())
    }
    /// 置顶/取消置顶。不改动 `updated_at`，避免打乱最近使用排序；
    /// 对 Xedit 桥接会话就地补丁其 JSON 的 `pinnedAt`（ISO8601），
    /// 不在本地生成会覆盖 Xedit 实时内容的影子副本。
    pub fn set_pinned(&self, id: Uuid, pinned: bool) -> Result<Session, SessionError> {
        let _guard = self.lock_session(id)?;
        let mut session = self.load(id)?;
        session.pinned_at = if pinned { Some(now()) } else { None };
        if let Some(source) = session.swift_source.clone() {
            let mut value: serde_json::Value = serde_json::from_slice(&std::fs::read(&source)?)?;
            let object = value.as_object_mut().ok_or_else(|| {
                serde_json::Error::io(std::io::Error::other("invalid Swift session object"))
            })?;
            match session.pinned_at {
                Some(at) => {
                    object.insert(
                        "pinnedAt".to_owned(),
                        serde_json::Value::String(format_iso8601(at)),
                    );
                }
                None => {
                    object.remove("pinnedAt");
                }
            }
            let temporary = source.with_extension(format!("{}.tmp", Uuid::new_v4()));
            std::fs::write(&temporary, serde_json::to_vec_pretty(&value)?)?;
            std::fs::rename(&temporary, &source)?;
        } else {
            self.write(&session)?;
        }
        // 置顶只动标量字段，但返回的快照可能被调用方再次保存，基线必须完整，
        // 否则下一次保存会把置顶后的执行状态当成「改动前」的基线。
        session.metadata_baseline = Some(metadata::Metadata::capture(&session)?);
        Ok(session)
    }
    fn write(&self, session: &Session) -> Result<(), SessionError> {
        use std::io::Write;
        std::fs::create_dir_all(&self.directory)?;
        let data = serde_json::to_vec_pretty(session)?;
        let temporary = self
            .directory
            .join(format!(".{}.{}.tmp", session.id, Uuid::new_v4()));
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&temporary)?;
        file.write_all(&data)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&temporary, self.path(session.id))?;
        #[cfg(unix)]
        std::fs::File::open(&self.directory)?.sync_all()?;
        Ok(())
    }
    pub fn delete(&self, id: Uuid) -> Result<bool, SessionError> {
        let _guard = self.lock_session(id)?;
        let path = self.path(id);
        if !path.exists() {
            return Ok(false);
        }
        std::fs::remove_file(path)?;
        Ok(true)
    }
    /// 会话文件的位置。只给需要按文件指纹判断「变没变」的调用方，
    /// 比如轮询路径上的归属校验缓存。
    pub fn path(&self, id: Uuid) -> PathBuf {
        self.directory.join(format!("{id}.json"))
    }
}

struct CachedDigest {
    fingerprint: (u64, u64),
    digest: SessionDigest,
}

fn digest_cache() -> &'static Mutex<HashMap<PathBuf, CachedDigest>> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, CachedDigest>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn json_files(directory: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return Vec::new();
    };
    entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().and_then(|value| value.to_str()) == Some("json"))
        .collect()
}

/// 文件指纹：修改时间（纳秒）+ 字节数。任一变化都重新解析。
fn fingerprint(metadata: &std::fs::Metadata) -> (u64, u64) {
    let modified = metadata
        .modified()
        .ok()
        .and_then(|value| value.duration_since(UNIX_EPOCH).ok())
        .map(|value| value.as_nanos() as u64)
        .unwrap_or_default();
    (modified, metadata.len())
}

fn cached_digest(
    path: &Path,
    parse: fn(&Path, &std::fs::Metadata) -> Option<SessionDigest>,
) -> Option<SessionDigest> {
    let metadata = std::fs::metadata(path).ok()?;
    let fingerprint = fingerprint(&metadata);
    if let Some(cached) = digest_cache()
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .get(path)
        .filter(|cached| cached.fingerprint == fingerprint)
    {
        return Some(cached.digest.clone());
    }
    let digest = parse(path, &metadata)?;
    digest_cache()
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .insert(
            path.to_path_buf(),
            CachedDigest {
                fingerprint,
                digest: digest.clone(),
            },
        );
    Some(digest)
}

/// 只声明列表视图用得到的字段；`messages` 用探针结构跳过正文的分配。
#[derive(Deserialize)]
struct LocalDigestProbe {
    id: Uuid,
    #[serde(default)]
    started_by: Option<Uuid>,
    #[serde(default)]
    parent_session_id: Option<Uuid>,
    #[serde(default)]
    delegation_read_only: bool,
    #[serde(default)]
    delegation_detached: bool,
    title: String,
    workspace: PathBuf,
    created_at: u64,
    updated_at: u64,
    #[serde(default)]
    pinned_at: Option<u64>,
    #[serde(default)]
    messages: Vec<MessageProbe>,
}

#[derive(Deserialize)]
struct MessageProbe {
    #[serde(default)]
    role: String,
    #[serde(default)]
    source: Option<String>,
    #[serde(default, deserialize_with = "text_preview")]
    content: Option<String>,
    #[serde(default)]
    attachments: Option<Vec<serde::de::IgnoredAny>>,
}

impl MessageProbe {
    fn is_user_input(&self) -> bool {
        self.role == "user"
            && self.source.as_deref() != Some("hostInstruction")
            && (self.content.is_some()
                || self
                    .attachments
                    .as_ref()
                    .is_some_and(|values| !values.is_empty()))
    }
}

/// 第一条用户消息的摘要。标题还是占位符时，列表靠它区分会话。
fn first_user_preview(messages: &[MessageProbe]) -> Option<String> {
    messages
        .iter()
        .filter(|message| message.is_user_input())
        .find_map(|message| message.content.clone())
        .filter(|text| !text.is_empty())
}

/// 摘要里保留的正文长度上限。够列表显示一行，又不至于把上百个会话文件的
/// 全部正文都读进内存——`digests()` 要扫的可能是几十 MB。
const PREVIEW_CHARS: usize = 96;

/// 把任意 JSON 值折叠成"正文的前一小段"，非文本内容只记在不在。
///
/// 原来这里只折叠成 bool，一个字节不分配。改成留一小段是为了让标题还没生成的
/// 会话在列表里也能认得出来——满屏 `New session` 等于没有列表。上限卡死在
/// `PREVIEW_CHARS`，所以增量是每条消息几十字节，不是整篇正文。
fn text_preview<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    struct TextVisitor;
    impl<'de> serde::de::Visitor<'de> for TextVisitor {
        type Value = Option<String>;
        fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
            formatter.write_str("message content")
        }
        fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<Self::Value, E> {
            let trimmed = value.trim();
            Ok((!trimmed.is_empty())
                .then(|| trimmed.chars().take(PREVIEW_CHARS).collect::<String>()))
        }
        fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_none<E: serde::de::Error>(self) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_some<D: serde::Deserializer<'de>>(
            self,
            deserializer: D,
        ) -> Result<Self::Value, D::Error> {
            deserializer.deserialize_any(self)
        }
        fn visit_seq<A: serde::de::SeqAccess<'de>>(
            self,
            mut seq: A,
        ) -> Result<Self::Value, A::Error> {
            // 结构化正文（图文混排等）不拆开取文本：这里只需要知道它非空。
            let mut present = false;
            while seq.next_element::<serde::de::IgnoredAny>()?.is_some() {
                present = true;
            }
            Ok(present.then(String::new))
        }
        fn visit_map<A: serde::de::MapAccess<'de>>(
            self,
            mut map: A,
        ) -> Result<Self::Value, A::Error> {
            let mut present = false;
            while map
                .next_entry::<serde::de::IgnoredAny, serde::de::IgnoredAny>()?
                .is_some()
            {
                present = true;
            }
            Ok(present.then(String::new))
        }
    }
    deserializer.deserialize_any(TextVisitor)
}

fn local_digest(path: &Path, _metadata: &std::fs::Metadata) -> Option<SessionDigest> {
    let probe: LocalDigestProbe = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    Some(SessionDigest {
        id: probe.id,
        started_by: probe.started_by,
        parent_session_id: probe.parent_session_id,
        delegation_read_only: probe.delegation_read_only,
        delegation_detached: probe.delegation_detached,
        title: probe.title,
        workspace: probe.workspace,
        created_at: probe.created_at,
        updated_at: probe.updated_at,
        pinned_at: probe.pinned_at,
        has_user_input: probe.messages.iter().any(MessageProbe::is_user_input),
        message_count: probe.messages.len(),
        preview: first_user_preview(&probe.messages),
        bridged: false,
    })
}

/// Xedit（Swift）写出的会话文件：字段名是 camelCase，时间以文件 mtime 为准。
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SwiftDigestProbe {
    id: Uuid,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    workspace_location: Option<SwiftWorkspaceLocation>,
    #[serde(default)]
    workspace_root_path: Option<String>,
    #[serde(default)]
    pinned_at: Option<String>,
    #[serde(default)]
    messages: Vec<MessageProbe>,
}

#[derive(Deserialize)]
struct SwiftWorkspaceLocation {
    #[serde(default)]
    path: Option<String>,
}

fn swift_digest(path: &Path, metadata: &std::fs::Metadata) -> Option<SessionDigest> {
    let probe: SwiftDigestProbe = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    let workspace = probe
        .workspace_location
        .and_then(|location| location.path)
        .or(probe.workspace_root_path)
        .unwrap_or_else(|| ".".to_owned());
    let updated = fingerprint(metadata).0 / 1_000_000_000;
    Some(SessionDigest {
        id: probe.id,
        started_by: None,
        parent_session_id: None,
        delegation_read_only: false,
        delegation_detached: false,
        title: probe.title.unwrap_or_else(|| "Swift session".to_owned()),
        workspace: PathBuf::from(workspace),
        created_at: updated,
        updated_at: updated,
        pinned_at: probe.pinned_at.as_deref().and_then(parse_iso8601),
        has_user_input: probe.messages.iter().any(MessageProbe::is_user_input),
        message_count: probe.messages.len(),
        preview: first_user_preview(&probe.messages),
        bridged: true,
    })
}

fn swift_session_directory(store_directory: &Path) -> Option<PathBuf> {
    swift_bridge_directory(
        store_directory,
        std::env::var_os("HOME").map(PathBuf::from).as_deref(),
    )
}

/// 桌面 App 把自己的 Session 写在固定的 Application Support 目录里，只有默认
/// 家目录（`~/.willdeep`）下的 Store 才代表"这台机器上这个用户的 CLI 历史"，
/// 才该把它们合并进来。任何别的家目录——测试、`WILLDEEP_HOME`、沙箱——必须保持
/// 自足：既不读别人的 Session，也不为解析它们付出代价（真实机器上这个目录可以
/// 有几百个文件、几十 MB，每次 list 都要全量解析）。
#[cfg(target_os = "macos")]
fn swift_bridge_directory(store_directory: &Path, home: Option<&Path>) -> Option<PathBuf> {
    let home = home?;
    (store_directory == home.join(DEFAULT_HOME_DIRECTORY).join("sessions"))
        .then(|| home.join("Library/Application Support/WillDeep/agent-sessions"))
}

#[cfg(not(target_os = "macos"))]
fn swift_bridge_directory(_store_directory: &Path, _home: Option<&Path>) -> Option<PathBuf> {
    None
}

fn swift_session(path: &Path) -> Result<Session, SessionError> {
    let value: serde_json::Value = serde_json::from_slice(&std::fs::read(path)?)?;
    let id = value
        .get("id")
        .and_then(|value| value.as_str())
        .and_then(|value| Uuid::parse_str(value).ok())
        .ok_or_else(|| serde_json::Error::io(std::io::Error::other("invalid Swift session id")))?;
    let workspace = value
        .get("workspaceLocation")
        .and_then(|value| value.get("path"))
        .and_then(|value| value.as_str())
        .or_else(|| {
            value
                .get("workspaceRootPath")
                .and_then(|value| value.as_str())
        })
        .unwrap_or(".");
    let mut messages = value
        .get("messages")
        .and_then(|value| value.as_array())
        .into_iter()
        .flatten()
        .filter_map(|message| {
            let role = match message.get("role")?.as_str()? {
                "user" => Role::User,
                "assistant" => Role::Assistant,
                "system" => Role::System,
                "tool" => Role::Tool,
                _ => return None,
            };
            let tool_call_id = (role == Role::Tool)
                .then(|| swift_string(message, "toolCallID"))
                .flatten();
            let tool_calls = if role == Role::Assistant {
                swift_tool_calls(message)
            } else {
                Vec::new()
            };
            Some(Message {
                role,
                runtime_turn_id: None,
                source: message
                    .get("source")
                    .and_then(|source| serde_json::from_value(source.clone()).ok()),
                content: message
                    .get("content")
                    .and_then(|value| value.as_str())
                    .unwrap_or_default()
                    .to_owned(),
                // 桌面端会话把思维链存成 reasoningContent / reasoning，导入时带上，
                // 否则续聊的第一条请求就会被 thinking 模型拒掉。
                reasoning: swift_string(message, "reasoningContent")
                    .or_else(|| swift_string(message, "reasoning")),
                tool_call_id,
                tool_calls,
                attachments: Vec::new(),
                // 桌面端会话不记逐条模型，导入后留空，不拿会话模型冒充。
                model: None,
                metadata: None,
            })
        })
        .collect();
    sanitize_tool_history(&mut messages);
    let updated = std::fs::metadata(path)?
        .modified()
        .ok()
        .and_then(|value| value.duration_since(UNIX_EPOCH).ok())
        .map(|value| value.as_secs())
        .unwrap_or_default();
    Ok(Session {
        agent_reports_received: BTreeSet::new(),
        agent_control_requests: BTreeSet::new(),
        metadata_baseline: None,
        version: SESSION_VERSION,
        id,
        title: value
            .get("title")
            .and_then(|value| value.as_str())
            .unwrap_or("Swift session")
            .to_owned(),
        // Xedit 有自己的两级标题流程，桥接过来的标题按既成事实读，不重算。
        title_source: TitleSource::Legacy,
        started_by: None,
        parent_session_id: None,
        delegation_read_only: false,
        delegation_detached: false,
        model_context_window: None,
        model_policy_workspace: Some(PathBuf::from(workspace)),
        workspace: PathBuf::from(workspace),
        profile: None,
        provider_selection_explicit: true,
        magpie_integration: false,
        model: None,
        config: None,
        created_at: updated,
        updated_at: updated,
        pinned_at: value
            .get("pinnedAt")
            .and_then(|value| value.as_str())
            .and_then(parse_iso8601),
        messages,
        current_plan: value
            .get("currentPlan")
            .and_then(|plan| serde_json::from_value(plan.clone()).ok()),
        attention_read: BTreeSet::new(),
        runtime_event_cursor: 0,
        runtime_managed: false,
        goal: None,
        goal_state: None,
        response_style: None,
        compression_generation: 0,
        compression_checkpoint: None,
        context_summary: None,
        manual_compression_usage: CompressionUsage::default(),
        execution_checkpoint: None,
        swift_source: Some(path.to_path_buf()),
    })
}

fn swift_string(value: &serde_json::Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(|value| value.as_str())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

fn swift_tool_calls(message: &serde_json::Value) -> Vec<ToolCall> {
    message
        .get("toolCalls")
        .and_then(|value| value.as_array())
        .into_iter()
        .flatten()
        .filter_map(|call| {
            Some(ToolCall {
                id: swift_string(call, "externalID")?,
                name: swift_string(call, "toolName")?,
                arguments: swift_string(call, "argumentsJSON").unwrap_or_else(|| "{}".to_owned()),
            })
        })
        .collect()
}

#[derive(Debug, thiserror::Error)]
pub enum SessionError {
    #[error("concurrent session update conflicts on {0}; reload before retrying")]
    ConcurrentUpdate(&'static str),
    #[error("unsupported session version {0}")]
    Version(u32),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}
fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

/// 解析 Xedit（Swift `JSONEncoder.dateEncodingStrategy = .iso8601`）写出的
/// UTC 时间戳，如 `2026-08-11T12:34:56Z`；容忍小数秒与 `+00:00` 形式。
fn parse_iso8601(text: &str) -> Option<u64> {
    let text = text.trim();
    let (date, time) = text.split_once('T')?;
    let mut parts = date.splitn(3, '-');
    let year: i64 = parts.next()?.parse().ok()?;
    let month: u32 = parts.next()?.parse().ok()?;
    let day: u32 = parts.next()?.parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let time = time
        .trim_end_matches('Z')
        .trim_end_matches("+00:00")
        .trim_end_matches("+0000");
    let time = time.split_once('.').map(|(v, _)| v).unwrap_or(time);
    let mut parts = time.splitn(3, ':');
    let hour: u64 = parts.next()?.parse().ok()?;
    let minute: u64 = parts.next()?.parse().ok()?;
    let second: u64 = parts.next().unwrap_or("0").parse().ok()?;
    if hour > 23 || minute > 59 || second > 60 {
        return None;
    }
    let days = days_from_civil(year, month, day);
    if days < 0 {
        return None;
    }
    Some(days as u64 * 86_400 + hour * 3_600 + minute * 60 + second)
}

/// 供 CLI 的 webhook 复用：Xedit 的 `willdeep.webhook.v1` 用同一种
/// ISO8601 UTC 表示，两端必须逐字一致。
pub fn format_iso8601(timestamp: u64) -> String {
    let days = (timestamp / 86_400) as i64;
    let seconds = timestamp % 86_400;
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        seconds / 3_600,
        seconds % 3_600 / 60,
        seconds % 60
    )
}

/// `format_iso8601` 的严格反向：接受 `YYYY-MM-DD`（按 00:00:00Z）和 `YYYY-MM-DDTHH:MM:SSZ`。
/// 1970 年之前、不存在的日期（2 月 30 日）、带时区偏移或小数秒的写法都返回 `None`——
/// 审计导出的时间窗宁可拒绝也不能猜。宽松的 Xedit 兼容解析是上面的 `parse_iso8601`，
/// 那个容忍 `+00:00` 与小数秒，但不收纯日期。
pub fn parse_iso8601_utc(text: &str) -> Option<u64> {
    let text = text.trim();
    let (date, time) = match text.split_once('T') {
        Some((date, time)) => (date, Some(time.strip_suffix('Z')?)),
        None => (text, None),
    };
    let mut fields = date.splitn(3, '-');
    let year: i64 = fields.next()?.parse().ok()?;
    let month: u32 = fields.next()?.parse().ok()?;
    let day: u32 = fields.next()?.parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let days = days_from_civil(year, month, day);
    if days < 0 || civil_from_days(days) != (year, month, day) {
        return None;
    }
    let mut seconds = 0;
    if let Some(time) = time {
        let mut fields = time.splitn(3, ':');
        let hour: u64 = fields.next()?.parse().ok()?;
        let minute: u64 = fields.next()?.parse().ok()?;
        let second: u64 = fields.next()?.parse().ok()?;
        if hour > 23 || minute > 59 || second > 59 {
            return None;
        }
        seconds = hour * 3_600 + minute * 60 + second;
    }
    Some(days as u64 * 86_400 + seconds)
}

// Howard Hinnant 的 days_from_civil / civil_from_days 算法（公历、以 1970-01-01 为第 0 天）。
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let yoe = (year - era * 400) as u64;
    let doy =
        (153 * (if month > 2 { month - 3 } else { month + 9 }) as u64 + 2) / 5 + day as u64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe as i64 - 719_468
}

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let days = days + 719_468;
    let era = days.div_euclid(146_097);
    let doe = (days - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if month <= 2 { year + 1 } else { year }, month, day)
}
#[cfg(test)]
mod iso8601_tests {
    use super::*;

    #[test]
    fn strict_parse_is_the_inverse_of_format() {
        for timestamp in [0, 86_399, 951_782_400, 1_789_000_000, 4_102_444_800] {
            assert_eq!(
                parse_iso8601_utc(&format_iso8601(timestamp)),
                Some(timestamp)
            );
        }
        assert_eq!(parse_iso8601_utc("2026-09-20"), Some(1_789_862_400));
        assert_eq!(
            parse_iso8601_utc(" 2026-09-20T03:30:00Z "),
            Some(1_789_862_400 + 3 * 3_600 + 30 * 60)
        );
    }

    #[test]
    fn strict_parse_rejects_dates_that_do_not_exist_or_are_ambiguous() {
        for text in [
            "",
            "2026-02-30",
            "2026-13-01",
            "1969-12-31",
            "2026-09-20T03:30:00+08:00",
            "2026-09-20T03:30:00+00:00",
            "2026-09-20T03:30:00.5Z",
            "2026-09-20T24:00:00Z",
            "2026/09/20",
            "yesterday",
        ] {
            assert_eq!(parse_iso8601_utc(text), None, "{text:?}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_subagent_receipt_is_hidden_without_changing_user_quotations() {
        use crate::types::MessageSource;
        let root = std::env::temp_dir().join(format!("willdeep-report-{}", Uuid::new_v4()));
        let store = SessionStore::new(&root);
        let mut session = Session::new(root.clone(), None, "parent");
        let agent_id = Uuid::new_v4();
        let run_id = Uuid::new_v4();
        let report = Message::subagent_report(agent_id, run_id, "private worker evidence");
        let quoted = Message::user(&report.content);
        session.messages = vec![Message::user(&report.content), quoted];
        session.agent_reports_received.insert(run_id);
        store.save(&mut session).unwrap();

        let mut reopened = store.load_baselined(session.id).unwrap();
        assert_eq!(reopened.messages[0].source, report.source);
        assert_eq!(reopened.messages[0].content, report.content);
        assert_eq!(
            reopened.messages[1].source,
            Some(MessageSource::OperatorInput)
        );
        let transcript = crate::conversation::project(&reopened.messages, None);
        assert_eq!(transcript.len(), 1);
        assert_eq!(transcript[0].content, report.content);
        reopened.messages.push(Message::user("follow-up"));
        store.save(&mut reopened).unwrap();
        assert_eq!(store.load(session.id).unwrap().messages.len(), 3);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn stale_execution_save_preserves_newer_metadata() {
        let root = std::env::temp_dir().join(format!("willdeep-stale-{}", Uuid::new_v4()));
        let store = SessionStore::new(&root);
        let mut original = Session::new(root.clone(), None, "initial");
        store.save(&mut original).unwrap();
        let mut stale = store.load_baselined(original.id).unwrap();
        store
            .update(original.id, |session| {
                session.title = "user renamed".into();
                session.title_source = TitleSource::User;
                session.model = Some("new model".into());
                session.provider_selection_explicit = false;
                session.magpie_integration = true;
            })
            .unwrap();
        store.set_pinned(original.id, true).unwrap();
        stale
            .messages
            .push(Message::assistant("new execution result", Vec::new()));
        store.save(&mut stale).unwrap();
        let saved = store.load(original.id).unwrap();
        assert_eq!(saved.title, "user renamed");
        assert_eq!(saved.title_source, TitleSource::User);
        assert_eq!(saved.model.as_deref(), Some("new model"));
        assert!(!saved.provider_selection_explicit);
        assert!(saved.magpie_integration);
        assert!(saved.pinned_at.is_some());
        assert_eq!(
            saved.messages.last().unwrap().content,
            "new execution result"
        );
        assert_eq!(stale.title, saved.title);
        let json = serde_json::to_value(saved).unwrap();
        assert!(json.get("metadata_baseline").is_none());
        std::fs::remove_dir_all(root).unwrap();
    }

    /// 分凉来源是身份，不是对话内容：后写的快照没带它，不能把已经记下的来源抹掉；
    /// 分凉快照本身也不继承母会话的来源。
    #[test]
    fn started_by_survives_a_later_save_and_forks_do_not_inherit_it() {
        let root = std::env::temp_dir().join(format!("willdeep-lineage-{}", Uuid::new_v4()));
        let store = SessionStore::new(&root);
        let mut parent = Session::new(root.clone(), None, "parent");
        let parent_id = parent.id;
        store.save(&mut parent).unwrap();

        let mut child = parent.fork_snapshot();
        assert_eq!(child.started_by, None, "快照不带母会话的来源");
        child.started_by = Some(parent_id);
        store.save(&mut child).unwrap();

        let mut stale = store.load_baselined(child.id).unwrap();
        stale.started_by = None;
        stale
            .messages
            .push(Message::assistant("later execution", Vec::new()));
        store.save(&mut stale).unwrap();
        let saved = store.load(child.id).unwrap();
        assert_eq!(saved.started_by, Some(parent_id));
        assert_eq!(saved.messages.last().unwrap().content, "later execution");

        let grandchild = saved.fork_snapshot();
        assert_eq!(grandchild.started_by, None, "再分凉一次不能继承祖父");

        let digest = store
            .digests()
            .into_iter()
            .find(|digest| digest.id == child.id)
            .unwrap();
        assert_eq!(digest.started_by, Some(parent_id));

        // 这个字段出现之前的文件没有它，读出来是空，列表也不能因此少一条。
        let legacy = serde_json::json!({
            "version": saved.version,
            "id": Uuid::new_v4(),
            "title": "old",
            "workspace": root,
            "created_at": 1,
            "updated_at": 2,
            "messages": []
        });
        let decoded: Session = serde_json::from_value(legacy.clone()).unwrap();
        assert_eq!(decoded.started_by, None);
        std::fs::write(
            root.join("sessions").join(format!("{}.json", decoded.id)),
            serde_json::to_vec(&legacy).unwrap(),
        )
        .unwrap();
        assert!(
            store.digests().iter().any(|digest| digest.id == decoded.id),
            "缺字段的旧会话不能从列表里消失"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn automatic_title_cannot_overwrite_a_concurrent_user_title() {
        let root = std::env::temp_dir().join(format!("willdeep-title-race-{}", Uuid::new_v4()));
        let store = SessionStore::new(&root);
        let mut session = Session::new(root.clone(), None, "initial");
        store.save(&mut session).unwrap();
        let mut automatic = store.load_baselined(session.id).unwrap();
        store
            .update(session.id, |session| {
                session.title = "my title".into();
                session.title_source = TitleSource::User;
            })
            .unwrap();
        automatic.title = "automatic title".into();
        automatic.title_source = TitleSource::Summarized;
        automatic
            .messages
            .push(Message::assistant("saved result", Vec::new()));
        store.save(&mut automatic).unwrap();
        assert_eq!(automatic.title, "my title");
        assert_eq!(automatic.title_source, TitleSource::User);
        assert_eq!(store.load(session.id).unwrap().messages.len(), 1);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn conflicting_metadata_save_fails_without_overwriting_disk() {
        let root = std::env::temp_dir().join(format!("willdeep-conflict-{}", Uuid::new_v4()));
        let store = SessionStore::new(&root);
        let mut session = Session::new(root.clone(), None, "initial");
        store.save(&mut session).unwrap();
        let mut stale = store.load_baselined(session.id).unwrap();
        store
            .update(session.id, |session| session.title = "newer title".into())
            .unwrap();
        stale.title = "conflicting title".into();
        stale.messages.push(Message::user("must not be persisted"));
        assert!(matches!(
            store.save(&mut stale),
            Err(SessionError::ConcurrentUpdate("title"))
        ));
        let saved = store.load(session.id).unwrap();
        assert_eq!(saved.title, "newer title");
        assert!(saved.messages.is_empty());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn concurrent_updates_preserve_execution_title_and_pin() {
        let root = std::env::temp_dir().join(format!("willdeep-session-lock-{}", Uuid::new_v4()));
        let store = SessionStore::new(&root);
        let mut session = Session::new(root.clone(), None, "initial");
        store.save(&mut session).unwrap();
        let id = session.id;
        std::thread::scope(|scope| {
            for _ in 0..3 {
                let root = &root;
                scope.spawn(move || {
                    let writer = SessionStore::new(root);
                    for _ in 0..25 {
                        writer
                            .update(id, |session| {
                                session
                                    .execution_checkpoint
                                    .get_or_insert_with(Default::default)
                                    .turns += 1;
                            })
                            .unwrap();
                    }
                });
            }
            let root = &root;
            scope.spawn(move || {
                let writer = SessionStore::new(root);
                for index in 0..25 {
                    writer
                        .update(id, |session| {
                            session.title = format!("title {index}");
                            session.title_source = TitleSource::User;
                        })
                        .unwrap();
                    writer.set_pinned(id, true).unwrap();
                }
            });
        });
        let saved = store.load(id).unwrap();
        assert_eq!(saved.execution_checkpoint.unwrap().turns, 75);
        assert_eq!(saved.title, "title 24");
        assert_eq!(saved.title_source, TitleSource::User);
        assert!(saved.pinned_at.is_some());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn atomically_round_trips_session() {
        let root = std::env::temp_dir().join(format!("willdeep-session-{}", Uuid::new_v4()));
        let store = SessionStore::new(&root);
        let mut session = Session::new(root.clone(), None, "hello session");
        session.config = Some(root.join("config.toml"));
        session.model = Some("test-model".to_owned());
        session.goal = Some("finish the migration".to_owned());
        session.response_style = Some(ResponseStyle::Detailed);
        session.messages.push(Message::user_with_attachments(
            "hello",
            vec![crate::MessageAttachment::Image {
                name: "test.png".to_owned(),
                media_type: "image/png".to_owned(),
                data: "YWJj".to_owned(),
                width: 1,
                height: 1,
            }],
        ));
        store.save(&mut session).unwrap();
        let loaded = store.load(session.id).unwrap();
        assert_eq!(loaded.config, session.config);
        assert_eq!(loaded.model, session.model);
        assert_eq!(loaded.goal, session.goal);
        assert_eq!(loaded.response_style, session.response_style);
        assert_eq!(loaded.compression_generation, 0);
        assert_eq!(loaded.messages.len(), 1);
        assert_eq!(loaded.messages[0].attachments.len(), 1);
        assert!(loaded.attention_read.is_empty());
        session.attention_read.insert("job_123".to_owned());
        store.save(&mut session).unwrap();
        assert!(
            store
                .load(session.id)
                .unwrap()
                .attention_read
                .contains("job_123")
        );
        assert!(store.delete(session.id).unwrap());
        assert!(!store.delete(session.id).unwrap());
        assert!(store.load(session.id).is_err());
        std::fs::remove_dir_all(root).unwrap();
    }

    /// 默认简洁：只有显式选过 `Detailed` 的会话才退回每阶段一句正文。
    /// 存盘格式也要钉住，`/verbose` 写的就是这个字符串。
    #[test]
    fn short_is_the_default_reply_style() {
        assert!(ResponseStyle::uses_short(None));
        assert!(ResponseStyle::uses_short(Some(ResponseStyle::Short)));
        assert!(!ResponseStyle::uses_short(Some(ResponseStyle::Detailed)));
        assert_eq!(
            serde_json::to_string(&ResponseStyle::Detailed).unwrap(),
            "\"detailed\""
        );
        assert_eq!(
            serde_json::from_str::<ResponseStyle>("\"short\"").unwrap(),
            ResponseStyle::Short
        );
    }

    #[test]
    fn digest_carries_the_first_user_message_for_untitled_sessions() {
        let root =
            std::env::temp_dir().join(format!("willdeep-session-preview-{}", Uuid::new_v4()));
        let store = SessionStore::new(&root);
        let mut session = Session::new(root.clone(), None, "New session");
        store.save(&mut session).unwrap();
        let id = session.id;
        let digest = || {
            store
                .digests()
                .into_iter()
                .find(|digest| digest.id == id)
                .expect("digest for the saved session")
        };
        // 一条消息都没有时无从预览。
        assert_eq!(digest().preview, None);

        // 助手消息不算：列表要显示的是「用户说了什么」。
        session
            .messages
            .push(Message::assistant("welcome", Vec::new()));
        store.save(&mut session).unwrap();
        assert_eq!(digest().preview, None);

        session
            .messages
            .push(Message::user("这个项目是做啥的，分析一下技术架构"));
        session.messages.push(Message::user("第二条不该被选中"));
        store.save(&mut session).unwrap();
        assert_eq!(
            digest().preview.as_deref(),
            Some("这个项目是做啥的，分析一下技术架构")
        );

        // 摘要有硬上限：digests() 要扫的可能是几十 MB，不能把正文整篇读进来。
        let mut long = Session::new(root.clone(), None, "New session");
        long.messages.push(Message::user("永".repeat(400)));
        store.save(&mut long).unwrap();
        let preview = store
            .digests()
            .into_iter()
            .find(|digest| digest.id == long.id)
            .and_then(|digest| digest.preview)
            .expect("preview");
        assert_eq!(preview.chars().count(), PREVIEW_CHARS);

        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn digest_reports_user_input_and_reuses_the_cache_until_the_file_changes() {
        let root = std::env::temp_dir().join(format!("willdeep-session-digest-{}", Uuid::new_v4()));
        let store = SessionStore::new(&root);
        let mut session = Session::new(root.clone(), None, "New session");
        store.save(&mut session).unwrap();
        let id = session.id;
        let digest = || {
            store
                .digests()
                .into_iter()
                .find(|digest| digest.id == id)
                .expect("digest for the saved session")
        };
        assert!(!digest().has_user_input);

        session
            .messages
            .push(Message::assistant("welcome", Vec::new()));
        store.save(&mut session).unwrap();
        assert!(!digest().has_user_input);

        // 只有附件、没有正文，也算用户输入。
        session.messages.push(Message::user_with_attachments(
            "",
            vec![crate::MessageAttachment::Text {
                name: "notes.txt".to_owned(),
                content: "context".to_owned(),
            }],
        ));
        store.save(&mut session).unwrap();
        assert!(digest().has_user_input);

        session.messages.push(Message::user("hello"));
        store.save(&mut session).unwrap();
        let current = digest();
        assert!(current.has_user_input);
        assert_eq!(current.title, session.title);
        assert_eq!(current.updated_at, session.updated_at);

        // 文件没动时走缓存，结果必须与上一轮完全一致。
        assert_eq!(digest(), current);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn digest_drops_cache_entries_for_deleted_sessions() {
        let root = std::env::temp_dir().join(format!("willdeep-session-prune-{}", Uuid::new_v4()));
        let store = SessionStore::new(&root);
        let mut session = Session::new(root.clone(), None, "temporary");
        store.save(&mut session).unwrap();
        let path = store.path(session.id);
        assert!(store.digests().iter().any(|digest| digest.id == session.id));
        assert!(
            digest_cache()
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .contains_key(&path)
        );
        assert!(store.delete(session.id).unwrap());
        assert!(!store.digests().iter().any(|digest| digest.id == session.id));
        assert!(
            !digest_cache()
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .contains_key(&path)
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn pins_session_without_touching_updated_at() {
        let root = std::env::temp_dir().join(format!("willdeep-session-pin-{}", Uuid::new_v4()));
        let store = SessionStore::new(&root);
        let mut session = Session::new(root.clone(), None, "pin me");
        store.save(&mut session).unwrap();
        let saved_updated_at = store.load(session.id).unwrap().updated_at;
        let pinned = store.set_pinned(session.id, true).unwrap();
        assert!(pinned.pinned_at.is_some());
        let loaded = store.load(session.id).unwrap();
        assert_eq!(loaded.pinned_at, pinned.pinned_at);
        assert_eq!(loaded.updated_at, saved_updated_at);
        let unpinned = store.set_pinned(session.id, false).unwrap();
        assert_eq!(unpinned.pinned_at, None);
        assert_eq!(store.load(session.id).unwrap().pinned_at, None);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn bridges_desktop_sessions_only_for_the_default_home() {
        let home = PathBuf::from("/Users/tester");
        let bridged = home.join("Library/Application Support/WillDeep/agent-sessions");

        let default_home_store = home.join(DEFAULT_HOME_DIRECTORY).join("sessions");
        assert_eq!(
            swift_bridge_directory(&default_home_store, Some(&home)),
            cfg!(target_os = "macos").then_some(bridged)
        );

        // 自定义家目录（测试、WILLDEEP_HOME、沙箱）必须自足，不去碰桌面 App 的 Session。
        for foreign in [
            PathBuf::from("/tmp/willdeep-test-home/sessions"),
            home.join("other-home").join("sessions"),
        ] {
            assert_eq!(swift_bridge_directory(&foreign, Some(&home)), None);
        }
        assert_eq!(swift_bridge_directory(&default_home_store, None), None);
    }

    /// Xedit 写的会话文件用 camelCase、时间戳是 ISO8601、正文键叫 `content`。
    /// 列表视图要从里面读出标题、工作区和消息数，并且认出它是桥接来的——
    /// 桥接会话在 rs 这边是只读的，UI 得能把这件事标出来。
    #[test]
    fn desktop_session_files_yield_a_readable_digest() {
        let root = std::env::temp_dir().join(format!("willdeep-swift-digest-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let id = Uuid::new_v4();
        let path = root.join(format!("{id}.json"));
        std::fs::write(
            &path,
            serde_json::json!({
                "id": id,
                "title": "代码提交一下。",
                "workspaceLocation": {"path": "/Users/tester/Sites/willdeep-rs"},
                "pinnedAt": "2026-08-11T00:00:00Z",
                "messages": [
                    {"role": "user", "content": "代码提交一下。"},
                    {"role": "assistant", "content": "好的"},
                ],
            })
            .to_string(),
        )
        .unwrap();

        let digest = cached_digest(&path, swift_digest).expect("Swift digest");
        assert_eq!(digest.id, id);
        assert_eq!(digest.title, "代码提交一下。");
        assert_eq!(
            digest.workspace,
            PathBuf::from("/Users/tester/Sites/willdeep-rs")
        );
        assert_eq!(digest.message_count, 2);
        assert!(digest.has_user_input);
        assert!(digest.bridged, "desktop sessions must be marked read-only");
        assert_eq!(digest.pinned_at, Some(1_786_406_400));

        // 没有标题的会话仍要出现在列表里，只是叫占位名——不能整条被丢掉。
        let untitled = Uuid::new_v4();
        let untitled_path = root.join(format!("{untitled}.json"));
        std::fs::write(
            &untitled_path,
            serde_json::json!({"id": untitled, "messages": []}).to_string(),
        )
        .unwrap();
        let digest = cached_digest(&untitled_path, swift_digest).expect("untitled Swift digest");
        assert_eq!(digest.title, "Swift session");
        assert_eq!(digest.message_count, 0);
        std::fs::remove_dir_all(root).unwrap();
    }

    /// 桥接会话读进来时按 `Legacy` 记：Xedit 有自己的两级标题流程，rs 这边
    /// 不该在别人的会话上再跑一遍自动改名。
    #[test]
    fn bridged_sessions_keep_their_desktop_title() {
        let root = std::env::temp_dir().join(format!("willdeep-swift-load-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let id = Uuid::new_v4();
        let path = root.join(format!("{id}.json"));
        std::fs::write(
            &path,
            serde_json::json!({
                "id": id,
                "title": "排查 CPU 负载",
                "workspaceRootPath": "/Users/tester/Sites/tokenhub",
                "messages": [{"role": "user", "content": "top 一下"}],
            })
            .to_string(),
        )
        .unwrap();

        let session = swift_session(&path).expect("Swift session");
        assert_eq!(session.title, "排查 CPU 负载");
        assert_eq!(session.title_source, TitleSource::Legacy);
        assert_eq!(session.swift_source.as_deref(), Some(path.as_path()));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn bridged_sessions_preserve_host_source_and_current_plan() {
        let root = std::env::temp_dir().join(format!("willdeep-swift-source-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("desktop.json");
        std::fs::write(&path, serde_json::json!({
            "id": Uuid::new_v4(), "title": "source regression", "workspaceRootPath": ".",
            "messages": [
                {"role":"user", "source":"hostInstruction", "content":"The previous Goal phase is complete."},
                {"role":"user", "source":"operatorInput", "content":"The previous Goal phase is complete."}
            ],
            "currentPlan": {"status":"executing", "summary":"核验", "steps":[
                {"id":Uuid::new_v4(), "text":"验证接口", "status":"in_progress", "detail":"运行测试"}
            ]}
        }).to_string()).unwrap();
        let session = swift_session(&path).unwrap();
        let items = crate::conversation::project(&session.messages, session.current_plan.as_ref());
        assert_eq!(items[0].role, "system");
        assert_eq!(items[1].role, "user");
        assert_eq!(
            items[2].plan.as_ref().unwrap().steps[0].status,
            crate::conversation::StepStatus::InProgress
        );
        let restored: Session =
            serde_json::from_slice(&serde_json::to_vec(&session).unwrap()).unwrap();
        assert_eq!(restored.current_plan, session.current_plan);
        assert_eq!(restored.messages[0].source, session.messages[0].source);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn stale_metadata_save_preserves_newer_plan_state() {
        let root = std::env::temp_dir().join(format!("willdeep-plan-merge-{}", Uuid::new_v4()));
        let store = SessionStore::new(&root);
        let mut session = Session::new(root.clone(), None, "plan merge");
        store.save(&mut session).unwrap();
        let mut stale = store.load_baselined(session.id).unwrap();
        let (plan, _) =
            crate::conversation::parse_plan_reply("```plan\n1. verify\n```", None).unwrap();
        store
            .update(session.id, |current| {
                current.current_plan = Some(plan.clone())
            })
            .unwrap();
        stale.title = "new title".to_owned();
        stale.title_source = TitleSource::User;
        store.save(&mut stale).unwrap();
        assert_eq!(store.load(session.id).unwrap().current_plan, Some(plan));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn bridged_sessions_preserve_complete_tool_round_trips() {
        let root = std::env::temp_dir().join(format!("willdeep-swift-tools-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let id = Uuid::new_v4();
        let path = root.join(format!("{id}.json"));
        std::fs::write(
            &path,
            serde_json::json!({
                "id": id,
                "title": "检查提交",
                "workspaceRootPath": "/Users/tester/Sites/project",
                "messages": [
                    {"role": "user", "content": "查看提交"},
                    {
                        "role": "assistant",
                        "content": "",
                        "toolCalls": [{
                            "externalID": "swift-call-1",
                            "toolName": "run_command",
                            "argumentsJSON": "{\"command\":\"git log -3\"}"
                        }]
                    },
                    {
                        "role": "tool",
                        "content": "three commits",
                        "toolCallID": "swift-call-1"
                    },
                    {"role": "assistant", "content": "完成"}
                ]
            })
            .to_string(),
        )
        .unwrap();

        let session = swift_session(&path).expect("Swift session with tool history");

        assert_eq!(session.messages.len(), 4);
        assert_eq!(session.messages[1].tool_calls.len(), 1);
        assert_eq!(session.messages[1].tool_calls[0].id, "swift-call-1");
        assert_eq!(session.messages[1].tool_calls[0].name, "run_command");
        assert_eq!(
            session.messages[2].tool_call_id.as_deref(),
            Some("swift-call-1")
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn bridged_sessions_drop_orphan_tool_results() {
        let root = std::env::temp_dir().join(format!("willdeep-swift-orphan-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let id = Uuid::new_v4();
        let path = root.join(format!("{id}.json"));
        std::fs::write(
            &path,
            serde_json::json!({
                "id": id,
                "messages": [
                    {"role": "user", "content": "hello"},
                    {"role": "tool", "content": "legacy output"},
                    {"role": "assistant", "content": "done"}
                ]
            })
            .to_string(),
        )
        .unwrap();

        let session = swift_session(&path).expect("Swift session with legacy orphan");

        assert_eq!(session.messages.len(), 2);
        assert_eq!(session.messages[0].role, Role::User);
        assert_eq!(session.messages[1].role, Role::Assistant);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn parses_and_formats_iso8601_round_trip() {
        assert_eq!(parse_iso8601("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_iso8601("2026-08-11T00:00:00Z"), Some(1_786_406_400));
        assert_eq!(
            parse_iso8601("2026-08-11T12:34:56.789Z"),
            Some(1_786_451_696)
        );
        assert_eq!(
            parse_iso8601("2026-08-11T12:34:56+00:00"),
            parse_iso8601("2026-08-11T12:34:56Z")
        );
        assert_eq!(parse_iso8601("not a date"), None);
        for timestamp in [0, 951_827_696, 1_786_451_696, 4_102_444_799] {
            assert_eq!(parse_iso8601(&format_iso8601(timestamp)), Some(timestamp));
        }
        assert_eq!(format_iso8601(1_786_451_696), "2026-08-11T12:34:56Z");
    }

    #[test]
    fn legacy_session_without_config_remains_readable() {
        let session = Session::new(PathBuf::from("/workspace"), None, "legacy");
        let mut value = serde_json::to_value(session).unwrap();
        value.as_object_mut().unwrap().remove("config");
        value
            .as_object_mut()
            .unwrap()
            .remove("compression_generation");
        value
            .as_object_mut()
            .unwrap()
            .remove("compression_checkpoint");
        let loaded: Session = serde_json::from_value(value).unwrap();
        assert_eq!(loaded.config, None);
        assert_eq!(loaded.compression_generation, 0);
        assert_eq!(loaded.compression_checkpoint, None);
        assert_eq!(loaded.context_summary, None);
    }

    #[test]
    fn records_only_effective_manual_compression() {
        let mut session = Session::new(PathBuf::from("/workspace"), None, "compression");
        session.messages = (0..10)
            .map(|index| Message::user(format!("message {index}")))
            .collect();
        session.context_summary = Some(crate::context_summary::ContextSummary {
            through: 8,
            fingerprint: "stale".to_owned(),
            system_fingerprint: "stale".to_owned(),
            summary: "old summary".to_owned(),
        });
        assert!(session.replace_with_compressed_messages(vec![Message::user("summary")]));
        assert_eq!(session.compression_generation, 1);
        assert_eq!(session.messages.len(), 1);
        // 被摘掉的原文已经不在了，旧摘要覆盖的前缀跟着作废。
        assert!(session.context_summary.is_none());
        assert_eq!(
            session.compression_checkpoint,
            Some(CompressionCheckpoint {
                generation: 1,
                previous_message_count: 10,
                compressed_message_count: 1,
                created_at: session.compression_checkpoint.as_ref().unwrap().created_at,
            })
        );
        assert!(!session.replace_with_compressed_messages(session.messages.clone()));
        assert_eq!(session.compression_generation, 1);
    }

    #[test]
    fn rewinding_drops_the_tail_and_the_execution_checkpoint_but_keeps_the_generation() {
        let mut session = Session::new(PathBuf::from("/workspace"), None, "rewind");
        session.messages = (0..6)
            .map(|index| Message::user(format!("message {index}")))
            .collect();
        assert!(
            session.replace_with_compressed_messages(
                (0..4)
                    .map(|index| Message::user(format!("kept {index}")))
                    .collect()
            )
        );
        session.execution_checkpoint = Some(crate::checkpoint::CheckpointMetadata::default());
        session.context_summary = Some(crate::context_summary::ContextSummary {
            through: 4,
            fingerprint: "stale".to_owned(),
            system_fingerprint: "stale".to_owned(),
            summary: "old summary".to_owned(),
        });
        assert!(session.rewind_to(2));
        assert_eq!(session.messages.len(), 2);
        assert_eq!(session.messages[1].content, "kept 1");
        assert!(session.execution_checkpoint.is_none());
        assert!(
            session.context_summary.is_none(),
            "truncation can cut inside the summarized prefix"
        );
        assert_eq!(
            session.compression_generation, 1,
            "truncation is not a compression"
        );
        assert!(
            !session.rewind_to(2),
            "nothing after the boundary, nothing to do"
        );
        assert!(!session.rewind_to(9));
        assert_eq!(session.messages.len(), 2);
    }
}
