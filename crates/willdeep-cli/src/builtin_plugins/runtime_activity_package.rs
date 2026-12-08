use std::path::Path;

use anyhow::{Context, Result};
use rust_embed::RustEmbed;
use serde_json::{Value, json};
use willdeep_core::plugin::package::PluginPackage;

use super::BuiltinPackage;

pub(crate) const PACKAGE: BuiltinPackage = BuiltinPackage {
    id: "willdeep-runtime-activity",
    short: "runtime-activity",
    server: None,
    version: env!("CARGO_PKG_VERSION"),
    display_name: "Runtime Activity",
    description: "Review Runtime activity and find conversations that need attention.",
    permissions: &["runtime.activity.read", "runtime.activity.control"],
    timeout_seconds: 0,
};

#[derive(RustEmbed)]
#[folder = "assets/willdeep-runtime-activity/ui"]
struct ActivityAssets;

pub(crate) fn has_bundled_page(package: &PluginPackage) -> bool {
    let Some(manifest) = &package.manifest else {
        return false;
    };
    let [page] = manifest.pages.as_slice() else {
        return false;
    };
    page.id == "runtime-activity.main"
        && page.entry_path.as_deref() == Some("ui/index.html")
        && ActivityAssets::iter().all(|name| {
            ActivityAssets::get(&name).is_some_and(|asset| {
                package
                    .read_resource(&format!("ui/{name}"), asset.data.len() as u64)
                    .is_ok_and(|installed| installed == asset.data.as_ref())
            })
        })
}

pub(super) fn contributions() -> Value {
    json!({
        "destinations": [{
            "id": "runtime-activity", "titleKey": "destination.activity", "icon": "sf:waveform.path.ecg",
            "mainPage": "runtime-activity.main", "defaultPinned": true
        }],
        "pages": [{"id": "runtime-activity.main", "runtime": "localWeb", "entryPath": "ui/index.html"}],
        "commands": [{"id": "runtime-activity.open", "titleKey": "command.open", "handler": {
            "type": "navigate", "destination": "runtime-activity"
        }}],
        "menus": {"commandPalette": ["runtime-activity.open"]}
    })
}

pub(super) fn locales() -> [(&'static str, Value); 2] {
    [
        (
            "en",
            json!({"destination.activity": "Runtime Activity", "command.open": "Open Runtime Activity"}),
        ),
        (
            "zh-Hans",
            json!({"destination.activity": "Runtime 活动", "command.open": "打开 Runtime 活动"}),
        ),
    ]
}

pub(super) fn write_assets(directory: &Path) -> Result<()> {
    ActivityAssets::get("index.html").context("missing bundled Runtime activity page")?;
    let ui = directory.join("ui");
    std::fs::create_dir_all(&ui)?;
    for name in ActivityAssets::iter() {
        let path = ui.join(name.as_ref());
        let asset = ActivityAssets::get(&name).context("missing bundled Runtime activity asset")?;
        std::fs::write(&path, asset.data)
            .with_context(|| format!("write Runtime activity asset {}", path.display()))?;
    }
    Ok(())
}
