//! Private access identity, scoped to one explicit Mac access epoch. Conversation
//! records live separately and are never erased by rotating this identity.
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{Read, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{
    DEVICE_TTL, Device, MAX_CREATE_HISTORY, MAX_DEVICES, Registry, control::disk::open_file,
    public_relay::Room,
};

const FILE: &str = "access-state.json";
const PENDING: &str = "access-state.new";
const MAX_BYTES: u64 = 4 * 1024 * 1024;
const SCHEMA: u32 = 1;

#[derive(Clone, Serialize, Deserialize)]
struct Identity {
    schema: u32,
    epoch: Uuid,
    origin: String,
    certificate: Vec<u8>,
    private_key: Vec<u8>,
    room_id: String,
    room_token: String,
    devices: BTreeMap<Uuid, SavedDevice>,
}

#[derive(Clone, Serialize, Deserialize)]
struct SavedDevice {
    name: String,
    token_hash: [u8; 32],
    expires_at: u64,
    can_create_terminal_tab: bool,
    #[serde(default)]
    can_control_terminal: bool,
    terminal_creates: BTreeSet<Uuid>,
    last_selected: Option<Uuid>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SaveError {
    NotCommitted,
    CommitUncertain,
}

impl SaveError {
    pub(super) fn committed(self) -> bool {
        self == Self::CommitUncertain
    }
    pub(super) fn code(self) -> &'static str {
        match self {
            Self::NotCommitted => "access_state_not_saved",
            Self::CommitUncertain => "access_state_commit_uncertain",
        }
    }
}

impl std::fmt::Display for SaveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.code())
    }
}
impl std::error::Error for SaveError {}

pub(super) struct Store {
    home: PathBuf,
    identity: Identity,
    #[cfg(test)]
    fail_stage: std::sync::atomic::AtomicU8,
}

pub(super) fn unix_now() -> Result<u64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())
}

impl Store {
    /// Called only after Disk owns the exclusive lock on the private home.
    pub(super) fn open(home: &Path, epoch: Uuid, origin: &str) -> Result<Self> {
        ensure!(!epoch.is_nil(), "invalid mobile access epoch");
        let path = home.join(FILE);
        let saved = match std::fs::symlink_metadata(&path) {
            Ok(_) => {
                let mut bytes = Vec::new();
                open_file(&path, false)?
                    .take(MAX_BYTES + 1)
                    .read_to_end(&mut bytes)?;
                ensure!(
                    bytes.len() as u64 <= MAX_BYTES,
                    "mobile access state exceeds limit"
                );
                Some(
                    serde_json::from_slice::<Identity>(&bytes)
                        .map_err(|_| anyhow::anyhow!("invalid private mobile access state"))?,
                )
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(_) => anyhow::bail!("cannot inspect private mobile access state"),
        };
        let identity = match saved {
            Some(saved) if saved.epoch == epoch => {
                ensure!(
                    saved.schema == SCHEMA && saved.origin == origin,
                    "mobile access identity contract mismatch"
                );
                saved
            }
            _ => Self::generate(epoch, origin)?,
        };
        let store = Self {
            home: home.to_path_buf(),
            identity,
            #[cfg(test)]
            fail_stage: std::sync::atomic::AtomicU8::new(0),
        };
        // Publish identity before advertising the room or a device credential.
        store.write(&store.identity)?;
        Ok(store)
    }

    fn generate(epoch: Uuid, origin: &str) -> Result<Identity> {
        let key = rcgen::KeyPair::generate()?;
        let certificate =
            rcgen::CertificateParams::new(vec!["127.0.0.1".into()])?.self_signed(&key)?;
        let room = Room::generate()?;
        Ok(Identity {
            schema: SCHEMA,
            epoch,
            origin: origin.into(),
            certificate: certificate.der().to_vec(),
            private_key: key.serialize_der(),
            room_id: room.id,
            room_token: room.token,
            devices: BTreeMap::new(),
        })
    }

    pub(super) fn tls(&self) -> (Vec<u8>, Vec<u8>) {
        (
            self.identity.certificate.clone(),
            self.identity.private_key.clone(),
        )
    }

    pub(super) fn room(&self) -> Room {
        Room {
            id: self.identity.room_id.clone(),
            token: self.identity.room_token.clone(),
        }
    }

    pub(super) fn registry(&self) -> Result<Registry> {
        let now = unix_now()?;
        ensure!(
            self.identity.devices.len() <= MAX_DEVICES,
            "invalid mobile access device count"
        );
        let mut registry = Registry::default();
        for (id, saved) in &self.identity.devices {
            if saved.expires_at <= now {
                continue;
            }
            let remaining = saved.expires_at - now;
            if remaining > DEVICE_TTL.as_secs() || saved.terminal_creates.len() > MAX_CREATE_HISTORY
            {
                // A backwards wall-clock jump must neither extend this device's
                // authority nor make every other device and the gateway fail.
                eprintln!("mobile_control_access_restore code=device_requires_pairing");
                continue;
            }
            let mut device = Device::new(
                saved.name.clone(),
                saved.token_hash,
                Instant::now() + Duration::from_secs(remaining),
            );
            device.expires_at = saved.expires_at;
            device.terminal_create = saved.can_create_terminal_tab;
            device.terminal_control = saved.can_control_terminal;
            device.terminal_creates = saved.terminal_creates.clone();
            device.last_selected = saved.last_selected;
            device.control_lease = Some(tokio::sync::watch::channel(()).0);
            registry.devices.insert(*id, device);
        }
        Ok(registry)
    }

    /// Acknowledgements of pairing, grants, revocation and request reservation
    /// follow this durable commit. No raw device token is ever stored.
    pub(super) fn save(&self, registry: &Registry) -> Result<(), SaveError> {
        let mut identity = self.identity.clone();
        identity.devices = registry
            .devices
            .iter()
            .filter(|(_, d)| d.active())
            .map(|(id, d)| {
                (
                    *id,
                    SavedDevice {
                        name: d.name.clone(),
                        token_hash: d.token_hash,
                        expires_at: d.expires_at,
                        can_create_terminal_tab: d.terminal_create,
                        can_control_terminal: d.terminal_control,
                        terminal_creates: d.terminal_creates.clone(),
                        last_selected: d.last_selected,
                    },
                )
            })
            .collect();
        self.write(&identity)
    }

    #[cfg(test)]
    pub(super) fn inject_failure(&self, stage: u8) {
        self.fail_stage
            .store(stage, std::sync::atomic::Ordering::SeqCst);
    }

    fn write(&self, identity: &Identity) -> Result<(), SaveError> {
        let replace = || -> Result<()> {
            let bytes = serde_json::to_vec(identity)?;
            ensure!(
                bytes.len() as u64 <= MAX_BYTES,
                "mobile access state exceeds limit"
            );
            let mut file = open_file(&self.home.join(PENDING), true)?;
            file.set_len(0)?;
            file.write_all(&bytes)?;
            file.sync_all()?;
            #[cfg(test)]
            ensure!(
                self.fail_stage.load(std::sync::atomic::Ordering::SeqCst) != 1,
                "injected before replacement"
            );
            std::fs::rename(self.home.join(PENDING), self.home.join(FILE))?;
            Ok(())
        };
        replace().map_err(|_| SaveError::NotCommitted)?;
        // The visible file already contains the new authority. From this point
        // callers must keep memory aligned and report uncertainty, never restore
        // stale permissions as if the replacement had not happened.
        #[cfg(test)]
        if self.fail_stage.load(std::sync::atomic::Ordering::SeqCst) == 2 {
            return Err(SaveError::CommitUncertain);
        }
        std::fs::File::open(&self.home)
            .and_then(|directory| directory.sync_all())
            .map_err(|_| SaveError::CommitUncertain)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn restart_preserves_identity_expiry_grants_receipts_and_revocation() {
        let home = std::env::temp_dir().join(format!("willdeep-access-{}", Uuid::new_v4()));
        std::fs::create_dir(&home).unwrap();
        std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o700)).unwrap();
        let epoch = Uuid::new_v4();
        let store = Store::open(&home, epoch, "loopback").unwrap();
        let (cert, key) = store.tls();
        let room = store.room();
        let id = Uuid::new_v4();
        let mut registry = Registry::default();
        let mut device = Device::new(
            "fixture".into(),
            [7; 32],
            Instant::now() + Duration::from_secs(30),
        );
        let original_expiry = device.expires_at;
        device.terminal_create = true;
        device.terminal_control = true;
        device.terminal_creates.insert(Uuid::new_v4());
        registry.devices.insert(id, device);
        store.save(&registry).unwrap();
        let reopened = Store::open(&home, epoch, "loopback").unwrap();
        assert_eq!(reopened.tls(), (cert, key));
        assert_eq!(reopened.room().id, room.id);
        assert_eq!(reopened.room().token, room.token);
        let restored = reopened.registry().unwrap();
        let restored = &restored.devices[&id];
        assert_eq!(restored.expires_at, original_expiry);
        assert_eq!(restored.token_hash, [7; 32]);
        assert!(restored.terminal_create);
        assert!(restored.terminal_control);
        assert_eq!(restored.terminal_creates.len(), 1);
        // Expired grants are not refreshed, and unused pairing codes are never
        // carried into the new process.
        let mut expired = Store::open(&home, epoch, "loopback").unwrap();
        expired.identity.devices.get_mut(&id).unwrap().expires_at = unix_now().unwrap() - 1;
        assert!(expired.registry().unwrap().devices.is_empty());
        let mut future = Store::open(&home, epoch, "loopback").unwrap();
        future.identity.devices.get_mut(&id).unwrap().expires_at =
            unix_now().unwrap() + DEVICE_TTL.as_secs() + 60;
        assert!(
            future.registry().unwrap().devices.is_empty(),
            "quarantine a device whose expiry exceeds the original maximum"
        );
        assert!(reopened.registry().unwrap().pairing.is_none());
        assert!(Store::open(&home, epoch, "different-origin").is_err());
        registry.devices.clear();
        reopened.save(&registry).unwrap();
        assert!(
            Store::open(&home, epoch, "loopback")
                .unwrap()
                .registry()
                .unwrap()
                .devices
                .is_empty()
        );
        let rotated = Store::open(&home, Uuid::new_v4(), "loopback").unwrap();
        assert_ne!(rotated.room().id, room.id);
        assert!(rotated.registry().unwrap().devices.is_empty());
        std::fs::remove_dir_all(home).unwrap();
    }
}
