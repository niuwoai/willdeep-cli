//! Fault-isolated, bounded Git verification snapshot inspector.
//!
//! Produces a structured [`willdeep_core::VerificationState`] that isolates
//! broken nested worktrees, broken nested repositories, invalid alternates,
//! permission errors, timeouts, and large-workspace scan budgets instead of
//! aborting the entire agent runtime.

use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use willdeep_core::{VerificationIssue, VerificationIssueKind, VerificationState};

use super::fingerprints::{
    MAX_SUBMODULE_DEPTH, UntrackedFingerprintBudget, content_fingerprint,
    fingerprint_untracked_with_metadata,
};
use super::{DiffFile, DiffFileKind, parse_status};

pub(crate) const DEFAULT_GIT_TIMEOUT: Duration = Duration::from_secs(10);
pub(crate) const DEFAULT_TOTAL_BUDGET: Duration = Duration::from_secs(5);
pub(crate) const DEFAULT_MAX_GIT_SUBPROCESSES: usize = 64;
pub(crate) const DEFAULT_MAX_ANCESTOR_CHECKS: usize = 65_536;
pub(crate) const DEFAULT_MAX_UNTRACKED_ENTRIES: usize = 100_000;
pub(crate) const DEFAULT_MAX_RECORDED_ISSUES: usize = 64;
const TIME_CHECK_INTERVAL: usize = 256;

#[derive(Clone, Copy, Debug)]
pub(crate) struct VerificationScanLimits {
    pub git_timeout: Duration,
    pub total_budget: Duration,
    pub max_git_subprocesses: usize,
    pub max_ancestor_checks: usize,
    pub max_untracked_entries: usize,
    pub max_recorded_issues: usize,
}

impl Default for VerificationScanLimits {
    fn default() -> Self {
        Self {
            git_timeout: DEFAULT_GIT_TIMEOUT,
            total_budget: DEFAULT_TOTAL_BUDGET,
            max_git_subprocesses: DEFAULT_MAX_GIT_SUBPROCESSES,
            max_ancestor_checks: DEFAULT_MAX_ANCESTOR_CHECKS,
            max_untracked_entries: DEFAULT_MAX_UNTRACKED_ENTRIES,
            max_recorded_issues: DEFAULT_MAX_RECORDED_ISSUES,
        }
    }
}

enum GitExecError {
    Unavailable(String),
    PermissionDenied(String),
    Timeout {
        command: String,
        timeout_ms: u128,
    },
    BudgetExceeded(String),
    Failed {
        command: String,
        status: String,
        stderr: String,
    },
    Io(String),
}

impl GitExecError {
    fn into_issue(self, path: Option<String>, prefix: Option<&str>) -> VerificationIssue {
        let with_prefix = |detail: String| match prefix {
            Some(label) => format!("{label}: {detail}"),
            None => detail,
        };
        match self {
            Self::Unavailable(detail) => VerificationIssue::new(
                VerificationIssueKind::GitUnavailable,
                path,
                with_prefix(detail),
                true,
            ),
            Self::PermissionDenied(detail) => VerificationIssue::new(
                VerificationIssueKind::PermissionDenied,
                path,
                with_prefix(detail),
                true,
            ),
            Self::Timeout {
                command,
                timeout_ms,
            } => VerificationIssue::new(
                VerificationIssueKind::SnapshotTimeout,
                path,
                with_prefix(format!("git {command} timed out after {timeout_ms}ms")),
                true,
            ),
            Self::BudgetExceeded(detail) => VerificationIssue::new(
                VerificationIssueKind::ScanBudgetExceeded,
                path,
                with_prefix(detail),
                true,
            ),
            Self::Failed {
                command,
                status,
                stderr,
            } => {
                let kind = classify_git_failure(&stderr);
                VerificationIssue::new(
                    kind,
                    path,
                    with_prefix(format!(
                        "git {command} failed ({status}): {}",
                        stderr.trim()
                    )),
                    true,
                )
            }
            Self::Io(detail) => VerificationIssue::new(
                VerificationIssueKind::Unknown,
                path,
                with_prefix(detail),
                true,
            ),
        }
    }
}

struct ScanContext<'a> {
    git_program: &'a OsStr,
    limits: VerificationScanLimits,
    deadline: Instant,
    subprocesses_run: usize,
    issues: Vec<VerificationIssue>,
    total_issues: usize,
    budget_issue_recorded: bool,
}

impl<'a> ScanContext<'a> {
    fn new(git_program: &'a OsStr, limits: VerificationScanLimits) -> Self {
        Self {
            git_program,
            limits,
            deadline: Instant::now() + limits.total_budget,
            subprocesses_run: 0,
            issues: Vec::new(),
            total_issues: 0,
            budget_issue_recorded: false,
        }
    }

    fn time_exhausted(&self) -> bool {
        Instant::now() >= self.deadline
    }

    fn record_issue(&mut self, issue: VerificationIssue) {
        self.total_issues += 1;
        if self.issues.len() < self.limits.max_recorded_issues {
            self.issues.push(issue);
        }
    }

    fn record_budget_exceeded(&mut self, path: Option<String>, detail: String) {
        if self.budget_issue_recorded {
            return;
        }
        self.budget_issue_recorded = true;
        self.record_issue(VerificationIssue::new(
            VerificationIssueKind::ScanBudgetExceeded,
            path,
            detail,
            true,
        ));
    }

    fn run_git_output(
        &mut self,
        dir: &Path,
        args: &[&str],
    ) -> Result<std::process::Output, GitExecError> {
        let command_label = args.join(" ");
        if self.subprocesses_run >= self.limits.max_git_subprocesses {
            return Err(GitExecError::BudgetExceeded(format!(
                "git subprocess budget exceeded ({} commands)",
                self.limits.max_git_subprocesses
            )));
        }
        let now = Instant::now();
        if now >= self.deadline {
            return Err(GitExecError::Timeout {
                command: command_label,
                timeout_ms: self.limits.total_budget.as_millis(),
            });
        }
        let remaining_total = self.deadline.saturating_duration_since(now);
        let command_timeout = self.limits.git_timeout.min(remaining_total);
        self.subprocesses_run += 1;

        let mut command = Command::new(self.git_program);
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        command
            .args([
                "--no-optional-locks",
                "-c",
                "core.fsmonitor=false",
                "-c",
                "core.untrackedCache=false",
            ])
            .args(args)
            .env("LC_ALL", "C")
            .env("GIT_TERMINAL_PROMPT", "0")
            .current_dir(dir)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(error) => {
                return Err(classify_spawn_error(dir, error));
            }
        };

        let stdout_pipe = child.stdout.take();
        let stderr_pipe = child.stderr.take();
        let stdout_reader = std::thread::spawn(move || {
            let mut buffer = Vec::new();
            if let Some(mut pipe) = stdout_pipe {
                let _ = pipe.read_to_end(&mut buffer);
            }
            buffer
        });
        let stderr_reader = std::thread::spawn(move || {
            let mut buffer = Vec::new();
            if let Some(mut pipe) = stderr_pipe {
                let _ = pipe.read_to_end(&mut buffer);
            }
            buffer
        });

        let command_deadline = Instant::now() + command_timeout;
        let mut sleep_ms = 2_u64;
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) => {
                    if Instant::now() >= command_deadline {
                        terminate_child_tree(&mut child);
                        // Do not block on reader threads if an orphaned descendant kept pipes open.
                        drop(stdout_reader);
                        drop(stderr_reader);
                        return Err(GitExecError::Timeout {
                            command: command_label,
                            timeout_ms: command_timeout.as_millis(),
                        });
                    }
                    std::thread::sleep(Duration::from_millis(sleep_ms));
                    sleep_ms = (sleep_ms * 2).min(25);
                }
                Err(error) => {
                    terminate_child_tree(&mut child);
                    drop(stdout_reader);
                    drop(stderr_reader);
                    return Err(GitExecError::Io(format!("wait for git failed: {error}")));
                }
            }
        };

        let stdout = stdout_reader.join().unwrap_or_default();
        let stderr = stderr_reader.join().unwrap_or_default();
        Ok(std::process::Output {
            status,
            stdout,
            stderr,
        })
    }

    fn run_git(&mut self, dir: &Path, args: &[&str]) -> Result<Vec<u8>, GitExecError> {
        let output = self.run_git_output(dir, args)?;
        if !output.status.success() {
            return Err(GitExecError::Failed {
                command: args.join(" "),
                status: output.status.to_string(),
                stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
            });
        }
        Ok(output.stdout)
    }

    fn repository_head(&mut self, dir: &Path) -> Result<Option<String>, GitExecError> {
        let output = self.run_git_output(dir, &["rev-parse", "--verify", "--quiet", "HEAD"])?;
        if output.status.success() {
            let head = String::from_utf8(output.stdout)
                .map_err(|_| GitExecError::Io("Git HEAD output is not UTF-8".to_owned()))?
                .trim()
                .to_owned();
            return Ok(Some(head));
        }
        if output.status.code() != Some(1) || !output.stderr.is_empty() {
            return Err(GitExecError::Failed {
                command: "rev-parse --verify --quiet HEAD".to_owned(),
                status: output.status.to_string(),
                stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
            });
        }
        let reference = self.run_git(dir, &["symbolic-ref", "--quiet", "HEAD"])?;
        let reference = std::str::from_utf8(&reference)
            .map_err(|_| GitExecError::Io("Git symbolic-ref output is not UTF-8".to_owned()))?
            .trim()
            .to_owned();
        let exists = self.run_git_output(dir, &["show-ref", "--verify", "--quiet", &reference])?;
        if exists.status.code() == Some(1) && exists.stderr.is_empty() {
            return Ok(None);
        }
        Err(GitExecError::Failed {
            command: format!("show-ref --verify --quiet {reference}"),
            status: exists.status.to_string(),
            stderr: String::from_utf8_lossy(&exists.stderr).into_owned(),
        })
    }
}

pub(crate) fn inspect_workspace(workspace: &Path) -> VerificationState {
    inspect_workspace_with_limits(workspace, VerificationScanLimits::default())
}

pub(crate) fn inspect_workspace_with_limits(
    workspace: &Path,
    limits: VerificationScanLimits,
) -> VerificationState {
    inspect_workspace_with_git_program(workspace, OsStr::new("git"), limits)
}

pub(crate) fn inspect_workspace_with_git_program(
    workspace: &Path,
    git_program: &OsStr,
    limits: VerificationScanLimits,
) -> VerificationState {
    let mut ctx = ScanContext::new(git_program, limits);

    if let Err(error) = std::fs::metadata(workspace) {
        let kind = if error.kind() == std::io::ErrorKind::PermissionDenied {
            VerificationIssueKind::PermissionDenied
        } else {
            VerificationIssueKind::InvalidGitMetadata
        };
        return VerificationState::unavailable(
            vec![VerificationIssue::new(
                kind,
                None,
                format!("cannot access workspace: {error}"),
                true,
            )],
            1,
        );
    }

    let discovery = match ctx.run_git_output(workspace, &["rev-parse", "--show-toplevel"]) {
        Ok(output) => output,
        Err(error) => {
            return VerificationState::unavailable(
                vec![error.into_issue(None, Some("Git workspace discovery"))],
                1,
            );
        }
    };

    if !discovery.status.success() {
        let stderr = String::from_utf8_lossy(&discovery.stderr);
        if repository_is_absent(&stderr) {
            return VerificationState::unsupported("workspace is not a Git repository");
        }
        let kind = classify_marker_or_stderr(workspace, &stderr);
        return VerificationState::unavailable(
            vec![VerificationIssue::new(
                kind,
                None,
                format!(
                    "Git workspace discovery failed ({}): {}",
                    discovery.status,
                    stderr.trim()
                ),
                true,
            )],
            1,
        );
    }

    let root = match String::from_utf8(discovery.stdout) {
        Ok(text) => PathBuf::from(text.trim_end_matches(['\n', '\r'])),
        Err(_) => {
            return VerificationState::unavailable(
                vec![VerificationIssue::new(
                    VerificationIssueKind::InvalidGitMetadata,
                    None,
                    "Git workspace root is not UTF-8",
                    true,
                )],
                1,
            );
        }
    };

    // Inspect main repository alternates before scanning working tree.
    inspect_repository_alternates(&mut ctx, &root, &root, None);

    let status = match ctx.run_git(
        &root,
        &[
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=all",
            "--ignore-submodules=none",
        ],
    ) {
        Ok(bytes) => bytes,
        Err(primary_error) => {
            // A broken tracked submodule makes `git status --ignore-submodules=none`
            // exit 128. Retry with `--ignore-submodules=all` so the main repo can
            // still be scanned while the gitlink loop isolates the exact broken
            // submodule path and preserves the degraded state.
            match ctx.run_git(
                &root,
                &[
                    "status",
                    "--porcelain=v1",
                    "-z",
                    "--untracked-files=all",
                    "--ignore-submodules=all",
                ],
            ) {
                Ok(fallback_bytes) => {
                    let issues_before = ctx.total_issues;
                    let head = match ctx.repository_head(&root) {
                        Ok(head) => head,
                        Err(head_err) => {
                            ctx.record_issue(
                                primary_error.into_issue(None, Some("main repository status")),
                            );
                            ctx.record_issue(head_err.into_issue(
                                Some(".git/HEAD".to_owned()),
                                Some("main repository HEAD"),
                            ));
                            return VerificationState::unavailable(ctx.issues, ctx.total_issues);
                        }
                    };
                    match scan_snapshot_at_depth(
                        &mut ctx,
                        &root,
                        &root,
                        &fallback_bytes,
                        head.as_deref(),
                        0,
                        true,
                    ) {
                        Ok(partial_id) => {
                            if ctx.total_issues == issues_before {
                                ctx.record_issue(
                                    primary_error.into_issue(None, Some("main repository status")),
                                );
                            }
                            return VerificationState::degraded(
                                Some(partial_id),
                                ctx.issues,
                                ctx.total_issues,
                            );
                        }
                        Err(scan_err) => {
                            ctx.record_issue(
                                primary_error.into_issue(None, Some("main repository status")),
                            );
                            ctx.record_issue(
                                scan_err.into_issue(None, Some("main repository snapshot")),
                            );
                            return VerificationState::unavailable(ctx.issues, ctx.total_issues);
                        }
                    }
                }
                Err(_) => {
                    ctx.record_issue(
                        primary_error.into_issue(None, Some("main repository status")),
                    );
                    return VerificationState::unavailable(ctx.issues, ctx.total_issues);
                }
            }
        }
    };

    let head = match ctx.repository_head(&root) {
        Ok(head) => head,
        Err(error) => {
            ctx.record_issue(
                error.into_issue(Some(".git/HEAD".to_owned()), Some("main repository HEAD")),
            );
            return VerificationState::unavailable(ctx.issues, ctx.total_issues);
        }
    };

    let partial_id =
        match scan_snapshot_at_depth(&mut ctx, &root, &root, &status, head.as_deref(), 0, false) {
            Ok(id) => id,
            Err(error) => {
                ctx.record_issue(error.into_issue(None, Some("main repository snapshot")));
                return VerificationState::unavailable(ctx.issues, ctx.total_issues);
            }
        };

    if ctx.total_issues == 0 {
        VerificationState::ready(partial_id)
    } else {
        VerificationState::degraded(Some(partial_id), ctx.issues, ctx.total_issues)
    }
}

fn scan_snapshot_at_depth(
    ctx: &mut ScanContext<'_>,
    root_workspace: &Path,
    repo_dir: &Path,
    status: &[u8],
    head: Option<&str>,
    depth: usize,
    ignore_submodules_in_diff: bool,
) -> Result<String, GitExecError> {
    let mut hasher = DefaultHasher::new();
    head.hash(&mut hasher);
    status.hash(&mut hasher);
    if ignore_submodules_in_diff {
        ctx.run_git(
            repo_dir,
            &[
                "diff",
                "--binary",
                "--no-ext-diff",
                "--ignore-submodules=all",
            ],
        )?
        .hash(&mut hasher);
        ctx.run_git(
            repo_dir,
            &[
                "diff",
                "--cached",
                "--binary",
                "--no-ext-diff",
                "--ignore-submodules=all",
            ],
        )?
        .hash(&mut hasher);
    } else {
        ctx.run_git(repo_dir, &["diff", "--binary", "--no-ext-diff"])?
            .hash(&mut hasher);
        ctx.run_git(repo_dir, &["diff", "--cached", "--binary", "--no-ext-diff"])?
            .hash(&mut hasher);
    }
    let index = ctx.run_git(repo_dir, &["ls-files", "--stage", "-z"])?;

    for entry in index
        .split(|byte| *byte == 0)
        .filter(|entry| entry.starts_with(b"160000 "))
    {
        let Some(split) = entry.iter().position(|byte| *byte == b'\t') else {
            ctx.record_issue(VerificationIssue::new(
                VerificationIssueKind::InvalidGitMetadata,
                relative_to_root(root_workspace, repo_dir),
                "invalid gitlink index entry",
                true,
            ));
            "invalid-gitlink".hash(&mut hasher);
            continue;
        };
        let Ok(relative) = std::str::from_utf8(&entry[split + 1..]) else {
            ctx.record_issue(VerificationIssue::new(
                VerificationIssueKind::InvalidGitMetadata,
                relative_to_root(root_workspace, repo_dir),
                "non-UTF8 gitlink path",
                true,
            ));
            "non-utf8-gitlink".hash(&mut hasher);
            continue;
        };
        relative.hash(&mut hasher);
        let path = repo_dir.join(relative);
        match std::fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.is_dir() => {
                fingerprint_nested_repo_isolated(
                    ctx,
                    root_workspace,
                    &path,
                    &mut hasher,
                    depth,
                    true,
                    true,
                );
            }
            Ok(_) => {
                if let Err(error) = content_fingerprint(&path, &mut hasher) {
                    record_fs_error(ctx, root_workspace, &path, &error);
                    "degraded-gitlink-file".hash(&mut hasher);
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                "missing-submodule".hash(&mut hasher);
            }
            Err(error) => {
                record_io_error(ctx, root_workspace, &path, &error);
                "degraded-submodule".hash(&mut hasher);
            }
        }
    }

    let mut healthy_ancestors = HashSet::<PathBuf>::new();
    let mut broken_roots = HashSet::<PathBuf>::new();
    let mut checked_ancestor_count = 0_usize;
    let mut budget = UntrackedFingerprintBudget::new();
    let untracked_files: Vec<_> = parse_status(status)
        .into_values()
        .filter(|file| file.kind == DiffFileKind::Untracked)
        .collect();

    // Pass 1a: inspect nested repositories reported directly by Git (`path/`) first
    // so broken nested repos or alternates are surfaced even if an untracked cache
    // directory later exhausts the directory scan budget.
    for (idx, file) in untracked_files
        .iter()
        .filter(|file| file.path.ends_with('/'))
        .enumerate()
    {
        if (idx % TIME_CHECK_INTERVAL == 0) && ctx.time_exhausted() {
            let (top_path, detail) = format_budget_exceeded_diagnostic(
                root_workspace,
                repo_dir,
                &untracked_files,
                &format!(
                    "workspace verification scan exceeded time budget ({}ms)",
                    ctx.limits.total_budget.as_millis()
                ),
            );
            ctx.record_budget_exceeded(top_path, detail);
            "scan-time-budget-exceeded".hash(&mut hasher);
            break;
        }
        let path = repo_dir.join(file.path.trim_end_matches('/'));
        if has_broken_ancestor(repo_dir, &path, &broken_roots) {
            continue;
        }
        if validate_untracked_ancestors_isolated(
            ctx,
            root_workspace,
            repo_dir,
            &path,
            &untracked_files,
            &mut healthy_ancestors,
            &mut checked_ancestor_count,
            &mut broken_roots,
            &mut hasher,
        ) {
            "ancestor-scan-budget-exceeded".hash(&mut hasher);
            break;
        }
        if !has_broken_ancestor(repo_dir, &path, &broken_roots) {
            match std::fs::symlink_metadata(&path) {
                Ok(metadata) if metadata.is_dir() => {
                    "nested-repository".hash(&mut hasher);
                    let ok = fingerprint_nested_repo_isolated(
                        ctx,
                        root_workspace,
                        &path,
                        &mut hasher,
                        depth,
                        false,
                        false,
                    );
                    if !ok {
                        broken_roots.insert(path);
                    }
                }
                _ => {}
            }
        }
    }

    // Pass 1b: validate unique untracked subdirectories inside `repo_dir` for broken
    // nested `.git` markers before fingerprinting individual untracked files.
    if !ctx.budget_issue_recorded {
        for (idx, file) in untracked_files
            .iter()
            .filter(|file| !file.path.ends_with('/'))
            .enumerate()
        {
            if (idx % TIME_CHECK_INTERVAL == 0) && ctx.time_exhausted() {
                let (top_path, detail) = format_budget_exceeded_diagnostic(
                    root_workspace,
                    repo_dir,
                    &untracked_files,
                    &format!(
                        "workspace verification scan exceeded time budget ({}ms)",
                        ctx.limits.total_budget.as_millis()
                    ),
                );
                ctx.record_budget_exceeded(top_path, detail);
                "scan-time-budget-exceeded".hash(&mut hasher);
                break;
            }
            let path = repo_dir.join(file.path.trim_end_matches('/'));
            if has_broken_ancestor(repo_dir, &path, &broken_roots) {
                continue;
            }
            if validate_untracked_ancestors_isolated(
                ctx,
                root_workspace,
                repo_dir,
                &path,
                &untracked_files,
                &mut healthy_ancestors,
                &mut checked_ancestor_count,
                &mut broken_roots,
                &mut hasher,
            ) {
                "ancestor-scan-budget-exceeded".hash(&mut hasher);
                break;
            }
        }
    }

    // Pass 2: hash untracked file paths and bounded contents.
    if !ctx.budget_issue_recorded {
        for (entries_inspected, file) in untracked_files.iter().enumerate() {
            file.path.hash(&mut hasher);
            if entries_inspected >= ctx.limits.max_untracked_entries {
                let (top_path, detail) = format_budget_exceeded_diagnostic(
                    root_workspace,
                    repo_dir,
                    &untracked_files,
                    &format!(
                        "untracked files inside this repository exceeded scan limit ({})",
                        ctx.limits.max_untracked_entries
                    ),
                );
                ctx.record_budget_exceeded(top_path, detail);
                "scan-budget-exceeded".hash(&mut hasher);
                break;
            }
            if (entries_inspected % TIME_CHECK_INTERVAL == 0) && ctx.time_exhausted() {
                let (top_path, detail) = format_budget_exceeded_diagnostic(
                    root_workspace,
                    repo_dir,
                    &untracked_files,
                    &format!(
                        "workspace verification scan exceeded time budget ({}ms)",
                        ctx.limits.total_budget.as_millis()
                    ),
                );
                ctx.record_budget_exceeded(top_path, detail);
                "scan-time-budget-exceeded".hash(&mut hasher);
                break;
            }

            let path = repo_dir.join(file.path.trim_end_matches('/'));
            if has_broken_ancestor(repo_dir, &path, &broken_roots) {
                "under-broken-root".hash(&mut hasher);
                continue;
            }
            if file.path.ends_with('/') {
                // Nested repo directories were already fingerprinted in Pass 1a.
                continue;
            }

            match std::fs::symlink_metadata(&path) {
                Ok(metadata) if metadata.is_dir() => {
                    "nested-repository".hash(&mut hasher);
                    let ok = fingerprint_nested_repo_isolated(
                        ctx,
                        root_workspace,
                        &path,
                        &mut hasher,
                        depth,
                        false,
                        false,
                    );
                    if !ok {
                        broken_roots.insert(path);
                    }
                }
                Ok(metadata) => {
                    if let Err(error) = fingerprint_untracked_with_metadata(
                        &path,
                        &metadata,
                        &mut hasher,
                        depth,
                        &mut budget,
                    ) {
                        record_fs_error(ctx, root_workspace, &path, &error);
                        "degraded-untracked-file".hash(&mut hasher);
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    "missing".hash(&mut hasher);
                }
                Err(error) => {
                    record_io_error(ctx, root_workspace, &path, &error);
                    "degraded-untracked-meta".hash(&mut hasher);
                }
            }
        }
    }

    Ok(format!("diff-{:016x}", hasher.finish()))
}

fn largest_untracked_top_dir(
    root_workspace: &Path,
    repo_dir: &Path,
    untracked_files: &[DiffFile],
) -> Option<(String, usize)> {
    let mut counts = HashMap::<&str, usize>::new();
    for file in untracked_files {
        let trimmed = file.path.trim_end_matches('/');
        if let Some((top, _)) = trimmed.split_once('/') {
            *counts.entry(top).or_default() += 1;
        }
    }
    let (top, count) = counts
        .into_iter()
        .max_by(|(a_name, a_count), (b_name, b_count)| {
            a_count.cmp(b_count).then_with(|| b_name.cmp(a_name))
        })?;
    let rel =
        relative_to_root(root_workspace, &repo_dir.join(top)).unwrap_or_else(|| top.to_owned());
    Some((rel, count))
}

fn format_budget_exceeded_diagnostic(
    root_workspace: &Path,
    repo_dir: &Path,
    untracked_files: &[DiffFile],
    headline: &str,
) -> (Option<String>, String) {
    if let Some((top_dir, count)) =
        largest_untracked_top_dir(root_workspace, repo_dir, untracked_files)
    {
        let detail = format!(
            "{headline}; largest untracked directory is `{top_dir}` ({count} untracked entries). Ignore large local cache/build directories in .gitignore or .git/info/exclude, or remove them."
        );
        (Some(top_dir), detail)
    } else {
        let detail = format!(
            "{headline}. Ignore large local cache/build directories in .gitignore or .git/info/exclude, or remove them."
        );
        (relative_to_root(root_workspace, repo_dir), detail)
    }
}

fn has_broken_ancestor(repo_dir: &Path, path: &Path, broken_roots: &HashSet<PathBuf>) -> bool {
    if broken_roots.is_empty() {
        return false;
    }
    path.ancestors()
        .take_while(|ancestor| *ancestor != repo_dir && ancestor.starts_with(repo_dir))
        .any(|ancestor| broken_roots.contains(ancestor))
}

#[allow(clippy::too_many_arguments)]
fn validate_untracked_ancestors_isolated(
    ctx: &mut ScanContext<'_>,
    root_workspace: &Path,
    repo_dir: &Path,
    path: &Path,
    untracked_files: &[DiffFile],
    healthy_ancestors: &mut HashSet<PathBuf>,
    checked_ancestor_count: &mut usize,
    broken_roots: &mut HashSet<PathBuf>,
    hasher: &mut DefaultHasher,
) -> bool {
    let Some(parent) = path.parent() else {
        return false;
    };
    if parent == repo_dir || !parent.starts_with(repo_dir) || healthy_ancestors.contains(parent) {
        return false;
    }

    let ancestors: Vec<PathBuf> = parent
        .ancestors()
        .take_while(|ancestor| *ancestor != repo_dir && ancestor.starts_with(repo_dir))
        .map(Path::to_path_buf)
        .collect();

    // Check outermost ancestors first so a broken top-level worktree prunes all nested paths.
    for ancestor in ancestors.into_iter().rev() {
        if broken_roots.contains(&ancestor) {
            return false;
        }
        if healthy_ancestors.contains(&ancestor) {
            continue;
        }
        if *checked_ancestor_count >= ctx.limits.max_ancestor_checks {
            let (top_path, detail) = format_budget_exceeded_diagnostic(
                root_workspace,
                repo_dir,
                untracked_files,
                &format!(
                    "untracked subdirectories inside this repository exceeded scan limit ({})",
                    ctx.limits.max_ancestor_checks
                ),
            );
            ctx.record_budget_exceeded(top_path, detail);
            return true;
        }
        *checked_ancestor_count += 1;
        match inspect_git_marker(&ancestor) {
            Ok(MarkerState::Absent) => {
                healthy_ancestors.insert(ancestor);
            }
            Ok(MarkerState::Broken { kind, diagnostic }) => {
                let rel = relative_to_root(root_workspace, &ancestor);
                ctx.record_issue(VerificationIssue::new(kind, rel, diagnostic, true));
                broken_roots.insert(ancestor);
                "broken-nested-ancestor".hash(hasher);
                return false;
            }
            Ok(MarkerState::Valid { git_dir }) => {
                if !inspect_alternates_for_git_dir(ctx, root_workspace, &ancestor, &git_dir, None) {
                    broken_roots.insert(ancestor);
                    "broken-nested-alternates".hash(hasher);
                    return false;
                }
                if let Err(error) = ctx.run_git(&ancestor, &["rev-parse", "--show-prefix"]) {
                    let rel = relative_to_root(root_workspace, &ancestor);
                    ctx.record_issue(error.into_issue(rel, Some("nested Git repository")));
                    broken_roots.insert(ancestor);
                    "broken-nested-rev-parse".hash(hasher);
                    return false;
                }
                healthy_ancestors.insert(ancestor);
            }
            Err(error) => {
                record_io_error(ctx, root_workspace, &ancestor.join(".git"), &error);
                broken_roots.insert(ancestor);
                "unreadable-nested-git-marker".hash(hasher);
                return false;
            }
        }
    }
    false
}

fn fingerprint_nested_repo_isolated(
    ctx: &mut ScanContext<'_>,
    root_workspace: &Path,
    path: &Path,
    hasher: &mut DefaultHasher,
    depth: usize,
    allow_uninitialized: bool,
    is_tracked_submodule: bool,
) -> bool {
    let rel = relative_to_root(root_workspace, path);
    let label = if is_tracked_submodule {
        "tracked submodule"
    } else {
        "nested repository"
    };

    if depth >= MAX_SUBMODULE_DEPTH {
        ctx.record_issue(VerificationIssue::new(
            VerificationIssueKind::BrokenNestedRepository,
            rel,
            format!("{label}: nesting exceeds snapshot limit ({MAX_SUBMODULE_DEPTH})"),
            true,
        ));
        "nested-depth-exceeded".hash(hasher);
        return false;
    }

    match inspect_git_marker(path) {
        Ok(MarkerState::Absent) => {
            if allow_uninitialized {
                "uninitialized-submodule".hash(hasher);
                return true;
            }
            ctx.record_issue(VerificationIssue::new(
                VerificationIssueKind::InvalidGitMetadata,
                rel,
                format!("{label}: nested Git metadata is missing"),
                true,
            ));
            "missing-nested-git-metadata".hash(hasher);
            return false;
        }
        Ok(MarkerState::Broken { kind, diagnostic }) => {
            ctx.record_issue(VerificationIssue::new(
                kind,
                rel,
                format!("{label}: {diagnostic}"),
                true,
            ));
            "broken-nested-marker".hash(hasher);
            return false;
        }
        Ok(MarkerState::Valid { git_dir }) => {
            if !inspect_alternates_for_git_dir(ctx, root_workspace, path, &git_dir, Some(label)) {
                "broken-nested-alternates".hash(hasher);
                return false;
            }
        }
        Err(error) => {
            record_io_error(ctx, root_workspace, &path.join(".git"), &error);
            "unreadable-nested-marker".hash(hasher);
            return false;
        }
    }

    let status = match ctx.run_git(
        path,
        &[
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=all",
            "--ignore-submodules=none",
        ],
    ) {
        Ok(status) => status,
        Err(error) => {
            let mut issue = error.into_issue(rel, Some(label));
            if issue.kind == VerificationIssueKind::GitCommandFailed {
                issue.kind = VerificationIssueKind::BrokenNestedRepository;
            }
            ctx.record_issue(issue);
            "broken-nested-status".hash(hasher);
            return false;
        }
    };

    let head = match ctx.repository_head(path) {
        Ok(head) => head,
        Err(error) => {
            let mut issue = error.into_issue(rel, Some(label));
            if issue.kind == VerificationIssueKind::GitCommandFailed {
                issue.kind = VerificationIssueKind::BrokenNestedRepository;
            }
            ctx.record_issue(issue);
            "broken-nested-head".hash(hasher);
            return false;
        }
    };

    match scan_snapshot_at_depth(
        ctx,
        root_workspace,
        path,
        &status,
        head.as_deref(),
        depth + 1,
        false,
    ) {
        Ok(nested_id) => {
            nested_id.hash(hasher);
            true
        }
        Err(error) => {
            let mut issue = error.into_issue(rel, Some(label));
            if issue.kind == VerificationIssueKind::GitCommandFailed {
                issue.kind = VerificationIssueKind::BrokenNestedRepository;
            }
            ctx.record_issue(issue);
            "broken-nested-snapshot".hash(hasher);
            false
        }
    }
}

enum MarkerState {
    Absent,
    Valid {
        git_dir: PathBuf,
    },
    Broken {
        kind: VerificationIssueKind,
        diagnostic: String,
    },
}

fn inspect_git_marker(repo_dir: &Path) -> Result<MarkerState, std::io::Error> {
    let marker = repo_dir.join(".git");
    let metadata = match std::fs::symlink_metadata(&marker) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(MarkerState::Absent);
        }
        Err(error) => return Err(error),
    };
    let metadata = if metadata.file_type().is_symlink() {
        match std::fs::metadata(&marker) {
            Ok(resolved) => resolved,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(MarkerState::Broken {
                    kind: VerificationIssueKind::InvalidGitMetadata,
                    diagnostic: "dangling .git symlink".to_owned(),
                });
            }
            Err(error) => return Err(error),
        }
    } else {
        metadata
    };

    if metadata.is_dir() {
        return Ok(MarkerState::Valid { git_dir: marker });
    }

    if !metadata.is_file() {
        return Ok(MarkerState::Broken {
            kind: VerificationIssueKind::InvalidGitMetadata,
            diagnostic: "unsupported .git metadata file type".to_owned(),
        });
    }

    let raw = std::fs::read_to_string(&marker)?;
    let first_line = raw.lines().next().unwrap_or_default().trim();
    let Some(target_str) = first_line.strip_prefix("gitdir:") else {
        return Ok(MarkerState::Broken {
            kind: VerificationIssueKind::InvalidGitMetadata,
            diagnostic: "invalid .git gitfile format (missing gitdir: prefix)".to_owned(),
        });
    };
    let target_str = target_str.trim();
    if target_str.is_empty() {
        return Ok(MarkerState::Broken {
            kind: VerificationIssueKind::InvalidGitMetadata,
            diagnostic: "invalid .git gitfile format (empty gitdir target)".to_owned(),
        });
    }
    let target = Path::new(target_str);
    let resolved = if target.is_absolute() {
        target.to_path_buf()
    } else {
        repo_dir.join(target)
    };
    let looks_like_worktree = target_str.contains("/worktrees/")
        || target_str.contains("\\worktrees\\")
        || target.is_absolute();
    match std::fs::metadata(&resolved) {
        Ok(meta) if meta.is_dir() => Ok(MarkerState::Valid { git_dir: resolved }),
        Ok(_) => Ok(MarkerState::Broken {
            kind: if looks_like_worktree {
                VerificationIssueKind::BrokenWorktree
            } else {
                VerificationIssueKind::InvalidGitMetadata
            },
            diagnostic: "referenced Git directory is not a directory".to_owned(),
        }),
        Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
            Ok(MarkerState::Broken {
                kind: VerificationIssueKind::PermissionDenied,
                diagnostic: format!("cannot access referenced Git directory: {error}"),
            })
        }
        Err(_) => Ok(MarkerState::Broken {
            kind: if looks_like_worktree {
                VerificationIssueKind::BrokenWorktree
            } else {
                VerificationIssueKind::BrokenNestedRepository
            },
            diagnostic: "referenced Git directory no longer exists (possible moved workspace or stale worktree)".to_owned(),
        }),
    }
}

fn inspect_repository_alternates(
    ctx: &mut ScanContext<'_>,
    root_workspace: &Path,
    repo_dir: &Path,
    label: Option<&str>,
) {
    if let Ok(MarkerState::Valid { git_dir }) = inspect_git_marker(repo_dir) {
        inspect_alternates_for_git_dir(ctx, root_workspace, repo_dir, &git_dir, label);
    }
}

fn inspect_alternates_for_git_dir(
    ctx: &mut ScanContext<'_>,
    root_workspace: &Path,
    repo_dir: &Path,
    git_dir: &Path,
    label: Option<&str>,
) -> bool {
    let common_dir = resolve_git_common_dir(git_dir);
    let mut healthy = true;
    let mut dirs_to_check = vec![git_dir.to_path_buf()];
    if common_dir != git_dir {
        dirs_to_check.push(common_dir);
    }
    for dir in dirs_to_check {
        let objects_dir = dir.join("objects");
        let alternates = objects_dir.join("info").join("alternates");
        let content = match std::fs::read_to_string(&alternates) {
            Ok(content) => content,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                let rel = relative_to_root(root_workspace, repo_dir);
                let kind = if error.kind() == std::io::ErrorKind::PermissionDenied {
                    VerificationIssueKind::PermissionDenied
                } else {
                    VerificationIssueKind::BrokenAlternates
                };
                ctx.record_issue(VerificationIssue::new(
                    kind,
                    rel,
                    format!("cannot read objects/info/alternates: {error}"),
                    true,
                ));
                healthy = false;
                continue;
            }
        };
        for line in content.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            let alt_path = Path::new(trimmed);
            let resolved = if alt_path.is_absolute() {
                alt_path.to_path_buf()
            } else {
                objects_dir.join(alt_path)
            };
            match std::fs::metadata(&resolved) {
                Ok(meta) if meta.is_dir() => {}
                Ok(_) | Err(_) => {
                    let rel = relative_to_root(root_workspace, repo_dir);
                    let detail = match label {
                        Some(prefix) => {
                            format!("{prefix}: Git objects/info/alternates target does not exist")
                        }
                        None => "Git objects/info/alternates target does not exist".to_owned(),
                    };
                    ctx.record_issue(VerificationIssue::new(
                        VerificationIssueKind::BrokenAlternates,
                        rel,
                        detail,
                        true,
                    ));
                    healthy = false;
                    break;
                }
            }
        }
    }
    healthy
}

fn resolve_git_common_dir(git_dir: &Path) -> PathBuf {
    let commondir_file = git_dir.join("commondir");
    let Ok(raw) = std::fs::read_to_string(&commondir_file) else {
        return git_dir.to_path_buf();
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return git_dir.to_path_buf();
    }
    let path = Path::new(trimmed);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        git_dir.join(path)
    }
}

fn terminate_child_tree(child: &mut std::process::Child) {
    #[cfg(unix)]
    {
        let pid = child.id() as libc::pid_t;
        if pid > 0 {
            unsafe {
                libc::kill(-pid, libc::SIGKILL);
            }
        }
    }
    let _ = child.kill();
    let _ = child.wait();
}

fn repository_is_absent(stderr: &str) -> bool {
    stderr.starts_with("fatal: not a git repository (or any of the parent directories): .git")
        || stderr.starts_with("fatal: not a git repository (or any parent up to mount point ")
}

fn classify_spawn_error(dir: &Path, error: std::io::Error) -> GitExecError {
    match error.kind() {
        std::io::ErrorKind::NotFound => {
            if dir.exists() {
                GitExecError::Unavailable(format!("git executable could not be started: {error}"))
            } else {
                GitExecError::Io(format!("directory does not exist: {error}"))
            }
        }
        std::io::ErrorKind::PermissionDenied => {
            GitExecError::PermissionDenied(format!("permission denied starting git: {error}"))
        }
        _ => GitExecError::Io(format!("cannot run git: {error}")),
    }
}

fn classify_marker_or_stderr(workspace: &Path, stderr: &str) -> VerificationIssueKind {
    if let Ok(MarkerState::Broken { kind, .. }) = inspect_git_marker(workspace) {
        return kind;
    }
    classify_git_failure(stderr)
}

fn classify_git_failure(stderr: &str) -> VerificationIssueKind {
    let lower = stderr.to_ascii_lowercase();
    if lower.contains("permission denied") || lower.contains("operation not permitted") {
        VerificationIssueKind::PermissionDenied
    } else if lower.contains("alternates")
        || (lower.contains("object directory") && lower.contains("does not exist"))
    {
        VerificationIssueKind::BrokenAlternates
    } else if lower.contains("worktree")
        || lower.contains("gitfile does not point to a valid repository")
        || lower.contains("not a git repository: (null)")
    {
        VerificationIssueKind::BrokenWorktree
    } else if lower.contains("invalid gitfile")
        || lower.contains("index file corrupt")
        || lower.contains("corrupt")
        || lower.contains("dubious ownership")
        || lower.contains("bad object")
        || lower.contains("head")
    {
        VerificationIssueKind::InvalidGitMetadata
    } else {
        VerificationIssueKind::GitCommandFailed
    }
}

fn relative_to_root(root: &Path, path: &Path) -> Option<String> {
    let rel = path.strip_prefix(root).ok()?;
    let text = rel.to_string_lossy();
    if text.is_empty() {
        None
    } else {
        Some(text.into_owned())
    }
}

fn record_io_error(
    ctx: &mut ScanContext<'_>,
    root_workspace: &Path,
    path: &Path,
    error: &std::io::Error,
) {
    let kind = if error.kind() == std::io::ErrorKind::PermissionDenied {
        VerificationIssueKind::PermissionDenied
    } else {
        VerificationIssueKind::Unknown
    };
    ctx.record_issue(VerificationIssue::new(
        kind,
        relative_to_root(root_workspace, path),
        error.to_string(),
        true,
    ));
}

fn record_fs_error(
    ctx: &mut ScanContext<'_>,
    root_workspace: &Path,
    path: &Path,
    error: &anyhow::Error,
) {
    let is_perm = error
        .chain()
        .filter_map(|cause| cause.downcast_ref::<std::io::Error>())
        .any(|io| io.kind() == std::io::ErrorKind::PermissionDenied);
    let kind = if is_perm {
        VerificationIssueKind::PermissionDenied
    } else {
        VerificationIssueKind::Unknown
    };
    ctx.record_issue(VerificationIssue::new(
        kind,
        relative_to_root(root_workspace, path),
        format!("{error:#}"),
        true,
    ));
}
