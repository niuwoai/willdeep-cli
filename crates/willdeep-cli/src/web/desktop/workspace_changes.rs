//! The daemon's review snapshot deliberately reads untracked files for
//! verification and recovery. The always-visible Git panel must never do so.
use std::collections::BTreeMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use serde::Serialize;
use tokio::sync::Semaphore;
use tokio::time::timeout;

use crate::daemon::diff_review::{DiffArea, DiffFileKind, status_kind};

use super::WebError;

mod git;
mod page_cache;
use git::Git;
#[cfg(test)]
mod tests;

const PAGE: usize = 200;
const MAX_STATUS: usize = 32 * 1024 * 1024;
const MAX_STATS: usize = 8 * 1024 * 1024;
const MAX_PREVIEW: usize = 512 * 1024;
const MAX_TRACKED: usize = 50_000;
const DIFF: &[&str] = &[
    "diff",
    "--no-ext-diff",
    "--no-textconv",
    "--no-color",
    "--no-relative",
    "--ignore-submodules=all",
    "--find-renames",
];
static READS: Semaphore = Semaphore::const_new(2);

#[derive(Serialize)]
pub(super) struct Snapshot {
    id: String,
    pub workspace: PathBuf,
    head: Option<String>,
    pub files: Vec<File>,
    additions: u64,
    deletions: u64,
    has_conflicts: bool,
    total_files: usize,
    untracked_total: usize,
    untracked_matched: usize,
    untracked_offset: usize,
    untracked_has_more: bool,
    truncated: bool,
    #[serde(skip)]
    pub attribution_id: Option<String>,
}

#[derive(Serialize)]
pub(super) struct File {
    pub path: String,
    old_path: Option<String>,
    kind: DiffFileKind,
    staged: bool,
    unstaged: bool,
    additions: u64,
    deletions: u64,
    binary: bool,
    staged_additions: u64,
    staged_deletions: u64,
    staged_binary: bool,
    unstaged_additions: u64,
    unstaged_deletions: u64,
    unstaged_binary: bool,
}

fn timed_out(_: tokio::time::error::Elapsed) -> WebError {
    WebError::internal("Git changes took too long to read")
}

#[cfg(test)]
async fn list(
    root: &Path,
    offset: usize,
    filter: &str,
) -> Result<Option<(Option<String>, Snapshot)>, WebError> {
    list_page(root, offset, filter, false, None).await
}

pub(super) async fn list_page(
    root: &Path,
    offset: usize,
    filter: &str,
    tracked_only: bool,
    snapshot_id: Option<&str>,
) -> Result<Option<(Option<String>, Snapshot)>, WebError> {
    if filter.len() > 512 || snapshot_id.is_some_and(|s| s.len() > 96) {
        return Err(WebError::bad_request("Git path filter is too long"));
    }
    // A large untracked directory must never hold the lock for the fast
    // tracked-only view. Keep a separate bounded lane for background walks.
    static WALKS: Semaphore = Semaphore::const_new(1);
    let full_walk = !tracked_only && snapshot_id.is_none();
    timeout(
        Duration::from_secs(if tracked_only { 20 } else { 60 }),
        async {
            let _permit = (if full_walk { &WALKS } else { &READS })
                .acquire()
                .await
                .expect("static semaphore is never closed");
            let Some(git) = Git::open(root).await? else {
                return Ok(None);
            };
            let branch = git.read(&["branch", "--show-current"], 4096).await?;
            let branch = String::from_utf8_lossy(&branch.bytes).trim().to_owned();
            let mut snapshot =
                snapshot(&git, root, offset, filter, !tracked_only, snapshot_id).await?;
            if tracked_only {
                // Detail requests bind to the tracked prefix. Do not claim
                // attribution without having observed the complete file set.
                snapshot.id.push_str(".0000000000000000");
                snapshot.attribution_id = None;
            }
            if snapshot_id.is_some_and(|id| id != snapshot.id) {
                return Err(WebError::conflict("refresh the workspace snapshot"));
            }
            Ok(Some(((!branch.is_empty()).then_some(branch), snapshot)))
        },
    )
    .await
    .map_err(timed_out)?
}

pub(super) async fn content(
    root: &Path,
    id: &str,
    path: &str,
    area: DiffArea,
) -> Result<String, WebError> {
    if !safe_path(path) {
        return Err(WebError::bad_request("invalid Git path"));
    }
    timeout(Duration::from_secs(20), async {
        let _permit = READS
            .acquire()
            .await
            .expect("static semaphore is never closed");
        let git = Git::open(root)
            .await?
            .ok_or_else(|| WebError::not_found("workspace is not a Git worktree root"))?;
        let stale = || WebError::conflict("refresh the workspace snapshot");
        // The detail request only needs the tracked fingerprint. New build
        // outputs must not invalidate a tracked patch or force two full walks.
        let (tracked_id, page_id) = id.split_once('.').ok_or_else(stale)?;
        if page_id.len() != 16 || !page_id.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(stale());
        }
        let before = snapshot(&git, root, 0, "", false, None).await?;
        if before.id != tracked_id {
            return Err(stale());
        }
        let file = before
            .files
            .iter()
            .find(|file| file.path == path && file.kind != DiffFileKind::Untracked)
            .ok_or_else(|| WebError::not_found("file is not tracked in the workspace snapshot"))?;
        let mut bytes = Vec::new();
        let mut truncated = false;
        for (staged, available) in [(true, file.staged), (false, file.unstaged)] {
            if !available
                || matches!(
                    (staged, area),
                    (true, DiffArea::Unstaged) | (false, DiffArea::Staged)
                )
            {
                continue;
            }
            let mut args = DIFF.to_vec();
            if staged {
                args.push("--cached");
            }
            // Only include the source in the area where Git saw a rename.
            // Don't include independent edits to that source in the patch.
            if let Some(source) = file.old_path.as_deref().filter(|_| staged == file.staged) {
                args.extend(["--diff-filter=R", "--", source, path]);
            } else {
                args.extend(["--", path]);
            }
            let output = git.read(&args, MAX_PREVIEW - bytes.len()).await?;
            bytes.extend(output.bytes);
            if output.truncated {
                truncated = true;
                break;
            }
        }
        if bytes.is_empty()
            && matches!(
                (area, file.staged, file.unstaged),
                (DiffArea::Staged, false, _) | (DiffArea::Unstaged, _, false)
            )
        {
            return Err(WebError::not_found("file is not in the requested Git area"));
        }
        if snapshot(&git, root, 0, "", false, None).await?.id != tracked_id {
            return Err(stale());
        }
        let mut text = String::from_utf8_lossy(&bytes).into_owned();
        if truncated {
            text.push_str("\n[diff truncated]");
        }
        Ok(text)
    })
    .await
    .map_err(timed_out)?
}

async fn snapshot(
    git: &Git<'_>,
    root: &Path,
    offset: usize,
    filter: &str,
    include_untracked: bool,
    previous: Option<&str>,
) -> Result<Snapshot, WebError> {
    let head = git.head().await?;
    let status = if let Some(id) = previous {
        page_cache::get(root, id)
            .ok_or_else(|| WebError::conflict("refresh the workspace snapshot"))?
    } else {
        let data = git
            .read(
                &[
                    "status",
                    "--porcelain=v1",
                    "-z",
                    if include_untracked {
                        "--untracked-files=all"
                    } else {
                        "--untracked-files=no"
                    },
                    "--ignore-submodules=all",
                    "--find-renames",
                    "--no-ahead-behind",
                ],
                MAX_STATUS,
            )
            .await?;
        page_cache::Status {
            bytes: std::sync::Arc::new(data.bytes),
            truncated: data.truncated,
        }
    };
    let mut rows = Rows {
        truncated: status.truncated,
        ..Rows::default()
    };
    rows.parse(&status.bytes, offset, filter);

    // Match the daemon's existing snapshot fingerprint for normal tracked
    // trees. No attribution is claimed when the full proof requires reading
    // untracked content. Panel IDs are separately bound to the project.
    let mut hash = DefaultHasher::new();
    head.as_deref().hash(&mut hash);
    // Porcelain v1 emits the untracked section last. Count complete
    // records (including rename sources) so odd filenames stay unambiguous.
    status.bytes[..rows.tracked_bytes].hash(&mut hash);
    let mut can_attribute = !rows.truncated && rows.total == 0;
    for staged in [false, true] {
        if !rows
            .tracked
            .values()
            .any(|file| if staged { file.staged } else { file.unstaged })
        {
            (&[] as &[u8]).hash(&mut hash);
            continue;
        }
        let mut args = DIFF.to_vec();
        // Use the daemon's exact patch mode. On some Git versions
        // --binary leaves text object IDs abbreviated, unlike --full-index.
        // The patch is hashed locally and never sent as the file preview.
        args.extend(["--numstat", "-z", "--patch", "--binary"]);
        if staged {
            args.push("--cached");
        }
        let diff = git.read(&args, MAX_STATS).await?;
        // With -z Git places a second NUL between numstat and patch data.
        let (counts, patch) = split_stats(&diff.bytes);
        rows.counts(counts, staged);
        patch.hash(&mut hash);
        if let Some(tail) = diff.tail {
            tail.hash(&mut hash);
            can_attribute = false;
            if patch.is_empty() {
                rows.truncated = true;
            }
        }
    }
    let attribution_id =
        (can_attribute && !rows.truncated).then(|| format!("diff-{:016x}", hash.finish()));
    root.hash(&mut hash);
    let mut id = format!("changes-{:016x}", hash.finish());
    if include_untracked {
        status.bytes[rows.tracked_bytes..].hash(&mut hash);
        id.push_str(&format!(".{:016x}", hash.finish()));
    }
    if include_untracked && previous.is_none() && rows.total > PAGE {
        page_cache::put(root, &id, status);
    }
    let mut files = rows.tracked.into_values().collect::<Vec<_>>();
    let total_files = files.len() + rows.total - rows.duplicates;
    files.extend(rows.page);
    Ok(Snapshot {
        id,
        attribution_id,
        workspace: root.to_owned(),
        head,
        additions: files.iter().map(|file| file.additions).sum(),
        deletions: files.iter().map(|file| file.deletions).sum(),
        has_conflicts: files.iter().any(|file| file.kind == DiffFileKind::Unmerged),
        files,
        total_files,
        untracked_total: rows.total,
        untracked_matched: rows.matched,
        untracked_offset: offset,
        untracked_has_more: rows.matched > offset.saturating_add(PAGE),
        truncated: rows.truncated,
    })
}

fn split_stats(data: &[u8]) -> (&[u8], &[u8]) {
    match data.windows(2).position(|pair| pair == [0, 0]) {
        Some(end) => (&data[..=end], &data[end + 2..]),
        None => (data, &[]),
    }
}

fn safe_path(path: &str) -> bool {
    !path.is_empty() && !path.contains('\0') && Path::new(path).components().all(|component| {
        matches!(component, Component::Normal(name) if !name.as_encoded_bytes().eq_ignore_ascii_case(b".git"))
    })
}

#[derive(Default)]
struct Rows {
    tracked: BTreeMap<String, File>,
    tracked_bytes: usize,
    page: Vec<File>,
    matched: usize,
    total: usize,
    duplicates: usize,
    truncated: bool,
}

impl Rows {
    fn parse(&mut self, data: &[u8], offset: usize, filter: &str) {
        let filter = filter.to_lowercase();
        let mut fields = data.split_inclusive(|byte| *byte == 0);
        while let Some(record) = fields.next() {
            let [x, y, b' ', rest @ .., 0] = record else {
                self.truncated = true;
                continue;
            };
            let (x, y) = (*x as char, *y as char);
            let old_path = if matches!(x, 'R' | 'C') || matches!(y, 'R' | 'C') {
                let Some(source) = fields
                    .next()
                    .and_then(|field| field.strip_suffix(&[0]))
                    .and_then(|source| std::str::from_utf8(source).ok())
                    .filter(|source| safe_path(source))
                else {
                    self.truncated = true;
                    continue;
                };
                Some(source.to_owned())
            } else {
                None
            };
            if x != '?' && self.total == 0 {
                self.tracked_bytes += record.len() + old_path.as_ref().map_or(0, |s| s.len() + 1);
            }
            let Some(path) = std::str::from_utf8(rest)
                .ok()
                .filter(|path| safe_path(path))
            else {
                // No lossy path conversions: a replacement character could
                // otherwise select a different, valid file in the same tree.
                self.truncated = true;
                continue;
            };
            let untracked = x == '?';
            if untracked {
                // Porcelain v1 emits tracked entries before untracked paths.
                // A staged deletion can have an untracked replacement.
                self.total += 1;
                self.duplicates += usize::from(self.tracked.contains_key(path));
                if !filter.is_empty() && !path.to_lowercase().contains(&filter) {
                    continue;
                }
                self.matched += 1;
                if self.matched <= offset || self.page.len() == PAGE {
                    continue;
                }
            } else if self.tracked.len() == MAX_TRACKED {
                self.truncated = true;
                continue;
            }
            let file = File {
                path: path.to_owned(),
                old_path,
                kind: status_kind(x, y),
                staged: !untracked && x != ' ',
                unstaged: !untracked && y != ' ',
                binary: false,
                additions: 0,
                deletions: 0,
                staged_additions: 0,
                staged_deletions: 0,
                staged_binary: false,
                unstaged_additions: 0,
                unstaged_deletions: 0,
                unstaged_binary: false,
            };
            if untracked {
                self.page.push(file);
            } else {
                self.tracked.insert(path.to_owned(), file);
            }
        }
    }

    fn counts(&mut self, data: &[u8], staged: bool) {
        let mut fields = data
            .split(|byte| *byte == 0)
            .filter(|field| !field.is_empty());
        while let Some(record) = fields.next() {
            let mut columns = record.splitn(3, |byte| *byte == b'\t');
            let (Some(additions), Some(deletions), Some(mut path)) =
                (columns.next(), columns.next(), columns.next())
            else {
                self.truncated = true;
                continue;
            };
            if path.is_empty() {
                let Some((_, destination)) = fields.next().zip(fields.next()) else {
                    self.truncated = true;
                    break;
                };
                path = destination;
            }
            let Some(file) = std::str::from_utf8(path)
                .ok()
                .and_then(|path| self.tracked.get_mut(path))
            else {
                self.truncated = true;
                continue;
            };
            let binary = additions == b"-" || deletions == b"-";
            let lines = |value: &[u8]| {
                std::str::from_utf8(value)
                    .ok()
                    .and_then(|text| text.parse::<u64>().ok())
                    .unwrap_or_default()
            };
            let (added, removed) = (lines(additions), lines(deletions));
            file.binary |= binary;
            file.additions += added;
            file.deletions += removed;
            if staged {
                file.staged_additions += added;
                file.staged_deletions += removed;
                file.staged_binary |= binary;
            } else {
                file.unstaged_additions += added;
                file.unstaged_deletions += removed;
                file.unstaged_binary |= binary;
            }
        }
    }
}
