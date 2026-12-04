use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{MAX_CONVERSATIONS, MAX_STORED_MESSAGES};

const LOCK: &str = "control.lock";
const RECORDS: &str = "control-conversations";
const MAX_RECORD_BYTES: u64 = 8 * 1024 * 1024;
const TITLE_CHARS: usize = 120;

pub(super) struct Disk {
    pub(super) home: PathBuf,
    records: PathBuf,
    _lock: File,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Role {
    User,
    Assistant,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Entry {
    pub(super) role: Role,
    pub(super) text: String,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Conversation {
    pub(super) id: Uuid,
    pub(super) created_at: u64,
    pub(super) updated_at: u64,
    pub(super) initial: bool,
    pub(super) message_base: u64,
    pub(super) messages: Vec<Entry>,
}

impl Conversation {
    pub(super) fn new(id: Uuid, initial: bool) -> Self {
        let now = epoch();
        Self {
            id,
            created_at: now,
            updated_at: now,
            initial,
            message_base: 0,
            messages: Vec::new(),
        }
    }

    pub(super) fn push(&mut self, role: Role, text: String) {
        self.messages.push(Entry { role, text });
        let excess = self.messages.len().saturating_sub(MAX_STORED_MESSAGES);
        self.messages.drain(..excess);
        self.message_base = self.message_base.saturating_add(excess as u64);
        self.updated_at = epoch();
    }

    pub(super) fn title(&self) -> String {
        self.messages
            .iter()
            .find(|m| matches!(m.role, Role::User))
            .map(|m| {
                super::super::chat::clip(
                    m.text.trim().lines().next().unwrap_or_default(),
                    TITLE_CHARS,
                )
            })
            .unwrap_or_default()
    }
}

fn epoch() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

impl Disk {
    #[cfg(not(unix))]
    pub(super) fn open(_path: &Path) -> Result<Self> {
        anyhow::bail!("mobile control requires a private Unix state directory and management pipe")
    }

    #[cfg(unix)]
    pub(super) fn open(path: &Path) -> Result<Self> {
        use std::os::unix::fs::DirBuilderExt;

        ensure!(
            path.is_absolute() && !path.components().any(|c| c == Component::ParentDir),
            "mobile control requires an absolute private state directory"
        );
        let candidate = prospective_real_path(path)?;
        let ordinary = prospective_real_path(&crate::config::willdeep_home()?)?;
        // Also reject the standard home when WILLDEEP_HOME points elsewhere.
        let standard = std::env::var_os("HOME")
            .filter(|s| !s.is_empty())
            .map(|p| prospective_real_path(&PathBuf::from(p).join(".willdeep")))
            .transpose()?;
        for ordinary in std::iter::once(&ordinary).chain(standard.iter()) {
            ensure!(
                !candidate.starts_with(ordinary) && !ordinary.starts_with(&candidate),
                "mobile control state directory overlaps the ordinary WillDeep home"
            );
        }
        if !path.exists() {
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(path)
                .context("create private mobile control state directory")?;
        }
        let home =
            fs::canonicalize(path).context("resolve private mobile control state directory")?;
        ensure!(
            candidate == home,
            "mobile control state directory changed during preparation"
        );
        check_dir(path)?;
        let lock = open_file(&home.join(LOCK), true)?;
        fs2::FileExt::try_lock_exclusive(&lock)
            .context("mobile control state directory already in use")?;
        for entry in fs::read_dir(&home)? {
            ensure!(
                matches!(entry?.file_name().to_str(), Some(LOCK | RECORDS)),
                "mobile control state directory contains unrelated files"
            );
        }
        let records = home.join(RECORDS);
        if !records.exists() {
            fs::DirBuilder::new().mode(0o700).create(&records)?;
        }
        check_dir(&records)?;
        Ok(Self {
            home,
            records,
            _lock: lock,
        })
    }

    pub(super) fn load(&self) -> Result<BTreeMap<Uuid, Conversation>> {
        let mut records = BTreeMap::new();
        for entry in
            fs::read_dir(&self.records).context("read private mobile control conversations")?
        {
            let path = entry?.path();
            let filename = path
                .file_name()
                .and_then(|s| s.to_str())
                .context("invalid mobile conversation filename")?;
            let Some(stem) = filename.strip_suffix(".json") else {
                // A stopped process may leave an uncommitted snapshot; it is never replayed.
                ensure!(
                    filename
                        .strip_suffix(".new")
                        .is_some_and(|stem| stem.parse::<Uuid>().is_ok()),
                    "unexpected entry in mobile control conversations"
                );
                continue;
            };
            let id = stem
                .parse::<Uuid>()
                .context("invalid mobile conversation id")?;
            let mut bytes = Vec::new();
            open_file(&path, false)?
                .take(MAX_RECORD_BYTES + 1)
                .read_to_end(&mut bytes)?;
            ensure!(
                bytes.len() as u64 <= MAX_RECORD_BYTES,
                "mobile conversation record too large"
            );
            let record: Conversation = serde_json::from_slice(&bytes)
                .map_err(|_| anyhow::anyhow!("invalid private mobile conversation record"))?;
            ensure!(
                id == record.id
                    && record.messages.len() <= MAX_STORED_MESSAGES
                    && records.len() < MAX_CONVERSATIONS,
                "invalid mobile conversation identity or size"
            );
            ensure!(
                records.insert(id, record).is_none(),
                "duplicate mobile conversation id"
            );
        }
        Ok(records)
    }

    pub(super) fn save(&self, record: &Conversation) -> Result<()> {
        let bytes = serde_json::to_vec(record)?;
        ensure!(
            bytes.len() as u64 <= MAX_RECORD_BYTES,
            "mobile conversation record too large"
        );
        let pending = self.records.join(format!("{}.new", record.id));
        let committed = self.records.join(format!("{}.json", record.id));
        let mut file = open_file(&pending, true)?;
        file.set_len(0)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        fs::rename(&pending, committed).context("commit mobile conversation")
    }
}

#[cfg(unix)]
fn check_dir(path: &Path) -> Result<()> {
    use std::os::unix::fs::MetadataExt;
    let meta = fs::symlink_metadata(path)?;
    // SAFETY: geteuid reads the current process identity and has no preconditions.
    ensure!(
        meta.is_dir() && meta.uid() == unsafe { libc::geteuid() } && meta.mode() & 0o077 == 0,
        "mobile control state directory must be owned by this user and private (0700)"
    );
    Ok(())
}

#[cfg(unix)]
fn prospective_real_path(path: &Path) -> Result<PathBuf> {
    match fs::canonicalize(path) {
        Ok(path) => Ok(path),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let parent = path.parent().context("mobile control path has no parent")?;
            Ok(prospective_real_path(parent)?.join(
                path.file_name()
                    .context("mobile control path has no name")?,
            ))
        }
        Err(error) => Err(error).context("resolve mobile control path"),
    }
}

#[cfg(unix)]
fn open_file(path: &Path, write: bool) -> Result<File> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    let file = OpenOptions::new()
        .read(true)
        .write(write)
        .create(write)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let meta = file.metadata()?;
    // SAFETY: geteuid reads the current process identity and has no preconditions.
    ensure!(
        meta.is_file()
            && meta.uid() == unsafe { libc::geteuid() }
            && meta.mode() & 0o077 == 0
            && meta.nlink() == 1,
        "mobile control state requires private regular files"
    );
    Ok(file)
}

#[cfg(not(unix))]
fn open_file(_path: &Path, _write: bool) -> Result<File> {
    anyhow::bail!("mobile control requires private Unix state files")
}
