use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{ClientKind, Outcome, UsageLedgerSink, now_millis};

pub const COMPRESSION_SCHEMA: &str = "willdeep.compression.v1";

pub fn compression_dir(ledger_dir: &Path) -> PathBuf {
    ledger_dir.join("compressions")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompressionMode {
    Automatic,
    Manual,
}

/// One context operation. Its billed requests remain in the usage ledger.
#[derive(Debug, Serialize, Deserialize)]
pub struct CompressionRecord {
    pub schema: String,
    pub id: Uuid,
    pub client: ClientKind,
    pub session_id: Option<Uuid>,
    pub agent_id: Option<String>,
    pub run_id: Option<Uuid>,
    pub subagent: bool,
    pub mode: CompressionMode,
    pub started_ms: u64,
    pub finished_ms: u64,
    pub outcome: Outcome,
    pub before_tokens: u64,
    pub after_tokens: Option<u64>,
    pub threshold_tokens: u64,
}

/// Records an interrupted operation even when its future is dropped.
pub(crate) struct CompressionOperation {
    sink: Arc<UsageLedgerSink>,
    record: Option<CompressionRecord>,
}

impl CompressionOperation {
    pub(super) fn new(sink: Arc<UsageLedgerSink>, record: CompressionRecord) -> Self {
        Self {
            sink,
            record: Some(record),
        }
    }

    pub(crate) fn id(&self) -> Uuid {
        self.record
            .as_ref()
            .expect("active compression operation")
            .id
    }

    pub(crate) fn finish(&mut self, after_tokens: Option<u64>) {
        if let Some(record) = self.record.as_mut() {
            record.after_tokens = after_tokens;
            record.outcome = if after_tokens.is_some() {
                Outcome::Ok
            } else {
                Outcome::Error
            };
        }
        self.write();
    }

    fn write(&mut self) {
        if let Some(mut record) = self.record.take() {
            record.finished_ms = now_millis().max(record.started_ms);
            self.sink.submit_compression(record);
        }
    }
}

impl Drop for CompressionOperation {
    fn drop(&mut self) {
        self.write();
    }
}
