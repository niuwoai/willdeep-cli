//! Cross-platform encrypted local credential vault stored under `<home>/credentials/`.
//! Uses AES-256-GCM (`ring`) with a per-home 256-bit key (`0o600` on Unix),
//! file-locked read-modify-write, and atomic replacement. No OS keychain calls.
use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};

use anyhow::{Context, Result, anyhow, bail, ensure};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use fs2::FileExt;
use ring::aead::{AES_256_GCM, Aad, LessSafeKey, NONCE_LEN, Nonce, UnboundKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use zeroize::{Zeroize, Zeroizing};

use super::{Scope, Secret};

const VAULT_DIR: &str = "credentials";
const KEY_FILE: &str = "vault.key";
const VAULT_FILE: &str = "vault.enc";
const LOCK_FILE: &str = "vault.lock";
const VAULT_VERSION: u32 = 1;
const VAULT_ALG: &str = "aes-256-gcm";
const VAULT_AAD: &[u8] = b"willdeep-credential-vault-v1";
const KEY_LEN: usize = 32;

// Serialize vault operations within the same process in addition to cross-process
// file locks so concurrent threads never contend on POSIX lock semantics.
static PROCESS_LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));

#[derive(Serialize, Deserialize)]
struct Envelope {
    version: u32,
    alg: String,
    nonce: String,
    ciphertext: String,
}

#[derive(Serialize, Deserialize, Default)]
struct VaultData {
    entries: BTreeMap<String, VaultEntry>,
}

#[derive(Serialize, Deserialize)]
struct VaultEntry {
    service: String,
    origin: String,
    secret: String,
}

impl Drop for VaultEntry {
    fn drop(&mut self) {
        self.secret.zeroize();
    }
}

struct VaultPaths {
    dir: PathBuf,
    key: PathBuf,
    vault: PathBuf,
    lock: PathBuf,
}

impl VaultPaths {
    fn new(home: &Path) -> Self {
        let dir = home.join(VAULT_DIR);
        Self {
            key: dir.join(KEY_FILE),
            vault: dir.join(VAULT_FILE),
            lock: dir.join(LOCK_FILE),
            dir,
        }
    }
}

fn entry_key(scope: &Scope) -> String {
    let digest = Sha256::new()
        .chain_update(scope.service.as_bytes())
        .chain_update([0])
        .chain_update(scope.origin.as_bytes())
        .finalize();
    format!("{digest:x}")
}

fn reject_symlink(path: &Path) -> Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) => {
            ensure!(
                !meta.file_type().is_symlink(),
                "refusing to access symlinked credential store path"
            );
            Ok(())
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).context("inspect credential store path"),
    }
}

fn ensure_regular_file(path: &Path) -> Result<()> {
    let meta = std::fs::symlink_metadata(path).context("inspect credential store file")?;
    ensure!(
        !meta.file_type().is_symlink() && meta.file_type().is_file(),
        "invalid credential store file"
    );
    Ok(())
}

fn ensure_vault_dir(paths: &VaultPaths) -> Result<()> {
    reject_symlink(&paths.dir)?;
    if let Some(parent) = paths.dir.parent() {
        std::fs::create_dir_all(parent).context("create willdeep home directory")?;
    }
    if paths.dir.exists() {
        let meta = std::fs::symlink_metadata(&paths.dir).context("inspect credential directory")?;
        ensure!(
            !meta.file_type().is_symlink() && meta.file_type().is_dir(),
            "credential store directory path is not a directory"
        );
    } else {
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            std::fs::DirBuilder::new()
                .mode(0o700)
                .create(&paths.dir)
                .context("create credential store directory")?;
        }
        #[cfg(not(unix))]
        {
            std::fs::create_dir(&paths.dir).context("create credential store directory")?;
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&paths.dir, std::fs::Permissions::from_mode(0o700))
            .context("restrict credential store directory permissions")?;
    }
    Ok(())
}

fn open_lock_file(paths: &VaultPaths, exclusive: bool) -> Result<File> {
    reject_symlink(&paths.lock)?;
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options
        .open(&paths.lock)
        .context("open credential store lock")?;
    if exclusive {
        file.lock_exclusive()
            .context("acquire exclusive credential store lock")?;
    } else {
        file.lock_shared()
            .context("acquire shared credential store lock")?;
    }
    Ok(file)
}

fn read_key(path: &Path) -> Result<Zeroizing<[u8; KEY_LEN]>> {
    ensure_regular_file(path)?;
    let file = File::open(path).context("open credential vault key")?;
    let mut raw = Zeroizing::new(Vec::with_capacity(KEY_LEN + 1));
    file.take((KEY_LEN + 1) as u64)
        .read_to_end(&mut raw)
        .context("read credential vault key")?;
    ensure!(raw.len() == KEY_LEN, "invalid credential vault key");
    let mut key = Zeroizing::new([0u8; KEY_LEN]);
    key.copy_from_slice(&raw);
    Ok(key)
}

fn load_or_create_key(paths: &VaultPaths) -> Result<Zeroizing<[u8; KEY_LEN]>> {
    reject_symlink(&paths.key)?;
    reject_symlink(&paths.vault)?;
    if paths.key.exists() {
        return read_key(&paths.key);
    }
    if paths.vault.exists() {
        bail!("credential vault key is missing");
    }
    let mut key = Zeroizing::new([0u8; KEY_LEN]);
    getrandom::getrandom(&mut *key).map_err(|_| anyhow!("generate credential vault key"))?;
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(&paths.key)
        .context("create credential vault key")?;
    file.write_all(&*key)
        .context("write credential vault key")?;
    file.sync_all().context("sync credential vault key")?;
    Ok(key)
}

fn decrypt_vault(key: &[u8; KEY_LEN], path: &Path) -> Result<VaultData> {
    ensure_regular_file(path)?;
    let raw = std::fs::read(path).context("read credential vault")?;
    let envelope: Envelope = serde_json::from_slice(&raw).context("parse credential vault")?;
    ensure!(
        envelope.version == VAULT_VERSION && envelope.alg == VAULT_ALG,
        "unsupported credential vault format"
    );
    let nonce_bytes = BASE64
        .decode(&envelope.nonce)
        .context("decode credential vault nonce")?;
    ensure!(
        nonce_bytes.len() == NONCE_LEN,
        "invalid credential vault nonce"
    );
    let mut nonce_arr = [0u8; NONCE_LEN];
    nonce_arr.copy_from_slice(&nonce_bytes);
    let mut buffer = Zeroizing::new(
        BASE64
            .decode(&envelope.ciphertext)
            .context("decode credential vault payload")?,
    );
    let unbound = UnboundKey::new(&AES_256_GCM, key)
        .map_err(|_| anyhow!("initialize credential vault cipher"))?;
    let cipher = LessSafeKey::new(unbound);
    let plaintext = cipher
        .open_in_place(
            Nonce::assume_unique_for_key(nonce_arr),
            Aad::from(VAULT_AAD),
            &mut buffer,
        )
        .map_err(|_| anyhow!("decrypt credential vault"))?;
    serde_json::from_slice(plaintext).context("decode credential vault entries")
}

fn write_vault_atomic(key: &[u8; KEY_LEN], paths: &VaultPaths, data: &VaultData) -> Result<()> {
    reject_symlink(&paths.vault)?;
    let mut buffer =
        Zeroizing::new(serde_json::to_vec(data).context("serialize credential vault")?);
    let mut nonce_arr = [0u8; NONCE_LEN];
    getrandom::getrandom(&mut nonce_arr).map_err(|_| anyhow!("generate credential vault nonce"))?;
    let unbound = UnboundKey::new(&AES_256_GCM, key)
        .map_err(|_| anyhow!("initialize credential vault cipher"))?;
    let cipher = LessSafeKey::new(unbound);
    cipher
        .seal_in_place_append_tag(
            Nonce::assume_unique_for_key(nonce_arr),
            Aad::from(VAULT_AAD),
            &mut *buffer,
        )
        .map_err(|_| anyhow!("encrypt credential vault"))?;
    let envelope = Envelope {
        version: VAULT_VERSION,
        alg: VAULT_ALG.to_owned(),
        nonce: BASE64.encode(nonce_arr),
        ciphertext: BASE64.encode(&*buffer),
    };
    let encoded = serde_json::to_vec_pretty(&envelope).context("encode credential vault")?;
    let temporary = paths
        .dir
        .join(format!(".{VAULT_FILE}.{}.tmp", uuid::Uuid::new_v4()));
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let write_result = (|| -> Result<()> {
        let mut file = options
            .open(&temporary)
            .context("create temporary credential vault")?;
        file.write_all(&encoded)
            .context("write temporary credential vault")?;
        file.sync_all().context("sync temporary credential vault")?;
        std::fs::rename(&temporary, &paths.vault).context("replace credential vault atomically")?;
        Ok(())
    })();
    if write_result.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    write_result
}

fn read_vault_if_present(paths: &VaultPaths) -> Result<Option<VaultData>> {
    reject_symlink(&paths.dir)?;
    reject_symlink(&paths.vault)?;
    reject_symlink(&paths.key)?;
    if !paths.vault.exists() {
        return Ok(None);
    }
    let _lock = open_lock_file(paths, false)?;
    if !paths.vault.exists() {
        return Ok(None);
    }
    let key = read_key(&paths.key)?;
    decrypt_vault(&key, &paths.vault).map(Some)
}

pub(super) fn configured(scope: &Scope) -> Result<bool> {
    let _guard = PROCESS_LOCK.lock().unwrap_or_else(|err| err.into_inner());
    let paths = VaultPaths::new(&scope.home);
    let Some(data) = read_vault_if_present(&paths)? else {
        return Ok(false);
    };
    let id = entry_key(scope);
    Ok(data
        .entries
        .get(&id)
        .is_some_and(|entry| entry.service == scope.service && entry.origin == scope.origin))
}

pub(super) fn lookup(scope: &Scope) -> Result<Option<Secret>> {
    let _guard = PROCESS_LOCK.lock().unwrap_or_else(|err| err.into_inner());
    let paths = VaultPaths::new(&scope.home);
    let Some(data) = read_vault_if_present(&paths)? else {
        return Ok(None);
    };
    let id = entry_key(scope);
    let Some(entry) = data.entries.get(&id) else {
        return Ok(None);
    };
    ensure!(
        entry.service == scope.service && entry.origin == scope.origin,
        "credential scope mismatch"
    );
    Secret::new(entry.secret.clone()).map(Some)
}

pub(super) fn save(scope: &Scope, secret: &Secret) -> Result<()> {
    write(scope, secret, true)
}

pub(super) fn add(scope: &Scope, secret: &Secret) -> Result<()> {
    write(scope, secret, false)
}

fn write(scope: &Scope, secret: &Secret, replace: bool) -> Result<()> {
    let _guard = PROCESS_LOCK.lock().unwrap_or_else(|err| err.into_inner());
    let paths = VaultPaths::new(&scope.home);
    ensure_vault_dir(&paths)?;
    let _lock = open_lock_file(&paths, true)?;
    let key = load_or_create_key(&paths)?;
    let mut data = if paths.vault.exists() {
        decrypt_vault(&key, &paths.vault)?
    } else {
        VaultData::default()
    };
    let id = entry_key(scope);
    if !replace {
        ensure!(!data.entries.contains_key(&id), "credential exists");
    }
    data.entries.insert(
        id,
        VaultEntry {
            service: scope.service.clone(),
            origin: scope.origin.clone(),
            secret: secret.expose().to_owned(),
        },
    );
    write_vault_atomic(&key, &paths, &data)
}

pub(super) fn delete(scope: &Scope) -> Result<()> {
    let _guard = PROCESS_LOCK.lock().unwrap_or_else(|err| err.into_inner());
    let paths = VaultPaths::new(&scope.home);
    reject_symlink(&paths.dir)?;
    reject_symlink(&paths.vault)?;
    reject_symlink(&paths.key)?;
    if !paths.vault.exists() {
        return Ok(());
    }
    let _lock = open_lock_file(&paths, true)?;
    if !paths.vault.exists() {
        return Ok(());
    }
    let key = read_key(&paths.key)?;
    let mut data = decrypt_vault(&key, &paths.vault)?;
    let id = entry_key(scope);
    if data.entries.remove(&id).is_some() {
        write_vault_atomic(&key, &paths, &data)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    struct TempHome(PathBuf);
    impl TempHome {
        fn new() -> Self {
            Self(std::env::temp_dir().join(format!("willdeep-vault-test-{}", Uuid::new_v4())))
        }
    }
    impl Drop for TempHome {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    const ORIGIN: &str = "https://api.example.test";
    const SECRET_A: &str = "sk-local-vault-fixture-alpha-12345";
    const SECRET_B: &str = "sk-local-vault-fixture-beta-67890";

    #[test]
    fn round_trip_encrypts_at_rest_and_isolates_scopes() {
        let home = TempHome::new();
        let other = TempHome::new();
        let scope = Scope::new(&home.0, "some-im", ORIGIN).unwrap();
        let other_service = Scope::new(&home.0, "q4", ORIGIN).unwrap();
        let other_origin = Scope::new(&home.0, "some-im", "https://other.example.test").unwrap();
        let other_home = Scope::new(&other.0, "some-im", ORIGIN).unwrap();

        // Reading or deleting an absent vault never creates files on disk.
        assert!(!configured(&scope).unwrap());
        assert!(lookup(&scope).unwrap().is_none());
        delete(&scope).unwrap();
        assert!(!home.0.exists());

        add(&scope, &Secret::new(SECRET_A.into()).unwrap()).unwrap();
        assert!(add(&scope, &Secret::new(SECRET_B.into()).unwrap()).is_err());
        assert!(configured(&scope).unwrap());
        assert!(!configured(&other_service).unwrap());
        assert!(!configured(&other_origin).unwrap());
        assert!(!configured(&other_home).unwrap());
        assert_eq!(lookup(&scope).unwrap().unwrap().expose(), SECRET_A);

        // Secret and service metadata must never appear in plaintext on disk.
        let vault_bytes = std::fs::read(home.0.join(VAULT_DIR).join(VAULT_FILE)).unwrap();
        let vault_text = String::from_utf8_lossy(&vault_bytes);
        assert!(!vault_text.contains(SECRET_A));
        assert!(!vault_text.contains("some-im"));
        assert!(!vault_text.contains(ORIGIN));

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let dir_mode = std::fs::metadata(home.0.join(VAULT_DIR))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            let key_mode = std::fs::metadata(home.0.join(VAULT_DIR).join(KEY_FILE))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            let vault_mode = std::fs::metadata(home.0.join(VAULT_DIR).join(VAULT_FILE))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(dir_mode, 0o700);
            assert_eq!(key_mode, 0o600);
            assert_eq!(vault_mode, 0o600);
        }

        save(&scope, &Secret::new(SECRET_B.into()).unwrap()).unwrap();
        assert_eq!(lookup(&scope).unwrap().unwrap().expose(), SECRET_B);

        delete(&scope).unwrap();
        delete(&scope).unwrap();
        assert!(!configured(&scope).unwrap());
        assert!(lookup(&scope).unwrap().is_none());
    }

    #[test]
    fn tampered_vault_or_missing_key_fails_closed() {
        let home = TempHome::new();
        let scope = Scope::new(&home.0, "some-im", ORIGIN).unwrap();
        save(&scope, &Secret::new(SECRET_A.into()).unwrap()).unwrap();

        let vault_path = home.0.join(VAULT_DIR).join(VAULT_FILE);
        let key_path = home.0.join(VAULT_DIR).join(KEY_FILE);
        let original = std::fs::read(&vault_path).unwrap();

        // Tamper ciphertext -> decrypt must fail closed and refuse overwrite.
        let mut envelope: Envelope = serde_json::from_slice(&original).unwrap();
        let mut ct = BASE64.decode(&envelope.ciphertext).unwrap();
        ct[0] ^= 0xff;
        envelope.ciphertext = BASE64.encode(ct);
        std::fs::write(&vault_path, serde_json::to_vec(&envelope).unwrap()).unwrap();

        assert!(configured(&scope).is_err());
        assert!(lookup(&scope).is_err());
        assert!(save(&scope, &Secret::new(SECRET_B.into()).unwrap()).is_err());

        // Restore vault but remove key -> must fail closed and never regenerate key.
        std::fs::write(&vault_path, &original).unwrap();
        std::fs::remove_file(&key_path).unwrap();
        assert!(configured(&scope).is_err());
        assert!(save(&scope, &Secret::new(SECRET_B.into()).unwrap()).is_err());
        assert!(!key_path.exists());
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_vault_paths_are_rejected() {
        let home = TempHome::new();
        let outside = TempHome::new();
        std::fs::create_dir_all(&home.0).unwrap();
        std::fs::create_dir_all(&outside.0).unwrap();
        std::os::unix::fs::symlink(&outside.0, home.0.join(VAULT_DIR)).unwrap();

        let scope = Scope::new(&home.0, "some-im", ORIGIN).unwrap();
        assert!(configured(&scope).is_err());
        assert!(save(&scope, &Secret::new(SECRET_A.into()).unwrap()).is_err());
    }
}
