//! 长程自主执行的续推契约（long-horizon.v1 RA1）。
//!
//! 设计文档：`docs/LONG_HORIZON_AUTONOMY.md`（canonical 在 Xedit 仓库）。
//!
//! 核心立场：目标未达 + 预算未尽 = 无条件注入 continuation。模型「不调工具就算完成」
//! 只是一个**候选**停止点，不是终态；只有模型显式声明完成、或预算耗尽，才真的停。
//! 本模块负责判定与话术；证据与快照 IO 委托宿主 resolver，并在 Goal 锁外执行。状态可以
//! 快照成 [`GoalState`] 交给宿主落盘，下次运行再 [`GoalContinuation::restore`] /
//! [`GoalContinuation::park`] 回来：预算与验收清单跨轮次、跨进程累计。

use std::sync::{Arc, Mutex};

mod evidence;
mod evidence_state;
pub use evidence::GoalEvidenceResolver;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

/// 模型声明目标达成的标记。宿主只认这一种显式收口方式。
pub const GOAL_COMPLETE_MARKER: &str = "<goal-status>complete</goal-status>";

/// 退避阶梯：连续无进展轮次达到该值前，只做引导。
const GUIDANCE_ROUNDS: u32 = 2;
/// 连续无进展轮次达到该值前，做只读对账；之后进入退避档。
const RECONCILE_ROUNDS: u32 = 4;
/// 退避档的真实等待：1 分钟、5 分钟，之后封顶 15 分钟。
const BACKOFF_DELAYS: [Duration; 3] = [
    Duration::from_secs(60),
    Duration::from_secs(5 * 60),
    Duration::from_secs(15 * 60),
];

/// 默认 wall-clock 预算：4 小时一段（设计文档 §7 假设 1）。
pub const DEFAULT_WALL_CLOCK_BUDGET: Duration = Duration::from_secs(4 * 60 * 60);
/// 默认续推次数上限。这是防失控的兜底，不是主要闸门——主要闸门是 wall-clock。
pub const DEFAULT_MAX_CONTINUATIONS: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GoalBudget {
    pub wall_clock: Option<Duration>,
    pub max_continuations: usize,
    /// 整个目标（跨轮次、跨重启）主 Agent 用掉的 token 上限；`None` 不限。
    pub max_tokens: Option<u64>,
}

impl Default for GoalBudget {
    fn default() -> Self {
        Self {
            wall_clock: Some(DEFAULT_WALL_CLOCK_BUDGET),
            max_continuations: DEFAULT_MAX_CONTINUATIONS,
            max_tokens: None,
        }
    }
}

/// 退避阶梯的档位。档位只改变 steering 话术与约束，不改变「继续」这个结论。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContinuationRung {
    /// 1-2 轮无进展：引导模型指名下一个动作。
    Guidance,
    /// 3-4 轮无进展：只读对账，要求用实际状态核对而不是继续猜。
    Reconcile,
    /// 5+ 轮无进展：退避，要求先确认在等什么外部条件，并真的等。
    Backoff,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SoftStopReason {
    WallClock,
    Continuations,
    Tokens,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ContinuationDecision {
    /// 模型显式声明完成，正常收口。
    Complete,
    /// 目标未达且预算未尽：注入 steering 继续干。
    Continue {
        steering: String,
        rung: ContinuationRung,
        /// 退避档的真实等待。引导档与对账档为 `None`。
        delay: Option<Duration>,
    },
    /// 预算耗尽：注入收尾引导，产出状态快照后有序停止。
    SoftStop {
        steering: String,
        reason: SoftStopReason,
    },
    /// 模型声明完成，但还有没满足的验收标准或在跑的 Worker：注入 steering
    /// 点名缺什么，继续干。
    CompletionRejected {
        steering: String,
        open_criteria: usize,
        workers_in_flight: usize,
    },
}

/// 判定所需的一轮观察结果。
#[derive(Clone, Debug, Default)]
pub struct RoundObservation {
    /// 本轮（自上次判定以来）是否有工具成功执行。
    pub tools_executed: usize,
    /// 是否仍有后台任务/子 Agent 存活——「在等一个长 CI」不算卡死。
    pub background_active: bool,
    /// 还在跑的委派 Worker 数。完成门禁要求它为 0：报告还没回来的目标不算完成。
    pub workers_in_flight: usize,
    /// 还没到终态的委派子会话标识。只用于拒绝说明里点名；计数已经含在
    /// `workers_in_flight` 里，完成判定不单独看它。
    pub delegated_sessions: Vec<String>,
}

impl RoundObservation {
    pub fn made_progress(&self) -> bool {
        self.tools_executed > 0
    }
}

/// 目标的收尾状态。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GoalStatus {
    #[default]
    Active,
    /// 模型声明完成且通过了完成门禁。
    Complete,
    /// 预算耗尽，按交接快照收尾。状态留着，之后可以接着做。
    BudgetLimited,
}

/// 一条验收标准。完成必须引用宿主生成、仍与当前快照匹配的真实记录。
/// `evidence` 只解释该记录与标准的关系，不能自证完成。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoalCriterion {
    pub text: String,
    #[serde(default)]
    pub done: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence_ref: Option<String>,
    /// Process-local cache only. Deserialized/legacy text is never verified.
    #[serde(skip)]
    pub evidence_verified: bool,
}

impl GoalCriterion {
    fn satisfied(&self) -> bool {
        self.done && self.evidence_verified && self.evidence_ref.is_some()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepStatus {
    #[default]
    Pending,
    InProgress,
    Done,
    Blocked,
}

impl StepStatus {
    fn label(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::InProgress => "in_progress",
            Self::Done => "done",
            Self::Blocked => "blocked",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoalStep {
    pub title: String,
    #[serde(default)]
    pub status: StepStatus,
}

/// 可持久化的目标状态：随会话落盘，重启 / 换进程后接着算预算、接着对清单。
///
/// `elapsed_ms` 只累计**实际在跑**的时间：轮次之间、进程不在的时候不算。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoalState {
    pub statement: String,
    /// Stable across restore; a newly activated goal receives a fresh identity.
    #[serde(default)]
    pub goal_id: String,
    #[serde(default)]
    pub criteria: Vec<GoalCriterion>,
    #[serde(default)]
    pub steps: Vec<GoalStep>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked_reason: Option<String>,
    #[serde(default)]
    pub status: GoalStatus,
    #[serde(default)]
    pub elapsed_ms: u64,
    #[serde(default)]
    pub continuations: usize,
    /// 主 Agent 为这个目标累计用掉的 token（输入 + 输出），跨轮次、跨重启。
    #[serde(default)]
    pub tokens_used: u64,
    #[serde(default)]
    pub consecutive_no_progress: u32,
    #[serde(default)]
    pub wrap_up_injected: bool,
}

impl GoalState {
    pub fn new(statement: impl Into<String>) -> Self {
        Self {
            statement: statement.into(),
            goal_id: uuid::Uuid::new_v4().to_string(),
            ..Self::default()
        }
    }

    pub fn elapsed(&self) -> Duration {
        Duration::from_millis(self.elapsed_ms)
    }

    /// 还没满足的验收标准，带 1 起的序号。
    pub fn open_criteria(&self) -> Vec<(usize, &GoalCriterion)> {
        self.criteria
            .iter()
            .enumerate()
            .filter(|(_, criterion)| !criterion.satisfied())
            .map(|(index, criterion)| (index + 1, criterion))
            .collect()
    }

    /// 两个写者（TUI 与 daemon）各自带着一份状态回来时，同一目标的计数取
    /// 单调较大者：预算只能往前走，不能被较旧的一份拨回去。
    pub fn merged_over(mut self, previous: Option<&GoalState>) -> Self {
        // Legacy records may merge only with another legacy record. Once a
        // runtime assigns an identity, a repeated statement is a new budget.
        if let Some(previous) = previous
            && previous.statement == self.statement
            && previous.goal_id == self.goal_id
        {
            self.elapsed_ms = self.elapsed_ms.max(previous.elapsed_ms);
            self.continuations = self.continuations.max(previous.continuations);
            self.tokens_used = self.tokens_used.max(previous.tokens_used);
        }
        self
    }

    /// 每轮钉在 system 消息里的目标块：压缩摘要不会碰 system 消息，所以目标、
    /// 清单与在飞 Worker 永远不会被摘要掉。
    pub fn render_pin(&self, budget: GoalBudget, workers_in_flight: usize) -> String {
        let mut out = String::from("<goal-state>\n");
        out.push_str(&format!("GOAL: {}\n", self.statement));
        out.push_str(&format!(
            "BUDGET: elapsed {}, continuation {} of {}, wall-clock remaining {}{}\n",
            format_elapsed(self.elapsed()),
            self.continuations,
            budget.max_continuations,
            format_remaining(budget, self.elapsed()),
            format_tokens(self.tokens_used, budget),
        ));
        if self.criteria.is_empty() {
            out.push_str("ACCEPTANCE CRITERIA: none recorded yet. Use `update_plan` to record the concrete, checkable criteria this goal must meet.\n");
        } else {
            out.push_str("ACCEPTANCE CRITERIA:\n");
            for (index, criterion) in self.criteria.iter().enumerate() {
                let mark = if criterion.satisfied() { "x" } else { " " };
                out.push_str(&format!("  {}. [{mark}] {}", index + 1, criterion.text));
                if let Some(evidence) = criterion
                    .evidence
                    .as_deref()
                    .filter(|_| criterion.satisfied())
                {
                    out.push_str(&format!(" — evidence: {}", truncate(evidence, 160)));
                }
                if criterion.satisfied()
                    && let Some(reference) = &criterion.evidence_ref
                {
                    out.push_str(&format!(" — evidence_ref: {}", truncate(reference, 160)));
                }
                out.push('\n');
            }
        }
        if !self.steps.is_empty() {
            out.push_str("PLAN:\n");
            for step in &self.steps {
                out.push_str(&format!("  - [{}] {}\n", step.status.label(), step.title));
            }
        }
        if let Some(reason) = &self.blocked_reason {
            out.push_str(&format!("BLOCKED: {reason}\n"));
        }
        if workers_in_flight > 0 {
            out.push_str(&format!(
                "DELEGATED WORKERS STILL RUNNING: {workers_in_flight}. The goal cannot be declared complete until their reports are back.\n"
            ));
        }
        out.push_str("</goal-state>");
        out
    }
}

fn truncate(text: &str, max_chars: usize) -> String {
    let text = text.trim();
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let mut cut: String = text.chars().take(max_chars).collect();
    cut.push('…');
    cut
}

/// `update_plan` 的参数。所有字段可选：只改给出的部分。
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlanUpdate {
    /// 整组替换验收标准（新定义或重新拆分时用）。已有的完成状态按文本对上号保留。
    #[serde(default)]
    pub criteria: Option<Vec<String>>,
    /// 按 1 起的序号更新验收标准的完成状态。
    #[serde(default)]
    pub checklist: Vec<ChecklistUpdate>,
    /// 整组替换步骤。
    #[serde(default)]
    pub steps: Option<Vec<GoalStep>>,
    /// 阻塞原因；传空字符串清除。
    #[serde(default)]
    pub blocked_reason: Option<String>,
    /// Optional revision of the active goal's wording; never activates a goal.
    #[serde(default)]
    pub goal_statement: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChecklistUpdate {
    pub index: usize,
    pub done: bool,
    #[serde(default)]
    pub evidence: Option<String>,
    #[serde(default)]
    pub evidence_ref: Option<String>,
}

/// 单条验收标准 / 步骤 / 证据的长度上限，免得清单本身把上下文吃掉。
const MAX_PLAN_TEXT_CHARS: usize = 500;
const MAX_GOAL_STATEMENT_CHARS: usize = 4_000;
const MAX_PLAN_ITEMS: usize = 24;

struct ActiveGoal {
    state: GoalState,
    budget: GoalBudget,
    /// 本段开始跑的时刻；暂停（轮次之间）时为 `None`。
    segment_start: Option<Instant>,
    /// 上次判定以来清单有没有变过。更新清单本身就是进展（§2.1）。
    plan_changed: bool,
}

impl ActiveGoal {
    fn new(state: GoalState, budget: GoalBudget, running: bool) -> Self {
        Self {
            state,
            budget,
            segment_start: running.then(Instant::now),
            plan_changed: false,
        }
    }

    fn elapsed(&self) -> Duration {
        self.state.elapsed()
            + self
                .segment_start
                .map(|start| start.elapsed())
                .unwrap_or_default()
    }

    /// 把在跑的这一段折进累计时长，得到一份可落盘的状态。
    fn snapshot(&self) -> GoalState {
        let mut state = self.state.clone();
        state.elapsed_ms = self.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;
        state
    }

    fn pause(&mut self) {
        self.state = self.snapshot();
        self.segment_start = None;
    }
}

#[derive(Default)]
struct Slots {
    /// Changes whenever a writer could invalidate an out-of-lock validation.
    revision: u64,
    resolver: Option<Arc<dyn GoalEvidenceResolver>>,
    active: Option<ActiveGoal>,
    /// 从会话里读回来、但还没被本轮确认的目标：只有本轮带着同一句目标来，
    /// 才接着用它的计数与清单；没带就不激活，免得已关掉的目标「复活」。
    parked: Option<GoalState>,
    /// 刚刚收尾的目标（完成 / 预算耗尽），留给持久化写回最终状态。
    finished: Option<GoalState>,
    /// Agent 是否在跑一轮。计时只在跑的时候走。
    running: bool,
}

/// 跨 turn 共享的 Goal 续推句柄。
///
/// 沿用 [`crate::AgentInstructionInbox`] 的既有模式：Agent 在 build 时持有 `Arc`，
/// 前端（TUI `/goal`、Web、daemon）在运行期改写内部状态，无需重建 Agent。
#[derive(Default)]
pub struct GoalContinuation {
    slots: Mutex<Slots>,
    /// 新激活或恢复的目标用的预算（`[agent] goal_*` 配置）。
    default_budget: GoalBudget,
}

impl GoalContinuation {
    pub fn new() -> Self {
        Self::default()
    }

    /// 带配置预算的句柄。
    pub fn with_default_budget(budget: GoalBudget) -> Self {
        Self {
            default_budget: budget,
            ..Self::default()
        }
    }

    pub fn default_budget(&self) -> GoalBudget {
        self.default_budget
    }

    /// 记一次模型调用的 token。没有激活目标时不记。
    pub fn record_tokens(&self, tokens: u64) {
        if let Ok(mut slots) = self.slots.lock()
            && let Some(active) = slots.active.as_mut()
        {
            active.state.tokens_used = active.state.tokens_used.saturating_add(tokens);
            slots.revision = slots.revision.wrapping_add(1);
        }
    }

    /// 激活或替换目标。语句为空视为清除。
    ///
    /// 同一目标重复激活不重置计时与清单；换了目标从零开始。停放着的同一目标
    /// （上次运行留下的持久化状态）在这里被接回来。
    pub fn activate(&self, statement: impl Into<String>, budget: GoalBudget) {
        let statement = statement.into().trim().to_owned();
        if statement.is_empty() {
            self.clear();
            return;
        }
        {
            let Ok(mut slots) = self.slots.lock() else {
                return;
            };
            slots.revision = slots.revision.wrapping_add(1);
            if let Some(active) = slots.active.as_mut()
                && active.state.statement == statement
            {
                active.budget = budget;
            } else {
                let mut state = match slots.parked.take() {
                    Some(parked) if parked.statement == statement => parked,
                    _ => GoalState::new(statement),
                };
                Self::forget_verified(&mut state);
                slots.finished = None;
                let running = slots.running;
                slots.active = Some(ActiveGoal::new(state, budget, running));
            }
        }
        self.sync_evidence_goal();
    }

    /// 用持久化的状态直接恢复为激活目标（宿主已确认这就是当前目标时用）。
    /// 已收尾的状态不恢复。
    pub fn restore(&self, mut state: GoalState, budget: GoalBudget) {
        if state.status != GoalStatus::Active || state.statement.trim().is_empty() {
            return;
        }
        Self::forget_verified(&mut state);
        {
            let Ok(mut slots) = self.slots.lock() else {
                return;
            };
            slots.revision = slots.revision.wrapping_add(1);
            slots.parked = None;
            slots.finished = None;
            let running = slots.running;
            slots.active = Some(ActiveGoal::new(state, budget, running));
        }
        self.sync_evidence_goal();
    }

    /// 停放一份持久化状态：等本轮用同一句目标 [`Self::activate`] 时再接回来。
    pub fn park(&self, state: GoalState) {
        if state.status != GoalStatus::Active {
            return;
        }
        if let Ok(mut slots) = self.slots.lock() {
            slots.parked = Some(state);
        }
    }

    /// 一轮开始：计时继续走。
    pub fn resume(&self) {
        if let Ok(mut slots) = self.slots.lock() {
            slots.running = true;
            slots.revision = slots.revision.wrapping_add(1);
            if let Some(active) = slots.active.as_mut()
                && active.segment_start.is_none()
            {
                active.segment_start = Some(Instant::now());
            }
        }
    }

    /// 一轮结束：计时停下，把这段折进累计时长。
    pub fn pause(&self) {
        if let Ok(mut slots) = self.slots.lock() {
            slots.running = false;
            slots.revision = slots.revision.wrapping_add(1);
            if let Some(active) = slots.active.as_mut() {
                active.pause();
            }
        }
    }

    pub fn clear(&self) {
        if let Ok(mut slots) = self.slots.lock() {
            *slots = Slots {
                revision: slots.revision.wrapping_add(1),
                resolver: slots.resolver.clone(),
                running: slots.running,
                ..Slots::default()
            };
        }
        self.sync_evidence_goal();
    }

    pub fn is_active(&self) -> bool {
        self.slots
            .lock()
            .map(|slots| slots.active.is_some())
            .unwrap_or(false)
    }

    pub fn statement(&self) -> Option<String> {
        self.slots.lock().ok().and_then(|slots| {
            slots
                .active
                .as_ref()
                .map(|goal| goal.state.statement.clone())
        })
    }

    /// 可落盘的状态：激活中的目标，或刚收尾的那个（带最终状态）。
    pub fn snapshot(&self) -> Option<GoalState> {
        let (mut state, resolver) = {
            let slots = self.slots.lock().ok()?;
            (
                slots
                    .active
                    .as_ref()
                    .map(ActiveGoal::snapshot)
                    .or_else(|| slots.finished.clone())?,
                slots.resolver.clone(),
            )
        };
        let _ = Self::validate_evidence(&mut state, resolver.as_ref());
        Some(state)
    }

    /// 钉在 system 消息里的目标块；没有激活目标时为 `None`。
    pub fn pin(&self, workers_in_flight: usize) -> Option<String> {
        let (mut state, budget, resolver) = {
            let slots = self.slots.lock().ok()?;
            let active = slots.active.as_ref()?;
            (active.snapshot(), active.budget, slots.resolver.clone())
        };
        let _ = Self::validate_evidence(&mut state, resolver.as_ref());
        Some(state.render_pin(budget, workers_in_flight))
    }

    /// 已经注入过收尾引导——此后模型的第一次自然收口应当被接受。
    pub fn wrap_up_pending(&self) -> bool {
        self.slots
            .lock()
            .map(|slots| {
                slots
                    .active
                    .as_ref()
                    .map(|goal| goal.state.wrap_up_injected)
                    .unwrap_or(false)
            })
            .unwrap_or(false)
    }

    /// 下一轮会落在哪一档。没有激活目标，或收尾引导已经注入过，返回 `None`：
    /// 那一轮不再收窄工具面。
    pub fn current_rung(&self) -> Option<ContinuationRung> {
        let slots = self.slots.lock().ok()?;
        let goal = slots.active.as_ref()?;
        if goal.state.wrap_up_injected {
            return None;
        }
        Some(rung_for(goal.state.consecutive_no_progress))
    }

    /// `update_plan` 工具：改清单、步骤、阻塞原因。返回给模型的回执。
    ///
    /// 校验失败返回 `Err`，什么都不改，也不消耗续推预算。
    pub fn update_plan(&self, update: PlanUpdate) -> Result<String, String> {
        let (mut next, revision, resolver) = {
            let slots = self
                .slots
                .lock()
                .map_err(|_| "goal state is unavailable".to_owned())?;
            let active = slots.active.as_ref().ok_or_else(|| {
                "there is no active goal; update_plan only applies while a /goal is active"
                    .to_owned()
            })?;
            (active.state.clone(), slots.revision, slots.resolver.clone())
        };
        let claimed_indices: Vec<_> = update
            .checklist
            .iter()
            .filter(|item| item.done)
            .map(|item| item.index)
            .collect();
        if let Some(statement) = update.goal_statement {
            let statement = statement.trim();
            if statement.is_empty()
                || statement.chars().count() > MAX_GOAL_STATEMENT_CHARS
                || statement.contains('\0')
            {
                return Err(format!(
                    "goal_statement must contain 1 to {MAX_GOAL_STATEMENT_CHARS} characters and no NUL byte"
                ));
            }
            if next.statement != statement {
                next.statement = statement.to_owned();
                // Evidence is scoped to goal_id. A revised objective must not
                // reuse receipts that proved the previous wording.
                next.goal_id = uuid::Uuid::new_v4().to_string();
                next.criteria.clear();
                next.steps.clear();
                next.blocked_reason = None;
                next.wrap_up_injected = false;
                next.consecutive_no_progress = 0;
            }
        }
        if let Some(criteria) = update.criteria {
            if criteria.len() > MAX_PLAN_ITEMS {
                return Err(format!(
                    "at most {MAX_PLAN_ITEMS} acceptance criteria are allowed"
                ));
            }
            let mut replaced = Vec::with_capacity(criteria.len());
            let mut claimed = vec![false; next.criteria.len()];
            for text in criteria {
                let text = text.trim().to_owned();
                if text.is_empty() || text.chars().count() > MAX_PLAN_TEXT_CHARS {
                    return Err(format!(
                        "each acceptance criterion must contain 1 to {MAX_PLAN_TEXT_CHARS} characters"
                    ));
                }
                // 只有文本逐字相同才保留完成状态与证据：改一个字就是一条新标准，
                // 旧证据证明的是旧文本，不能跟着走。同一条原句重复出现时，每条旧
                // 记录只被认领一次，第二条按新标准从零开始。
                let kept = next
                    .criteria
                    .iter()
                    .zip(claimed.iter_mut())
                    .find(|(existing, taken)| !**taken && existing.text == text)
                    .map(|(existing, taken)| {
                        *taken = true;
                        existing.clone()
                    })
                    .unwrap_or(GoalCriterion {
                        text,
                        ..GoalCriterion::default()
                    });
                replaced.push(kept);
            }
            next.criteria = replaced;
        }
        for item in update.checklist {
            let count = next.criteria.len();
            let criterion = item
                .index
                .checked_sub(1)
                .and_then(|index| next.criteria.get_mut(index))
                .ok_or_else(|| {
                    format!(
                        "checklist index {} is out of range (1 to {count})",
                        item.index
                    )
                })?;
            let evidence = item
                .evidence
                .map(|evidence| evidence.trim().to_owned())
                .filter(|evidence| !evidence.is_empty());
            let evidence_ref = item
                .evidence_ref
                .map(|reference| reference.trim().to_owned())
                .filter(|reference| !reference.is_empty());
            if item.done && evidence_ref.is_none() {
                return Err(format!(
                    "criterion {} cannot be marked done without evidence_ref from a real runtime verification receipt; evidence text is explanation only",
                    item.index
                ));
            }
            if evidence_ref
                .as_ref()
                .is_some_and(|reference| reference.len() > MAX_PLAN_TEXT_CHARS)
            {
                return Err("evidence_ref is too long".into());
            }
            if let Some(evidence) = &evidence
                && evidence.chars().count() > MAX_PLAN_TEXT_CHARS
            {
                return Err(format!(
                    "evidence must be at most {MAX_PLAN_TEXT_CHARS} characters"
                ));
            }
            criterion.done = item.done;
            criterion.evidence = if item.done { evidence } else { None };
            criterion.evidence_ref = if item.done { evidence_ref } else { None };
            criterion.evidence_verified = false;
        }
        if let Some(steps) = update.steps {
            if steps.len() > MAX_PLAN_ITEMS {
                return Err(format!("at most {MAX_PLAN_ITEMS} steps are allowed"));
            }
            if steps.iter().any(|step| {
                step.title.trim().is_empty() || step.title.chars().count() > MAX_PLAN_TEXT_CHARS
            }) {
                return Err(format!(
                    "each step title must contain 1 to {MAX_PLAN_TEXT_CHARS} characters"
                ));
            }
            next.steps = steps;
        }
        if let Some(reason) = update.blocked_reason {
            let reason = reason.trim();
            next.blocked_reason =
                (!reason.is_empty()).then(|| truncate(reason, MAX_PLAN_TEXT_CHARS));
        }
        // Revalidate all retained claims, but reject the transaction only if a
        // completion claimed by this update is invalid. Historical stale refs
        // stay open and cannot block recovery of another item one at a time.
        let validation = Self::validate_evidence(&mut next, resolver.as_ref());
        if claimed_indices.iter().any(|index| {
            next.criteria
                .get(index - 1)
                .is_some_and(|criterion| criterion.done && !criterion.evidence_verified)
        }) {
            return Err(validation
                .err()
                .unwrap_or_else(|| "goal evidence is unavailable".into()));
        }
        let mut slots = self
            .slots
            .lock()
            .map_err(|_| "goal state is unavailable".to_owned())?;
        if slots.revision != revision {
            return Err("goal changed while validating evidence; retry update_plan against the current goal".into());
        }
        slots.revision = slots.revision.wrapping_add(1);
        let active = slots.active.as_mut().ok_or("goal is no longer active")?;
        if next != active.state {
            active.plan_changed = true;
        }
        active.state = next;
        let open = active.state.open_criteria().len();
        let result = format!(
            "Plan updated: {} of {} acceptance criteria met, {} step(s). {}",
            active.state.criteria.len() - open,
            active.state.criteria.len(),
            active.state.steps.len(),
            if active.state.criteria.is_empty() {
                "No acceptance criteria are recorded yet."
            } else if open == 0 {
                "All criteria have current runtime evidence; completion will revalidate the references and workspace snapshot."
            } else {
                "Keep working on the open criteria."
            }
        );
        drop(slots);
        self.sync_evidence_goal();
        Ok(result)
    }

    /// 预算是否已经耗尽：壁钟、续推次数或 token 任一维超限就算。
    ///
    /// 与 [`Self::evaluate`] 里的预算判定用同一套阈值。这里只读不改：
    /// 调工具的轮次也要先问一句，否则模型一直调工具就永远走不到「没调工具」那条收尾路径。
    /// 没有激活目标，或收尾引导已经注入过，返回 `None`。
    pub fn budget_exhausted(&self) -> Option<SoftStopReason> {
        let Ok(guard) = self.slots.lock() else {
            return None;
        };
        let goal = guard.active.as_ref()?;
        if goal.state.wrap_up_injected {
            return None;
        }
        budget_reason(goal, goal.elapsed())
    }

    /// 对一次「模型没有调用工具」的候选停止点做判定。
    ///
    /// 返回 `None` 表示当前没有激活的目标，调用方按原有逻辑正常收口。
    pub fn evaluate(
        &self,
        reply: &str,
        observation: &RoundObservation,
    ) -> Option<ContinuationDecision> {
        let checked = if declares_complete(reply) {
            let (mut state, revision, resolver, needs_validation) = {
                let slots = self.slots.lock().ok()?;
                let active = slots.active.as_ref()?;
                (
                    active.state.clone(),
                    slots.revision,
                    slots.resolver.clone(),
                    !active.state.wrap_up_injected
                        && budget_reason(active, active.elapsed()).is_none(),
                )
            };
            if needs_validation {
                let _ = Self::validate_evidence(&mut state, resolver.as_ref());
            }
            Some((state, revision))
        } else {
            None
        };
        let mut guard = self.slots.lock().ok()?;
        let slots = &mut *guard;
        let revision = slots.revision;
        slots.revision = slots.revision.wrapping_add(1);
        let goal = slots.active.as_mut()?;
        if let Some((checked, expected)) = checked {
            // A concurrent writer must not have its state replaced by our earlier
            // snapshot. Deny completion conservatively and let the next round retry.
            for (index, criterion) in goal.state.criteria.iter_mut().enumerate() {
                criterion.evidence_verified = revision == expected
                    && checked.goal_id == goal.state.goal_id
                    && checked
                        .criteria
                        .get(index)
                        .is_some_and(|c| c.evidence_verified);
            }
        }

        // 收尾引导已注入过：这一轮无论说什么都收口，不再无限追问。状态保留为
        // 「预算耗尽」，以后可以接着做。
        if goal.state.wrap_up_injected {
            let mut finished = goal.snapshot();
            finished.status = GoalStatus::BudgetLimited;
            slots.finished = Some(finished);
            slots.active = None;
            return Some(ContinuationDecision::Complete);
        }

        let elapsed = goal.elapsed();
        if let Some(reason) = budget_reason(goal, elapsed) {
            goal.state.wrap_up_injected = true;
            return Some(ContinuationDecision::SoftStop {
                steering: wrap_up_steering(&goal.state.statement, reason, elapsed),
                reason,
            });
        }
        if declares_complete(reply) {
            let open = goal.state.open_criteria().len();
            // 空清单不是「全过」：没写过可核对条目时，完成标记只是自报。
            if !goal.state.criteria.is_empty() && open == 0 && observation.workers_in_flight == 0 {
                let mut finished = goal.snapshot();
                finished.status = GoalStatus::Complete;
                slots.finished = Some(finished);
                slots.active = None;
                return Some(ContinuationDecision::Complete);
            }
            // 声明完成但门禁不认：照样算一次续推，免得虚报完成变成绕开预算的死循环。
            goal.state.continuations = goal.state.continuations.saturating_add(1);
            goal.plan_changed = false;
            return Some(ContinuationDecision::CompletionRejected {
                steering: rejection_steering(&goal.state, observation),
                open_criteria: open,
                workers_in_flight: observation.workers_in_flight,
            });
        }

        if observation.made_progress() || std::mem::take(&mut goal.plan_changed) {
            goal.state.consecutive_no_progress = 0;
        } else {
            goal.state.consecutive_no_progress =
                goal.state.consecutive_no_progress.saturating_add(1);
        }
        goal.state.continuations = goal.state.continuations.saturating_add(1);

        let rung = rung_for(goal.state.consecutive_no_progress);
        let steering = continuation_steering(
            &goal.state.statement,
            rung,
            elapsed,
            (goal.state.continuations, goal.state.tokens_used),
            goal.budget,
            observation.clone(),
        );
        Some(ContinuationDecision::Continue {
            steering,
            rung,
            delay: backoff_delay(rung, goal.state.consecutive_no_progress),
        })
    }
}

/// 模型声明完成、门禁不认时的引导：点名还缺什么。
fn rejection_steering(state: &GoalState, observation: &RoundObservation) -> String {
    let mut steering = String::from(
        "[goal-completion-rejected] This is an automated harness message, not a user reply.\n\n",
    );
    steering.push_str(&format!("GOAL: {}\n\n", state.statement));
    steering.push_str("You declared the goal complete, but the harness cannot accept that yet:\n");
    if state.criteria.is_empty() {
        steering.push_str(
            "- No acceptance criteria are recorded. Use `update_plan` to record the concrete, checkable criteria this goal must meet before declaring completion.\n",
        );
    }
    let open = state.open_criteria();
    if !open.is_empty() {
        steering.push_str("- These acceptance criteria are not marked done with evidence:\n");
        for (index, criterion) in &open {
            steering.push_str(&format!("  {index}. {}\n", criterion.text));
        }
    }
    if observation.workers_in_flight > 0 {
        steering.push_str(&format!(
            "- {} delegated worker(s) are still running. Wait for their reports with `await_agents` (or stop them deliberately) before declaring completion.\n",
            observation.workers_in_flight
        ));
        if !observation.delegated_sessions.is_empty() {
            steering.push_str(
                "  These delegated sessions have not reached a terminal state; their result is not in your history yet:\n",
            );
            for session in &observation.delegated_sessions {
                steering.push_str(&format!("  - {session}\n"));
            }
        }
    }
    steering.push_str(
        "\nEither finish the open work, or, if a criterion is already met, verify it now and record the evidence with `update_plan` (checklist index, done=true, evidence_ref from the runtime receipt; evidence is optional explanation). \
If a criterion turned out to be wrong or impossible, say so explicitly and replace the criteria with `update_plan` — do not mark it done without proof. \
Then declare completion again.\n",
    );
    steering
}

/// 壁钟、续推次数、token 三道预算，按这个顺序取第一道超限的。都没超返回 `None`。
fn budget_reason(goal: &ActiveGoal, elapsed: Duration) -> Option<SoftStopReason> {
    if let Some(limit) = goal.budget.wall_clock
        && elapsed >= limit
    {
        return Some(SoftStopReason::WallClock);
    }
    if goal.state.continuations >= goal.budget.max_continuations {
        return Some(SoftStopReason::Continuations);
    }
    if let Some(limit) = goal.budget.max_tokens
        && goal.state.tokens_used >= limit
    {
        return Some(SoftStopReason::Tokens);
    }
    None
}

fn rung_for(consecutive_no_progress: u32) -> ContinuationRung {
    if consecutive_no_progress == 0 || consecutive_no_progress <= GUIDANCE_ROUNDS {
        ContinuationRung::Guidance
    } else if consecutive_no_progress <= RECONCILE_ROUNDS {
        ContinuationRung::Reconcile
    } else {
        ContinuationRung::Backoff
    }
}

/// 退避档第 1、2、3 次起分别等 1、5、15 分钟，之后封顶 15 分钟。
/// 其他档不等。
fn backoff_delay(rung: ContinuationRung, consecutive_no_progress: u32) -> Option<Duration> {
    if rung != ContinuationRung::Backoff {
        return None;
    }
    let step = usize::try_from(consecutive_no_progress.saturating_sub(RECONCILE_ROUNDS + 1))
        .unwrap_or(BACKOFF_DELAYS.len());
    Some(BACKOFF_DELAYS[step.min(BACKOFF_DELAYS.len() - 1)])
}

/// 对账档与退避档只留只读核对：写文件、跑命令、派工、建工作区、
/// 调外部工具和问用户都不执行。引导档不收窄。
///
/// 白名单对着 `ToolRegistry::definitions` 来：只放不产生新动作的工具。
/// 查状态（`get_session_task`、`list_workspace_sessions`、`read_session_messages`、
/// `workflow_read`、`agent_library_read`、`configuration_read`）也在其中。
/// `await_agents` 是在收已经派出的工人，`update_plan` 是在改清单，都不算新动作。
/// 没有名字的工具按拦下处理：新工具默认不能绕过这一档。
pub fn rung_blocks_tool(rung: ContinuationRung, tool: &str) -> bool {
    if !matches!(
        rung,
        ContinuationRung::Reconcile | ContinuationRung::Backoff
    ) {
        return false;
    }
    !matches!(
        tool,
        "read_file"
            | "view_image"
            | "read_tool_output"
            | "grep_files"
            | "search_files"
            | "list_directory"
            | "list_skills"
            | "read_skill"
            | "git_status"
            | "git_diff"
            | "git_log"
            | "git_blame"
            | "list_worktrees"
            | "get_job_output"
            | "list_agent_recoveries"
            | "list_mcp_tools"
            | "board_read"
            | "get_session_task"
            | "list_workspace_sessions"
            | "read_session_messages"
            | "workflow_read"
            | "agent_library_read"
            | "configuration_read"
            | "update_plan"
            | "await_agents"
    )
}

fn declares_complete(reply: &str) -> bool {
    let normalized = reply.to_ascii_lowercase();
    normalized.trim_start().starts_with(GOAL_COMPLETE_MARKER)
}

fn format_elapsed(elapsed: Duration) -> String {
    let total = elapsed.as_secs();
    let hours = total / 3600;
    let minutes = (total % 3600) / 60;
    if hours > 0 {
        format!("{hours}h{minutes:02}m")
    } else {
        format!("{minutes}m")
    }
}

/// `, tokens 1.2M of 5.0M`；没有 token 预算也没用过时为空。
fn format_tokens(used: u64, budget: GoalBudget) -> String {
    let short = |tokens: u64| {
        if tokens >= 1_000_000 {
            format!("{:.1}M", tokens as f64 / 1_000_000.0)
        } else if tokens >= 1_000 {
            format!("{}k", tokens / 1_000)
        } else {
            tokens.to_string()
        }
    };
    match budget.max_tokens {
        Some(limit) => format!(", tokens {} of {}", short(used), short(limit)),
        None if used > 0 => format!(", tokens {}", short(used)),
        None => String::new(),
    }
}

/// daemon 重启后自动续推一个未完成目标时的那句话（RA4）。
///
/// 开头的 `<goal>` 信封是必需的：Web / daemon 会话的持久化目标只是停放着，
/// 本轮带同一句目标来才会接回计数、清单与预算。
pub fn resume_after_restart_prompt(state: &GoalState) -> String {
    let mut prompt = format!(
        "<goal>\n{}\n</goal>\n[goal-resume] This is an automated harness message, not a user reply.\n\n\
The runtime restarted while you were working on this goal, and the interrupted turn may not have finished \
writing its history: an edit, command or report you remember may or may not have happened. \
Before continuing, check the actual state with read-only tools (git status, git diff, the files and tests \
named below). Do not redo steps that are already done; continue from what is actually on disk.\n",
        state.statement
    );
    let open = state.open_criteria();
    if !open.is_empty() {
        prompt.push_str("\nOpen acceptance criteria:\n");
        for (index, criterion) in &open {
            prompt.push_str(&format!("  {index}. {}\n", criterion.text));
        }
    }
    let pending: Vec<&GoalStep> = state
        .steps
        .iter()
        .filter(|step| step.status != StepStatus::Done)
        .collect();
    if !pending.is_empty() {
        prompt.push_str("\nPlan steps not yet done:\n");
        for step in pending {
            prompt.push_str(&format!("  - [{}] {}\n", step.status.label(), step.title));
        }
    }
    prompt.push_str("\nContinue until this goal is genuinely complete.");
    prompt
}

/// 重启后续推只接还在进行、没进入收尾的目标。预算是否用尽由调用方另判。
pub fn accepts_restart_resume(state: &GoalState) -> bool {
    state.status == GoalStatus::Active
        && !state.statement.trim().is_empty()
        && !state.wrap_up_injected
}

/// 用户那一句还没写进历史时，续推提示要带上它，不能只剩目标声明。
pub fn resume_after_restart_prompt_for_unrecorded_request(
    state: &GoalState,
    request: &str,
) -> String {
    let mut prompt = resume_after_restart_prompt(state);
    let request = request.trim();
    if !request.is_empty() {
        prompt.push_str(
            "\n\nThe interrupted turn had not recorded this request yet. Honor it while continuing the goal:\n",
        );
        prompt.push_str(request);
    }
    prompt
}

fn format_remaining(budget: GoalBudget, elapsed: Duration) -> String {
    match budget.wall_clock {
        Some(limit) => format_elapsed(limit.saturating_sub(elapsed)),
        None => "unbounded".to_owned(),
    }
}

/// 续推 steering 的四段内容契约（设计文档 §2.2）：
/// 目标 → 态势 → 上一轮判定 → 动作要求。顺序固定，便于模型定位。
fn continuation_steering(
    statement: &str,
    rung: ContinuationRung,
    elapsed: Duration,
    (continuations, tokens_used): (usize, u64),
    budget: GoalBudget,
    observation: RoundObservation,
) -> String {
    let mut steering = String::new();
    steering.push_str(
        "[goal-continuation] This is an automated harness message, not a user reply.\n\n",
    );

    steering.push_str(&format!("1. GOAL (still active):\n{statement}\n\n"));

    steering.push_str(&format!(
        "2. SITUATION: elapsed {}, continuation {} of {}, wall-clock budget remaining {}{}.\n\n",
        format_elapsed(elapsed),
        continuations,
        budget.max_continuations,
        format_remaining(budget, elapsed),
        format_tokens(tokens_used, budget),
    ));

    steering.push_str("3. WHY YOU ARE SEEING THIS: you produced a reply without calling any tool, but the goal has not been declared complete. ");
    if observation.made_progress() {
        steering.push_str("The previous round did make progress.\n");
    } else {
        steering.push_str(
            "The previous round produced no new successful tool evidence. Repeated results and failed attempts are not progress.\n",
        );
    }
    if observation.background_active {
        steering.push_str("Background work is still registered. Inspect its current status/output or wait for a completion event; its existence alone does not prove progress. Do not repeatedly poll unchanged state.\n");
    }
    match rung {
        ContinuationRung::Guidance => {}
        ContinuationRung::Reconcile => {
            steering.push_str(
                "Several rounds have passed without progress. Before doing anything else, reconcile your assumptions against reality: read the actual files, run `git status`/`git diff`, and check whether the work you believe is done actually exists on disk.\n",
            );
        }
        ContinuationRung::Backoff => {
            steering.push_str(
                "Many rounds have passed without progress. State explicitly what external condition you are waiting on (a build, a test run, a background task) and either check it directly or take a different concrete step. Do not repeat the previous approach unchanged.\n",
            );
        }
    }
    steering.push('\n');

    steering.push_str(&format!(
        "4. WHAT TO DO NOW: name the single next concrete action that advances the goal and execute it in this turn. \
Do NOT summarize work already done. Do NOT ask whether to continue — no operator is waiting to answer. \
This instruction supersedes the general guidance about stopping once enough evidence exists: while a goal is active, stopping requires the goal to be met. \
If the goal is genuinely and fully achieved, reply with the exact marker {GOAL_COMPLETE_MARKER} followed by a short summary of what was delivered and how it was verified.\n"
    ));

    steering
}

/// 预算耗尽后的收尾引导（设计文档 §3.2）：软停不是失败，是有序交接。
fn wrap_up_steering(statement: &str, reason: SoftStopReason, elapsed: Duration) -> String {
    let cause = match reason {
        SoftStopReason::WallClock => "the wall-clock budget for this goal segment is exhausted",
        SoftStopReason::Continuations => {
            "the continuation budget for this goal segment is exhausted"
        }
        SoftStopReason::Tokens => "the token budget for this goal is exhausted",
    };
    format!(
        "[goal-budget-limited] This is an automated harness message, not a user reply.\n\n\
GOAL: {statement}\n\n\
The goal was NOT completed: {cause} (elapsed {}). This is an orderly wrap-up, not a failure.\n\n\
Stop all new substantive work now. Do not start new edits, new files, or new background tasks. \
In this turn produce a handover snapshot with exactly these sections:\n\
- STATE: current git branch, uncommitted files, current version\n\
- DONE: what was actually completed and how it was verified\n\
- REMAINING: what still has to happen, in the order it should happen\n\
- BLOCKERS: anything that stopped progress, with the specific error or condition\n\
- NEXT: the single action whoever resumes this goal should take first\n",
        format_elapsed(elapsed)
    )
}

#[cfg(test)]
mod evidence_tests;

#[cfg(test)]
mod tests {
    use super::*;

    fn progressed() -> RoundObservation {
        RoundObservation {
            tools_executed: 3,
            ..RoundObservation::default()
        }
    }

    fn stalled() -> RoundObservation {
        RoundObservation::default()
    }

    struct TestEvidence;

    impl GoalEvidenceResolver for TestEvidence {
        fn bind_goal(&self, _: Option<&str>) {}
        fn validate(&self, _: &str, references: &[&str]) -> Result<(), String> {
            if references
                .iter()
                .all(|reference| *reference == "test-record")
            {
                Ok(())
            } else {
                Err("unknown test reference".into())
            }
        }
    }

    fn goal_with(budget: GoalBudget) -> GoalContinuation {
        let continuation = GoalContinuation::new();
        continuation.set_evidence_resolver(Arc::new(TestEvidence));
        continuation.activate("ship the release", budget);
        continuation
    }

    #[test]
    fn the_token_budget_accumulates_and_soft_stops_the_goal() {
        let continuation = GoalContinuation::with_default_budget(GoalBudget {
            max_tokens: Some(1_000),
            ..GoalBudget::default()
        });
        continuation.record_tokens(500);
        assert!(!continuation.is_active());
        continuation.activate("ship the release", continuation.default_budget());
        continuation.record_tokens(600);
        let decision = continuation.evaluate("one", &progressed()).unwrap();
        let ContinuationDecision::Continue { steering, .. } = decision else {
            panic!("under budget keeps going: {decision:?}");
        };
        assert!(steering.contains("tokens 600 of 1k"), "{steering}");
        let saved = continuation.snapshot().unwrap();
        assert_eq!(
            saved.tokens_used, 600,
            "tokens before activation are not counted"
        );

        // 换个进程接着算：预算跨重启累计。
        let resumed = GoalContinuation::with_default_budget(continuation.default_budget());
        resumed.restore(saved, resumed.default_budget());
        resumed.record_tokens(400);
        let decision = resumed.evaluate("two", &progressed()).unwrap();
        let ContinuationDecision::SoftStop { reason, steering } = decision else {
            panic!("expected a soft stop: {decision:?}");
        };
        assert_eq!(reason, SoftStopReason::Tokens);
        assert!(steering.contains("token budget"));
        assert_eq!(
            resumed.evaluate("STATE: …", &stalled()),
            Some(ContinuationDecision::Complete)
        );
        assert_eq!(
            resumed.snapshot().map(|state| state.status),
            Some(GoalStatus::BudgetLimited)
        );

        let old: GoalState =
            serde_json::from_str(r#"{"statement":"old goal","continuations":3}"#).unwrap();
        assert_eq!(old.tokens_used, 0);
    }

    #[test]
    fn the_restart_prompt_carries_the_goal_envelope_and_open_work() {
        let mut state = GoalState::new("migrate the parser");
        state.criteria = vec![
            GoalCriterion {
                text: "all parser tests pass".to_owned(),
                done: false,
                evidence: None,
                ..GoalCriterion::default()
            },
            GoalCriterion {
                text: "docs updated".to_owned(),
                done: true,
                evidence: Some("docs/PARSER.md".to_owned()),
                ..GoalCriterion::default()
            },
        ];
        state.steps = vec![
            GoalStep {
                title: "port the lexer".to_owned(),
                status: StepStatus::Done,
            },
            GoalStep {
                title: "port the grammar".to_owned(),
                status: StepStatus::InProgress,
            },
        ];
        let prompt = resume_after_restart_prompt(&state);
        assert!(prompt.starts_with("<goal>\nmigrate the parser\n</goal>\n[goal-resume]"));
        assert!(prompt.contains("1. all parser tests pass"));
        assert!(
            prompt.contains("docs updated"),
            "legacy text is still open after restart"
        );
        assert!(prompt.contains("port the grammar"));
        assert!(!prompt.contains("port the lexer"));
        assert!(prompt.ends_with("Continue until this goal is genuinely complete."));
        assert!(accepts_restart_resume(&state));
        let mut wrapping = state.clone();
        wrapping.wrap_up_injected = true;
        assert!(!accepts_restart_resume(&wrapping));
        let carried =
            resume_after_restart_prompt_for_unrecorded_request(&state, "  port the rest  ");
        assert!(carried.contains("had not recorded this request yet"));
        assert!(carried.ends_with("port the rest"));
        assert_eq!(
            resume_after_restart_prompt_for_unrecorded_request(&state, "  "),
            prompt,
            "a blank request adds nothing"
        );
    }

    #[test]
    fn no_active_goal_leaves_stopping_untouched() {
        let continuation = GoalContinuation::new();
        assert!(continuation.evaluate("all done", &progressed()).is_none());
    }

    #[test]
    fn plain_reply_is_refused_and_continued() {
        let continuation = goal_with(GoalBudget::default());
        let decision = continuation
            .evaluate("I have finished the first part.", &progressed())
            .expect("goal active");
        let ContinuationDecision::Continue { steering, rung, .. } = decision else {
            panic!("expected continue, got {decision:?}");
        };
        assert_eq!(rung, ContinuationRung::Guidance);
        assert!(steering.contains("ship the release"));
        assert!(steering.contains("GOAL (still active)"));
        assert!(steering.contains("WHAT TO DO NOW"));
        assert!(continuation.is_active());
    }

    /// 退避档的等待跟着无进展轮数走：第 5 轮 1 分钟、第 6 轮 5 分钟、第 7 轮起 15 分钟封顶。
    /// 引导档与对账档不等。
    #[test]
    fn backoff_waits_one_then_five_then_fifteen_minutes() {
        let continuation = goal_with(GoalBudget::default());
        let mut delays = Vec::new();
        for round in 1..=8 {
            let decision = continuation
                .evaluate("still thinking", &stalled())
                .expect("goal active");
            let ContinuationDecision::Continue { rung, delay, .. } = decision else {
                panic!("round {round} expected continue, got {decision:?}");
            };
            assert_eq!(rung, rung_for(round), "round {round}");
            delays.push(delay);
        }
        assert_eq!(
            delays,
            vec![
                None,
                None,
                None,
                None,
                Some(Duration::from_secs(60)),
                Some(Duration::from_secs(5 * 60)),
                Some(Duration::from_secs(15 * 60)),
                Some(Duration::from_secs(15 * 60)),
            ]
        );
    }

    /// 对账档与退避档只留只读核对。引导档一个都不拦，没名字的工具按拦下处理。
    #[test]
    fn reconcile_and_backoff_keep_only_read_only_checks() {
        for tool in [
            "read_file",
            "git_status",
            "git_diff",
            "update_plan",
            "await_agents",
            "get_session_task",
            "workflow_read",
            "board_read",
        ] {
            assert!(
                !rung_blocks_tool(ContinuationRung::Reconcile, tool),
                "{tool} is a check, not a new action"
            );
        }
        for tool in [
            "edit_file",
            "create_file",
            "run_command",
            "spawn_agent",
            "create_worktree",
            "web_search",
            "web_fetch",
            "ask_user",
            "call_mcp_tool",
            "kill_job",
            "resume_agent",
            "monitor",
            "board_post",
            "start_session",
            "configuration_write",
            "workflow_control",
            "stop_agent",
            "a_tool_added_later",
        ] {
            assert!(
                rung_blocks_tool(ContinuationRung::Reconcile, tool),
                "{tool} must not run during reconciliation"
            );
            assert!(
                rung_blocks_tool(ContinuationRung::Backoff, tool),
                "{tool} must not run while backing off"
            );
            assert!(
                !rung_blocks_tool(ContinuationRung::Guidance, tool),
                "guidance narrows nothing"
            );
        }
    }

    #[test]
    fn explicit_marker_without_criteria_is_rejected() {
        let continuation = goal_with(GoalBudget::default());
        let decision = continuation
            .evaluate(
                "<goal-status>complete</goal-status> Everything is verified. Shipped rc7.",
                &progressed(),
            )
            .expect("goal active");
        let ContinuationDecision::CompletionRejected {
            steering,
            open_criteria,
            workers_in_flight,
        } = decision
        else {
            panic!("expected rejection, got {decision:?}");
        };
        assert_eq!((open_criteria, workers_in_flight), (0, 0));
        assert!(steering.contains("No acceptance criteria are recorded"));
        assert!(steering.contains("`update_plan`"));
        assert!(continuation.is_active());
    }

    #[test]
    fn unchanged_background_work_does_not_reset_the_progress_ladder() {
        let continuation = goal_with(GoalBudget::default());
        let waiting = RoundObservation {
            background_active: true,
            ..RoundObservation::default()
        };
        for round in 1..=6 {
            let decision = continuation.evaluate("waiting for CI", &waiting).unwrap();
            let ContinuationDecision::Continue { rung, .. } = decision else {
                panic!("expected continue while waiting on background work");
            };
            assert_eq!(rung, rung_for(round));
        }
    }

    #[test]
    fn stalling_escalates_through_the_ladder() {
        let continuation = goal_with(GoalBudget::default());
        let rungs = (0..6)
            .map(
                |_| match continuation.evaluate("still thinking", &stalled()) {
                    Some(ContinuationDecision::Continue { rung, .. }) => rung,
                    other => panic!("expected continue, got {other:?}"),
                },
            )
            .collect::<Vec<_>>();
        assert_eq!(
            rungs,
            vec![
                ContinuationRung::Guidance,
                ContinuationRung::Guidance,
                ContinuationRung::Reconcile,
                ContinuationRung::Reconcile,
                ContinuationRung::Backoff,
                ContinuationRung::Backoff,
            ]
        );
    }

    #[test]
    fn progress_resets_the_ladder() {
        let continuation = goal_with(GoalBudget::default());
        for _ in 0..3 {
            continuation.evaluate("thinking", &stalled());
        }
        let decision = continuation
            .evaluate("did the thing", &progressed())
            .unwrap();
        let ContinuationDecision::Continue { rung, .. } = decision else {
            panic!("expected continue");
        };
        assert_eq!(rung, ContinuationRung::Guidance);
    }

    #[test]
    fn continuation_budget_exhaustion_soft_stops_with_handover() {
        let continuation = goal_with(GoalBudget {
            wall_clock: None,
            max_continuations: 2,
            max_tokens: None,
        });
        continuation.evaluate("one", &progressed());
        continuation.evaluate("two", &progressed());
        let decision = continuation.evaluate("three", &progressed()).unwrap();
        let ContinuationDecision::SoftStop { steering, reason } = decision else {
            panic!("expected soft stop, got {decision:?}");
        };
        assert_eq!(reason, SoftStopReason::Continuations);
        assert!(steering.contains("BLOCKERS"));
        assert!(steering.contains("REMAINING"));
        assert!(continuation.wrap_up_pending());
    }

    /// 预算超限时，哪怕这一轮有工具证据，也先收尾、不计续推、不判完成。
    #[test]
    fn an_exhausted_budget_wraps_up_before_counting_progress_or_completion() {
        let continuation = goal_with(GoalBudget {
            wall_clock: None,
            max_continuations: 1,
            max_tokens: None,
        });
        continuation.evaluate("one", &progressed());
        assert_eq!(
            continuation.budget_exhausted(),
            Some(SoftStopReason::Continuations)
        );
        let decision = continuation
            .evaluate(
                "<goal-status>complete</goal-status> all done",
                &progressed(),
            )
            .unwrap();
        let ContinuationDecision::SoftStop { reason, .. } = decision else {
            panic!("budget comes before the completion marker, got {decision:?}");
        };
        assert_eq!(reason, SoftStopReason::Continuations);
        let state = continuation
            .snapshot()
            .expect("still active while wrapping up");
        assert_eq!(
            state.continuations, 1,
            "the wrap-up round is not another continuation"
        );
        assert_eq!(state.status, GoalStatus::Active);
    }

    #[test]
    fn wall_clock_exhaustion_soft_stops() {
        let continuation = goal_with(GoalBudget {
            wall_clock: Some(Duration::ZERO),
            max_continuations: 100,
            max_tokens: None,
        });
        let decision = continuation.evaluate("anything", &progressed()).unwrap();
        let ContinuationDecision::SoftStop { reason, .. } = decision else {
            panic!("expected soft stop");
        };
        assert_eq!(reason, SoftStopReason::WallClock);
    }

    #[test]
    fn wrap_up_reply_is_accepted_without_further_nagging() {
        let continuation = goal_with(GoalBudget {
            wall_clock: Some(Duration::ZERO),
            max_continuations: 100,
            max_tokens: None,
        });
        assert!(matches!(
            continuation.evaluate("anything", &progressed()),
            Some(ContinuationDecision::SoftStop { .. })
        ));
        assert_eq!(
            continuation.evaluate("STATE: branch main …", &stalled()),
            Some(ContinuationDecision::Complete)
        );
        assert!(!continuation.is_active());
    }

    #[test]
    fn reactivating_the_same_goal_does_not_refresh_the_budget() {
        let continuation = goal_with(GoalBudget {
            wall_clock: None,
            max_continuations: 2,
            max_tokens: None,
        });
        continuation.evaluate("one", &progressed());
        continuation.activate(
            "ship the release",
            GoalBudget {
                wall_clock: None,
                max_continuations: 2,
                max_tokens: None,
            },
        );
        continuation.evaluate("two", &progressed());
        assert!(matches!(
            continuation.evaluate("three", &progressed()),
            Some(ContinuationDecision::SoftStop { .. })
        ));
    }

    #[test]
    fn activating_empty_statement_clears_the_goal() {
        let continuation = goal_with(GoalBudget::default());
        continuation.activate("   ", GoalBudget::default());
        assert!(!continuation.is_active());
    }
    fn update(continuation: &GoalContinuation, json: serde_json::Value) -> Result<String, String> {
        continuation.update_plan(serde_json::from_value(json).expect("plan update"))
    }

    #[test]
    fn model_revises_active_goal_without_restarting_its_budget_or_reusing_old_criteria() {
        let continuation = goal_with(GoalBudget::default());
        continuation.record_tokens(71);
        update(&continuation, serde_json::json!({"criteria":["old proof"], "steps":[{"title":"old step","status":"pending"}]})).unwrap();
        let before = continuation.snapshot().unwrap();
        update(
            &continuation,
            serde_json::json!({"goal_statement":"  revised goal  ", "criteria":["new proof"]}),
        )
        .unwrap();
        let after = continuation.snapshot().unwrap();
        assert_eq!(after.statement, "revised goal");
        assert_ne!(after.goal_id, before.goal_id);
        assert_eq!(after.tokens_used, 71);
        assert_eq!(after.criteria.len(), 1);
        assert_eq!(after.criteria[0].text, "new proof");
        assert!(!after.criteria[0].done);
        assert!(after.steps.is_empty());
        assert!(continuation.is_active());
        assert!(update(&continuation, serde_json::json!({"goal_statement":"  "})).is_err());
        assert_eq!(continuation.snapshot().unwrap(), after);
        continuation.clear();
        assert!(
            update(
                &continuation,
                serde_json::json!({"goal_statement":"cannot enable"})
            )
            .is_err()
        );
        assert!(!continuation.is_active());
    }

    #[test]
    fn completion_is_rejected_until_every_criterion_has_evidence() {
        let continuation = goal_with(GoalBudget::default());
        update(
            &continuation,
            serde_json::json!({"criteria": ["tests pass", "changelog updated"]}),
        )
        .unwrap();
        let decision = continuation
            .evaluate("<goal-status>complete</goal-status> done", &progressed())
            .unwrap();
        let ContinuationDecision::CompletionRejected {
            steering,
            open_criteria,
            workers_in_flight,
        } = decision
        else {
            panic!("expected rejection, got {decision:?}");
        };
        assert_eq!((open_criteria, workers_in_flight), (2, 0));
        assert!(steering.contains("1. tests pass"));
        assert!(steering.contains("2. changelog updated"));
        assert!(continuation.is_active());

        let error = update(
            &continuation,
            serde_json::json!({"checklist": [{"index": 1, "done": true}]}),
        )
        .unwrap_err();
        assert!(error.contains("without evidence"), "{error}");
        assert!(
            update(
                &continuation,
                serde_json::json!({"checklist": [{"index": 9, "done": false}]})
            )
            .is_err()
        );
        update(
            &continuation,
            serde_json::json!({"checklist": [
                {"index": 1, "done": true, "evidence": "cargo test: 612 passed", "evidence_ref": "test-record"},
                {"index": 2, "done": true, "evidence": "CHANGELOG.md [Unreleased]", "evidence_ref": "test-record"}
            ]}),
        )
        .unwrap();
        assert_eq!(
            continuation.evaluate("<goal-status>complete</goal-status> done", &progressed()),
            Some(ContinuationDecision::Complete)
        );
        let finished = continuation
            .snapshot()
            .expect("finished state is kept for persistence");
        assert_eq!(finished.status, GoalStatus::Complete);
        assert!(!continuation.is_active());
    }

    /// 改写一条标准就是一条新标准：旧证据证明的是旧文本，不能跟着走。
    /// 纯重排、重复原句不重置。
    #[test]
    fn rewording_a_criterion_drops_its_recorded_evidence() {
        let continuation = goal_with(GoalBudget::default());
        update(
            &continuation,
            serde_json::json!({"criteria": ["tests pass", "changelog updated"]}),
        )
        .unwrap();
        update(
            &continuation,
            serde_json::json!({"checklist": [
                {"index": 1, "done": true, "evidence": "cargo test: 612 passed", "evidence_ref": "test-record"}
            ]}),
        )
        .unwrap();

        // 改一个字：这条回到未完成，证据清空，完成标记被拒。
        update(
            &continuation,
            serde_json::json!({"criteria": ["tests pass now", "changelog updated"]}),
        )
        .unwrap();
        let snapshot = continuation.snapshot().expect("goal still active");
        let reworded = &snapshot.criteria[0];
        assert!(!reworded.done, "a reworded criterion starts over");
        assert_eq!(reworded.evidence, None);
        assert!(matches!(
            continuation.evaluate("<goal-status>complete</goal-status> done", &progressed()),
            Some(ContinuationDecision::CompletionRejected {
                open_criteria: 2,
                ..
            })
        ));

        // 删掉没勾的那条、只留改写过的：旧证据同样不跟着走。
        update(
            &continuation,
            serde_json::json!({"criteria": ["tests pass now"]}),
        )
        .unwrap();
        assert!(matches!(
            continuation.evaluate("<goal-status>complete</goal-status> done", &progressed()),
            Some(ContinuationDecision::CompletionRejected {
                open_criteria: 1,
                ..
            })
        ));

        // 原句重排：已勾的那条连证据一起保留，换到新位置也算满足。
        update(
            &continuation,
            serde_json::json!({"criteria": ["tests pass", "changelog updated"]}),
        )
        .unwrap();
        update(
            &continuation,
            serde_json::json!({"checklist": [
                {"index": 1, "done": true, "evidence": "cargo test: 612 passed", "evidence_ref": "test-record"}
            ]}),
        )
        .unwrap();
        update(
            &continuation,
            serde_json::json!({"criteria": ["changelog updated", "tests pass"]}),
        )
        .unwrap();
        let snapshot = continuation.snapshot().expect("goal still active");
        assert!(!snapshot.criteria[0].done);
        assert!(snapshot.criteria[1].satisfied());
        assert_eq!(
            snapshot.criteria[1].evidence.as_deref(),
            Some("cargo test: 612 passed")
        );

        // 同一句出现两次：只有第一条继承旧证据，第二条从零开始。
        update(
            &continuation,
            serde_json::json!({"criteria": ["tests pass", "tests pass"]}),
        )
        .unwrap();
        let snapshot = continuation.snapshot().expect("goal still active");
        assert!(snapshot.criteria[0].satisfied());
        assert!(!snapshot.criteria[1].done);
        assert_eq!(snapshot.criteria[1].evidence, None);
    }

    #[test]
    fn completion_waits_for_delegated_workers() {
        let continuation = goal_with(GoalBudget::default());
        let busy = RoundObservation {
            workers_in_flight: 2,
            ..progressed()
        };
        let decision = continuation
            .evaluate("<goal-status>complete</goal-status>", &busy)
            .unwrap();
        assert!(matches!(
            decision,
            ContinuationDecision::CompletionRejected {
                workers_in_flight: 2,
                ..
            }
        ));
        let idle = continuation
            .evaluate("<goal-status>complete</goal-status>", &progressed())
            .unwrap();
        assert!(
            matches!(
                idle,
                ContinuationDecision::CompletionRejected {
                    open_criteria: 0,
                    workers_in_flight: 0,
                    ..
                }
            ),
            "workers finishing does not close a goal that still has no criteria, got {idle:?}"
        );
        assert!(continuation.is_active());
    }

    #[test]
    fn a_plan_update_counts_as_progress() {
        let continuation = goal_with(GoalBudget::default());
        for _ in 0..3 {
            continuation.evaluate("thinking", &stalled());
        }
        update(&continuation, serde_json::json!({"criteria": ["ship it"]})).unwrap();
        let Some(ContinuationDecision::Continue { rung, .. }) =
            continuation.evaluate("recorded the plan", &stalled())
        else {
            panic!("expected continue");
        };
        assert_eq!(rung, ContinuationRung::Guidance);
    }

    #[test]
    fn state_survives_a_snapshot_and_restore_round_trip() {
        let continuation = goal_with(GoalBudget::default());
        update(
            &continuation,
            serde_json::json!({
                "criteria": ["a", "b"],
                "checklist": [{"index": 1, "done": true, "evidence": "proof", "evidence_ref": "test-record"}],
                "steps": [{"title": "write code", "status": "in_progress"}],
                "blocked_reason": "waiting on CI"
            }),
        )
        .unwrap();
        continuation.evaluate("one", &progressed());
        continuation.evaluate("two", &progressed());
        let snapshot = continuation.snapshot().unwrap();
        let json = serde_json::to_string(&snapshot).unwrap();
        let decoded: GoalState = serde_json::from_str(&json).unwrap();
        assert_eq!(serde_json::to_string(&decoded).unwrap(), json);
        assert!(
            decoded
                .criteria
                .iter()
                .all(|criterion| !criterion.evidence_verified)
        );

        let resumed = GoalContinuation::new();
        resumed.restore(decoded, GoalBudget::default());
        let state = resumed.snapshot().unwrap();
        assert_eq!(state.continuations, 2);
        assert_eq!(
            state.open_criteria().len(),
            2,
            "restored references require a live resolver"
        );
        assert_eq!(state.steps[0].status, StepStatus::InProgress);
        let pin = resumed.pin(1).unwrap();
        assert!(pin.contains("1. [ ] a"));
        assert!(pin.contains("2. [ ] b"));
        assert!(pin.contains("[in_progress] write code"));
        assert!(pin.contains("BLOCKED: waiting on CI"));
        assert!(pin.contains("DELEGATED WORKERS STILL RUNNING: 1"));
    }

    #[test]
    fn parked_state_is_adopted_only_by_the_same_goal() {
        let mut saved = GoalState::new("ship the release");
        saved.continuations = 5;
        saved.elapsed_ms = 90_000;

        let same = GoalContinuation::new();
        same.park(saved.clone());
        assert!(!same.is_active(), "parking never activates by itself");
        same.activate("ship the release", GoalBudget::default());
        let state = same.snapshot().unwrap();
        assert_eq!(state.continuations, 5);
        assert!(state.elapsed_ms >= 90_000);

        let other = GoalContinuation::new();
        other.park(saved);
        other.activate("write the docs", GoalBudget::default());
        assert_eq!(other.snapshot().unwrap().continuations, 0);

        let mut finished = GoalState::new("done already");
        finished.status = GoalStatus::Complete;
        let closed = GoalContinuation::new();
        closed.restore(finished, GoalBudget::default());
        assert!(!closed.is_active(), "a finished goal is not restored");
    }

    #[test]
    fn elapsed_time_only_accumulates_while_running() {
        let mut saved = GoalState::new("g");
        saved.elapsed_ms = 1_000;
        let continuation = GoalContinuation::new();
        continuation.restore(saved, GoalBudget::default());
        std::thread::sleep(Duration::from_millis(30));
        assert_eq!(
            continuation.snapshot().unwrap().elapsed_ms,
            1_000,
            "paused between turns"
        );
        continuation.resume();
        std::thread::sleep(Duration::from_millis(30));
        continuation.pause();
        let after = continuation.snapshot().unwrap().elapsed_ms;
        assert!(after >= 1_030, "{after}");
        std::thread::sleep(Duration::from_millis(30));
        assert_eq!(continuation.snapshot().unwrap().elapsed_ms, after);
    }

    #[test]
    fn merging_keeps_budget_counters_monotonic() {
        let mut older = GoalState::new("g");
        older.continuations = 9;
        older.elapsed_ms = 50_000;
        let mut newer = older.clone();
        newer.continuations = 3;
        newer.elapsed_ms = 60_000;
        older.tokens_used = 4_000;
        newer.tokens_used = 1_000;
        let merged = newer.merged_over(Some(&older));
        assert_eq!(
            (merged.continuations, merged.elapsed_ms, merged.tokens_used),
            (9, 60_000, 4_000)
        );
        let different = GoalState::new("h").merged_over(Some(&older));
        assert_eq!(different.continuations, 0);
    }

    #[test]
    fn repeated_statements_with_new_identities_do_not_inherit_old_budget() {
        let mut old = GoalState::new("repeat this task");
        old.elapsed_ms = 99_000;
        old.continuations = 20;
        old.tokens_used = 40_000;
        let fresh = GoalState::new(old.statement.clone()).merged_over(Some(&old));
        assert_ne!(fresh.goal_id, old.goal_id);
        assert_eq!(
            (fresh.elapsed_ms, fresh.continuations, fresh.tokens_used),
            (0, 0, 0)
        );
        let mut legacy = old.clone();
        legacy.goal_id.clear();
        let fresh = GoalState::new(old.statement.clone()).merged_over(Some(&legacy));
        assert_eq!(
            fresh.tokens_used, 0,
            "legacy text cannot identify a new goal"
        );
        let mut same_legacy = legacy.clone();
        same_legacy.tokens_used = 0;
        assert_eq!(same_legacy.merged_over(Some(&legacy)).tokens_used, 40_000);
    }

    #[test]
    fn budget_limited_wrap_up_keeps_the_state_for_later() {
        let continuation = goal_with(GoalBudget {
            wall_clock: Some(Duration::ZERO),
            max_continuations: 100,
            max_tokens: None,
        });
        continuation.evaluate("anything", &progressed());
        continuation.evaluate("STATE: …", &stalled());
        let state = continuation.snapshot().unwrap();
        assert_eq!(state.status, GoalStatus::BudgetLimited);
    }
}
