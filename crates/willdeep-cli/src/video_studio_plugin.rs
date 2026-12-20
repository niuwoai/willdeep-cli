//! Bundled video studio. Installation never grants plugin permissions.
use std::path::Path;

use anyhow::{Context, Result};
use rust_embed::RustEmbed;
use willdeep_core::plugin::{PluginHost, installed_versions};

pub(crate) const ID: &str = "willdeep-video-studio";
pub(crate) const VERSION: &str = "0.63.0-rc1";

#[derive(RustEmbed)]
#[folder = "assets/willdeep-video-studio"]
struct VideoStudioAssets;

pub(crate) async fn ensure_installed(home: &Path) -> Result<()> {
    if installed_versions(&PluginHost::shared_root(home), ID)
        .iter()
        .any(|version| version == VERSION)
    {
        return Ok(());
    }
    let staging = std::env::temp_dir().join(format!("video-studio-{}", uuid::Uuid::new_v4()));
    let result = async {
        write_package(&staging)?;
        crate::plugin_cmd::install_one(home, &staging)?;
        Ok(())
    }
    .await;
    if let Err(error) = std::fs::remove_dir_all(&staging) {
        eprintln!("warning: video_studio_staging_cleanup_failed error={error}");
    }
    result
}

pub(crate) fn write_package(directory: &Path) -> Result<()> {
    for name in VideoStudioAssets::iter() {
        let path = directory.join(name.as_ref());
        std::fs::create_dir_all(path.parent().context("video studio asset has no parent")?)?;
        let asset = VideoStudioAssets::get(&name).context("missing bundled video studio asset")?;
        std::fs::write(path, asset.data)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn bundled_studio_installs_without_approval_and_preserves_existing_package() {
        let home = std::env::temp_dir().join(format!("video-studio-test-{}", uuid::Uuid::new_v4()));
        ensure_installed(&home).await.unwrap();
        let host = PluginHost::discover(&home).unwrap();
        let package = host.package(ID).unwrap();
        assert_eq!(package.version, VERSION);
        assert!(package.root.join("ui/dist/index.html").is_file());
        assert!(package.root.join("server/video_studio.rb").is_file());
        assert!(
            package
                .root
                .join("server/lib/production_service.rb")
                .is_file()
        );
        assert!(
            package
                .root
                .join("server/lib/production_remote.rb")
                .is_file()
        );
        for module in [
            "sqlite_db",
            "video_store",
            "background_job_store",
            "studio_service",
            "studio_generation",
            "studio_assets",
            "studio_planner",
            "studio_planner_imagery",
            "studio_branding",
            "studio_lipsync",
            "studio_stock",
            "studio_stock_http",
            "studio_stock_nasa",
            "studio_stock_providers",
            "studio_understanding",
            "studio_renderer",
            "studio_score",
            "studio_foley",
            "studio_foley_synth",
            "episode_effects",
            "studio_arrangement",
            "studio_music_cues",
            "episode_score",
            "studio_fill",
            "studio_direction",
            "studio_casting",
            "studio_project",
            "studio_exchange",
            "studio_review_checkpoint",
            "studio_mix",
            "studio_coverage",
        ] {
            assert!(
                package
                    .root
                    .join(format!("server/lib/{module}.rb"))
                    .is_file()
            );
        }
        let manifest = package.manifest.as_ref().unwrap();
        for command in [
            "video.prune",
            "production.start",
            "studio.list",
            "studio.upload",
            "studio.remove",
            "studio.analyze",
            "studio.search",
            "studio.preview",
            "studio.download",
            "studio.lipsync",
            "studio.plan",
            "studio.generate",
            "studio.score",
            "studio.foley",
            "studio.fill",
            "studio.recipe",
            "studio.restore",
            "studio.resume",
            "studio.review",
            "studio.publish",
            "production.publish",
            "studio.save",
            "studio.cancel",
            "studio.render",
            "studio.status",
        ] {
            assert!(manifest.command(command).is_some(), "missing {command}");
        }
        for key in [
            "visionApiKey",
            "audioUnderstandingApiKey",
            "pexelsApiKey",
            "pixabayApiKey",
            "lipsyncApiKey",
        ] {
            assert!(
                manifest.settings.iter().any(|setting| {
                    setting.id == key
                        && setting.setting_type == willdeep_core::plugin::SettingType::Secret
                }),
                "missing secret {key}"
            );
        }
        assert!(!host.is_enabled(ID).await);
        assert!(host.approval_gap(ID).await.unwrap().is_some());
        assert!(
            crate::plugin_production::routing_guidance(&home, true)
                .await
                .is_none()
        );
        host.approve(ID, 1).await.unwrap();
        host.set_enabled(ID, true).await.unwrap().unwrap();
        let guidance = crate::plugin_production::routing_guidance(&home, true)
            .await
            .unwrap();
        assert!(guidance.contains("studio.plan"));
        assert!(guidance.contains("studio.foley") && guidance.contains("offsetMs"));
        assert!(guidance.contains("studio.score") && guidance.contains("musicCue"));
        assert!(guidance.contains("production.start"));
        assert!(
            crate::plugin_production::routing_guidance(&home, false)
                .await
                .is_none()
        );
        let marker = package.root.join("preserved.txt");
        std::fs::write(&marker, "existing package").unwrap();
        ensure_installed(&home).await.unwrap();
        assert!(marker.is_file());
        std::fs::remove_dir_all(home).unwrap();
    }
}
