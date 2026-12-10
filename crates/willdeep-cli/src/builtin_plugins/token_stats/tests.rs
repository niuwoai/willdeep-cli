use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;

use serde_json::{Value, json};
use uuid::Uuid;
use willdeep_core::types::{InferencePhase, ServerTiming};
use willdeep_core::usage_ledger::{
    ClientKind, Execution, MAX_LINE_BYTES, Outcome, UsageKind, UsageLedgerRecord, append_record,
    parse_ts,
};

use super::{Query, TokenStats, read_report};
use crate::builtin_plugins::stdio_server::serve;

#[tokio::test]
async fn mcp_query_reads_only_the_configured_home_ledger() {
    use std::sync::Arc;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, duplex, split};
    use willdeep_core::usage_ledger::ledger_dir;

    let home = Fixture::new();
    let record = row("2026-09-15T12:00:00Z", UsageKind::Main);
    append_record(&ledger_dir(&home.home), &record).unwrap();
    let (client, server) = duplex(64 * 1024);
    let (server_read, server_write) = split(server);
    let task = tokio::spawn(serve(
        Arc::new(TokenStats::new(home.home.clone())),
        server_read,
        server_write,
    ));
    let mut client = BufReader::new(client);
    let arguments = args("2026-09-15", "2026-09-15", "UTC", "all", "day");
    let request = json!({
        "jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": {"name": "query", "arguments": arguments},
    });
    client
        .write_all(format!("{request}\n").as_bytes())
        .await
        .unwrap();
    let mut reply = String::new();
    client.read_line(&mut reply).await.unwrap();
    let reply: Value = serde_json::from_str(&reply).unwrap();
    assert_eq!(reply["result"]["isError"], false);
    let report: Value =
        serde_json::from_str(reply["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(report["totals"]["calls"], 1);
    assert_eq!(report["models"][0]["model"], "model-a");
    drop(client);
    task.await.unwrap();
}

struct Fixture {
    home: PathBuf,
    ledger: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let home =
            std::env::temp_dir().join(format!("willdeep-token-stats-test-{}", Uuid::new_v4()));
        let ledger = home.join("usage");
        fs::create_dir_all(&ledger).unwrap();
        Self { home, ledger }
    }

    fn add(&self, record: &UsageLedgerRecord) {
        append_record(&self.ledger, record).unwrap();
    }

    fn raw(&self, shard: &str, contents: &[u8]) {
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.ledger.join(shard))
            .unwrap()
            .write_all(contents)
            .unwrap();
    }

    fn session(&self, updated_at: u64, messages: Value) {
        let sessions = self.home.join("sessions");
        fs::create_dir_all(&sessions).unwrap();
        let body = json!({"version": 1, "updated_at": updated_at, "messages": messages});
        fs::write(
            sessions.join(format!("{}.json", Uuid::new_v4())),
            serde_json::to_vec(&body).unwrap(),
        )
        .unwrap();
    }

    fn report(&self, start: &str, end: &str, timezone: &str, source: &str, detail: &str) -> Value {
        let query = Query::parse(args(start, end, timezone, source, detail)).unwrap();
        let report = read_report(&self.ledger, &self.home, query).unwrap();
        serde_json::from_str(&serde_json::to_string(&report).unwrap()).unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_dir_all(&self.home) {
            eprintln!("Could not clean up the token statistics test fixture: {error}");
        }
    }
}

fn args(start: &str, end: &str, timezone: &str, source: &str, detail: &str) -> Value {
    json!({"start": start, "end": end, "timezone": timezone, "source": source, "detail": detail})
}

fn row(ts: &str, kind: UsageKind) -> UsageLedgerRecord {
    let mut record = UsageLedgerRecord::new(kind, Execution::InProcess);
    record.ts = parse_ts(ts).unwrap();
    record.model = Some("model-a".into());
    record.provider = Some("provider-a".into());
    record
}

#[test]
fn compression_report_joins_cross_month_calls_and_counts_operations_once() {
    let fixture = Fixture::new();
    let operations = fixture.ledger.join("compressions");
    fs::create_dir(&operations).unwrap();
    let started = parse_ts("2026-09-30T23:59:00Z").unwrap();
    let finished = parse_ts("2026-10-01T00:01:00Z").unwrap();
    let id = Uuid::new_v4();
    let mut operation = json!({
        "schema": "willdeep.compression.v1", "id": id, "client": "tui", "subagent": true,
        "mode": "automatic", "started_ms": started, "finished_ms": finished,
        "outcome": "ok", "before_tokens": 9000, "after_tokens": 4000, "threshold_tokens": 8500,
    });
    let shard = "compressions/2026-10.jsonl";
    fixture.raw(shard, format!("{operation}\n{operation}\n").as_bytes());
    operation["id"] = json!(Uuid::new_v4());
    operation["subagent"] = json!(false);
    operation["mode"] = json!("manual");
    fixture.raw(shard, format!("{operation}\n").as_bytes());

    let mut failed = row("2026-09-30T23:59:15Z", UsageKind::Compression);
    failed.client = ClientKind::Tui;
    failed.compression_id = Some(id);
    failed.outcome = Outcome::Error;
    fixture.add(&failed);
    fixture.add(&failed);
    let mut fallback = row("2026-10-01T00:00:10Z", UsageKind::Compression);
    fallback.client = ClientKind::Tui;
    fallback.compression_id = Some(id);
    fallback.model = Some("fallback".into());
    fallback.usage.input_tokens = Some(8700);
    fallback.usage.output_tokens = Some(470);
    fixture.add(&fallback);
    let legacy = row("2026-10-01T00:00:30Z", UsageKind::Compression);
    fixture.add(&legacy);
    let mut orphan = row("2026-10-01T00:00:45Z", UsageKind::Compression);
    orphan.compression_id = Some(Uuid::new_v4());
    orphan.usage.total_tokens = Some(55);
    fixture.add(&orphan);

    let report = fixture.report("2026-10-01", "2026-10-01", "UTC", "all", "compressions");
    let compressions = &report["compressions"];
    assert_eq!(report["totals"]["calls"], 3);
    assert_eq!(compressions["main_count"], 1);
    assert_eq!(compressions["subagent_count"], 1);
    let rows = compressions["operations"].as_array().unwrap();
    let worker = rows.iter().find(|row| row["id"] == json!(id)).unwrap();
    assert_eq!(worker["before_tokens"], 9000);
    assert_eq!(worker["after_tokens"], 4000);
    let calls = worker["calls"].as_array().unwrap();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0]["outcome"], "error");
    assert!(calls[0]["input_tokens"].is_null());
    assert_eq!(calls[1]["model"], "fallback");
    assert_eq!(calls[1]["input_tokens"], 8700);
    assert_eq!(calls[1]["output_tokens"], 470);
    assert!(
        rows.iter()
            .any(|row| row["mode"] == "manual" && row["calls"] == json!([]))
    );
    let unlinked = &compressions["unlinked_calls"][0];
    assert_eq!(unlinked["calls"], 2);
    assert!(unlinked["input_tokens"].is_null());
    assert_eq!(unlinked["total_tokens"], 55);
    assert_eq!(unlinked["total_samples"], 1);
    assert_eq!(
        fixture.report("2026-10-01", "2026-10-01", "UTC", "cli", "compressions")["compressions"]["operations"],
        json!([])
    );
}

#[test]
fn executions_are_counted_by_run_and_finish_date_not_model_calls() {
    let fixture = Fixture::new();
    let done = parse_ts("2026-10-01T00:05:00Z").unwrap();
    let alpha = Uuid::new_v4();
    let legacy = Uuid::new_v4();
    let parent = Uuid::new_v4();
    let execution = |id,
                     label: &str,
                     status: &str,
                     turns,
                     compressions,
                     elapsed_ms,
                     client: &str| {
        json!({
            "id": id, "agent_id": id, "label": label, "model": "model-a", "client": client,
            "status": status, "turns": turns, "compressions": compressions, "elapsed_ms": elapsed_ms,
            "stream_recovery_attempts": if id == alpha { 2 } else if status == "cancelled" { 1 } else { 0 },
            "finished_at_ms": done,
        })
    };
    let first = execution(alpha, "Inspect records", "completed", 2, 1, 1_500, "cli");
    let second = execution(
        Uuid::new_v4(),
        "Read usage",
        "completed",
        5,
        0,
        3_000,
        "cli",
    );
    let failed = execution(
        Uuid::new_v4(),
        "Cancelled lookup",
        "cancelled",
        9,
        2,
        500,
        "tui",
    );
    fs::create_dir_all(fixture.ledger.join("subagents")).unwrap();
    fixture.raw(
        "subagents/2026-10.jsonl",
        format!("{first}\n{first}\n{second}\n{failed}\n").as_bytes(),
    );
    let team = fixture
        .home
        .join("workers/team-runs")
        .join(parent.to_string());
    fs::create_dir_all(&team).unwrap();
    for id in [alpha, legacy] {
        fs::write(team.join(format!("{id}.json")), json!({
            "version": 1, "dispatch": {"prompt": "not part of report"}, "record": {
                "id": id, "request_id": id, "agent_id": id, "parent_session_id": parent,
                "sequence": 1, "reason": "spawn", "status": "completed", "label": "Legacy worker",
                "model": "model-a", "queued_at_ms": done - 90_000, "started_at_ms": done - 10_000,
                "finished_at_ms": done, "current_turn": 12, "report": "not part of report"
            }
        }).to_string()).unwrap();
    }
    for model in ["model-a", "compressor-b"] {
        let mut call = row("2026-09-30T23:59:00Z", UsageKind::Subagent);
        call.run_id = Some(alpha);
        call.model = Some(model.into());
        fixture.add(&call);
    }
    let report = fixture.report(
        "2026-09-30",
        "2026-09-30",
        "America/Los_Angeles",
        "all",
        "day",
    );
    let stats = &report["executions"];
    let summary = &stats["summary"];
    assert_eq!(stats["runs"].as_array().unwrap().len(), 4);
    assert_eq!(summary["completed"], 3);
    assert_eq!(summary["median_turns"], 3.5);
    assert_eq!(summary["turn_samples"], 2);
    assert_eq!(summary["compressions"], 3);
    assert_eq!(summary["compression_samples"], 3);
    assert_eq!(summary["stream_recovery_attempts"], 3);
    assert_eq!(summary["stream_recovery_samples"], 3);
    assert_eq!(summary["runs_with_stream_recovery"], 2);
    assert_eq!(summary["completed_after_stream_recovery"], 1);
    assert_eq!(summary["elapsed_ms"], 15_000);
    let old = stats["runs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|run| run["label"] == "Legacy worker")
        .unwrap();
    assert!(old["turns"].is_null() && old["compressions"].is_null());
    assert!(!report.to_string().contains("not part of report"));
    let cli = fixture.report("2026-10-01", "2026-10-01", "UTC", "cli", "agents");
    assert_eq!(cli["executions"]["summary"]["completed"], 2);
    assert_eq!(cli["totals"]["calls"], 0);
    let none = fixture.report("2026-09-30", "2026-09-30", "UTC", "all", "agents");
    assert!(none["executions"]["runs"].as_array().unwrap().is_empty());
}

#[test]
fn joins_execution_usage_across_months_without_leaking_legacy_reports() {
    let fixture = Fixture::new();
    let completed = Uuid::new_v4();
    let failed = Uuid::new_v4();
    let timed_out = Uuid::new_v4();
    let parent = Uuid::new_v4();
    let start = parse_ts("2026-11-29T03:00:00Z").unwrap();
    let finish = parse_ts("2026-12-01T06:12:00Z").unwrap();
    let runs = fixture
        .home
        .join("workers/team-runs")
        .join(parent.to_string());
    fs::create_dir_all(&runs).unwrap();
    for (id, status, report) in [
        (completed, "completed", "private completed report"),
        (
            failed,
            "failed",
            "provider stream interrupted: invalid provider response: provider stream error: internal_error: private diagnostic",
        ),
        (
            timed_out,
            "failed",
            "Agent run reached its execution timeout; existing changes were preserved.",
        ),
    ] {
        let dispatch = if id == completed {
            json!({"execution":{"id":"generalist"},"args":{"profile":"reviewer","prompt":"private dispatch"}})
        } else if id == failed {
            json!({"args":{"profile":"reviewer","prompt":"private dispatch"}})
        } else {
            Value::Null
        };
        fs::write(
            runs.join(format!("{id}.json")),
            json!({
                "version": 1, "dispatch": dispatch, "record": {
                    "id": id, "request_id": id, "agent_id": completed, "parent_session_id": parent,
                    "sequence": 1, "reason": "spawn", "status": status, "label": status,
                    "queued_at_ms": start, "started_at_ms": start, "finished_at_ms": finish,
                    "current_turn": 1, "report": report,
                },
            })
            .to_string(),
        )
        .unwrap();
    }
    fs::create_dir_all(fixture.ledger.join("subagents")).unwrap();
    let observation = json!({
        "id": failed, "agent_id": completed, "label": "Observed failure", "client": "cli",
        "status": "failed", "finished_at_ms": finish, "turns": 1, "compressions": 0,
    });
    fixture.raw(
        "subagents/2026-12.jsonl",
        format!("{observation}\n").as_bytes(),
    );
    let mut primary = row("2026-11-29T03:01:00Z", UsageKind::Subagent);
    primary.run_id = Some(completed);
    primary.client = ClientKind::Cli;
    primary.model = Some("deepseek-v4-flash".into());
    primary.usage.input_tokens = Some(1_000_000);
    primary.usage.cache_read_tokens = Some(500_000);
    primary.usage.output_tokens = Some(50_000);
    fixture.add(&primary);
    fixture.add(&primary); // Duplicate storage must not double either total.
    let mut compression = row("2026-12-01T06:10:00Z", UsageKind::Compression);
    compression.run_id = primary.run_id;
    compression.client = primary.client;
    compression.usage.total_tokens = Some(20_000);
    fixture.add(&compression); // Metered but the compression model is unpriced.
    let mut error = row("2026-12-01T06:11:00Z", UsageKind::Subagent);
    error.run_id = Some(failed);
    error.client = primary.client;
    error.outcome = Outcome::Error;
    fixture.add(&error);
    let report = fixture.report("2026-12-01", "2026-12-01", "UTC", "cli", "day");
    let by_status = |status| {
        report["executions"]["runs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|run| run["status"] == status)
            .unwrap()
    };
    let done = by_status("completed");
    assert_eq!(report["totals"]["calls"], 2);
    assert_eq!(
        done["usage"],
        json!({
            "total_tokens": 1_070_000, "estimated_usd": 0.1065, "calls": 2, "token_calls": 2,
            "priced_calls": 1,
        })
    );
    assert!(done["failure_reason"].is_null());
    assert_eq!(done["profile"], "generalist");
    let error = by_status("failed");
    assert_eq!(error["profile"], "reviewer");
    assert_eq!(error["failure_reason"], "model_internal");
    assert_eq!(error["label"], "Observed failure");
    assert_eq!(error["turns"], 1);
    assert_eq!(error["usage"]["calls"], 1);
    assert!(error["usage"]["total_tokens"].is_null());
    assert!(error["usage"]["estimated_usd"].is_null());
    assert!(!report.to_string().contains("private"));
    let all = fixture.report("2026-12-01", "2026-12-01", "UTC", "all", "agents");
    let timeout = all["executions"]["runs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|run| run["status"] == "timed_out")
        .unwrap();
    assert_eq!(timeout["id"], timed_out.to_string());
    assert_eq!(timeout["failure_reason"], "execution_timeout");
}

#[test]
fn rolling_window_and_profile_averages_use_the_same_execution_set() {
    let fixture = Fixture::new();
    let start = parse_ts("2026-10-31T18:00:00Z").unwrap();
    let end = parse_ts("2026-11-01T18:00:00Z").unwrap();
    let known = Uuid::new_v4();
    let partial = Uuid::new_v4();
    fs::create_dir_all(fixture.ledger.join("subagents")).unwrap();
    for (id, finished, profile, status, elapsed) in [
        (
            Uuid::new_v4(),
            start - 1,
            Some("generalist"),
            "completed",
            Some(1000),
        ),
        (known, start, Some("generalist"), "completed", Some(1000)),
        (Uuid::new_v4(), start + 20, None, "cancelled", None),
        (partial, end, Some("generalist"), "failed", Some(3000)),
        (
            Uuid::new_v4(),
            end + 1,
            Some("generalist"),
            "completed",
            Some(1000),
        ),
    ] {
        let value = json!({
            "id": id, "agent_id": id, "label": "example", "profile": profile, "status": status,
            "client": "cli", "finished_at_ms": finished, "elapsed_ms": elapsed,
        });
        let date = willdeep_core::usage_ledger::format_ts(finished);
        fixture.raw(
            &format!("subagents/{}.jsonl", &date[..7]),
            format!("{value}\n").as_bytes(),
        );
    }
    let mut before = row("2026-10-31T17:59:59.500Z", UsageKind::Subagent);
    before.client = ClientKind::Cli;
    before.run_id = Some(known);
    before.usage.total_tokens = Some(0);
    fixture.add(&before); // keep whole-run usage even when the call precedes the rolling window.
    let mut metered = row("2026-11-01T17:59:00Z", UsageKind::Subagent);
    metered.client = ClientKind::Cli;
    metered.run_id = Some(partial);
    metered.usage.total_tokens = Some(500);
    fixture.add(&metered);
    let mut unmetered = row("2026-11-01T17:59:01Z", UsageKind::Compression);
    unmetered.client = ClientKind::Cli;
    unmetered.run_id = Some(partial);
    fixture.add(&unmetered);
    let arguments = args(
        "2026-10-31",
        "2026-11-01",
        "America/New_York",
        "cli",
        "agents",
    );
    let mut exact = arguments.clone();
    exact["window"] = json!({"start_ms": start, "end_ms": end});
    let query = Query::parse(exact.clone()).unwrap();
    let report =
        serde_json::to_value(read_report(&fixture.ledger, &fixture.home, query).unwrap()).unwrap();
    let executions = &report["executions"];
    assert_eq!(executions["runs"].as_array().unwrap().len(), 3);
    assert_eq!(report["totals"]["calls"], 2);
    assert_eq!(
        executions["profiles"][0],
        json!({
            "profile":"generalist", "runs":2, "completed":1, "completion_rate":0.5,
            "average_elapsed_ms":2000.0, "elapsed_samples":2, "average_tokens":0.0, "token_samples":1,
        })
    );
    assert_eq!(executions["profiles"][1]["runs"], 1);
    assert!(executions["profiles"][1]["profile"].is_null());
    assert!(executions["profiles"][1]["average_tokens"].is_null());
    assert!(executions["profiles"][1]["average_elapsed_ms"].is_null());
    exact["detail"] = json!("summary");
    assert!(Query::parse(exact).is_err());
    let mut mismatched_days = arguments;
    mismatched_days["window"] = json!({"start_ms": end, "end_ms": end});
    assert!(Query::parse(mismatched_days).is_err());
}

#[test]
fn rejects_invalid_queries_before_reading() {
    for (start, end, timezone, source, detail) in [
        ("2024-01-01", "2025-01-01", "UTC", "all", "summary"),
        ("2024-01-02", "2024-01-01", "UTC", "all", "summary"),
        ("2024-01-01", "2024-01-02", "UTC", "all", "day"),
        ("2024-1-01", "2024-01-01", "UTC", "all", "summary"),
        ("2024-02-30", "2024-03-03", "UTC", "all", "summary"),
        ("2024-01-01", "2024-01-01", "+05:00", "all", "summary"),
        ("2024-01-01", "2024-01-01", "UTC", "web", "summary"),
        ("2024-01-01", "2024-01-01", "UTC", "all", "raw"),
    ] {
        assert!(Query::parse(args(start, end, timezone, source, detail)).is_err());
    }
    let valid = args(
        "2024-01-01",
        "2024-12-31",
        "Asia/Shanghai",
        "all",
        "summary",
    );
    assert!(Query::parse(valid.clone()).is_ok());
    let mut extra = valid;
    extra["path"] = json!("usage.jsonl");
    assert!(Query::parse(extra).is_err());
}

#[test]
fn uses_local_calendar_dates_across_utc_shards_and_historical_transitions() {
    for (day, timezone, timestamps) in [
        (
            "2026-10-01",
            "Asia/Shanghai",
            [
                "2026-09-30T15:59:59Z",
                "2026-09-30T16:00:00Z",
                "2026-10-01T15:59:59Z",
                "2026-10-01T16:00:00Z",
            ],
        ),
        (
            "2026-09-30",
            "America/New_York",
            [
                "2026-09-30T03:59:59Z",
                "2026-09-30T04:00:00Z",
                "2026-10-01T03:59:59Z",
                "2026-10-01T04:00:00Z",
            ],
        ),
        (
            "2026-03-08",
            "America/New_York",
            [
                "2026-03-08T04:59:59Z",
                "2026-03-08T05:00:00Z",
                "2026-03-09T03:59:59Z",
                "2026-03-09T04:00:00Z",
            ],
        ),
        (
            "2026-11-01",
            "America/New_York",
            [
                "2026-11-01T03:59:59Z",
                "2026-11-01T05:30:00Z",
                "2026-11-01T06:30:00Z",
                "2026-11-02T05:00:00Z",
            ],
        ),
    ] {
        let fixture = Fixture::new();
        for ts in timestamps {
            fixture.add(&row(ts, UsageKind::Main));
        }
        let result = fixture.report(day, day, timezone, "all", "day");
        assert_eq!(result["totals"]["calls"], 2, "{day} {timezone}");
        assert_eq!(result["days"][0]["date"], day);
        assert_eq!(result["models"][0]["totals"]["calls"], 2);
    }
    let fixture = Fixture::new();
    fixture.add(&row("2011-12-30T09:59:59Z", UsageKind::Main));
    fixture.add(&row("2011-12-30T10:00:00Z", UsageKind::Main));
    let result = fixture.report("2011-12-30", "2011-12-30", "Pacific/Apia", "all", "day");
    assert_eq!(result["totals"]["calls"], 0);
}

#[test]
fn deduplicates_calls_and_counts_complete_bad_rows() {
    let fixture = Fixture::new();
    let record = row("2026-09-30T18:00:00Z", UsageKind::Main);
    fixture.add(&record);
    fixture.raw("2026-10.jsonl", &record.to_line().unwrap());
    fixture.raw("2026-09.jsonl", &[0xff, b'\n']);
    let mut long = vec![b'x'; MAX_LINE_BYTES * 2];
    long.push(b'\n');
    fixture.raw("2026-09.jsonl", &long);
    let mut wrong_schema = record.clone();
    wrong_schema.schema = "unknown-schema".into();
    fixture.add(&wrong_schema);
    let invalid_ts = record.to_line().unwrap();
    let invalid_ts = String::from_utf8(invalid_ts)
        .unwrap()
        .replace("2026-09-30", "2026-09-31");
    fixture.raw("2026-09.jsonl", invalid_ts.as_bytes());
    fixture.add(&row("2026-09-30T18:00:01Z", UsageKind::Main));
    fixture.raw("2026-10.jsonl", b"{\"incomplete\":");
    fixture.raw("2026-04.jsonl", b"{malformed unselected shard}\n");
    let result = fixture.report(
        "2026-10-01",
        "2026-10-01",
        "Asia/Shanghai",
        "all",
        "summary",
    );
    assert_eq!(result["totals"]["calls"], 2);
    assert_eq!(result["skipped_rows"], 4);
}

#[test]
fn groups_main_and_delegated_usage_by_parent_session() {
    let fixture = Fixture::new();
    let session = Uuid::new_v4();
    let agent = Uuid::new_v4();
    let mut main = row("2026-09-02T12:00:00Z", UsageKind::Main);
    main.session_id = Some(session);
    main.client = ClientKind::Cli;
    main.usage.input_tokens = Some(1_000);
    main.usage.output_tokens = Some(500);
    main.usage.total_tokens = Some(1_500);
    fixture.add(&main);
    let mut delegated = row("2026-09-02T12:05:00Z", UsageKind::Subagent);
    delegated.session_id = Some(session);
    delegated.agent_id = Some(agent.to_string());
    delegated.model = Some("worker-model".into());
    delegated.client = ClientKind::Cli;
    delegated.usage.input_tokens = Some(2_000);
    delegated.usage.output_tokens = Some(1_000);
    delegated.usage.total_tokens = Some(3_000);
    fixture.add(&delegated);
    let mut other = row("2026-09-02T13:00:00Z", UsageKind::Main);
    other.session_id = Some(Uuid::new_v4());
    other.client = ClientKind::Cli;
    other.usage.total_tokens = Some(700);
    fixture.add(&other);
    let result = fixture.report("2026-09-02", "2026-09-02", "UTC", "all", "agents");
    let sessions = result["sessions"].as_array().unwrap();
    assert_eq!(sessions.len(), 2, "{sessions:?}");
    let pair = sessions
        .iter()
        .find(|row| row["session"] == session.to_string())
        .unwrap();
    assert_eq!(pair["main"]["input"], 1_000);
    assert_eq!(pair["main"]["output"], 500);
    assert_eq!(pair["subagents"]["total"], 3_000);
    assert_eq!(pair["ratio"].as_f64(), Some(2.0));
    assert_eq!(pair["agents"][0]["agent"], agent.to_string());
    assert_eq!(pair["agents"][0]["tokens"]["total"], 3_000);
    let solo = sessions
        .iter()
        .find(|row| row["session"] != session.to_string())
        .unwrap();
    assert_eq!(solo["subagents"]["calls"], 0);
    assert!(solo["ratio"].is_null());
}

#[test]
fn session_usage_respects_the_source_filter() {
    let fixture = Fixture::new();
    let session = Uuid::new_v4();
    let mut main = row("2026-09-02T12:00:00Z", UsageKind::Main);
    main.session_id = Some(session);
    main.client = ClientKind::Cli;
    main.usage.total_tokens = Some(100);
    fixture.add(&main);
    let mut delegated = row("2026-09-02T12:01:00Z", UsageKind::Subagent);
    delegated.session_id = Some(session);
    delegated.agent_id = Some(Uuid::new_v4().to_string());
    delegated.client = ClientKind::Tui;
    delegated.usage.total_tokens = Some(900);
    fixture.add(&delegated);
    let cli = fixture.report("2026-09-02", "2026-09-02", "UTC", "cli", "agents");
    assert_eq!(cli["sessions"][0]["subagents"]["calls"], 0);
    assert_eq!(cli["sessions"][0]["main"]["total"], 100);
    let tui = fixture.report("2026-09-02", "2026-09-02", "UTC", "tui", "agents");
    assert_eq!(tui["sessions"][0]["main"]["calls"], 0);
    assert_eq!(tui["sessions"][0]["subagents"]["total"], 900);
}

#[test]
fn day_totals_price_unknown_models_at_the_fallback_rate() {
    let fixture = Fixture::new();
    let mut unknown = row("2026-09-02T12:00:00Z", UsageKind::Main);
    unknown.model = Some("qwen4-35b-a3b-q4".into());
    unknown.usage.input_tokens = Some(100);
    unknown.usage.cache_read_tokens = Some(25);
    unknown.usage.output_tokens = Some(0);
    fixture.add(&unknown);
    let mut local = row("2026-09-02T13:00:00Z", UsageKind::Main);
    local.model = Some("qwen4-35b-a3b-q4".into());
    local.local = true;
    local.usage.input_tokens = Some(100);
    local.usage.output_tokens = Some(0);
    fixture.add(&local);
    let mut missing_usage = row("2026-09-02T14:00:00Z", UsageKind::Main);
    missing_usage.model = Some("qwen4-35b-a3b-q4".into());
    fixture.add(&missing_usage);
    let result = fixture.report("2026-09-02", "2026-09-02", "UTC", "all", "day");
    // 2026-09-02T12:00Z is off-peak: half of (300_000, 6_000, 1_200_000) per M.
    let expected = ((300_000u64 / 2) * 75 + 6_000 / 2 * 25) as f64 / 1e12;
    assert_eq!(result["totals"]["calls"], 3);
    assert_eq!(result["totals"]["priced_calls"], 1);
    assert_eq!(result["totals"]["unpriced_calls"], 2);
    assert_eq!(result["totals"]["estimated_usd"], expected);
    let model = &result["models"][0];
    assert_eq!(model["totals"]["priced_calls"], 1);
    assert_eq!(model["totals"]["unpriced_calls"], 2);
    assert_eq!(model["totals"]["estimated_usd"], expected);
}

#[test]
fn rolls_up_usage_independently_and_filters_source() {
    let fixture = Fixture::new();
    let mut first = row("2026-09-02T12:00:00Z", UsageKind::Main);
    first.session_id = Some(Uuid::new_v4());
    first.client = ClientKind::Cli;
    first.usage.input_tokens = Some(100);
    first.usage.cache_read_tokens = Some(25);
    first.usage.output_tokens = Some(0);
    first.workspace = Some(PathBuf::from("synthetic-private-workspace"));
    fixture.add(&first);
    let mut second = row("2026-09-03T12:00:00Z", UsageKind::Main);
    second.session_id = first.session_id;
    second.client = ClientKind::Cli;
    second.usage.input_tokens = Some(300);
    second.usage.total_tokens = Some(310);
    second.outcome = Outcome::Error;
    fixture.add(&second);
    let mut third = row("2026-09-03T13:00:00Z", UsageKind::Main);
    third.client = ClientKind::Tui;
    third.outcome = Outcome::Cancelled;
    fixture.add(&third);
    let result = fixture.report("2026-09-01", "2026-09-03", "UTC", "cli", "summary");
    // 2026-09-02T12:00Z is outside DeepSeek peak hours: off-peak flash rates are
    // half of (300_000, 6_000, 1_200_000) per million tokens.
    let off_peak = ((300_000u64 / 2) * 75 + 6_000 / 2 * 25) as f64 / 1e12;
    assert_eq!(
        result["totals"],
        json!({
            "tokens": 310, "input": 400, "output": 0, "cache_read": 25, "cache_rate": 0.25,
            "prefill_tps": null, "decode_tps": null, "prefill_calls": 0, "decode_calls": 0,
            "calls": 2, "sessions": 1, "active_days": 2, "known_usage_calls": 2,
            "priced_calls": 1,
            "unpriced_calls": 1,
            "estimated_usd": off_peak,
            "worker_runs": 0, "unknown_run_calls": 0,
            "errors": 1, "cancelled": 0
        })
    );
    assert_eq!(result["days"][0]["totals"]["calls"], 0);
    assert!(result["days"][1]["totals"]["tokens"].is_null());
    assert_eq!(result["days"][1]["totals"]["sessions"], 1);
    assert_eq!(result["days"][2]["totals"]["sessions"], 1);
    assert_eq!(result["days"][0]["source_calls"], json!({}));
    assert_eq!(result["days"][2]["source_calls"], json!({"cli": 1}));
    let all = fixture.report("2026-09-03", "2026-09-03", "UTC", "all", "summary");
    assert_eq!(all["days"][0]["source_calls"], json!({"cli": 1, "tui": 1}));
    assert!(!result.to_string().contains("synthetic-private-workspace"));
    assert!(
        !result
            .to_string()
            .contains(&first.session_id.unwrap().to_string())
    );
    let tui = fixture.report("2026-09-03", "2026-09-03", "UTC", "tui", "day");
    assert_eq!(tui["totals"]["calls"], 1);
    assert_eq!(tui["totals"]["cancelled"], 1);
    assert_eq!(tui["totals"]["known_usage_calls"], 0);
    assert!(tui["totals"]["cache_rate"].is_null());
}

#[test]
fn inference_speeds_are_weighted_deduplicated_and_source_filtered() {
    let fixture = Fixture::new();
    for (index, client, tokens, seconds) in
        [(0, ClientKind::Cli, 100, 1), (1, ClientKind::Tui, 900, 3)]
    {
        let mut sample = row("2026-09-01T12:00:00Z", UsageKind::Main);
        sample.client = client;
        sample.usage.input_tokens = Some(10_000);
        sample.usage.cache_read_tokens = Some(9_000);
        sample.usage.server_timing = Some(ServerTiming {
            prefill: Some(InferencePhase {
                tokens,
                duration_us: seconds * 1_000_000,
            }),
            decode: Some(InferencePhase {
                tokens: tokens / 10,
                duration_us: seconds * 1_000_000,
            }),
        });
        fixture.add(&sample);
        if index == 1 {
            fixture.add(&sample);
        }
        let mut unsuccessful = sample.clone();
        unsuccessful.id = Uuid::new_v4();
        unsuccessful.outcome = if index == 0 {
            Outcome::Error
        } else {
            Outcome::Cancelled
        };
        fixture.add(&unsuccessful);
    }
    let result = fixture.report("2026-09-01", "2026-09-01", "UTC", "all", "day");
    let totals = &result["models"][0]["totals"];
    assert_eq!(totals["calls"], 4);
    assert_eq!(totals["prefill_calls"], 2);
    assert_eq!(totals["decode_calls"], 2);
    assert_eq!(totals["prefill_tps"].as_f64(), Some(250.0));
    assert_eq!(totals["decode_tps"].as_f64(), Some(25.0));
    let filtered = fixture.report("2026-09-01", "2026-09-01", "UTC", "cli", "day");
    assert_eq!(
        filtered["models"][0]["totals"]["prefill_tps"].as_f64(),
        Some(100.0)
    );
    assert_eq!(filtered["models"][0]["totals"]["prefill_calls"], 1);
}

#[test]
fn inference_phases_have_independent_coverage_and_legacy_rows_stay_unknown() {
    let fixture = Fixture::new();
    let legacy = row("2026-09-01T12:00:00Z", UsageKind::Main);
    fixture.add(&legacy);
    let mut partial = legacy.clone();
    partial.id = Uuid::new_v4();
    partial.usage.server_timing = Some(ServerTiming {
        prefill: Some(InferencePhase {
            tokens: 100,
            duration_us: 0,
        }),
        decode: Some(InferencePhase {
            tokens: 0,
            duration_us: 1_000_000,
        }),
    });
    fixture.add(&partial);
    let mut other = legacy;
    other.id = Uuid::new_v4();
    other.provider = Some("provider-b".to_owned());
    fixture.add(&other);
    let result = fixture.report("2026-09-01", "2026-09-01", "UTC", "all", "day");
    let first = &result["models"][0]["totals"];
    assert!(first["prefill_tps"].is_null());
    assert_eq!(first["prefill_calls"], 0);
    assert_eq!(first["decode_tps"].as_f64(), Some(0.0));
    assert_eq!(first["decode_calls"], 1);
    let second = &result["models"][1]["totals"];
    assert!(second["prefill_tps"].is_null());
    assert!(second["decode_tps"].is_null());
}

#[test]
fn attributes_worker_auxiliary_and_compression_without_inventing_runs() {
    let fixture = Fixture::new();
    let mut worker = row("2026-09-01T12:00:00Z", UsageKind::Subagent);
    worker.run_id = Some(Uuid::new_v4());
    fixture.add(&worker);
    let mut helper = row("2026-09-02T12:00:00Z", UsageKind::Auxiliary);
    helper.run_id = worker.run_id;
    helper.provider = Some("provider-b".into());
    fixture.add(&helper);
    let mut compression = row("2026-09-01T14:00:00Z", UsageKind::Compression);
    compression.agent_id = Some(Uuid::new_v4().to_string());
    fixture.add(&compression);
    let legacy = row("2026-09-01T15:00:00Z", UsageKind::Subagent);
    let mut legacy_json = serde_json::to_value(legacy).unwrap();
    legacy_json.as_object_mut().unwrap().remove("run_id");
    fixture.raw("2026-09.jsonl", format!("{legacy_json}\n").as_bytes());
    fixture.add(&row("2026-09-01T16:00:00Z", UsageKind::Auxiliary));
    let result = fixture.report("2026-09-01", "2026-09-02", "UTC", "unknown", "agents");
    assert_eq!(result["totals"]["calls"], 5);
    assert_eq!(result["totals"]["worker_runs"], 1);
    assert_eq!(result["totals"]["unknown_run_calls"], 2);
    assert_eq!(result["agents"].as_array().unwrap().len(), 2);
    assert_eq!(result["agents"][0]["totals"]["calls"], 3);
    assert_eq!(result["agents"][0]["totals"]["unknown_run_calls"], 2);
    assert_eq!(result["agents"][1]["totals"]["worker_runs"], 1);
    assert_eq!(result["agents"][0]["agent"], "model-a");
    assert_eq!(result["models"], json!([]));
    assert_eq!(result["skills"], json!([]));
}

#[test]
fn day_detail_lists_subagents_and_skill_reads() {
    let fixture = Fixture::new();
    let run = Uuid::new_v4();
    let mut reader = row("2026-09-02T00:30:00Z", UsageKind::Subagent);
    reader.run_id = Some(run);
    reader.model = Some("model-reader".into());
    fixture.add(&reader);
    let mut repeated = row("2026-09-02T01:00:00Z", UsageKind::Subagent);
    repeated.run_id = Some(run);
    repeated.model = Some("model-reader".into());
    fixture.add(&repeated);
    let mut unnamed = row("2026-09-02T02:00:00Z", UsageKind::Subagent);
    unnamed.model = None;
    fixture.add(&unnamed);
    fixture.add(&row("2026-09-02T03:00:00Z", UsageKind::Main));
    let read = |name: &str| {
        json!({"role": "assistant", "content": "", "tool_calls": [
            {"id": "call-1", "name": "read_skill", "arguments": serde_json::to_string(&json!({"name": name})).unwrap()}
        ]})
    };
    // 2026-09-02T12:00:00Z. A later session must not be counted for this UTC day.
    fixture.session(
        1_788_350_400,
        json!([
            read("image-processing"),
            read("image-processing"),
            {"role": "assistant", "content": "", "tool_calls": [
                {"id": "browse", "name": "list_skills", "arguments": "{\"name\":\"image-processing\"}"}
            ]},
            {"role": "assistant", "content": "", "tool_calls": [
                {"id": "bad-json", "name": "read_skill", "arguments": "not json"},
                {"id": "bad-name", "name": "read_skill", "arguments": "{\"name\":\"../secret\"}"}
            ]},
            {"role": "assistant", "content": "", "toolCalls": [
                {"id": "swift", "toolName": "read_skill", "argumentsJSON": "{\"name\":\"lark-doc\"}"}
            ]}
        ]),
    );
    fixture.session(1_788_393_600, json!([read("next-day")]));
    let result = fixture.report("2026-09-02", "2026-09-02", "UTC", "all", "day");
    assert_eq!(result["totals"]["calls"], 4);
    assert_eq!(result["models"].as_array().unwrap().len(), 3);
    assert_eq!(result["agents"].as_array().unwrap().len(), 2);
    let reader = result["agents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|group| group["agent"] == "model-reader")
        .unwrap();
    assert_eq!(reader["totals"]["calls"], 2);
    assert_eq!(reader["totals"]["worker_runs"], 1);
    assert_eq!(reader["provider"], "provider-a");
    let unnamed = result["agents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|group| group["agent"] == "unknown")
        .unwrap();
    assert_eq!(unnamed["totals"]["unknown_run_calls"], 1);
    assert_eq!(
        result["skills"],
        json!([
            {"name": "", "executions": 2},
            {"name": "image-processing", "executions": 2},
            {"name": "lark-doc", "executions": 1}
        ])
    );
    let agents = fixture.report("2026-09-02", "2026-09-02", "UTC", "all", "agents");
    assert_eq!(agents["skills"], json!([]));
    let runs: u64 = agents["agents"]
        .as_array()
        .unwrap()
        .iter()
        .map(|group| group["totals"]["worker_runs"].as_u64().unwrap())
        .sum();
    assert_eq!(runs, 1);
}

#[test]
fn missing_shards_are_empty_and_unreadable_shards_return_errors() {
    let fixture = Fixture::new();
    let result = fixture.report("2026-09-15", "2026-09-15", "UTC", "mobile", "summary");
    assert_eq!(result["totals"]["calls"], 0);
    assert!(result["totals"]["tokens"].is_null());
    fs::create_dir(fixture.ledger.join("2026-09.jsonl")).unwrap();
    let query = Query::parse(args("2026-09-15", "2026-09-15", "UTC", "all", "summary")).unwrap();
    let error = read_report(&fixture.ledger, &fixture.home, query)
        .err()
        .unwrap();
    assert!(error.contains("2026-09.jsonl"));
}
