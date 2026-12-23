//! Display state only. A queued user echo is not a turn boundary, and a tool
//! receipt or a disconnected stream does not imply a final answer.
use super::*;
use narration::{
    THOUGHT_ENTRY_PREFIX, THOUGHT_EXPANDED_PREFIX, TOOL_DONE, TOOL_FAILED, TOOL_PENDING,
    tool_row_marker,
};

#[derive(Default)]
pub(super) struct TurnProjection {
    pub(super) start: Option<usize>,
    /// Preserved across `finish_turn()` so out-of-order Runtime completion
    /// events (`task.completed` before `task.output {"type":"completed"}`)
    /// still know the exact turn boundary when `note_reply` runs.
    pending_start: Option<usize>,
    completed_steps: BTreeSet<usize>,
}

/// Only replay verified, still-aligned Runtime boundaries. Failed, pending,
/// or unconfirmed tool rows stay visible via `is_step` even when ordinary
/// intermediate steps are folded behind a final answer.
pub(super) fn completed_messages(
    session: &Session,
    turns: &[crate::daemon::session_store::RuntimeTurn],
) -> BTreeSet<usize> {
    use crate::daemon::session_store::RuntimeTurnStatus;
    use willdeep_core::Role;
    use willdeep_core::conversation::ToolReceipt;
    use willdeep_core::types::MessageSource;
    let mut steps = BTreeSet::new();
    for turn in turns {
        let (Some(start), Some(end)) = (turn.message_start, turn.message_end) else {
            continue;
        };
        if !matches!(
            turn.status,
            RuntimeTurnStatus::Completed
                | RuntimeTurnStatus::Partial
                | RuntimeTurnStatus::Cancelled
        ) || turn.completed_at.is_none()
            || turn.session_id != session.id
            || turn.message_generation != session.compression_generation
        {
            continue;
        }
        let Some(range) = session.messages.get(start..end) else {
            continue;
        };
        // The first model call can prepend its system prompt after Runtime has
        // captured message_start. Never fold the preceding answer that shifted
        // into the range, or skip across another user's turn.
        let Some(offset) = range.iter().position(|message| {
            message.role == Role::User && message.source != Some(MessageSource::HostInstruction)
        }) else {
            continue;
        };
        let slice = &range[offset..];
        if slice.len() < 2 {
            continue;
        }
        let user = &slice[0];
        if user.runtime_turn_id != Some(turn.id)
            || range
                .iter()
                .any(|message| message.runtime_turn_id.is_some_and(|id| id != turn.id))
        {
            continue;
        }
        if turn.status == RuntimeTurnStatus::Cancelled {
            // Cancelled turns (for example, after a long tool loop) can hold
            // dozens of pre-tool narrations. Keep the last assistant message
            // visible for context and fold earlier verified tool steps so
            // scrolling history is not flooded; `/tools` still reveals all.
            let Some(keep_rel) =
                slice
                    .iter()
                    .enumerate()
                    .skip(1)
                    .rev()
                    .find_map(|(idx, message)| {
                        (message.role == Role::Assistant
                            && !willdeep_core::conversation::visible_assistant_text(
                                &message.content,
                            )
                            .trim()
                            .is_empty())
                        .then_some(idx)
                    })
            else {
                continue;
            };
            if keep_rel <= 1 {
                continue;
            }
            let work = &slice[1..keep_rel];
            let mut pending = BTreeMap::new();
            let verified = work.iter().all(|message| match message.role {
                Role::Assistant => message
                    .tool_calls
                    .iter()
                    .all(|call| pending.insert(call.id.as_str(), call).is_none()),
                Role::Tool => message
                    .tool_call_id
                    .as_deref()
                    .and_then(|id| pending.remove(id))
                    .is_some_and(|call| {
                        matches!(
                            ToolReceipt::classify(call, message),
                            ToolReceipt::Returned | ToolReceipt::Failed
                        )
                    }),
                Role::System => true,
                Role::User => message.source == Some(MessageSource::HostInstruction),
            });
            if verified && pending.is_empty() {
                steps.extend(start + offset + 1..start + offset + keep_rel);
            }
            continue;
        }
        let [_, work @ .., answer] = slice else {
            continue;
        };
        if answer.role != Role::Assistant
            || !answer.tool_calls.is_empty()
            || willdeep_core::conversation::visible_assistant_text(&answer.content)
                .trim()
                .is_empty()
            || willdeep_core::conversation::is_plan_reply(&answer.content)
        {
            continue;
        }
        let mut pending = BTreeMap::new();
        let verified = work.iter().all(|message| match message.role {
            Role::Assistant => message
                .tool_calls
                .iter()
                .all(|call| pending.insert(call.id.as_str(), call).is_none()),
            Role::Tool => message
                .tool_call_id
                .as_deref()
                .and_then(|id| pending.remove(id))
                .is_some_and(|call| {
                    matches!(
                        ToolReceipt::classify(call, message),
                        ToolReceipt::Returned | ToolReceipt::Failed
                    )
                }),
            Role::System => true,
            Role::User => message.source == Some(MessageSource::HostInstruction),
        });
        if verified && pending.is_empty() {
            steps.extend(start + offset + 1..end - 1);
        }
    }
    steps
}

fn is_step(row: &str) -> bool {
    row.starts_with(ASSISTANT_ROW_PREFIX)
        || row.starts_with(THOUGHT_ENTRY_PREFIX)
        || row.starts_with(THOUGHT_EXPANDED_PREFIX)
        || tool_row_marker(row) == Some(TOOL_DONE)
}

impl TurnProjection {
    pub(super) fn begin(&mut self, index: usize) {
        self.start = Some(index);
        self.pending_start = Some(index);
    }

    pub(super) fn end_active(&mut self) {
        self.start = None;
    }

    pub(super) fn remap(&mut self, removed: usize) {
        if let Some(start) = &mut self.start
            && removed < *start
        {
            *start -= 1;
        }
        if let Some(pending) = &mut self.pending_start
            && removed < *pending
        {
            *pending -= 1;
        }
        self.completed_steps = self
            .completed_steps
            .iter()
            .copied()
            .filter(|&index| index != removed)
            .map(|index| if index > removed { index - 1 } else { index })
            .collect();
    }

    pub(super) fn move_to_end(&mut self, index: usize, last: usize) {
        let hidden = self.completed_steps.contains(&index);
        self.remap(index);
        if hidden {
            self.completed_steps.insert(last);
        }
    }

    pub(super) fn record_steps(&mut self, rows: &[String], start: usize, end: usize) {
        self.completed_steps
            .extend((start..end).filter(|&index| is_step(&rows[index])));
    }
}

impl App {
    /// Startup and session switch must restore both the style and row identities.
    pub(super) fn load_transcript(&mut self, session: &Session) {
        let display = self.display_home.as_ref().and_then(|home| {
            crate::daemon::turn_queue::display_session_with_turns(home, session).ok()
        });
        let (session, turns) = display
            .as_ref()
            .map_or((session, &[][..]), |(s, t)| (s, t.as_slice()));
        let steps = completed_messages(session, turns);
        let history = plan_ui::project_session(
            &session.messages,
            session.current_plan.as_ref(),
            self.language,
            &steps,
        );
        self.response_style = session.response_style;
        self.turn_projection = history.projection;
        self.transcript_render_cache = None;
        self.transcript = history.rows;
        self.transcript_attachments = history.attachments;
        self.transcript_models = history.models;
        self.ensure_welcome(&session.workspace, self.language);
    }

    /// Fold ordinary intermediate steps before the explicit final reply of a
    /// settled turn (`Completed` or `Partial` with a non-empty answer). Errors,
    /// failed/pending tools, cards, and system notices remain visible.
    pub(super) fn confirm_turn_answer_at(&mut self, answer_start: Option<usize>, text: &str) {
        let Some(start) = self
            .turn_projection
            .start
            .or(self.turn_projection.pending_start)
        else {
            return;
        };
        if !matches!(
            self.last_turn_outcome,
            Some(turn_status::TurnOutcome::Completed | turn_status::TurnOutcome::Partial)
        ) || text.trim().is_empty()
        {
            return;
        }
        let fold_end = answer_start
            .filter(|&index| index >= start && index < self.transcript.len())
            .or_else(|| {
                let answer = terminal_safe_text(text.trim());
                self.transcript
                    .iter()
                    .enumerate()
                    .skip(start)
                    .rev()
                    .find(|(_, row)| row.starts_with(ASSISTANT_ROW_PREFIX))
                    .filter(|(_, row)| {
                        row.strip_prefix(ASSISTANT_ROW_PREFIX) == Some(answer.as_str())
                    })
                    .map(|(index, _)| index)
            });
        if let Some(index) = fold_end {
            self.turn_projection
                .record_steps(&self.transcript, start, index);
            self.turn_projection.start = None;
            self.turn_projection.pending_start = None;
            self.transcript_render_cache = None;
        }
    }

    /// Keep a single recent activity in the transcript while the separate live
    /// reply is streaming. Errors, pending tools, cards and explicit expansions
    /// stay independent of the rolling activity.
    pub(super) fn latest_step(&self) -> Option<usize> {
        let start = self.turn_projection.start?;
        self.transcript
            .iter()
            .enumerate()
            .skip(start)
            .rev()
            .find_map(|(index, row)| {
                let visible = (!row.starts_with(THOUGHT_ENTRY_PREFIX)
                    && !row.starts_with(THOUGHT_EXPANDED_PREFIX))
                    || self.ui.show_thinking;
                (visible
                    && (is_step(row)
                        || matches!(tool_row_marker(row), Some(TOOL_FAILED | TOOL_PENDING))))
                .then_some(index)
            })
    }

    pub(super) fn step_visible(&self, index: usize, latest: Option<usize>) -> bool {
        if self.expanded_tool_rows.contains(&index) || !is_step(&self.transcript[index]) {
            return true;
        }
        !self.turn_projection.completed_steps.contains(&index)
            && (self.turn_projection.start.is_none_or(|start| index < start)
                || latest == Some(index))
    }
}
