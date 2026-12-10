//! Task execution is a different unit from model usage. Use exact observations
//! first and fall back to the older durable background run's known fields.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io;
use std::path::Path;

use chrono::{DateTime, NaiveDate, Utc};
use serde::Serialize;
use uuid::Uuid;
use willdeep_core::subagent::AgentRunStore;
use willdeep_core::subagent::execution_stats::{
    EXECUTION_STATS_DIR, ExecutionStatus, FailureReason, SubagentExecution, execution_label,
    execution_profile,
};
use willdeep_core::usage_ledger::ClientKind;
use willdeep_runtime_protocol::AgentStatus;

use super::run_usage::{RunUsage, RunUsageTotals};
use super::shards::{self, Row};
use super::{Query, Source};

#[derive(Default, Serialize)]
pub(super) struct ExecutionSummary {
    pub completed: usize,
    pub median_turns: Option<f64>,
    pub turn_samples: usize,
    pub compressions: Option<u128>,
    pub compression_samples: usize,
    pub stream_recovery_attempts: Option<u128>,
    pub stream_recovery_samples: usize,
    pub runs_with_stream_recovery: usize,
    pub completed_after_stream_recovery: usize,
    pub elapsed_ms: Option<u128>,
    pub elapsed_samples: usize,
}

#[derive(Default, Serialize)]
pub(super) struct Executions {
    pub summary: ExecutionSummary,
    profiles: Vec<ProfileSummary>,
    runs: Vec<ExecutionRow>,
}

#[derive(Serialize)]
struct ExecutionRow {
    #[serde(flatten)]
    run: SubagentExecution,
    usage: RunUsageTotals,
}

#[derive(Default)]
struct ProfileBucket {
    runs: usize,
    completed: usize,
    elapsed_ms: u128,
    elapsed_samples: usize,
    tokens: u128,
    token_samples: usize,
}

#[derive(Serialize)]
struct ProfileSummary {
    profile: Option<String>,
    runs: usize,
    completed: usize,
    completion_rate: f64,
    average_elapsed_ms: Option<f64>,
    elapsed_samples: usize,
    average_tokens: Option<f64>,
    token_samples: usize,
}

impl ProfileBucket {
    fn record(&mut self, row: &ExecutionRow) {
        self.runs += 1;
        self.completed += usize::from(row.run.status == ExecutionStatus::Completed);
        if let Some(ms) = row.run.elapsed_ms {
            self.elapsed_ms += u128::from(ms);
            self.elapsed_samples += 1;
        }
        if let Some(tokens) = row.usage.complete_tokens() {
            self.tokens += tokens;
            self.token_samples += 1;
        }
    }

    fn finish(self, profile: Option<&str>) -> ProfileSummary {
        let average = |sum, count| (count != 0).then(|| sum as f64 / count as f64);
        ProfileSummary {
            profile: profile.map(str::to_owned),
            runs: self.runs,
            completed: self.completed,
            completion_rate: self.completed as f64 / self.runs as f64,
            average_elapsed_ms: average(self.elapsed_ms, self.elapsed_samples),
            elapsed_samples: self.elapsed_samples,
            average_tokens: average(self.tokens, self.token_samples),
            token_samples: self.token_samples,
        }
    }
}

impl Executions {
    /// The short, redacted task label retained for a delegated run.
    pub(super) fn label_for(&self, agent: Uuid) -> Option<String> {
        self.runs
            .iter()
            .find(|row| row.run.agent_id == agent)
            .map(|row| row.run.label.clone())
            .filter(|label| !label.is_empty())
    }

    fn from_rows(mut runs: Vec<ExecutionRow>) -> Self {
        runs.sort_unstable_by_key(|row| (std::cmp::Reverse(row.run.finished_at_ms), row.run.id));
        let mut summary = ExecutionSummary::default();
        let mut turns = Vec::new();
        let mut groups = BTreeMap::<Option<&str>, ProfileBucket>::new();
        for row in &runs {
            let run = &row.run;
            groups
                .entry(run.profile.as_deref())
                .or_default()
                .record(row);
            if run.status == ExecutionStatus::Completed {
                summary.completed += 1;
                turns.extend(run.turns);
            }
            if let Some(count) = run.compressions {
                *summary.compressions.get_or_insert(0) += u128::from(count);
                summary.compression_samples += 1;
            }
            if let Some(count) = run.stream_recovery_attempts {
                *summary.stream_recovery_attempts.get_or_insert(0) += u128::from(count);
                summary.stream_recovery_samples += 1;
                if count > 0 {
                    summary.runs_with_stream_recovery += 1;
                    if run.status == ExecutionStatus::Completed {
                        summary.completed_after_stream_recovery += 1;
                    }
                }
            }
            if let Some(elapsed) = run.elapsed_ms {
                *summary.elapsed_ms.get_or_insert(0) += u128::from(elapsed);
                summary.elapsed_samples += 1;
            }
        }
        turns.sort_unstable();
        summary.turn_samples = turns.len();
        if !turns.is_empty() {
            summary.median_turns =
                Some((turns[(turns.len() - 1) / 2] as f64 + turns[turns.len() / 2] as f64) / 2.0);
        }
        let mut profiles: Vec<_> = groups
            .into_iter()
            .map(|(profile, group)| group.finish(profile))
            .collect();
        profiles.sort_by(|a, b| {
            a.profile
                .is_none()
                .cmp(&b.profile.is_none())
                .then_with(|| b.runs.cmp(&a.runs))
                .then_with(|| a.profile.cmp(&b.profile))
        });
        Self {
            summary,
            profiles,
            runs,
        }
    }
}

struct Candidate {
    run: SubagentExecution,
    legacy: bool,
    usage: RunUsage,
}

pub(super) struct RunIndex {
    rows: HashMap<Uuid, Candidate>,
    seen_calls: std::collections::HashSet<Uuid>,
    first_usage_date: NaiveDate,
}

impl RunIndex {
    pub(super) fn new(start: NaiveDate) -> Self {
        Self {
            rows: HashMap::new(),
            seen_calls: Default::default(),
            first_usage_date: start,
        }
    }

    pub(super) fn first_usage_date(&self) -> NaiveDate {
        self.first_usage_date
    }

    fn insert(&mut self, run: SubagentExecution, legacy: bool, started_at_ms: Option<u64>) {
        if let Some(started) = started_at_ms.and_then(timestamp) {
            self.first_usage_date = self.first_usage_date.min(started.date_naive());
        }
        self.rows.insert(
            run.id,
            Candidate {
                run,
                legacy,
                usage: RunUsage::default(),
            },
        );
    }

    pub(super) fn record_call(&mut self, row: &Row, completed_at: DateTime<Utc>) {
        if let Some(candidate) = row.run_id.and_then(|id| self.rows.get_mut(&id))
            && self.seen_calls.insert(row.id)
        {
            candidate.usage.record(row, completed_at);
        }
    }

    pub(super) fn finish(self, source: Source) -> Executions {
        let runs = self
            .rows
            .into_values()
            .filter_map(
                |Candidate {
                     mut run,
                     legacy,
                     usage,
                 }| {
                    if legacy {
                        run.client = usage.source();
                    }
                    source.includes(run.client).then(|| ExecutionRow {
                        run,
                        usage: usage.totals(),
                    })
                },
            )
            .collect();
        Executions::from_rows(runs)
    }
}

pub(super) fn read(dir: &Path, home: &Path, query: &Query) -> Result<(RunIndex, u64), String> {
    let mut rows = HashMap::<Uuid, SubagentExecution>::new();
    let skipped = shards::visit_months(
        &dir.join(EXECUTION_STATS_DIR),
        query.start,
        query.end,
        |line| {
            let mut row: SubagentExecution = serde_json::from_slice(line).ok()?;
            timestamp(row.finished_at_ms)?;
            row.profile = row.profile.as_deref().and_then(execution_profile);
            if rows
                .get(&row.id)
                .is_none_or(|entry| row.finished_at_ms >= entry.finished_at_ms)
            {
                rows.insert(row.id, row);
            }
            Some(())
        },
    )?;
    // Preserve precedence over older durable history, including a later observation
    // for the same ID that puts it outside the selected range or client.
    let mut index = RunIndex::new(query.start);
    let observed_ids = rows.keys().copied().collect();
    for row in rows.into_values() {
        if in_range(query, row.finished_at_ms) && query.source.includes(row.client) {
            let started = row
                .elapsed_ms
                .and_then(|ms| row.finished_at_ms.checked_sub(ms));
            index.insert(row, false, started);
        }
    }
    let skipped_legacy = read_legacy(home, query, &observed_ids, &mut index)?;
    Ok((index, skipped + skipped_legacy))
}

fn timestamp(ms: u64) -> Option<DateTime<Utc>> {
    DateTime::from_timestamp_millis(i64::try_from(ms).ok()?)
}

fn in_range(query: &Query, ms: u64) -> bool {
    timestamp(ms).is_some_and(|ts| query.includes_timestamp(ts))
}

fn read_legacy(
    home: &Path,
    query: &Query,
    observed_ids: &std::collections::HashSet<Uuid>,
    index: &mut RunIndex,
) -> Result<u64, String> {
    let workers = home.join("workers");
    let teams = match fs::read_dir(workers.join("team-runs")) {
        Ok(teams) => teams,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(error) => return Err(format!("Read subagent run history: {error}")),
    };
    let mut skipped = 0;
    for team in teams {
        let Ok(team) = team else {
            skipped += 1;
            continue;
        };
        let Some(parent) = team
            .file_name()
            .to_str()
            .and_then(|name| Uuid::parse_str(name).ok())
        else {
            continue;
        };
        if !team.file_type().is_ok_and(|kind| kind.is_dir()) {
            continue;
        }
        let Ok(files) = fs::read_dir(team.path()) else {
            skipped += 1;
            continue;
        };
        let store = AgentRunStore::new(&workers, parent);
        for file in files {
            let Ok(file) = file else {
                skipped += 1;
                continue;
            };
            let name = file.file_name();
            let Some(id) = name
                .to_str()
                .and_then(|name| name.strip_suffix(".json"))
                .and_then(|id| Uuid::parse_str(id).ok())
            else {
                continue;
            };
            let needs_backfill = index.rows.get(&id).is_some_and(|candidate| {
                !candidate.legacy
                    && (candidate.run.profile.is_none()
                        || (candidate.run.status == ExecutionStatus::Failed
                            && candidate.run.failure_reason.is_none()))
            });
            if !needs_backfill && (observed_ids.contains(&id) || index.rows.contains_key(&id)) {
                continue;
            }
            if !file.file_type().is_ok_and(|kind| kind.is_file()) {
                continue;
            }
            let (run, profile) = match store.get_for_execution_stats(id) {
                Ok(Some(pair)) => pair,
                Ok(None) => continue,
                Err(_) => {
                    skipped += 1;
                    continue;
                }
            };
            let Some(finished) = run.finished_at_ms.filter(|ms| in_range(query, *ms)) else {
                continue;
            };
            let status = match run.status {
                AgentStatus::Completed => ExecutionStatus::Completed,
                AgentStatus::Partial => ExecutionStatus::Partial,
                AgentStatus::Blocked => ExecutionStatus::Blocked,
                AgentStatus::Failed => ExecutionStatus::Failed,
                AgentStatus::Cancelled => ExecutionStatus::Cancelled,
                AgentStatus::Interrupted => ExecutionStatus::Interrupted,
                _ => continue,
            };
            let reason = (status == ExecutionStatus::Failed)
                .then(|| run.report.as_deref().and_then(FailureReason::from_report))
                .flatten();
            let status = if reason == Some(FailureReason::ExecutionTimeout) {
                ExecutionStatus::TimedOut
            } else {
                status
            };
            if needs_backfill {
                let candidate = index.rows.get_mut(&id).expect("observed execution exists");
                if candidate.run.agent_id == run.agent_id
                    && candidate.run.finished_at_ms == finished
                {
                    if candidate.run.profile.is_none() {
                        candidate.run.profile = profile;
                    }
                    if candidate.run.status == ExecutionStatus::Failed
                        && candidate.run.failure_reason.is_none()
                        && reason.is_some()
                    {
                        candidate.run.failure_reason = reason;
                        if status == ExecutionStatus::TimedOut {
                            candidate.run.status = status;
                        }
                    }
                }
                continue;
            }
            index.insert(
                SubagentExecution {
                    id,
                    agent_id: run.agent_id,
                    label: execution_label(&run.label),
                    profile,
                    model: run.model,
                    client: ClientKind::Unknown,
                    status,
                    failure_reason: reason,
                    finished_at_ms: finished,
                    // The last loop index and compression model-call counts are not
                    // the exact execution counts (retries and chunked summaries).
                    turns: None,
                    compressions: None,
                    stream_recovery_attempts: None,
                    elapsed_ms: if status == ExecutionStatus::Interrupted {
                        None
                    } else {
                        run.started_at_ms
                            .and_then(|started| finished.checked_sub(started))
                    },
                },
                true,
                run.started_at_ms,
            );
        }
    }
    Ok(skipped)
}
