use std::path::Path;

use anyhow::{Context, Result, bail};
use rust_embed::RustEmbed;
use serde_json::{Value, json};
use willdeep_core::plugin::{
    PluginHost, PluginRegistry, PluginSource, installed_versions, load_package,
};

use super::BuiltinPackage;

pub(super) const PACKAGE: BuiltinPackage = BuiltinPackage {
    id: "willdeep-token-stats",
    short: "token-stats",
    server: Some("token_stats"),
    version: "0.8.0-rc2",
    display_name: "用量统计",
    description: "查看本机 Token 活动、上下文压缩、子代理执行和单日明细。",
    permissions: &["process.execute"],
    timeout_seconds: 30,
};

#[derive(RustEmbed)]
#[folder = "assets/willdeep-token-stats/ui"]
struct StatsAssets;

pub(super) fn contributions() -> Value {
    json!({
        "destinations": [{
            "id": "token-stats", "titleKey": "destination.stats", "icon": "sf:chart.bar.xaxis",
            "mainPage": "token-stats.main", "defaultPinned": true
        }],
        "pages": [{"id": "token-stats.main", "runtime": "localWeb", "entryPath": "ui/index.html"}],
        "commands": [
            {"id": "token-stats.open", "titleKey": "command.open", "handler": {
                "type": "navigate", "destination": "token-stats"
            }},
            {"id": "token-stats.query", "titleKey": "command.query", "handler": {
                "type": "mcpTool", "server": PACKAGE.server, "tool": "query"
            }}
        ],
        "menus": {"commandPalette": ["token-stats.open"]}
    })
}

pub(super) fn locales() -> Value {
    json!({
        "destination.stats": "用量统计",
        "command.open": "打开用量统计",
        "command.query": "查询用量统计"
    })
}

pub(super) fn write_assets(directory: &Path) -> Result<()> {
    let _entry = StatsAssets::get("index.html").context("missing bundled token stats page")?;
    for name in StatsAssets::iter() {
        let path = directory.join("ui").join(name.as_ref());
        std::fs::create_dir_all(path.parent().context("token stats asset has no parent")?)?;
        let asset = StatsAssets::get(&name).context("missing bundled token stats asset")?;
        std::fs::write(&path, asset.data)
            .with_context(|| format!("write token stats asset {}", path.display()))?;
    }
    Ok(())
}

pub(super) fn ensure_installed(home: &Path) -> Result<()> {
    let shared = PluginHost::shared_root(home);
    let installed = installed_versions(&shared, PACKAGE.id)
        .iter()
        .any(|version| version == PACKAGE.version);
    let staging =
        std::env::temp_dir().join(format!("willdeep-token-stats-{}", uuid::Uuid::new_v4()));
    let result = (|| {
        super::write_package(&PACKAGE, &staging)?;
        if !installed {
            crate::plugin_cmd::install_one(home, &staging)?;
        }
        // Never replace an explicit override's approval with the bundled one.
        if willdeep_core::plugin::package::web_revision(&shared.join(PACKAGE.id))?.is_some() {
            return Ok(());
        }
        let package = load_package(
            &shared.join(PACKAGE.id).join(PACKAGE.version),
            PluginSource::Shared,
        )?;
        let mut registry = PluginRegistry::load(&PluginRegistry::default_path(home))?;
        if let Some(state) = registry.state(PACKAGE.id) {
            // Explicit disable/hide choices survive installation and upgrades.
            if !state.enabled {
                return Ok(());
            }
            if registry.approval_gap(&package)?.is_none() {
                return Ok(());
            }
            if !state.approval.as_ref().is_some_and(|approval| {
                PACKAGE.permissions.iter().all(|permission| {
                    approval
                        .permissions
                        .iter()
                        .any(|approved| approved.as_str() == *permission)
                })
            }) {
                return Ok(());
            }
        }
        // Default-enable only the exact bundled bytes, never an arbitrary package
        // that happens to use the same id. Normal third-party approvals are unchanged.
        let bundled = load_package(&staging, PluginSource::Shared)?;
        if package.digest_with_contents(|_, _| {})? != bundled.digest_with_contents(|_, _| {})? {
            bail!("installed token statistics package differs from the bundled package");
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_secs();
        registry.approve(&bundled, now)?;
        registry
            .set_enabled(&package, true)?
            .map_err(|gap| anyhow::anyhow!("enable bundled token statistics: {}", gap.as_str()))?;
        Ok(())
    })();
    if let Err(error) = std::fs::remove_dir_all(&staging)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        eprintln!("warning: token_stats_staging_cleanup_failed error={error}");
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enabled_bundled_upgrade_keeps_the_hidden_rail_preference() {
        let root = std::env::temp_dir().join(format!("stats-upgrade-{}", uuid::Uuid::new_v4()));
        let source = root.join("old-package");
        let old = BuiltinPackage {
            version: "0.8.0-rc1",
            ..PACKAGE
        };
        super::super::write_package(&old, &source).unwrap();
        crate::plugin_cmd::install_one(&root, &source).unwrap();
        let package = load_package(
            &PluginHost::shared_root(&root)
                .join(PACKAGE.id)
                .join(old.version),
            PluginSource::Shared,
        )
        .unwrap();
        let path = PluginRegistry::default_path(&root);
        let mut registry = PluginRegistry::load(&path).unwrap();
        registry.approve(&package, 1).unwrap();
        registry.set_enabled(&package, true).unwrap().unwrap();
        registry.set_show_in_rail(PACKAGE.id, Some(false)).unwrap();
        ensure_installed(&root).unwrap();
        let registry = PluginRegistry::load(&path).unwrap();
        let state = registry.state(PACKAGE.id).unwrap();
        assert!(state.enabled);
        assert_eq!(state.show_in_rail, Some(false));
        assert_eq!(state.approval.as_ref().unwrap().version, PACKAGE.version);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_modified_installed_package_is_not_default_approved() {
        let root = std::env::temp_dir().join(format!("stats-modified-{}", uuid::Uuid::new_v4()));
        let source = root.join("source");
        super::super::write_package(&PACKAGE, &source).unwrap();
        crate::plugin_cmd::install_one(&root, &source).unwrap();
        let installed = PluginHost::shared_root(&root)
            .join(PACKAGE.id)
            .join(PACKAGE.version);
        std::fs::write(installed.join("ui/stats.js"), "modified fixture").unwrap();
        assert!(ensure_installed(&root).is_err());
        assert!(
            PluginRegistry::load(&PluginRegistry::default_path(&root))
                .unwrap()
                .state(PACKAGE.id)
                .is_none()
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn bundled_stats_are_enabled_and_pinned_without_overwriting_user_choices() {
        let root = std::env::temp_dir().join(format!("stats-defaults-{}", uuid::Uuid::new_v4()));
        ensure_installed(&root).unwrap();
        let path = PluginRegistry::default_path(&root);
        let mut registry = PluginRegistry::load(&path).unwrap();
        assert!(registry.is_enabled(PACKAGE.id));
        assert!(
            contributions()["destinations"][0]["defaultPinned"]
                .as_bool()
                .unwrap()
        );
        let package = load_package(
            &PluginHost::shared_root(&root)
                .join(PACKAGE.id)
                .join(PACKAGE.version),
            PluginSource::Shared,
        )
        .unwrap();
        assert!(registry.approval_gap(&package).unwrap().is_none());
        registry.set_show_in_rail(PACKAGE.id, Some(false)).unwrap();
        ensure_installed(&root).unwrap();
        assert_eq!(
            PluginRegistry::load(&path)
                .unwrap()
                .state(PACKAGE.id)
                .unwrap()
                .show_in_rail,
            Some(false)
        );
        registry.set_enabled(&package, false).unwrap().unwrap();
        ensure_installed(&root).unwrap();
        assert!(!PluginRegistry::load(&path).unwrap().is_enabled(PACKAGE.id));
        std::fs::remove_dir_all(root).unwrap();
    }
}
