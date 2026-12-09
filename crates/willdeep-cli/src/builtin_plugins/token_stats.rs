//! Read-only statistics over the local usage ledger.

#[path = "token_stats/aggregate.rs"]
mod aggregate;
#[path = "token_stats/compressions.rs"]
mod compressions;
#[path = "token_stats/executions.rs"]
mod executions;
#[path = "token_stats/pricing.rs"]
mod pricing;
#[path = "token_stats/run_usage.rs"]
mod run_usage;
#[path = "token_stats/shards.rs"]
mod shards;
#[path = "token_stats/skills.rs"]
mod skills;
#[cfg(test)]
#[path = "token_stats/tests.rs"]
mod tests;

use std::path::{Path, PathBuf};

use async_trait::async_trait;
use chrono::{DateTime, NaiveDate, Utc};
use chrono_tz::Tz;
use serde::Deserialize;
use serde_json::{Value, json};
use willdeep_core::usage_ledger::{ClientKind, ledger_dir};

use self::aggregate::{Report, ReportBuilder};
use self::skills::SkillActivity;
use super::stdio_server::{BuiltinPlugin, HostClient};

const QUERY: &str = "query";
const MAX_DAYS: i64 = 366;
const DATE_FORMAT: &str = "%Y-%m-%d";

pub(crate) struct TokenStats {
    home: PathBuf,
}

impl TokenStats {
    pub(crate) fn new(home: PathBuf) -> Self {
        Self { home }
    }
}

#[async_trait]
impl BuiltinPlugin for TokenStats {
    fn server_name(&self) -> &'static str {
        "token_stats"
    }

    fn tools(&self) -> Vec<Value> {
        vec![json!({
            "name": QUERY,
            "description": "Query aggregate local model usage for up to 366 inclusive calendar days.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["start", "end", "timezone", "source", "detail"],
                "properties": {
                    "start": {"type": "string", "format": "date"},
                    "end": {"type": "string", "format": "date"},
                    "timezone": {"type": "string", "description": "IANA timezone name"},
                    "source": {"enum": ["all", "cli", "tui", "mobile", "unknown"]},
                    "detail": {"enum": ["summary", "day", "agents", "compressions"]},
                    "window": {"type": "object", "description": "Exact epoch-millisecond window (agents and compressions)",
                        "additionalProperties": false, "required": ["start_ms", "end_ms"],
                        "properties": {"start_ms": {"type": "integer", "minimum": 0}, "end_ms": {"type": "integer", "minimum": 0}}}
                }
            }
        })]
    }

    async fn call(
        &self,
        name: &str,
        arguments: Value,
        _host: &HostClient,
    ) -> Result<String, String> {
        if name != QUERY {
            return Err("Unknown token statistics tool".to_owned());
        }
        let query = Query::parse(arguments)?;
        let home = self.home.clone();
        tokio::task::spawn_blocking(move || {
            let report = read_report(&ledger_dir(&home), &home, query)?;
            serde_json::to_string(&report)
                .map_err(|error| format!("Encode token statistics: {error}"))
        })
        .await
        .map_err(|error| format!("Token statistics task failed: {error}"))?
    }
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Source {
    All,
    Cli,
    Tui,
    Mobile,
    Unknown,
}

impl Source {
    fn includes(self, client: ClientKind) -> bool {
        matches!(
            (self, client),
            (Self::All, _)
                | (Self::Cli, ClientKind::Cli)
                | (Self::Tui, ClientKind::Tui)
                | (Self::Mobile, ClientKind::Mobile)
                | (Self::Unknown, ClientKind::Unknown)
        )
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Detail {
    Summary,
    Day,
    Agents,
    Compressions,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Args {
    start: String,
    end: String,
    timezone: String,
    source: Source,
    detail: Detail,
    window: Option<AgentWindow>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AgentWindow {
    start_ms: i64,
    end_ms: i64,
}

struct Query {
    start: NaiveDate,
    end: NaiveDate,
    timezone: Tz,
    source: Source,
    detail: Detail,
    window: Option<std::ops::RangeInclusive<i64>>,
}

impl Query {
    fn parse(value: Value) -> Result<Self, String> {
        let args: Args = serde_json::from_value(value).map_err(|_| {
            "Expected start, end, timezone, source and detail with valid types and enum values"
                .to_owned()
        })?;
        let start = parse_date(&args.start, "start")?;
        let end = parse_date(&args.end, "end")?;
        let span = (end - start).num_days() + 1;
        if !(1..=MAX_DAYS).contains(&span) {
            return Err(format!(
                "Expected start <= end and at most {MAX_DAYS} inclusive days"
            ));
        }
        if args.detail == Detail::Day && span != 1 {
            return Err("Day detail requires start and end to be the same date".to_owned());
        }
        let timezone = args
            .timezone
            .parse::<Tz>()
            .map_err(|_| "Expected an IANA timezone name".to_owned())?;
        let window = if let Some(window) = args.window {
            let local_day = |ms| {
                DateTime::from_timestamp_millis(ms)
                    .map(|ts| ts.with_timezone(&timezone).date_naive())
            };
            if !matches!(args.detail, Detail::Agents | Detail::Compressions)
                || window.start_ms < 0
                || window.start_ms > window.end_ms
                || local_day(window.start_ms) != Some(start)
                || local_day(window.end_ms) != Some(end)
            {
                return Err("An exact window requires agents or compressions detail and ordered timestamps matching start and end in the query timezone".into());
            }
            Some(window.start_ms..=window.end_ms)
        } else {
            None
        };
        Ok(Self {
            start,
            end,
            timezone,
            source: args.source,
            detail: args.detail,
            window,
        })
    }

    fn includes_timestamp(&self, ts: DateTime<Utc>) -> bool {
        let local_date = ts.with_timezone(&self.timezone).date_naive();
        (self.start..=self.end).contains(&local_date)
            && self
                .window
                .as_ref()
                .is_none_or(|window| window.contains(&ts.timestamp_millis()))
    }
}

fn parse_date(raw: &str, field: &str) -> Result<NaiveDate, String> {
    NaiveDate::parse_from_str(raw, DATE_FORMAT)
        .ok()
        .filter(|date| date.format(DATE_FORMAT).to_string() == raw && raw.len() == 10)
        .ok_or_else(|| format!("Expected {field} as YYYY-MM-DD"))
}

fn read_report(dir: &Path, home: &Path, query: Query) -> Result<Report, String> {
    let mut report = ReportBuilder::new(query.start, query.end, query.detail);
    let (mut runs, skipped_executions) = if matches!(query.detail, Detail::Agents | Detail::Day) {
        executions::read(dir, home, &query)?
    } else {
        (executions::RunIndex::new(query.start), 0)
    };
    let (mut compressions, skipped_compressions) =
        if matches!(query.detail, Detail::Compressions | Detail::Day) {
            let (index, skipped) = compressions::CompressionIndex::read(dir, &query)?;
            (Some(index), skipped)
        } else {
            (None, 0)
        };
    let first_usage_date = compressions
        .as_ref()
        .map_or(runs.first_usage_date(), |index| {
            index.first_usage_date(&query).min(runs.first_usage_date())
        });
    let skipped_rows = shards::visit(dir, first_usage_date, query.end, |record, ts| {
        runs.record_call(&record, ts);
        if let Some(index) = &mut compressions {
            index.record_call(&record, ts, &query);
        }
        let local_date = ts.with_timezone(&query.timezone).date_naive();
        if query.includes_timestamp(ts) && query.source.includes(record.client) {
            report.record(local_date, record, ts);
        }
    })?;
    // Skill reads live in session history, which has no client attribution, so the
    // source filter does not apply to them. A failure here is reported, not hidden.
    let skills = if query.detail == Detail::Day {
        skills::read(home, query.start, query.end, query.timezone)?
    } else {
        SkillActivity::default()
    };
    let mut report = report.finish(
        skipped_rows + skipped_executions + skipped_compressions,
        skills,
    );
    let executions = runs.finish(query.source);
    report.attach_labels(&executions);
    report.executions = executions;
    report.compressions = compressions.map(compressions::CompressionIndex::finish);
    Ok(report)
}
