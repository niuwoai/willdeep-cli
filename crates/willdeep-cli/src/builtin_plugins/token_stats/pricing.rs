//! Public USD reference rates, not what a gateway or a subscription charged.

use chrono::{DateTime, Datelike, Timelike, Utc, Weekday};

use super::shards::Row;

// A microdollar per million tokens is a picodollar per token. Keep the
// multiplication and addition exact, converting to dollars at serialization.
const PICOUSD_PER_USD: f64 = 1_000_000_000_000.0;
const DEEPSEEK_SPLIT_RATE_AT: i64 = 1_786_896_000; // 2026-08-16 16:00 UTC
const OPENAI_STANDARD_CONTEXT: u64 = 272_000;
/// Models missing from the rate table are estimated at this model's public
/// price, so a gateway alias or a newly added model still gets a comparable
/// cost instead of being reported as unpriced.
const FALLBACK_PRICE_MODEL: &str = "deepseek-v4-flash";

type Price = (u64, u64, u64); // uncached input, cached input, output

pub(super) fn to_usd(picousd: u128) -> f64 {
    picousd as f64 / PICOUSD_PER_USD
}

pub(super) fn estimate(row: &Row, completed_at: DateTime<Utc>) -> Option<u128> {
    if row.local {
        return None;
    }
    // Do not turn arbitrary namespaced aliases into a recognized public model:
    // an exact rate-table hit keeps its own price, everything else is estimated
    // at the fallback model's rate for the same completion time.
    let input = row.usage.input_tokens?;
    let output = row.usage.output_tokens?;
    let cache = row.usage.cache_read_tokens.unwrap_or(0);
    let uncached = input.checked_sub(cache)?;
    let (input_rate, cache_rate, output_rate) = rate(row.model.as_deref(), input, completed_at)?;
    Some(
        u128::from(uncached) * u128::from(input_rate)
            + u128::from(cache) * u128::from(cache_rate)
            + u128::from(output) * u128::from(output_rate),
    )
}

fn rate(model: Option<&str>, input: u64, completed_at: DateTime<Utc>) -> Option<Price> {
    model
        .map(str::trim)
        .filter(|model| !model.is_empty())
        .map(str::to_ascii_lowercase)
        .and_then(|model| price(&model, input, completed_at))
        .or_else(|| price(FALLBACK_PRICE_MODEL, input, completed_at))
}

fn price(model: &str, input: u64, completed_at: DateTime<Utc>) -> Option<Price> {
    // DeepSeek public API pricing, matched to historical rates from Xedit.
    // https://api-docs.deepseek.com/quick_start/pricing
    let historical = completed_at.timestamp() < DEEPSEEK_SPLIT_RATE_AT;
    let peak = match model {
        "deepseek-v4-flash" | "deepseek-v4-flash-vision-exp" if historical => {
            return Some((140_000, 2_800, 280_000));
        }
        "deepseek-flash"
        | "deepseek-v4-flash"
        | "deepseek-v4-flash-vision-exp"
        | "deepseek-v4.1-flash"
        | "deepseek-v4.1-flash-1017" => Some((300_000, 6_000, 1_200_000)),
        "deepseek-v4-pro" if historical => return Some((435_000, 3_625, 870_000)),
        "deepseek-v4-pro" | "deepseek-v4-pro-0813" => Some((1_320_000, 44_000, 3_960_000)),
        _ => None,
    };
    if let Some((input, cache, output)) = peak {
        return Some(if deepseek_off_peak(completed_at) {
            (input / 2, cache / 2, output / 2)
        } else {
            (input, cache, output)
        });
    }

    // Exact IDs only. Snapshot from Xedit AgentModelPricing (2026-10-26).
    // Exclude variants whose billing depends on cache writes, ambiguous meter
    // semantics (native Anthropic), or an unpublished gateway rate (someim-*).
    let standard = match model {
        "gpt-6-astra" => (10_000_000, 1_000_000, 50_000_000),
        "gpt-6-sol" => (2_000_000, 200_000, 10_000_000),
        "gpt-6.1-sol" => (2_000_000, 100_000, 10_000_000),
        "gpt-6-luna" => (100_000, 10_000, 500_000),
        "gpt-5.6-sol" => (4_000_000, 400_000, 20_000_000),
        "gpt-5.6-terra" => (2_000_000, 200_000, 12_000_000),
        "gpt-5.6-luna" => (200_000, 20_000, 1_200_000),
        "gpt-5.6" => (5_000_000, 500_000, 30_000_000),
        "gpt-5.5" => (5_000_000, 500_000, 30_000_000),
        "gpt-5.4-mini" => (750_000, 75_000, 4_500_000),
        "gpt-5.3-codex" => (1_750_000, 175_000, 14_000_000),
        "gpt-5" | "gpt-5-codex" => (1_250_000, 125_000, 10_000_000),
        "gpt-5-mini" => (250_000, 25_000, 2_000_000),
        "gpt-5-nano" => (50_000, 5_000, 400_000),
        "gpt-4.1-mini" => (400_000, 100_000, 1_600_000),
        "gpt-4.1-nano" => (100_000, 25_000, 400_000),
        "gpt-4.1" => (2_000_000, 500_000, 8_000_000),
        "gpt-4o-mini" => (150_000, 75_000, 600_000),
        "gpt-4o" => (2_500_000, 1_250_000, 10_000_000),
        "o3" => (2_000_000, 500_000, 8_000_000),
        "o4-mini" => (1_100_000, 275_000, 4_400_000),
        "o3-mini" => (1_100_000, 550_000, 4_400_000),
        "gemini-2.5-flash-lite" => (100_000, 10_000, 400_000),
        "gemini-2.5-flash" => (300_000, 30_000, 2_500_000),
        "kimi-k3" => (3_000_000, 300_000, 15_000_000),
        _ => return None,
    };
    if input > OPENAI_STANDARD_CONTEXT
        && matches!(
            model,
            "gpt-6-sol" | "gpt-6.1-sol" | "gpt-6-astra" | "gpt-5.6-terra" | "gpt-5.6-luna"
        )
    {
        let (input, cache, output) = standard;
        return Some((input * 2, cache * 2, output * 3 / 2));
    }
    Some(standard)
}

fn deepseek_off_peak(utc: DateTime<Utc>) -> bool {
    if matches!(utc.weekday(), Weekday::Sat | Weekday::Sun)
        || !((1..4).contains(&utc.hour()) || (6..10).contains(&utc.hour()))
    {
        return true;
    }
    // Published State Council 2026 holiday calendar. Outside this calendar
    // keep the peak list rate rather than guessing when a holiday applies.
    // https://www.gov.cn/zhengce/content/202511/content_7047090.htm
    let local = utc.with_timezone(&chrono_tz::Asia::Shanghai);
    local.year() == 2026
        && matches!(
            (local.month(), local.day()),
            (1, 1..=3)
                | (2, 15..=23)
                | (4, 4..=6)
                | (5, 1..=5)
                | (6, 19..=21)
                | (9, 25..=27)
                | (10, 1..=7)
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uses_historical_peak_off_peak_and_holiday_rates() {
        let cases = [
            ("2026-08-16T15:59:59Z", (140_000, 2_800, 280_000)),
            ("2026-08-16T16:00:00Z", (150_000, 3_000, 600_000)),
            ("2026-12-03T01:00:00Z", (300_000, 6_000, 1_200_000)),
            ("2026-12-03T04:00:00Z", (150_000, 3_000, 600_000)),
            ("2026-10-01T06:00:00Z", (150_000, 3_000, 600_000)),
        ];
        for (ts, expected) in cases {
            assert_eq!(
                price("deepseek-v4-flash", 10, ts.parse().unwrap()),
                Some(expected),
                "{ts}"
            );
        }
    }

    #[test]
    fn unknown_models_are_estimated_at_the_fallback_rate() {
        for ts in [
            "2026-08-16T15:59:59Z",
            "2026-12-03T01:00:00Z",
            "2026-12-03T04:00:00Z",
        ] {
            let at: DateTime<Utc> = ts.parse().unwrap();
            let baseline = rate(Some(FALLBACK_PRICE_MODEL), 10, at);
            assert!(baseline.is_some(), "{ts}");
            for model in [
                Some("qwen4-35b-a3b-q4"),
                Some("niuwoai/Qwen4-35B-A3B-Q4"),
                Some("model-a"),
                Some(""),
                Some("   "),
                None,
            ] {
                assert_eq!(rate(model, 10, at), baseline, "{ts} {model:?}");
            }
        }
    }

    #[test]
    fn exact_table_hits_keep_their_own_rate() {
        let at = "2026-12-03T01:00:00Z".parse().unwrap();
        assert_ne!(
            rate(Some("gpt-5"), 10, at),
            rate(Some(FALLBACK_PRICE_MODEL), 10, at)
        );
    }
}
