use std::io::{Cursor, Write};
use std::path::PathBuf;
use std::sync::Arc;

use axum::extract::DefaultBodyLimit;
use reqwest::{Client, RequestBuilder, StatusCode, header};
use serde_json::{Value, json};
use willdeep_core::plugin::{PluginHost, test_support::scratch_home};
use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

use crate::plugin_web::{PluginWebState, router};

const ID: &str = "zip-fixture";
const ZIP: &str = "/api/plugins/install/zip";
const GITHUB: &str = "/api/plugins/install/github";
const REVIEW: &str = "/api/plugins?review=true";
const MIB: usize = 1024 * 1024;

fn package(version: &str, payload: &[u8]) -> Vec<u8> {
    named_package(ID, version, payload)
}

fn named_package(id: &str, version: &str, payload: &[u8]) -> Vec<u8> {
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    zip.start_file("fixture-main/.codex-plugin/plugin.json", options)
        .unwrap();
    write!(zip, "{}", json!({"name":id, "version":version})).unwrap();
    zip.start_file("fixture-main/ui/data.txt", options).unwrap();
    zip.write_all(payload).unwrap();
    zip.finish().unwrap().into_inner()
}

struct Api {
    temp: PathBuf,
    server: tokio::task::JoinHandle<()>,
    client: Client,
    origin: String,
}

impl Drop for Api {
    fn drop(&mut self) {
        self.server.abort();
        let _ = std::fs::remove_dir_all(&self.temp);
    }
}

impl Api {
    async fn start(local_management: bool) -> Self {
        let temp = scratch_home("zip-http");
        let home = temp.join("home");
        std::fs::create_dir(&home).unwrap();
        // A non-polling host makes the checks for immediate catalog refresh deterministic.
        let mut state = PluginWebState::new(
            Arc::new(PluginHost::discover(&home).unwrap()),
            home.join("config.toml"),
            home,
            Arc::new(std::sync::RwLock::new(Vec::new())),
        );
        state.local_management = local_management;
        let app = router(Arc::new(state)).layer(DefaultBodyLimit::max(MIB));
        let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = Client::builder().no_proxy().build().unwrap();
        Self {
            temp,
            server,
            client,
            origin,
        }
    }

    fn post(&self, path: &str) -> RequestBuilder {
        self.client
            .post(format!("{}{path}", self.origin))
            .header(header::ORIGIN, &self.origin)
    }

    fn zip(&self, bytes: Vec<u8>) -> RequestBuilder {
        self.post(ZIP)
            .header(header::CONTENT_TYPE, "application/zip")
            .body(bytes)
    }

    async fn list(&self, path: &str) -> Value {
        response(
            self.client.get(format!("{}{path}", self.origin)),
            StatusCode::OK,
        )
        .await
    }

    async fn review(&self) -> Value {
        let list = self.list(REVIEW).await;
        assert_eq!(list["plugins"].as_array().unwrap().len(), 1);
        let plugin = &list["plugins"][0];
        assert_eq!(plugin["id"], ID);
        assert!(plugin["digest"].is_string());
        plugin.clone()
    }

    fn approve(&self, review: &Value) -> RequestBuilder {
        self.post(&format!("/api/plugins/{ID}/approve"))
            .json(&json!({
                "version": review["version"], "source": review["source"], "digest": review["digest"]
            }))
    }

    async fn enable(&self) -> Value {
        response(
            self.post(&format!("/api/plugins/{ID}/enabled"))
                .json(&json!({"enabled": true})),
            StatusCode::OK,
        )
        .await
    }

    async fn asset(&self, expected: StatusCode) -> String {
        let res = self
            .client
            .get(format!("{}/plugin-host/{ID}/ui/data.txt", self.origin))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), expected);
        res.text().await.unwrap()
    }
}

async fn response(request: RequestBuilder, expected: StatusCode) -> Value {
    let res = request.send().await.unwrap();
    let status = res.status();
    let text = res.text().await.unwrap();
    assert_eq!(status, expected, "{text}");
    serde_json::from_str(&text).unwrap()
}

#[tokio::test]
async fn zip_install_upgrade_and_replacement_refresh_the_host_and_invalidate_old_approval() {
    let api = Api::start(true).await;
    assert_eq!(api.list(REVIEW).await["install_available"], true);
    let first_zip = package("1.0.0", b"first");
    let installed = response(api.zip(first_zip.clone()), StatusCode::OK).await;
    assert_eq!(
        installed,
        json!({
            "id": ID, "version": "1.0.0", "previous_version": null, "action": "installed", "builtin": false
        })
    );
    let initial = api.review().await;
    assert_eq!(initial["enabled"], false);
    assert_eq!(initial["approval_gap"]["reason"], "never-approved");
    assert_eq!(api.enable().await["enabled"], false);
    api.asset(StatusCode::CONFLICT).await;
    response(api.approve(&initial), StatusCode::OK).await;
    assert_eq!(api.enable().await["enabled"], true);
    assert_eq!(api.asset(StatusCode::OK).await, "first");

    let same = response(api.zip(first_zip.clone()), StatusCode::OK).await;
    assert_eq!(same["action"], "unchanged");
    assert_eq!(api.asset(StatusCode::OK).await, "first");

    let upgrade = response(api.zip(package("2.0.0", b"second")), StatusCode::OK).await;
    assert_eq!(upgrade["action"], "upgraded");
    assert_eq!(upgrade["previous_version"], "1.0.0");
    assert_eq!(
        api.list("/api/plugins").await["plugins"][0]["version"],
        "2.0.0"
    );
    let second = api.review().await;
    assert_eq!(second["enabled"], true);
    assert_eq!(second["approval_gap"]["reason"], "version-changed");
    api.asset(StatusCode::CONFLICT).await;
    response(api.approve(&initial), StatusCode::CONFLICT).await;
    response(api.approve(&second), StatusCode::OK).await;
    assert_eq!(api.asset(StatusCode::OK).await, "second");

    let lower = response(api.zip(first_zip), StatusCode::CONFLICT).await;
    assert_eq!(lower["code"], "downgrade");
    assert_eq!(api.asset(StatusCode::OK).await, "second");

    let replace = response(api.zip(package("2.0.0", b"edited")), StatusCode::OK).await;
    assert_eq!(replace["action"], "replaced");
    let edited = api.review().await;
    assert_ne!(edited["digest"], second["digest"]);
    assert_eq!(edited["approval_gap"]["reason"], "digest-changed");
    api.asset(StatusCode::CONFLICT).await;
    response(api.approve(&second), StatusCode::CONFLICT).await;
    response(api.approve(&edited), StatusCode::OK).await;
    assert_eq!(api.asset(StatusCode::OK).await, "edited");
}

#[tokio::test]
async fn zip_upload_has_its_own_limit_and_github_json_remains_bounded() {
    let api = Api::start(true).await;
    let zip = package("1.0.0", &vec![b'x'; MIB]);
    assert!(zip.len() > MIB);
    response(api.zip(zip), StatusCode::OK).await;
    assert_eq!(api.review().await["version"], "1.0.0");
    let body = json!({"url": "x".repeat(8193)});
    response(api.post(GITHUB).json(&body), StatusCode::PAYLOAD_TOO_LARGE).await;
}

#[tokio::test]
async fn bad_packages_and_cross_origin_requests_leave_approved_plugin_untouched() {
    let api = Api::start(true).await;
    response(api.zip(package("1.0.0", b"keep")), StatusCode::OK).await;
    response(api.approve(&api.review().await), StatusCode::OK).await;
    assert_eq!(api.enable().await["enabled"], true);
    let before = api.review().await;
    for zip in [b"not a ZIP".to_vec(), package("invalid", b"bad manifest")] {
        response(api.zip(zip), StatusCode::BAD_REQUEST).await;
    }
    let github = api
        .post(GITHUB)
        .json(&json!({"url": "https://example.invalid/owner/repo"}));
    assert_eq!(
        response(github, StatusCode::BAD_REQUEST).await["code"],
        "invalid_url"
    );
    let valid_zip = package("2.0.0", b"changed");
    response(
        api.post(ZIP)
            .header(header::CONTENT_TYPE, "text/plain")
            .body(valid_zip.clone()),
        StatusCode::BAD_REQUEST,
    )
    .await;
    for origin in [None, Some("null"), Some("https://example.invalid")] {
        let mut request = api
            .client
            .post(format!("{}{ZIP}", api.origin))
            .header(header::CONTENT_TYPE, "application/zip")
            .body(valid_zip.clone());
        if let Some(value) = origin {
            request = request.header(header::ORIGIN, value);
        }
        response(request, StatusCode::FORBIDDEN).await;
    }
    response(
        api.zip(valid_zip).header("sec-fetch-site", "cross-site"),
        StatusCode::FORBIDDEN,
    )
    .await;
    assert_eq!(api.review().await, before);
    assert_eq!(api.asset(StatusCode::OK).await, "keep");
}

#[tokio::test]
async fn remote_listener_does_not_offer_or_allow_installation_even_with_loopback_headers() {
    let api = Api::start(false).await;
    assert_eq!(api.list(REVIEW).await["install_available"], false);
    response(api.zip(package("1.0.0", b"blocked")), StatusCode::FORBIDDEN).await;
    response(
        api.post(GITHUB).json(&json!({"url": "invalid"})),
        StatusCode::FORBIDDEN,
    )
    .await;
    assert_eq!(api.list(REVIEW).await["plugins"], json!([]));
}

#[tokio::test]
async fn restore_is_local_only_and_reinstates_the_embedded_package() {
    let api = Api::start(true).await;
    let id = crate::favorites_plugin::ID;
    let version = crate::favorites_plugin::VERSION;
    let home = api.temp.join("home");
    crate::favorites_plugin::ensure_installed(&home)
        .await
        .unwrap();
    let before = api.list(REVIEW).await;
    let original = &before["plugins"][0];
    assert_eq!(original["builtin"], true);
    assert_eq!(original["overrides_builtin"], false);
    let receipt = response(
        api.zip(named_package(id, version, b"replacement")),
        StatusCode::OK,
    )
    .await;
    assert_eq!(receipt["action"], "replaced");
    assert_eq!(receipt["builtin"], true);
    let active = api.list(REVIEW).await;
    let custom = &active["plugins"][0];
    assert_eq!(custom["overrides_builtin"], true);
    assert_ne!(custom["digest"], original["digest"]);
    let delete = || {
        api.client
            .delete(format!("{}/api/plugins/{id}", api.origin))
    };
    response(
        delete().header(header::ORIGIN, "null"),
        StatusCode::FORBIDDEN,
    )
    .await;
    assert_eq!(api.list(REVIEW).await, active);
    let restored = response(delete().header(header::ORIGIN, &api.origin), StatusCode::OK).await;
    assert_eq!(restored["restored"], true);
    assert_eq!(api.list(REVIEW).await, before);
    response(
        delete().header(header::ORIGIN, &api.origin),
        StatusCode::CONFLICT,
    )
    .await;
    assert_eq!(api.list(REVIEW).await, before);
}

#[tokio::test]
async fn incompatible_or_unbuilt_updates_are_rejected_before_publication() {
    let api = Api::start(true).await;
    response(api.zip(package("1.0.0", b"good")), StatusCode::OK).await;
    let before = api.review().await;
    for (manifest, code) in [
        (json!({"schemaVersion":2,"contributes":{}}), "incompatible"),
        (
            json!({"schemaVersion":1,"contributes":{"pages":[{"id":"main","runtime":"localWeb","entryPath":"dist/index.html"}]}}),
            "invalid_package",
        ),
    ] {
        let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
        let options = SimpleFileOptions::default();
        zip.start_file(".codex-plugin/plugin.json", options)
            .unwrap();
        write!(zip, "{}", json!({"name":ID,"version":"2.0.0"})).unwrap();
        zip.start_file(".willdeep-plugin/plugin.json", options)
            .unwrap();
        write!(zip, "{manifest}").unwrap();
        let result = response(
            api.zip(zip.finish().unwrap().into_inner()),
            StatusCode::BAD_REQUEST,
        )
        .await;
        assert_eq!(result["code"], code);
        assert_eq!(api.review().await, before);
    }
}

#[tokio::test]
async fn video_studio_with_the_macos_minimum_version_can_be_overridden_and_restored() {
    fn pack(root: &std::path::Path, dir: &std::path::Path, zip: &mut ZipWriter<Cursor<Vec<u8>>>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                pack(root, &path, zip);
            } else {
                let name = path
                    .strip_prefix(root)
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .replace('\\', "/");
                zip.start_file(format!("studio-main/{name}"), SimpleFileOptions::default())
                    .unwrap();
                zip.write_all(&std::fs::read(path).unwrap()).unwrap();
            }
        }
    }
    let api = Api::start(true).await;
    let home = api.temp.join("home");
    crate::video_studio_plugin::ensure_installed(&home)
        .await
        .unwrap();
    let id = crate::video_studio_plugin::ID;
    let before = api.list(REVIEW).await;
    let src = api.temp.join("studio-fork");
    crate::video_studio_plugin::write_package(&src).unwrap();
    std::fs::write(src.join("custom.txt"), "local build").unwrap();
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    pack(&src, &src, &mut zip);
    let receipt = response(api.zip(zip.finish().unwrap().into_inner()), StatusCode::OK).await;
    assert_eq!(receipt["action"], "replaced");
    assert_eq!(
        api.list(REVIEW).await["plugins"][0]["overrides_builtin"],
        true
    );
    response(
        api.client
            .delete(format!("{}/api/plugins/{id}", api.origin))
            .header(header::ORIGIN, &api.origin),
        StatusCode::OK,
    )
    .await;
    assert_eq!(api.list(REVIEW).await, before);
}
