use crate::types::{InferencePhase, ServerTiming};
use serde_json::Value;

const MICROS_PER_MILLI: f64 = 1_000.0;

/// llama.cpp-compatible timings use the tokens actually evaluated in each phase.
/// Never substitute billable input/output counts or client-side request latency.
pub(super) fn parse(value: &Value) -> Option<ServerTiming> {
    let timing = ServerTiming {
        prefill: phase(value, "prompt_n", "prompt_ms"),
        decode: phase(value, "predicted_n", "predicted_ms"),
    };
    (timing.prefill.is_some() || timing.decode.is_some()).then_some(timing)
}

fn phase(value: &Value, tokens: &str, millis: &str) -> Option<InferencePhase> {
    let tokens = value.get(tokens)?.as_u64()?;
    let micros = (value.get(millis)?.as_f64()? * MICROS_PER_MILLI).round();
    if !micros.is_finite() || micros < 1.0 || micros >= u64::MAX as f64 {
        return None;
    }
    Some(InferencePhase {
        tokens,
        duration_us: micros as u64,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn preserves_native_phase_counts_and_fractional_milliseconds() {
        let timing = parse(&json!({
            "prompt_n": 80, "prompt_ms": 2.125,
            "predicted_n": 12, "predicted_ms": 300.5
        }))
        .unwrap();
        assert_eq!(
            timing.prefill.unwrap(),
            InferencePhase {
                tokens: 80,
                duration_us: 2_125
            }
        );
        assert_eq!(
            timing.decode.unwrap(),
            InferencePhase {
                tokens: 12,
                duration_us: 300_500
            }
        );
    }

    #[test]
    fn missing_or_invalid_phases_do_not_invent_a_speed() {
        for value in [
            json!({}),
            json!({"prompt_n": 12}),
            json!({"prompt_ms": 20}),
            json!({"prompt_n": 12, "prompt_ms": 0}),
            json!({"prompt_n": 12, "prompt_ms": -2}),
            json!({"prompt_n": -1, "prompt_ms": 20}),
            json!({"prompt_n": 12, "prompt_ms": 1e100}),
        ] {
            assert!(parse(&value).is_none(), "{value}");
        }
        let timing = parse(&json!({"prompt_n": 0, "prompt_ms": 0,
            "predicted_n": 6, "predicted_ms": 120}))
        .unwrap();
        assert!(timing.prefill.is_none());
        assert_eq!(timing.decode.unwrap().tokens, 6);
    }
}
