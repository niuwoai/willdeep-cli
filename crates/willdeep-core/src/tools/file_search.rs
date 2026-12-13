//! Literal and regex workspace search backed by ripgrep.
//!
//! The rg child is async and killed when its deadline expires: a slow tree must
//! not block the agent loop or leave a process behind.

use globset::Glob;
use regex::RegexBuilder;

use super::{DEFAULT_MAX_RESULTS, GrepArgs, MAX_RESULTS, SearchArgs, ToolError, ToolRegistry};

/// Same ceiling Claude Code puts on Grep/Glob, so a pathological tree cannot
/// hold the agent for minutes.
const SEARCH_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);

impl ToolRegistry {
    pub(super) async fn search_files(&self, args: SearchArgs) -> Result<String, ToolError> {
        if matches!(args.mode, super::SearchMode::Map) {
            let map = crate::code_map::lookup(
                &self.workspace,
                &args.query,
                args.max_results.unwrap_or(crate::code_map::DEFAULT_LIMIT),
            )
            .await?;
            return serde_json::to_string(&map)
                .map_err(|e| ToolError::Io(std::io::Error::other(e)));
        }
        if args.query.is_empty() {
            return Ok("query is empty".to_owned());
        }
        match self
            .search_with_rg(&args.query, true, true, None, None, args.max_results)
            .await
        {
            Ok(Some(output)) => return Ok(output),
            Ok(None) => {}
            Err(error) => return Err(error),
        }
        let query = args.query.to_lowercase();
        self.search(None, None, args.max_results, |line| {
            line.to_lowercase().contains(&query)
        })
    }

    pub(super) async fn grep_files(&self, args: GrepArgs) -> Result<String, ToolError> {
        let regex = RegexBuilder::new(&args.pattern)
            .case_insensitive(!args.case_sensitive.unwrap_or(false))
            .build()
            .map_err(|error| ToolError::InvalidRegex(error.to_string()))?;
        let include = args
            .include
            .as_deref()
            .map(|pattern| {
                Glob::new(pattern)
                    .map(|glob| glob.compile_matcher())
                    .map_err(|error| ToolError::InvalidGlob(error.to_string()))
            })
            .transpose()?;
        match self
            .search_with_rg(
                &args.pattern,
                false,
                !args.case_sensitive.unwrap_or(false),
                args.path.as_deref(),
                args.include.as_deref(),
                args.max_results,
            )
            .await
        {
            Ok(Some(output)) => return Ok(output),
            Ok(None) => {}
            Err(error) => return Err(error),
        }
        self.search(
            args.path.as_deref(),
            include.as_ref(),
            args.max_results,
            |line| regex.is_match(line),
        )
    }

    async fn search_with_rg(
        &self,
        pattern: &str,
        fixed_strings: bool,
        ignore_case: bool,
        relative_path: Option<&str>,
        include: Option<&str>,
        max_results: Option<usize>,
    ) -> Result<Option<String>, ToolError> {
        let search_path = match relative_path {
            Some(path) if !path.is_empty() => {
                if self.resolve_existing(path).is_err() {
                    return Ok(None);
                }
                path
            }
            _ => ".",
        };
        let limit = max_results
            .unwrap_or(DEFAULT_MAX_RESULTS)
            .clamp(1, MAX_RESULTS);
        let mut command = tokio::process::Command::new("rg");
        command
            .kill_on_drop(true)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .current_dir(&self.workspace)
            .args(["--line-number", "--no-heading", "--color", "never"]);
        if fixed_strings {
            command.arg("--fixed-strings");
        }
        if ignore_case {
            command.arg("--ignore-case");
        }
        if let Some(glob) = include {
            command.args(["--glob", glob]);
        }
        let child = match command.args(["--", pattern, search_path]).spawn() {
            Ok(child) => child,
            Err(_) => return Ok(None),
        };
        let output = match tokio::time::timeout(SEARCH_TIMEOUT, child.wait_with_output()).await {
            Ok(Ok(output)) => output,
            Ok(Err(_)) => return Ok(None),
            Err(_) => {
                return Err(ToolError::Io(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    format!(
                        "search timed out after {} seconds; narrow the path or pattern",
                        SEARCH_TIMEOUT.as_secs()
                    ),
                )));
            }
        };
        if !output.status.success() && output.status.code() != Some(1) {
            return Ok(None);
        }
        let mut lines = String::from_utf8_lossy(&output.stdout)
            .lines()
            .take(limit)
            .map(str::to_owned)
            .collect::<Vec<_>>();
        if lines.len() == limit && String::from_utf8_lossy(&output.stdout).lines().count() > limit {
            lines.push(format!("... truncated at {limit} results"));
        }
        Ok(Some(if lines.is_empty() {
            "No matches found.".to_owned()
        } else {
            lines.join("\n")
        }))
    }
}
