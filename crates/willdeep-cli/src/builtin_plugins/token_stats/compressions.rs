use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

use chrono::{DateTime, NaiveDate, Utc};
use serde::Serialize;
use uuid::Uuid;
use willdeep_core::usage_ledger::{
    COMPRESSION_SCHEMA, CompressionRecord, Outcome, UsageKind, compression_dir,
};

use super::{Query, shards};

#[derive(Default, Serialize)]
pub(super) struct Report {
    main_count: usize,
    subagent_count: usize,
    operations: Vec<Operation>,
    unlinked_calls: Vec<UnlinkedCalls>,
}

#[derive(Serialize)]
struct Operation {
    #[serde(flatten)]
    record: CompressionRecord,
    calls: Vec<Call>,
}

#[derive(Serialize)]
struct Call {
    model: Option<String>,
    provider: Option<String>,
    input_tokens: Option<u64>,
    output_tokens: Option<u64>,
    total_tokens: Option<u64>,
    outcome: Outcome,
}

#[derive(Default, Serialize)]
struct UnlinkedCalls {
    subagent: bool,
    model: Option<String>,
    provider: Option<String>,
    calls: usize,
    input_tokens: Option<u128>,
    input_samples: usize,
    output_tokens: Option<u128>,
    output_samples: usize,
    total_tokens: Option<u128>,
    total_samples: usize,
}

type ModelKey = (bool, Option<String>, Option<String>);

#[derive(Default)]
pub(super) struct CompressionIndex {
    operations: HashMap<Uuid, Operation>,
    unlinked: BTreeMap<ModelKey, UnlinkedCalls>,
    seen: HashSet<Uuid>,
}

impl CompressionIndex {
    pub(super) fn read(dir: &Path, query: &Query) -> Result<(Self, u64), String> {
        let mut index = Self::default();
        let skipped =
            shards::visit_months(&compression_dir(dir), query.start, query.end, |line| {
                let record: CompressionRecord = serde_json::from_slice(line).ok()?;
                if record.schema != COMPRESSION_SCHEMA || record.started_ms > record.finished_ms {
                    return None;
                }
                let finished =
                    DateTime::from_timestamp_millis(i64::try_from(record.finished_ms).ok()?)?;
                if query.includes_timestamp(finished) && query.source.includes(record.client) {
                    index.operations.entry(record.id).or_insert(Operation {
                        record,
                        calls: Vec::new(),
                    });
                }
                Some(())
            })?;
        Ok((index, skipped))
    }

    pub(super) fn first_usage_date(&self, query: &Query) -> NaiveDate {
        self.operations
            .values()
            .filter_map(|operation| {
                DateTime::from_timestamp_millis(operation.record.started_ms.try_into().ok()?)
            })
            .map(|started| started.with_timezone(&query.timezone).date_naive())
            .fold(query.start, NaiveDate::min)
    }

    pub(super) fn record_call(&mut self, row: &shards::Row, ts: DateTime<Utc>, query: &Query) {
        if row.kind != UsageKind::Compression || !query.source.includes(row.client) {
            return;
        }
        let operation = row
            .compression_id
            .and_then(|id| self.operations.get_mut(&id));
        if operation.is_none() && !query.includes_timestamp(ts) {
            return;
        }
        if !self.seen.insert(row.id) {
            return;
        }
        let input_tokens = row.usage.input_tokens;
        let output_tokens = row.usage.output_tokens;
        let total_tokens = row.usage.total_tokens;
        if let Some(operation) = operation {
            operation.calls.push(Call {
                model: row.model.clone(),
                provider: row.provider.clone(),
                input_tokens,
                output_tokens,
                total_tokens,
                outcome: row.outcome,
            });
            return;
        }
        // A missing operation may reflect an older runtime, an interrupted
        // writer, or an operation finishing outside the selected window. Keep
        // the bill visible by call timestamp without inventing an operation.
        let subagent = row.run_id.is_some()
            || row.agent_id.as_ref().is_some_and(|id| !id.is_empty())
            || row
                .family_session_id
                .is_some_and(|root| Some(root) != row.session_id);
        let key = (subagent, row.model.clone(), row.provider.clone());
        let bucket = self.unlinked.entry(key).or_insert_with(|| UnlinkedCalls {
            subagent,
            model: row.model.clone(),
            provider: row.provider.clone(),
            ..Default::default()
        });
        bucket.calls += 1;
        if let Some(input) = input_tokens {
            *bucket.input_tokens.get_or_insert(0) += u128::from(input);
            bucket.input_samples += 1;
        }
        if let Some(output) = output_tokens {
            *bucket.output_tokens.get_or_insert(0) += u128::from(output);
            bucket.output_samples += 1;
        }
        if let Some(total) = total_tokens {
            *bucket.total_tokens.get_or_insert(0) += u128::from(total);
            bucket.total_samples += 1;
        }
    }

    pub(super) fn finish(self) -> Report {
        let mut operations: Vec<_> = self.operations.into_values().collect();
        operations
            .sort_unstable_by_key(|op| (std::cmp::Reverse(op.record.finished_ms), op.record.id));
        let subagent_count = operations.iter().filter(|op| op.record.subagent).count();
        Report {
            main_count: operations.len() - subagent_count,
            subagent_count,
            operations,
            unlinked_calls: self.unlinked.into_values().collect(),
        }
    }
}
