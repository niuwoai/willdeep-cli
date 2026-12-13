//! Single-writer, authenticated approval journal. No command or payload goes
//! into the checkpoint. Legacy lines are included in the first signed digest.
use crate::model_routing::write_private_atomic;
use anyhow::{Context, Result, ensure};
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::Sha256;
use std::{
    fs::{self, File, OpenOptions},
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

const ROTATE_BYTES: u64 = 8 * 1024 * 1024;
// Each competing writer must flush both its row and its checkpoint. The
// uncontended path never sleeps; bound contention even if a verifier stalls.
const LOCK_BUDGET: Duration = Duration::from_secs(2);
type Signer = Hmac<Sha256>;
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
struct Head {
    seq: u64,
    tag: String,
    active_bytes: u64,
}

#[derive(Serialize, Debug, Default)]
pub(crate) struct Health {
    pub signed: u64,
    pub legacy: u64,
    pub archives: usize,
    pub head: Option<String>,
    pub missing_receipts: usize,
    pub recorded_write_errors: u64,
}

fn sibling(path: &Path, name: &str) -> PathBuf {
    path.with_file_name(format!("approvals.{name}"))
}
fn lock(path: &Path, write: bool) -> Result<Option<File>> {
    let file = sibling(path, "lock");
    if !write && !file.try_exists()? {
        return Ok(None);
    }
    let mut options = OpenOptions::new();
    options.read(true).write(write).create(write);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let handle = options.open(file)?;
    let start = Instant::now();
    loop {
        let result = if write {
            handle.try_lock()
        } else {
            handle.try_lock_shared()
        };
        match result {
            Ok(()) => return Ok(Some(handle)),
            Err(std::fs::TryLockError::WouldBlock) if start.elapsed() < LOCK_BUDGET => {
                std::thread::sleep(Duration::from_millis(3))
            }
            Err(e) => anyhow::bail!("audit journal lock: {e}"),
        }
    }
}

fn signer(key: &[u8]) -> Result<Signer> {
    ensure!(key.len() == 32, "invalid journal key");
    Ok(Signer::new_from_slice(key).expect("32 byte HMAC key"))
}
fn tag(key: &[u8], row: &Value) -> Result<String> {
    let mut mac = signer(key)?;
    mac.update(b"willdeep.approval.v1\0");
    mac.update(&serde_json::to_vec(row)?);
    Ok(format!("{:x}", mac.finalize().into_bytes()))
}
fn parts(path: &Path) -> Result<Vec<PathBuf>> {
    let dir = sibling(path, "archive");
    let mut parts = Vec::new();
    if dir.try_exists()? {
        ensure!(!dir.is_symlink(), "audit archive cannot be a symbolic link");
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            if entry.path().extension().is_some_and(|ext| ext == "jsonl") {
                ensure!(entry.file_type()?.is_file(), "expected a regular archive");
                parts.push(entry.path());
            }
        }
        parts.sort();
    }
    if path.try_exists()? {
        ensure!(
            !path.is_symlink() && path.is_file(),
            "expected a regular audit log"
        );
        parts.push(path.to_owned());
    }
    Ok(parts)
}

fn read_head(path: &Path) -> Result<Head> {
    let file = sibling(path, "head");
    if !file.try_exists()? {
        return Ok(Head::default());
    }
    Ok(serde_json::from_slice(&fs::read(file)?)?)
}

// While holding the journal lock, check the entire prefix including segment
// boundaries. A complete authenticated row can survive a crash before head sync.
fn scan(
    path: &Path,
    key: &[u8],
    saved: &Head,
    anchor: Option<&str>,
    mut visit: impl FnMut(&str),
) -> Result<(Head, Health)> {
    let mut state = Head::default();
    let mut legacy = signer(key)?;
    legacy.update(b"willdeep.legacy.v1\0");
    let mut matched = saved.seq == 0;
    let mut anchored = anchor.is_none();
    let mut health = Health::default();
    let mut pending = std::collections::HashSet::new();
    for file in parts(path)? {
        let active = file == path;
        if active {
            state.active_bytes = fs::metadata(&file)?.len();
        } else {
            health.archives += 1;
        }
        let mut reader = BufReader::new(File::open(&file)?);
        let mut line = String::new();
        loop {
            line.clear();
            if reader.read_line(&mut line)? == 0 {
                break;
            }
            let mut row = serde_json::from_str::<Value>(&line).unwrap_or(Value::Null);
            if row.get("audit_mac").is_none() {
                ensure!(
                    state.seq == 0,
                    "unsigned or damaged row after sequence {}",
                    state.seq
                );
                legacy.update(line.as_bytes());
                health.legacy += 1;
            } else {
                ensure!(line.ends_with('\n'), "incomplete approval row");
                if state.seq == 0 {
                    state.tag = format!("{:x}", legacy.clone().finalize().into_bytes());
                }
                let actual = row.as_object_mut().unwrap().remove("audit_mac").unwrap();
                ensure!(
                    row["audit_seq"] == state.seq + 1 && row["audit_previous"] == state.tag,
                    "approval chain gap at sequence {}",
                    state.seq + 1
                );
                let expected = tag(key, &row)?;
                ensure!(
                    actual == expected,
                    "invalid approval signature at sequence {}",
                    state.seq + 1
                );
                state.tag = expected;
                state.seq += 1;
                if state.seq == saved.seq {
                    matched = saved.tag == state.tag;
                }
                if anchor == Some(state.tag.as_str()) {
                    anchored = true;
                }
                if let Some(id) = row["action_id"].as_str() {
                    match row["source"].as_str() {
                        Some("tool-start") => {
                            pending.insert(id.to_owned());
                        }
                        Some("tool-receipt") => {
                            pending.remove(id);
                        }
                        _ => {}
                    }
                }
            }
            visit(&line);
        }
    }
    ensure!(matched, "approval journal truncated or checkpoint mismatch");
    ensure!(anchored, "previously trusted journal anchor is absent");
    health.signed = state.seq;
    health.head = (state.seq > 0).then(|| state.tag.clone());
    health.missing_receipts = pending.len();
    health.recorded_write_errors = errors(path);
    if state.seq == 0 {
        state.tag = format!("{:x}", legacy.finalize().into_bytes());
    }
    Ok((state, health))
}

fn errors(path: &Path) -> u64 {
    fs::read_to_string(sibling(path, "errors"))
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or_default()
}
pub(crate) fn verify(path: &Path, anchor: Option<&str>, visit: impl FnMut(&str)) -> Result<Health> {
    let _guard = lock(path, false)?;
    let saved = read_head(path)?;
    let keyfile = sibling(path, "key");
    let key = if keyfile.try_exists()? {
        fs::read(keyfile)?
    } else {
        ensure!(
            saved.seq == 0 && !sibling(path, "archive").try_exists()?,
            "missing approval key"
        );
        vec![0; 32]
    };
    let (_, health) = scan(path, &key, &saved, anchor, visit)?;
    ensure!(
        health.signed == 0 || (saved.seq > 0 && sibling(path, "key").try_exists()?),
        "missing approval checkpoint or key"
    );
    Ok(health)
}

pub(crate) fn append(path: &Path, row: Value) -> Result<()> {
    let result = append_with_limit(path, row, ROTATE_BYTES);
    if result.is_err() {
        // Independent best effort health signal, never rewrite or truncate a broken journal.
        let _ = write_private_atomic(
            &sibling(path, "errors"),
            errors(path).saturating_add(1).to_string().as_bytes(),
        );
    }
    result
}
fn append_with_limit(path: &Path, mut row: Value, limit: u64) -> Result<()> {
    fs::create_dir_all(path.parent().context("approval path has no parent")?)?;
    let _guard = lock(path, true)?;
    let mut head = read_head(path)?;
    let keyfile = sibling(path, "key");
    if !keyfile.try_exists()? {
        ensure!(
            head.seq == 0 && !sibling(path, "archive").try_exists()?,
            "missing journal key"
        );
        let mut key = [0u8; 32];
        getrandom::getrandom(&mut key)
            .map_err(|_| anyhow::anyhow!("journal key generation failed"))?;
        write_private_atomic(&keyfile, &key)?;
    }
    let key = fs::read(keyfile)?;
    ensure!(!path.is_symlink(), "refuse symlink journal");
    let size = if path.try_exists()? {
        fs::metadata(path)?.len()
    } else {
        0
    };
    if head.seq == 0 || size != head.active_bytes {
        (head, _) = scan(path, &key, &head, None, |_| {})?;
    }
    if size > 0 && size >= limit {
        let archive = sibling(path, "archive");
        ensure!(!archive.is_symlink(), "refuse symlink archive");
        fs::create_dir_all(&archive)?;
        let dest = archive.join(format!("{:020}.jsonl", head.seq));
        ensure!(!dest.try_exists()?, "approval archive already exists");
        fs::rename(path, dest)?;
        head.active_bytes = 0;
    }
    let mut options = OpenOptions::new();
    options.append(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    if head.seq == 0 && head.active_bytes > 0 {
        use std::io::{Read, Seek, SeekFrom};
        let mut reader = File::open(path)?;
        reader.seek(SeekFrom::End(-1))?;
        let mut last = [0];
        reader.read_exact(&mut last)?;
        if last != [b'\n'] {
            file.write_all(b"\n")?;
            (head, _) = scan(path, &key, &head, None, |_| {})?;
        }
    }
    head.seq += 1;
    row["audit_seq"] = head.seq.into();
    row["audit_previous"] = head.tag.into();
    head.tag = tag(&key, &row)?;
    row["audit_mac"] = head.tag.clone().into();
    let mut bytes = serde_json::to_vec(&row)?;
    bytes.push(b'\n');
    file.write_all(&bytes)?;
    file.sync_data()?;
    head.active_bytes += bytes.len() as u64;
    write_private_atomic(&sibling(path, "head"), &serde_json::to_vec(&head)?)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    fn path() -> PathBuf {
        std::env::temp_dir()
            .join(format!("wd-journal-{}", uuid::Uuid::new_v4()))
            .join("approvals.jsonl")
    }
    #[test]
    fn legacy_rotation_tamper_and_truncation_are_distinguished() {
        let p = path();
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, "{\"command\":\"legacy\"}\n").unwrap();
        append_with_limit(&p, json!({"source":"tool-start","action_id":"job"}), 1).unwrap();
        let initial = verify(&p, None, |_| {}).unwrap();
        assert_eq!((initial.legacy, initial.missing_receipts), (1, 1));
        let anchor = initial.head.as_deref();
        append_with_limit(&p, json!({"source":"tool-receipt","action_id":"job"}), 1).unwrap();
        let complete = verify(&p, anchor, |_| {}).unwrap();
        assert_eq!(
            (
                complete.signed,
                complete.archives,
                complete.missing_receipts
            ),
            (2, 2, 0)
        );
        assert!(verify(&p, Some("bad"), |_| {}).is_err());
        let active = fs::read(&p).unwrap();
        fs::write(&p, []).unwrap();
        assert!(verify(&p, None, |_| {}).is_err());
        assert!(append(&p, json!({"test":"event"})).is_err());
        fs::write(&p, active).unwrap();
        assert_eq!(verify(&p, None, |_| {}).unwrap().recorded_write_errors, 1);
        let archived = parts(&p).unwrap()[1].clone();
        let old = fs::read_to_string(&archived).unwrap();
        fs::write(&archived, old.replace("job", "bad")).unwrap();
        assert!(verify(&p, anchor, |_| {}).is_err());
        fs::remove_dir_all(p.parent().unwrap()).unwrap();
    }
    #[test]
    fn multiple_processes_append_to_one_chain() {
        const CHILD: &str = "WILLDEEP_TEST_JOURNAL_WRITER";
        let directory =
            |id: uuid::Uuid| std::env::temp_dir().join(format!("wd-journal-process-{id}"));
        if let Ok(id) = std::env::var(CHILD) {
            let path = directory(id.parse().unwrap()).join("approvals.jsonl");
            for step in 0..5 {
                append(&path, json!({"pid":std::process::id(),"step":step})).unwrap();
            }
            return;
        }
        let id = uuid::Uuid::new_v4();
        let home = directory(id);
        fs::create_dir(&home).unwrap();
        let children: Vec<_> = (0..4)
            .map(|_| {
                std::process::Command::new(std::env::current_exe().unwrap())
                    .args([
                        "--exact",
                        "approval_journal::tests::multiple_processes_append_to_one_chain",
                    ])
                    .env(CHILD, id.to_string())
                    .stdout(std::process::Stdio::null())
                    .spawn()
                    .unwrap()
            })
            .collect();
        let statuses: Vec<_> = children
            .into_iter()
            .map(|mut child| child.wait().unwrap())
            .collect();
        assert!(statuses.iter().all(std::process::ExitStatus::success));
        let health = verify(&home.join("approvals.jsonl"), None, |_| {}).unwrap();
        assert_eq!((health.signed, health.recorded_write_errors), (20, 0));
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn short_lock_contention_does_not_lose_the_next_decision() {
        let p = path();
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        let guard = lock(&p, true).unwrap().unwrap();
        std::thread::scope(|scope| {
            let writer = scope.spawn(|| append(&p, json!({"source":"approver"})));
            std::thread::sleep(Duration::from_millis(350));
            drop(guard);
            writer.join().unwrap().unwrap();
        });
        let health = verify(&p, None, |_| {}).unwrap();
        assert_eq!((health.signed, health.recorded_write_errors), (1, 0));
        fs::remove_dir_all(p.parent().unwrap()).unwrap();
    }
    #[test]
    fn concurrent_append_and_crash_after_row_before_checkpoint() {
        let p = path();
        std::thread::scope(|scope| {
            for i in 0..4 {
                let path = p.clone();
                scope.spawn(move || {
                    for j in 0..5 {
                        append(&path, json!({"i":i,"j":j})).unwrap();
                    }
                });
            }
        });
        let checkpoint = fs::read(sibling(&p, "head")).unwrap();
        append(&p, json!({"last":1})).unwrap();
        fs::write(sibling(&p, "head"), checkpoint).unwrap();
        append(&p, json!({"last":2})).unwrap();
        assert_eq!(verify(&p, None, |_| {}).unwrap().signed, 22);
        fs::remove_dir_all(p.parent().unwrap()).unwrap();
    }
}
