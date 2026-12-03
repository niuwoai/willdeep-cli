//! Task execution is a different unit from model usage. Use exact observations
//! first and fall back to the older durable background run's known fields.

use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::Path;

use chrono::{DateTime, Utc};
use serde::Serialize;
use uuid::Uuid;
use willdeep_core::subagent::AgentRunStore;
use willdeep_core::subagent::execution_stats::{
    EXECUTION_STATS_DIR, ExecutionStatus, SubagentExecution, execution_label,
};
use willdeep_core::usage_ledger::ClientKind;
use willdeep_runtime_protocol::AgentStatus;

use super::{Query, shards};

#[derive(Default, Serialize)]
pub(super) struct ExecutionSummary {
    pub completed: usize,
    pub median_turns: Option<f64>,
    pub turn_samples: usize,
    pub compressions: Option<u128>,
    pub compression_samples: usize,
    pub elapsed_ms: Option<u128>,
    pub elapsed_samples: usize,
}

#[derive(Default, Serialize)]
pub(super) struct Executions {
    pub summary: ExecutionSummary,
    pub runs: Vec<SubagentExecution>,
}

impl Executions {
    fn from_rows(mut runs: Vec<SubagentExecution>) -> Self {
        runs.sort_unstable_by_key(|run| (std::cmp::Reverse(run.finished_at_ms), run.id));
        let mut summary = ExecutionSummary::default();
        let mut turns = Vec::new();
        for run in &runs {
            if run.status == ExecutionStatus::Completed {
                summary.completed += 1;
                turns.extend(run.turns);
            }
            if let Some(count) = run.compressions {
                *summary.compressions.get_or_insert(0) += u128::from(count);
                summary.compression_samples += 1;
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
        Self { summary, runs }
    }
}

pub(super) fn note_source(
    sources: &mut HashMap<Uuid, Option<ClientKind>>,
    run_id: Uuid,
    client: ClientKind,
) {
    sources
        .entry(run_id)
        .and_modify(|known| {
            if known.is_some_and(|previous| previous != client) {
                *known = None;
            }
        })
        .or_insert(Some(client));
}

pub(super) fn read(
    dir: &Path,
    home: &Path,
    query: &Query,
    sources: &HashMap<Uuid, Option<ClientKind>>,
) -> Result<(Executions, u64), String> {
    let mut rows = HashMap::<Uuid, SubagentExecution>::new();
    let skipped = shards::visit_months(
        &dir.join(EXECUTION_STATS_DIR),
        query.start,
        query.end,
        |line| {
            let row: SubagentExecution = serde_json::from_slice(line).ok()?;
            timestamp(row.finished_at_ms)?;
            if rows
                .get(&row.id)
                .is_none_or(|entry| row.finished_at_ms >= entry.finished_at_ms)
            {
                rows.insert(row.id, row);
            }
            Some(())
        },
    )?;
    let skipped_legacy = read_legacy(home, query, sources, &mut rows)?;
    let runs = rows
        .into_values()
        .filter(|row| in_range(query, row.finished_at_ms) && query.source.includes(row.client))
        .collect();
    Ok((Executions::from_rows(runs), skipped + skipped_legacy))
}

fn timestamp(ms: u64) -> Option<DateTime<Utc>> {
    DateTime::from_timestamp_millis(i64::try_from(ms).ok()?)
}

fn in_range(query: &Query, ms: u64) -> bool {
    timestamp(ms).is_some_and(|ts| {
        (query.start..=query.end).contains(&ts.with_timezone(&query.timezone).date_naive())
    })
}

fn read_legacy(
    home: &Path,
    query: &Query,
    sources: &HashMap<Uuid, Option<ClientKind>>,
    rows: &mut HashMap<Uuid, SubagentExecution>,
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
            if rows.contains_key(&id) {
                continue;
            }
            let client = sources
                .get(&id)
                .copied()
                .flatten()
                .unwrap_or(ClientKind::Unknown);
            if !query.source.includes(client) {
                continue;
            }
            if !file.file_type().is_ok_and(|kind| kind.is_file()) {
                continue;
            }
            let run = match store.get(id) {
                Ok(Some(run)) => run,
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
            rows.insert(
                id,
                SubagentExecution {
                    id,
                    agent_id: run.agent_id,
                    label: execution_label(&run.label),
                    profile: None,
                    model: run.model,
                    client,
                    status,
                    finished_at_ms: finished,
                    // The last loop index and compression model-call counts are not
                    // the exact execution counts (retries and chunked summaries).
                    turns: None,
                    compressions: None,
                    elapsed_ms: if status == ExecutionStatus::Interrupted {
                        None
                    } else {
                        run.started_at_ms
                            .and_then(|started| finished.checked_sub(started))
                    },
                },
            );
        }
    }
    Ok(skipped)
}
