# Verification Snapshot Degradation Fix Report (`v0.198.5`)

- **Base Branch**: `develop` (`v0.198.4`, commit `92468101`)
- **Fix Branch**: `fix/verification-snapshot-degradation`
- **Date**: 2026-12-22
- **JSON Report**: [verification-snapshot-degradation-0.198.5.json](verification-snapshot-degradation-0.198.5.json)

## 1. Real-Git Incident Reproduction (Before vs. After)

Simulated the reported production incident in an isolated temporary Git repository:
- Healthy main Git repository (`README.md` committed)
- 14 direct broken linked worktrees under `.scratch/` + 2 deeper broken release worktrees (16 broken worktrees total)
- 62 nested dependency checkouts with broken `objects/info/alternates` targets
- 25,142 untracked files (`.scratch/build-artifacts/` + worktree files)

| Metric | Before (`v0.198.4` strict snapshot) | After (`v0.198.5` isolated probe) |
| --- | --- | --- |
| Snapshot outcome | Hard `Err` on first broken worktree | `VerificationState::Degraded` |
| Agent can answer user | No (exits before calling model) | Yes (normal Q&A, image analysis, diagnostics) |
| Mutating tools (`edit_file`, `run_command`, MCP, `spawn_agent`) | Unreachable (Agent crashed) | Runtime-blocked with `ToolError::VerificationDegraded` |
| Verified pass allowed | N/A | Prohibited (`can_verify = false`, `trusted_snapshot_id = None`) |
| Issues detected | 1 (aborted on first error) | 79 total (64 detailed recorded, 15 omitted summary) |
| Scan elapsed time | 479 ms | 399 ms |
| Recovery after repair | Required fixing before any turn could run | Automatic on next message or `workspace_verification_status { recheck: true }` in same session |

## 2. 24-Scenario Verification Matrix

| # | Scenario | Test Function | Result |
| --- | --- | --- | --- |
| 01 | Normal Git repository | `scenario_01_normal_git_repo_is_ready` | PASS |
| 02 | Non-Git directory | `scenario_02_non_git_directory_is_unsupported` | PASS |
| 03 | Healthy main repo + broken nested worktree | `scenario_03_04_12_13_14_15_16_17_broken_worktree_moved_project_full_acceptance` | PASS |
| 04 | Whole project directory moved | `scenario_03_04_12_13_14_15_16_17_broken_worktree_moved_project_full_acceptance` | PASS |
| 05 | Corrupted nested `.git` gitfile | `scenario_05_corrupted_nested_gitfile_degrades_with_diagnostic` | PASS |
| 06 | Broken Git `objects/info/alternates` (main & nested) | `scenario_06_broken_git_alternates_main_and_nested` | PASS |
| 07 | Corrupted main repo `HEAD` | `scenario_07_corrupted_main_head_allows_chat_blocks_writes` | PASS |
| 08 | Corrupted main repo Git index | `scenario_08_corrupted_git_index_allows_chat_blocks_writes` | PASS |
| 09 | Git binary unavailable | `scenario_09_git_unavailable_allows_basic_conversation` | PASS |
| 10 | Git command timeout degrades in bounded time | `scenario_10_git_command_timeout_degrades_in_bounded_time` | PASS |
| 11 | File/directory permission denied | `scenario_11_permission_denied_does_not_abort_agent` | PASS |
| 12 | Plain text question reaches model after snapshot failure | `snapshot_failure_allows_read_only_conversation` | PASS |
| 13 | Image attachment preserved after snapshot failure | `snapshot_failure_preserves_user_message` | PASS |
| 14 | Degraded mode blocks file edits at tool layer | `snapshot_failure_blocks_unverified_mutations` | PASS |
| 15 | Degraded mode blocks shell commands at tool layer | `scenario_03_04_12_13_14_15_16_17_broken_worktree_moved_project_full_acceptance` | PASS |
| 16 | Degraded mode blocks MCP & subagents at tool layer | `scenario_03_04_12_13_14_15_16_17_broken_worktree_moved_project_full_acceptance` | PASS |
| 17 | Automatic recovery without new session | `verification_recovers_without_new_session` | PASS |
| 18 | Large untracked workspace respects scan budgets | `scenario_18_large_untracked_workspace_respects_budget` | PASS |
| 19 | Multiple broken nested repos aggregated | `scenario_19_multiple_broken_nested_repos_are_aggregated` | PASS |
| 20 | Degraded snapshot cannot produce verified pass | `scenario_20_degraded_snapshot_cannot_produce_verified_pass` | PASS |
| 21 | Broken tracked Git submodule isolated & restricted | `scenario_21_broken_tracked_submodule_degrades_with_restriction` | PASS |
| 22 | Workspace changes between/during scans | `scenario_22_workspace_change_during_scan_is_detected_or_safe` | PASS |
| 23 | Same-session normal → broken → recovered | `scenario_23_same_session_normal_to_broken_to_recovered` | PASS |
| 24 | Concurrent multi-session isolation | `scenario_24_concurrent_multi_session_broken_and_healthy_no_crosstalk` | PASS |

## 3. Security Invariants Verified

- Verification snapshot mechanism is preserved; low-level `diff_review::snapshot` and `harness::verification::snapshot` remain strict for Diff Review and metadata-corruption detection.
- Degraded or unavailable snapshots never convert into `Ok(None)` (non-Git) and never yield a `trusted_snapshot_id()`.
- Runtime tool enforcement uses an explicit read-only allowlist (`verification_degraded_read_tool`), blocking file writes, shell commands, MCP calls, plugin tools, subagents, external executors (`@agy`/`@codex`/`@claude`), lifecycle hooks, and HTTP POST mutations.
- Read-only Git tools (`git_status`, `git_diff`, `git_log`, `git_blame`, `list_worktrees`) and snapshot probing run with `--no-optional-locks -c core.fsmonitor=false -c core.untrackedCache=false` and `GIT_TERMINAL_PROMPT=0`.
- Untrusted Git stderr and paths are redacted (`redact_credentials`, URL redaction), bounded in length/count, and XML-tag-escaped (`</` → `<\/`) before injection into `<workspace-verification-status>`.
