//! Paging a large untracked listing must not walk the entire worktree again.
//! No file content, patches, configuration, or credentials enter this cache.
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const BUDGET: usize = 48 * 1024 * 1024;
const MAX_ENTRIES: usize = 6;
const TTL: Duration = Duration::from_secs(180);

#[derive(Clone)]
pub(super) struct Status {
    pub bytes: Arc<Vec<u8>>,
    pub truncated: bool,
}

struct Entry {
    root: PathBuf,
    snapshot: String,
    saved: Instant,
    status: Status,
}
static ENTRIES: Mutex<VecDeque<Entry>> = Mutex::new(VecDeque::new());

pub(super) fn get(root: &Path, snapshot: &str) -> Option<Status> {
    let mut entries = ENTRIES.lock().ok()?;
    entries.retain(|e| e.saved.elapsed() < TTL);
    entries
        .iter()
        .find(|e| e.root == root && e.snapshot == snapshot)
        .map(|e| e.status.clone())
}

pub(super) fn put(root: &Path, snapshot: &str, mut status: Status) {
    if let Some(bytes) = Arc::get_mut(&mut status.bytes) {
        bytes.shrink_to_fit();
    }
    let size = status.bytes.capacity();
    let Ok(mut entries) = ENTRIES.lock() else {
        return;
    };
    entries.retain(|e| e.root != root && e.saved.elapsed() < TTL);
    if size > BUDGET {
        return;
    }
    while entries.len() >= MAX_ENTRIES
        || size
            + entries
                .iter()
                .map(|e| e.status.bytes.capacity())
                .sum::<usize>()
            > BUDGET
    {
        entries.pop_front();
    }
    entries.push_back(Entry {
        root: root.to_path_buf(),
        snapshot: snapshot.to_owned(),
        saved: Instant::now(),
        status,
    });
}
