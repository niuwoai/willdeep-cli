//! Move only a validated, complete package into discovery. Rebuilt versions
//! and bundled overrides use a private immutable revision and atomic selector.
//! No install step executes package code, edits app resources or grants trust.
use std::{
    fs::{self, File},
    io,
    path::{Path, PathBuf},
    sync::Arc,
};
use uuid::Uuid;
use willdeep_core::plugin::{
    ManifestError, PackageError, PageRuntime, PluginHost, PluginPackage, PluginSource,
    load_package,
    package::{WEB_REVISIONS, compare_versions, web_revision},
};

use super::{
    CONFLICT, INTERNAL, INVALID, InstallError, LARGE, Receipt, archive, builtin_version, github,
    is_override,
};

type Result<T> = std::result::Result<T, InstallError>;

struct Scratch(PathBuf);
impl Scratch {
    fn new(home: &Path) -> Result<Self> {
        let path = home.join(format!(".plugin-install-{}", Uuid::new_v4().simple()));
        private_dir(&path)?;
        Ok(Self(path))
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn private_dir(path: &Path) -> Result<()> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path).map_err(|_| INTERNAL)
}

fn directory(path: &Path) -> Result<()> {
    match path.symlink_metadata() {
        Ok(meta) if meta.is_dir() => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => private_dir(path),
        _ => Err(CONFLICT),
    }
}

fn lock(home: &Path) -> Result<File> {
    let mut options = File::options();
    options.write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW).mode(0o600);
    }
    let file = options
        .open(home.join(".plugin-install.lock"))
        .map_err(|_| INTERNAL)?;
    fs2::FileExt::try_lock_exclusive(&file).map_err(|_| CONFLICT)?;
    Ok(file)
}

fn current(host: &PluginHost, id: &str) -> Option<Arc<PluginPackage>> {
    host.packages_for_review()
        .0
        .into_iter()
        .find(|p| p.id == id)
}

fn managed_dir(home: &Path, id: &str) -> Result<PathBuf> {
    let shared = PluginHost::shared_root(home);
    directory(&shared)?;
    // Avoid aliases on case-insensitive filesystems. The ID was already
    // validated by CodexManifest::parse, not taken directly from a URL.
    for item in fs::read_dir(&shared).map_err(|_| INTERNAL)? {
        let name = item.map_err(|_| INTERNAL)?.file_name();
        if name.to_string_lossy().eq_ignore_ascii_case(id) && name != id {
            return Err(CONFLICT);
        }
    }
    let plugin = shared.join(id);
    directory(&plugin)?;
    Ok(plugin)
}

pub(super) fn install(host: &PluginHost, data: &[u8]) -> Result<Receipt> {
    let scratch = Scratch::new(host.home())?;
    let root =
        archive::extract(data, &scratch.0).map_err(|error| match error.to_string().as_str() {
            github::TOO_LARGE => LARGE,
            archive::MISSING => InstallError(archive::MISSING),
            archive::MULTIPLE => InstallError(archive::MULTIPLE),
            _ => INVALID,
        })?;
    // minimumWillDeepVersion targets Xedit's version sequence, not this
    // binary's. Apply the same schema checks as the CLI and discovery.
    let package = load_package(&root, PluginSource::Shared).map_err(|error| match error {
        PackageError::Manifest(ManifestError::SchemaVersion(_)) => InstallError("incompatible"),
        _ => INVALID,
    })?;
    // The settings service is a private host component with a config path,
    // not a plugin-center package.
    if package.id.eq_ignore_ascii_case("willdeep-config") {
        return Err(CONFLICT);
    }
    if let Some(manifest) = &package.manifest {
        for page in &manifest.pages {
            if page.runtime == PageRuntime::LocalWeb {
                let entry = page.entry_path.as_deref().ok_or(INVALID)?;
                if !package.resource_path(entry).map_err(|_| INVALID)?.is_file() {
                    return Err(INVALID);
                }
            }
        }
    }
    publish(host, &package)
}

fn publish(host: &PluginHost, package: &PluginPackage) -> Result<Receipt> {
    let digest = package
        .digest_with_contents(|_, _| {})
        .map_err(|_| INVALID)?;
    let _lock = lock(host.home())?;
    let dir = managed_dir(host.home(), &package.id)?;
    let previous = current(host, &package.id);
    let builtin = builtin_version(&package.id).is_some();
    let mut receipt = Receipt {
        id: package.id.clone(),
        version: package.version.clone(),
        previous_version: previous.as_ref().map(|p| p.version.clone()),
        action: "installed",
        builtin,
    };
    let flat = dir.join(".codex-plugin/plugin.json").is_file();
    if flat && !previous.as_ref().is_some_and(|p| p.root == dir) {
        return Err(CONFLICT);
    }
    let mut revision = builtin;
    if let Some(old) = previous.as_deref() {
        let order = compare_versions(&package.version, &old.version);
        if old.source == PluginSource::Shared {
            if !old.root.starts_with(&dir) || old.root.is_symlink() {
                return Err(CONFLICT);
            }
            if order.is_lt() && (!builtin || is_override(old)) {
                return Err(InstallError("downgrade"));
            }
            if package.version == old.version
                && old
                    .digest_with_contents(|_, _| {})
                    .is_ok_and(|d| d == digest)
            {
                receipt.action = "unchanged";
                return Ok(receipt);
            }
            revision |= order.is_eq() && !flat;
        }
        receipt.action = if order.is_gt() {
            "upgraded"
        } else {
            "replaced"
        };
    }
    // A flat, manually copied package takes precedence over version
    // subdirectories. Stage the complete replacement outside discovery and
    // retain the old tree (including any user files) for recovery.
    if flat {
        let staged = Scratch::new(host.home())?;
        let root = staged.0.join("versions");
        private_dir(&root)?;
        publish_version(&root, package, revision, builtin)?;
        replace_tree(host.home(), &dir, &package.id, &root)?;
    } else {
        publish_version(&dir, package, revision, builtin)?;
    }
    Ok(receipt)
}

fn publish_version(
    dir: &Path,
    package: &PluginPackage,
    revision: bool,
    builtin: bool,
) -> Result<()> {
    let previous_revision = web_revision(dir).map_err(|_| CONFLICT)?;
    if revision {
        let revisions = dir.join(WEB_REVISIONS);
        directory(&revisions)?;
        let kind = if builtin { "override" } else { "revision" };
        let name = format!("{kind}-{}", Uuid::new_v4().simple());
        let published = revisions.join(&name);
        fs::rename(&package.root, &published).map_err(|_| INTERNAL)?;
        if crate::model_routing::write_private_atomic(&revisions.join("active"), name.as_bytes())
            .is_err()
        {
            let _ = fs::remove_dir_all(published);
            return Err(INTERNAL);
        }
    } else {
        // New versions retain the existing CLI/Xedit directory convention.
        let target = dir.join(&package.version);
        if target.try_exists().map_err(|_| INTERNAL)? || target.is_symlink() {
            return Err(CONFLICT);
        }
        fs::rename(&package.root, target).map_err(|_| INTERNAL)?;
    }
    // Only discard an old managed revision after the new one is visible.
    if let Some((path, _)) = previous_revision
        && (revision || fs::remove_file(dir.join(WEB_REVISIONS).join("active")).is_ok())
    {
        let _ = fs::remove_dir_all(path);
    }
    Ok(())
}

pub(super) fn remove(host: &PluginHost, id: &str) -> Result<bool> {
    let _lock = lock(host.home())?;
    let package = current(host, id).ok_or(InstallError("not_found"))?;
    if package.source != PluginSource::Shared {
        return Err(CONFLICT);
    }
    let dir = managed_dir(host.home(), &package.id)?;
    if !package.root.starts_with(&dir) {
        return Err(CONFLICT);
    }
    if let Some(version) = builtin_version(id) {
        if !is_override(&package) {
            return Err(CONFLICT);
        }
        restore_builtin(host.home(), &dir, id, version)?;
        return Ok(true);
    }
    fs::remove_dir_all(dir).map_err(|_| INTERNAL)?;
    Ok(false)
}

/// Restore the embedded bytes, even if an older CLI installation already
/// occupied the same version name. Keep user preferences and plugin data.
fn restore_builtin(home: &Path, dir: &Path, id: &str, version: &str) -> Result<()> {
    let scratch = Scratch::new(home)?;
    let root = scratch.0.join("restore");
    let bundled = root.join(version);
    match id {
        crate::favorites_plugin::ID => crate::favorites_plugin::write_package(&bundled),
        crate::video_studio_plugin::ID => crate::video_studio_plugin::write_package(&bundled),
        _ => crate::builtin_plugins::write_package(
            crate::builtin_plugins::PACKAGES
                .iter()
                .find(|p| p.id == id)
                .ok_or(CONFLICT)?,
            &bundled,
        ),
    }
    .map_err(|_| INTERNAL)?;
    let original = load_package(&bundled, PluginSource::Shared).map_err(|_| INTERNAL)?;
    if original.id != id || original.version != version {
        return Err(INTERNAL);
    }
    let digest = original
        .digest_with_contents(|_, _| {})
        .map_err(|_| INTERNAL)?;
    let on_disk = dir.join(version);
    if !on_disk.is_symlink()
        && load_package(&on_disk, PluginSource::Shared)
            .and_then(|p| p.digest())
            .is_ok_and(|d| d == digest)
        && !fs::read_dir(dir)
            .map_err(|_| INTERNAL)?
            .flatten()
            .any(|entry| {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                !name.starts_with('.')
                    && name != version
                    && !compare_versions(&name, version).is_lt()
                    && entry.path().join(".codex-plugin/plugin.json").is_file()
            })
    {
        // Usual case: unpublish the selector, leaving all regular versions.
        let revisions = dir.join(WEB_REVISIONS);
        fs::rename(revisions, scratch.0.join("removed")).map_err(|_| INTERNAL)?;
        return Ok(());
    }

    // A missing or locally replaced bundle cannot safely be selected by
    // version. Keep the previous tree outside discovery for manual recovery.
    replace_tree(home, dir, id, &root)
}

fn replace_tree(home: &Path, dir: &Path, id: &str, root: &Path) -> Result<()> {
    let backup = home.join(format!(".plugin-backup-{id}-{}", Uuid::new_v4().simple()));
    fs::rename(dir, &backup).map_err(|_| INTERNAL)?;
    if fs::rename(root, dir).is_err() {
        let _ = fs::rename(backup, dir);
        return Err(INTERNAL);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use willdeep_core::plugin::test_support::scratch_home;

    fn fixture(home: &Path, id: &str, version: &str, contents: &str) -> PluginPackage {
        let src = home.join(Uuid::new_v4().simple().to_string());
        fs::create_dir_all(src.join(".codex-plugin")).unwrap();
        fs::write(
            src.join(".codex-plugin/plugin.json"),
            serde_json::to_vec(&serde_json::json!({"name":id,"version":version})).unwrap(),
        )
        .unwrap();
        fs::write(src.join("payload"), contents).unwrap();
        load_package(&src, PluginSource::Shared).unwrap()
    }

    #[tokio::test]
    async fn user_override_survives_restarts_and_restores_original_bytes_and_settings() {
        let home = Scratch(scratch_home("override"));
        let home = &home.0;
        let id = crate::favorites_plugin::ID;
        crate::favorites_plugin::ensure_installed(home)
            .await
            .unwrap();
        let host = PluginHost::discover(home).unwrap();
        let bundled = host.package(id).unwrap();
        let digest = bundled.digest().unwrap();
        host.approve(id, 1).await.unwrap();
        host.set_enabled(id, true).await.unwrap().unwrap();
        host.set_show_in_rail(id, Some(false)).await.unwrap();

        // A locally built fork may start below the version shipped in the app.
        let installed = publish(&host, &fixture(home, id, "0.1.0", "override")).unwrap();
        assert!(installed.builtin);
        assert_eq!(installed.action, "replaced");
        host.refresh_after_package_change(id).await;
        assert!(host.approval_gap(id).await.unwrap().is_some());
        assert!(host.approved_package(id).is_err());
        assert_eq!(bundled.digest().unwrap(), digest);
        host.approve(id, 2).await.unwrap();
        crate::favorites_plugin::ensure_installed(home)
            .await
            .unwrap();
        let restarted = PluginHost::discover(home).unwrap();
        let active = restarted.approved_package(id).unwrap();
        assert!(is_override(&active));
        assert_eq!(active.version, "0.1.0");
        assert_eq!(active.read_resource("payload", 128).unwrap(), b"override");

        assert_eq!(
            publish(&restarted, &fixture(home, id, "0.1.0", "changed"))
                .unwrap()
                .action,
            "replaced"
        );
        restarted.refresh_after_package_change(id).await;
        assert!(restarted.approved_package(id).is_err());
        let same = publish(&restarted, &fixture(home, id, "0.1.0", "changed")).unwrap();
        assert_eq!(same.action, "unchanged");
        assert_eq!(
            publish(&restarted, &fixture(home, id, "0.2.0", "next"))
                .unwrap()
                .action,
            "upgraded"
        );
        assert!(remove(&restarted, id).unwrap());
        restarted.refresh_after_package_change(id).await;
        let restored = restarted.package(id).unwrap();
        assert!(!is_override(&restored));
        assert_eq!(restored.digest().unwrap(), digest);
        assert!(restarted.is_enabled(id).await);
        assert!(restarted.approval_gap(id).await.unwrap().is_some());
        assert_eq!(
            restarted
                .registry_snapshot()
                .unwrap()
                .state(id)
                .unwrap()
                .show_in_rail,
            Some(false)
        );
    }

    #[tokio::test]
    async fn token_stats_seed_does_not_reapprove_or_displace_a_same_version_override() {
        let home = Scratch(scratch_home("stats-override"));
        let home = &home.0;
        let id = "willdeep-token-stats";
        crate::builtin_plugins::ensure_web_packages_installed(home);
        let host = PluginHost::discover(home).unwrap();
        let bundled = host.approved_package(id).unwrap();
        publish(&host, &fixture(home, id, &bundled.version, "custom")).unwrap();
        crate::builtin_plugins::ensure_web_packages_installed(home);
        let restarted = PluginHost::discover(home).unwrap();
        assert!(restarted.approved_package(id).is_err());
        restarted.approve(id, 42).await.unwrap();
        crate::builtin_plugins::ensure_web_packages_installed(home);
        let approved = PluginHost::discover(home)
            .unwrap()
            .approved_package(id)
            .unwrap();
        assert!(is_override(&approved));
        assert_ne!(approved.digest().unwrap(), bundled.digest().unwrap());
    }

    #[test]
    fn newer_cli_install_takes_over_after_a_normal_same_version_rebuild() {
        let home = Scratch(scratch_home("cli-after-web"));
        let home = &home.0;
        let host = PluginHost::discover(home).unwrap();
        let id = "ordinary";
        publish(&host, &fixture(home, id, "1.0.0", "initial")).unwrap();
        publish(&host, &fixture(home, id, "1.0.0", "rebuilt")).unwrap();
        let next = fixture(home, id, "2.0.0", "cli");
        crate::plugin_cmd::install_one(home, &next.root).unwrap();
        assert_eq!(current(&host, id).unwrap().version, "2.0.0");
        assert_eq!(
            publish(&host, &fixture(home, id, "3.0.0", "web"))
                .unwrap()
                .action,
            "upgraded"
        );
        assert_eq!(current(&host, id).unwrap().version, "3.0.0");
        assert!(
            web_revision(&PluginHost::shared_root(home).join(id))
                .unwrap()
                .is_none()
        );
        assert!(!remove(&host, id).unwrap());
        assert!(current(&host, id).is_none());
    }

    #[test]
    fn flat_packages_upgrade_without_overwriting_unmanaged_files() {
        let home = Scratch(scratch_home("flat-upgrade"));
        let home = &home.0;
        let dir = PluginHost::shared_root(home);
        fs::create_dir_all(&dir).unwrap();
        let id = "ordinary";
        let old = fixture(home, id, "1.0.0", "manual");
        fs::rename(old.root, dir.join(id)).unwrap();
        let host = PluginHost::discover(home).unwrap();
        let new = fixture(home, id, "2.0.0", "updated");
        assert_eq!(publish(&host, &new).unwrap().action, "upgraded");
        assert_eq!(current(&host, id).unwrap().version, "2.0.0");
        assert!(!remove(&host, id).unwrap());
        let backup = fs::read_dir(home)
            .unwrap()
            .flatten()
            .find(|item| {
                item.file_name()
                    .to_string_lossy()
                    .starts_with(".plugin-backup-ordinary-")
            })
            .unwrap();
        assert_eq!(fs::read(backup.path().join("payload")).unwrap(), b"manual");
    }

    #[cfg(unix)]
    #[test]
    fn installer_rejects_directory_aliases_and_untrusted_revision_selectors() {
        let home = Scratch(scratch_home("override-paths"));
        let home = &home.0;
        let host = PluginHost::discover(home).unwrap();
        let base = PluginHost::shared_root(home);
        let outside = home.join("outside");
        fs::create_dir_all(&outside).unwrap();
        fs::create_dir_all(&base).unwrap();
        std::os::unix::fs::symlink(&outside, base.join("linked")).unwrap();
        assert!(publish(&host, &fixture(home, "linked", "1.0.0", "bad")).is_err());
        assert!(fs::read_dir(&outside).unwrap().next().is_none());
        publish(&host, &fixture(home, "my-plugin", "1.0.0", "good")).unwrap();
        assert!(publish(&host, &fixture(home, "My-Plugin", "2.0.0", "bad")).is_err());
        let dir = base.join("my-plugin").join(WEB_REVISIONS);
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("active"), "override-../../outside").unwrap();
        assert!(web_revision(&base.join("my-plugin")).is_err());
        assert!(current(&host, "my-plugin").is_none());
    }
}
