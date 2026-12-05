use std::fs::{File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};

use fs2::FileExt;

use super::DaemonPaths;

fn presence_path(home: &Path) -> PathBuf {
    DaemonPaths::new(home)
        .directory
        .join("desktop-presence.lock")
}

fn options() -> OpenOptions {
    let mut options = OpenOptions::new();
    options.read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
}

/// Represents one held desktop-presence lock, shared by the Web adapter or
/// exclusively held by the idle probe. Unlinking the sidecar is not necessary.
pub(crate) struct PresenceGuard(File);

impl Drop for PresenceGuard {
    fn drop(&mut self) {
        // Closing alone can leave a forked child holding the file description
        // until exec. Release at the end of the actual owner's lifetime.
        if let Err(error) = FileExt::unlock(&self.0) {
            eprintln!("failed to release desktop presence lock: {error}");
        }
    }
}

/// The Web adapter holds this guard while its desktop windows are reachable.
/// The OS also releases the lock on exit once its descriptors are closed.
pub(crate) fn acquire(home: &Path) -> io::Result<PresenceGuard> {
    std::fs::create_dir_all(DaemonPaths::new(home).directory)?;
    let file = options()
        .create(true)
        .truncate(false)
        .open(presence_path(home))?;
    FileExt::lock_shared(&file)?;
    Ok(PresenceGuard(file))
}

pub(super) fn active(home: &Path) -> io::Result<bool> {
    let file = match options().open(presence_path(home)) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    match FileExt::try_lock_exclusive(&file) {
        Ok(()) => {
            let _probe = PresenceGuard(file);
            Ok(false)
        }
        Err(error) if error.raw_os_error() == fs2::lock_contended_error().raw_os_error() => {
            Ok(true)
        }
        Err(error) => Err(error),
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn inherited_handle_is_not_a_live_desktop_window() {
        let home = std::env::temp_dir().join(format!(
            "willdeep-desktop-presence-{}",
            uuid::Uuid::new_v4()
        ));
        let first = acquire(&home).unwrap();
        let last = acquire(&home).unwrap();
        let inherited = last.0.try_clone().unwrap();
        drop(first);
        assert!(active(&home).unwrap());
        drop(last);
        assert!(!active(&home).unwrap());
        let new_owner = acquire(&home).unwrap();
        drop(inherited);
        assert!(active(&home).unwrap());
        drop(new_owner);
        assert!(!active(&home).unwrap());
        std::fs::remove_dir_all(home).unwrap();
    }
}
