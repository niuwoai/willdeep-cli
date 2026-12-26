//! Keep the approved argument vector intact. Require evidence from the selected
//! runner in addition to its exit status; an empty selection is not a pass.
use anyhow::{Result, bail, ensure};
use regex::Regex;
use willdeep_core::{judge::redact_credentials_preserving_layout, sandbox};

#[derive(Clone, Copy, Debug)]
pub(crate) enum Runner {
    Cargo,
    Go,
    Node,
    Pytest,
    Unittest,
    Ruby,
    Javascript,
}

impl Runner {
    pub(crate) fn parse(argv: &[String]) -> Result<Self> {
        ensure!(
            (1..=64).contains(&argv.len())
                && argv.iter().all(|arg| {
                    !arg.is_empty()
                        && arg.len() <= 1024
                        && !arg.starts_with(['/', '@'])
                        && !arg.contains(['\\', '=', ';', '|', '&', '$', '`', '<', '>'])
                        && !arg.split('/').any(|s| s == "..")
                        && !arg.chars().any(|c| c.is_whitespace() || c.is_control())
                        && redact_credentials_preserving_layout(arg) == *arg
                }),
            "expected a bounded, literal test argument vector"
        );
        let args: Vec<_> = argv.iter().map(String::as_str).collect();
        let (runner, rest) = match args.as_slice() {
            ["cargo" | "docker-cargo", "test", rest @ ..] => (Self::Cargo, rest),
            ["go", "test", rest @ ..] => (Self::Go, rest),
            ["node", "--test", rest @ ..] => (Self::Node, rest),
            ["python3", "-m", "unittest", rest @ ..] => (Self::Unittest, rest),
            ["python3", "-m", "pytest", rest @ ..] | ["pytest", rest @ ..] => (Self::Pytest, rest),
            ["ruby", file, rest @ ..] if !file.starts_with('-') && file.ends_with(".rb") => {
                (Self::Ruby, rest)
            }
            ["npm" | "yarn" | "pnpm", "test"] => return Ok(Self::Javascript),
            _ => bail!("unsupported test entry point; a test subcommand is required"),
        };
        for &arg in rest {
            if !arg.starts_with('-') {
                continue;
            }
            let allowed = match runner {
                Self::Cargo => matches!(
                    arg,
                    "-p" | "--package"
                        | "--workspace"
                        | "--lib"
                        | "--bin"
                        | "--test"
                        | "--tests"
                        | "--all-targets"
                        | "--locked"
                        | "--offline"
                        | "--frozen"
                        | "--features"
                        | "--all-features"
                        | "--no-default-features"
                        | "--"
                        | "--exact"
                        | "--nocapture"
                        | "--no-fail-fast"
                        | "-q"
                        | "--quiet"
                ),
                Self::Go => matches!(arg, "-v" | "-run" | "-count" | "-short"),
                Self::Unittest => {
                    matches!(arg, "-v" | "-q" | "-k" | "-s" | "-p" | "-t" | "--verbose")
                }
                Self::Pytest => {
                    matches!(arg, "-v" | "-q" | "-k" | "-x" | "-s" | "-m" | "--verbose")
                }
                Self::Ruby => matches!(arg, "-v" | "-n" | "--name"),
                Self::Node | Self::Javascript => false,
            };
            ensure!(allowed, "unsupported verification flag");
        }
        Ok(runner)
    }

    pub(super) fn assess(self, code: i32, output: &str) -> Result<()> {
        let passed = code == 0;
        let failure = if matches!(self, Self::Cargo) { 101 } else { 1 };
        let lower = output.to_ascii_lowercase();
        ensure!(
            (passed || code == failure)
                && !sandbox::looks_like_denial(output)
                && !sandbox::looks_like_network_denial(output)
                && ![
                    "permission denied",
                    "command not found",
                    "no tests found",
                    "no tests ran",
                    "no tests to run",
                    "could not compile",
                    "build failed",
                    "syntaxerror:",
                    "failed to resolve",
                    "no such file or directory",
                    "failed to start",
                    "error during collection",
                    "error collecting",
                    "(cached)"
                ]
                .iter()
                .any(|marker| lower.contains(marker)),
            "test execution was blocked or inconclusive (exit {code})"
        );
        let summary = match (self, passed) {
            (Self::Cargo, true) => r"(?m)^test result: ok\. [1-9]\d* passed; 0 failed;",
            (Self::Cargo, false) => r"(?m)^test result: FAILED\. \d+ passed; [1-9]\d* failed;",
            (Self::Go, true) => r"(?m)^ok\s+\S+\s+\d+\.\d+s",
            (Self::Go, false) => r"(?m)^--- FAIL: \S+",
            (Self::Node, true) => r"(?m)^(?:#|ℹ) pass [1-9]\d*\s*$",
            (Self::Node, false) => r"(?m)^(?:#|ℹ) fail [1-9]\d*\s*$",
            (Self::Pytest, true) => r"(?m)^=*[ \t]*[1-9]\d* passed\b.* in \d",
            (Self::Pytest, false) => r"(?m)^=*[ \t]*[1-9]\d* failed\b.* in \d",
            (Self::Unittest, true) => r"(?m)^Ran [1-9]\d* tests? in [\d.]+s\s+OK\s*$",
            (Self::Unittest, false) => {
                r"(?m)^Ran [1-9]\d* tests? in [\d.]+s\s+FAILED \(failures=[1-9]\d*\)\s*$"
            }
            (Self::Ruby, true) => {
                r"(?m)^[1-9]\d* (?:runs|tests), [1-9]\d* assertions, 0 failures, 0 errors"
            }
            (Self::Ruby, false) => {
                r"(?m)^[1-9]\d* (?:runs|tests), [1-9]\d* assertions, [1-9]\d* failures, 0 errors"
            }
            (Self::Javascript, true) => r"(?m)^\s*Tests:?\s+[1-9]\d* passed\b",
            (Self::Javascript, false) => r"(?m)^\s*Tests:?\s+[1-9]\d* failed\b",
        };
        ensure!(
            Regex::new(summary)?.is_match(output),
            "missing test evidence or unexpected runner result (exit {code})"
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_only_direct_test_invocations() {
        for (input, ok) in [
            ("cargo test -p example --lib case -- --exact", true),
            ("go test ./...", true),
            ("python3 -m unittest discover", true),
            ("node --test tests/unit.js", true),
            ("ruby test/unit.rb", true),
            ("sh -c anything", false),
            ("/bin/cargo test", false),
            ("python3 -c anything", false),
            ("node -e anything", false),
            ("cargo run", false),
            ("cargo test --no-run", false),
            ("cargo test --config other", false),
            ("npm exec -- test", false),
            ("pytest ../outside", false),
            ("pytest --collect-only", false),
        ] {
            let argv = input
                .split_whitespace()
                .map(String::from)
                .collect::<Vec<_>>();
            assert_eq!(Runner::parse(&argv).is_ok(), ok, "{input}");
        }
    }

    #[test]
    fn status_and_test_evidence_must_agree() {
        let pass = "test result: ok. 1 passed; 0 failed; 0 ignored";
        let fail = "test result: FAILED. 0 passed; 1 failed; 0 ignored";
        for (runner, code, output, ok) in [
            (Runner::Cargo, 0, pass, true),
            (Runner::Cargo, 101, fail, true),
            (Runner::Cargo, 0, fail, false),
            (Runner::Cargo, 127, fail, false),
            (
                Runner::Cargo,
                0,
                "test result: ok. 0 passed; 0 failed;",
                false,
            ),
            (Runner::Pytest, 0, "3 passed in 0.04s", true),
            (
                Runner::Pytest,
                1,
                "1 failed in 0.04s\nPermission denied",
                false,
            ),
            (
                Runner::Unittest,
                1,
                "Ran 1 test in 0.003s\n\nFAILED (failures=1)",
                true,
            ),
            (
                Runner::Unittest,
                0,
                "Ran 1 test in 0.003s\n\nOK (skipped=1)",
                false,
            ),
            (Runner::Go, 0, "ok\tpkg\t(cached)", false),
            (
                Runner::Ruby,
                1,
                "1 runs, 1 assertions, 1 failures, 0 errors",
                true,
            ),
            (Runner::Node, 0, "# pass 0\n# fail 0", false),
        ] {
            assert_eq!(
                runner.assess(code, output).is_ok(),
                ok,
                "{runner:?}: {output}"
            );
        }
    }
}
