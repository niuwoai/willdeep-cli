//! Hints for the next action, never evidence. Parsing does no I/O. Treat process
//! output as untrusted and keep all free-form error text out of host guidance.
use std::collections::VecDeque;
use std::path::{Component, Path};
use std::sync::LazyLock;

use regex::Regex;
use serde::Serialize;

use super::{CommandVerification, VerificationStatus};

const HISTORY_LIMIT: usize = 32;
const SCAN_BYTES: usize = 128 * 1024;
const MAX_LINE: usize = 2048;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Kind {
    Assertion,
    Compiler,
    Runtime,
    Dependency,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub(in crate::tools) struct Signal {
    kind: Kind,
    #[serde(skip_serializing_if = "Option::is_none")]
    location: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    code: Option<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Trend {
    First,
    Repeated,
    PersistsAfterChange,
    DifferentSignal,
}

#[derive(Clone, Debug, Serialize)]
pub(in crate::tools) struct Diagnosis {
    #[serde(flatten)]
    signal: Signal,
    change: Trend,
    next: &'static str,
}

impl Diagnosis {
    pub(in crate::tools) fn append_to(&self, output: &mut String) {
        if let Ok(json) = serde_json::to_string(self) {
            output.push_str("\n[verification-diagnosis] ");
            output.push_str(&json);
        }
    }
}

struct Entry {
    command: String,
    snapshot: Option<String>,
    diagnosis: Diagnosis,
}

#[derive(Default)]
pub(in crate::tools) struct History(VecDeque<Entry>);

impl History {
    pub(in crate::tools) fn observe(
        &mut self,
        record: &CommandVerification,
        signal: Option<Signal>,
    ) -> Option<Diagnosis> {
        let previous = self
            .0
            .iter()
            .position(|entry| entry.command == record.command)
            .and_then(|i| self.0.remove(i));
        // A pass, an inconclusive run or an unrecognized error ends the streak.
        let signal = signal?;
        let change = match previous {
            None => Trend::First,
            Some(entry) if entry.diagnosis.signal != signal => Trend::DifferentSignal,
            Some(entry)
                if matches!((&entry.snapshot, &record.snapshot_id),
                (Some(before), Some(after)) if before != after) =>
            {
                Trend::PersistsAfterChange
            }
            Some(_) => Trend::Repeated,
        };
        let next = match change {
            Trend::Repeated => {
                "Stop blind retries. Inspect the failing code and test a different hypothesis before rerunning the same check."
            }
            Trend::PersistsAfterChange => {
                "The same signal persists. Review the diff against the failing path and test a new hypothesis before rerunning the same check."
            }
            Trend::DifferentSignal => {
                "Inspect the new failure and check the last diff for regressions. Rerun the original check with the same cwd and filters."
            }
            Trend::First => match signal.kind {
                Kind::Assertion => {
                    "Compare expected and actual values. Trace the implementation without weakening the test. Rerun the original check with the same cwd and filters."
                }
                Kind::Compiler => {
                    "Inspect the first compiler error and relevant declarations. Fix the cause and rerun the same check."
                }
                Kind::Runtime => {
                    "Inspect the project stack frame and the inputs that reached it. Recheck the fix with the original command."
                }
                Kind::Dependency => {
                    "Check the selected runtime and declared dependencies before editing code. Rerun the same check in the intended environment."
                }
            },
        };
        let diagnosis = Diagnosis {
            signal,
            change,
            next,
        };
        if self.0.len() == HISTORY_LIMIT {
            self.0.pop_front();
        }
        self.0.push_back(Entry {
            command: record.command.clone(),
            snapshot: record.snapshot_id.clone(),
            diagnosis: diagnosis.clone(),
        });
        Some(diagnosis)
    }

    pub(super) fn current(&self, command: &str, snapshot: &Option<String>) -> Option<&Diagnosis> {
        self.0
            .iter()
            .find(|entry| entry.command == command && &entry.snapshot == snapshot)
            .map(|entry| &entry.diagnosis)
    }
}

static ANSI: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\x1b\[[0-9;]*m").unwrap());
static RUST_ERROR: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^error\[(E[0-9]{4})\]:").unwrap());
static TS_ERROR: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\berror (TS[0-9]{3,6}):").unwrap());
static LOCATION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"^([A-Za-z0-9_./-]+\.(?:rs|py|js|jsx|cjs|mjs|ts|tsx|go|java|kt|swift|rb|c|cpp|h))(?::|\(|", line )([1-9][0-9]{0,6})(?:[:,]([1-9][0-9]{0,5}))?(?:\)|:|,| |$)"#,
    )
    .unwrap()
});

fn location(root: &Path, cwd: &str, input: &str) -> Option<String> {
    let matched = LOCATION.captures(input)?;
    let path = Path::new(&matched[1]);
    let relative = if path.is_absolute() {
        path.strip_prefix(root).ok()?.to_owned()
    } else {
        Path::new(cwd).join(path)
    };
    let mut parts = Vec::new();
    for component in relative.components() {
        match component {
            Component::CurDir => continue,
            Component::Normal(part) => {
                let part = part.to_str()?;
                if part.starts_with('.')
                    || matches!(part, "node_modules" | "target" | "site-packages")
                    || !part
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
                {
                    return None;
                }
                parts.push(part);
            }
            _ => return None,
        }
    }
    let path = parts.join("/");
    if path.is_empty() || path.len() > 200 {
        return None;
    }
    let mut result = format!("{}:{}", path, &matched[2]);
    if let Some(column) = matched.get(3) {
        result.push(':');
        result.push_str(column.as_str());
    }
    Some(result)
}

pub(in crate::tools) fn parse(
    record: &CommandVerification,
    root: &Path,
    output: &str,
) -> Option<Signal> {
    if record.status != VerificationStatus::Failed || record.exit_code.is_none_or(|code| code <= 0)
    {
        return None;
    }
    // Long builds can put the only useful frame after thousands of progress
    // lines. Never join a partial path or traceback across the skipped middle.
    let (head, tail) = if output.len() > SCAN_BYTES {
        let half = SCAN_BYTES / 2;
        let head = &output[..output.floor_char_boundary(half)];
        let tail = &output[output.ceil_char_boundary(output.len() - half)..];
        (
            head.rsplit_once('\n').map_or("", |(s, _)| s),
            tail.split_once('\n').map_or("", |(_, s)| s),
        )
    } else {
        (output, "")
    };
    if [head, tail].into_iter().any(|text| {
        crate::sandbox::looks_like_denial(text) || crate::sandbox::looks_like_network_denial(text)
    }) {
        return None;
    }
    let cwd = record
        .command
        .strip_prefix("[cwd:")
        .and_then(|s| s.split_once("] "))
        .map_or("", |(cwd, _)| cwd);
    parse_lines(root, cwd, head).or_else(|| parse_lines(root, cwd, tail))
}

fn parse_lines(root: &Path, cwd: &str, output: &str) -> Option<Signal> {
    let mut frame = None;
    let mut kind = None;
    let mut rust = None;
    let mut rust_error = false;
    for raw in output.lines().filter(|s| s.len() <= MAX_LINE) {
        let clean = ANSI.replace_all(raw, "");
        let line = clean.trim();
        if let Some(found) = RUST_ERROR.captures(line) {
            rust = Some(found[1].to_owned());
            rust_error = true;
            continue;
        }
        if line.starts_with("error: ") || line.starts_with("warning: ") {
            rust_error = line.starts_with("error: ");
            continue;
        }
        if rust_error && let Some(path) = line.strip_prefix("--> ") {
            return Some(Signal {
                kind: Kind::Compiler,
                location: location(root, cwd, path),
                code: rust,
            });
        }
        if let Some(found) = TS_ERROR.captures(line) {
            return Some(Signal {
                kind: Kind::Compiler,
                location: location(root, cwd, line),
                code: Some(found[1].to_owned()),
            });
        }
        if line.starts_with("ModuleNotFoundError:")
            || line.starts_with("Error: Cannot find module ")
            || line.starts_with("ImportError:")
        {
            kind = Some(Kind::Dependency);
            break;
        }
        if let Some(path) = line.strip_prefix("File \"") {
            // Python prints the innermost frame last.
            if let Some(path) = location(root, cwd, path) {
                frame = Some(path);
            }
            continue;
        }
        if let Some((_, path)) = line.split_once(" panicked at ") {
            frame = location(root, cwd, path);
            kind = Some(Kind::Runtime);
            continue;
        }
        if line.starts_with("AssertionError")
            || line.contains(": AssertionError")
            || line.starts_with("E       AssertionError")
            || (line.starts_with("assertion ") && line.contains("failed"))
            || line.starts_with("Error: expect(")
            || line.starts_with("E       assert ")
        {
            kind = Some(Kind::Assertion);
            if let Some(path) = location(root, cwd, line) {
                frame = Some(path);
            }
            if frame.is_some() {
                break;
            }
        } else if line.starts_with("TypeError:")
            || line.starts_with("ValueError:")
            || line.starts_with("ReferenceError:")
            || line.starts_with("panic:")
        {
            kind.get_or_insert(Kind::Runtime);
        }
        if let Some(rest) = line.strip_prefix("at ") {
            let path = rest.rsplit_once('(').map_or(rest, |(_, path)| path);
            if frame.is_none() {
                frame = location(root, cwd, path);
            }
        } else if line.starts_with("--- FAIL: ") {
            kind.get_or_insert(Kind::Runtime);
        } else if kind.is_some() && frame.is_none() && line.contains(".go:") {
            frame = location(root, cwd, line);
        }
    }
    if rust.is_some() {
        return Some(Signal {
            kind: Kind::Compiler,
            location: None,
            code: rust,
        });
    }
    Some(Signal {
        kind: kind?,
        location: frame,
        code: None,
    })
}

#[cfg(test)]
mod tests;
