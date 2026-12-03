use chrono::{DateTime, Utc};
use serde::Serialize;
use willdeep_core::usage_ledger::ClientKind;

use super::{pricing, shards::Row};

#[derive(Default)]
pub(super) struct RunUsage {
    total_tokens: Option<u128>,
    estimated_picousd: Option<u128>,
    calls: u64,
    token_calls: u64,
    priced_calls: u64,
    source: Option<ClientKind>,
}

#[derive(Default, Serialize)]
pub(super) struct RunUsageTotals {
    total_tokens: Option<u128>,
    estimated_usd: Option<f64>,
    calls: u64,
    token_calls: u64,
    priced_calls: u64,
}

impl RunUsageTotals {
    /// Partial task subtotals are suitable for the detail row, not the role average.
    pub(super) fn complete_tokens(&self) -> Option<u128> {
        if self.token_calls == self.calls {
            self.total_tokens
        } else {
            None
        }
    }
}

impl RunUsage {
    pub(super) fn record(&mut self, row: &Row, completed_at: DateTime<Utc>) {
        if self.calls == 0 {
            self.source = Some(row.client);
        } else if self.source != Some(row.client) {
            self.source = None;
        }
        self.calls += 1;
        let usage = &row.usage;
        let total = usage
            .total_tokens
            .map(u128::from)
            .or_else(|| Some(u128::from(usage.input_tokens?) + u128::from(usage.output_tokens?)));
        if let Some(tokens) = total {
            *self.total_tokens.get_or_insert(0) += tokens;
            self.token_calls += 1;
        }
        if let Some(cost) = pricing::estimate(row, completed_at) {
            *self.estimated_picousd.get_or_insert(0) += cost;
            self.priced_calls += 1;
        }
    }

    pub(super) fn source(&self) -> ClientKind {
        self.source.unwrap_or(ClientKind::Unknown)
    }

    pub(super) fn totals(self) -> RunUsageTotals {
        RunUsageTotals {
            total_tokens: self.total_tokens,
            estimated_usd: self.estimated_picousd.map(pricing::to_usd),
            calls: self.calls,
            token_calls: self.token_calls,
            priced_calls: self.priced_calls,
        }
    }
}
