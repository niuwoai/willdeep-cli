//! Real Desktop HTTP acceptance against a private Runtime and a loopback-only relay target.
//! Run explicitly: cargo test -p willdeep --test desktop_mobile_pairing -- --ignored
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use reqwest::{Client, StatusCode, header};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};

const CLI: &str = env!("CARGO_BIN_EXE_willdeep");
const STARTUP_TIMEOUT: Duration = Duration::from_secs(30);

struct DesktopFixture {
    home: PathBuf,
    child: Child,
}

impl Drop for DesktopFixture {
    fn drop(&mut self) {
        let _ = self.child.start_kill();
        // The daemon outlives Desktop by design. Stop only this fixture's Runtime
        // before removing its home; never touch the user's regular installation.
        let stopped = std::process::Command::new(CLI)
            .args(["daemon", "stop"])
            .env("WILLDEEP_HOME", &self.home)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        if stopped.is_ok_and(|status| status.success()) {
            let _ = std::fs::remove_dir_all(&self.home);
        }
    }
}

#[tokio::test]
#[ignore = "starts a real isolated Runtime; run explicitly after building embedded web assets"]
async fn desktop_mobile_pairing_status_enable_qr_disable() {
    let home =
        std::env::temp_dir().join(format!("willdeep-desktop-mobile-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&home).unwrap();
    std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::write(home.join("config.toml"), "").unwrap();
    let credentials = home.join("mobile-relay.toml");
    std::fs::write(
        &credentials,
        format!(
            "relay_base_url = \"http://127.0.0.1:9\"\nroom = \"{}\"\ntoken = \"{}\"\n",
            uuid::Uuid::new_v4(),
            uuid::Uuid::new_v4()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&credentials, std::fs::Permissions::from_mode(0o600)).unwrap();

    let mut child = Command::new(CLI)
        .arg("desktop-serve")
        .env("WILLDEEP_HOME", &home)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let stdout = child.stdout.take().unwrap();
    let mut fixture = DesktopFixture { home, child };
    let mut reader = BufReader::new(stdout);
    let mut launch = String::new();
    let bytes = tokio::time::timeout(STARTUP_TIMEOUT, reader.read_line(&mut launch))
        .await
        .expect("Desktop did not start within its deadline")
        .expect("Desktop launch frame could not be read");
    assert!(bytes > 0, "Desktop exited without a launch frame");
    // Never print the one-use bootstrap URL, the cookie or the pairing matrix.
    let launch: serde_json::Value = serde_json::from_str(&launch).unwrap();
    let bootstrap = launch["willdeep_desktop_url"].as_str().unwrap();
    let url = reqwest::Url::parse(bootstrap).unwrap();
    assert_eq!(url.host_str(), Some("127.0.0.1"));
    let origin = format!("http://127.0.0.1:{}", url.port().unwrap());
    let client = Client::builder().no_proxy().build().unwrap();

    let unauthorized = client
        .get(format!("{origin}/api/desktop/mobile"))
        .send()
        .await
        .unwrap();
    assert_eq!(unauthorized.status(), StatusCode::UNAUTHORIZED);
    let response = client.get(bootstrap).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let cookie = response
        .headers()
        .get(header::SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap();
    let cookie = cookie.split(';').next().unwrap().to_owned();
    assert_eq!(
        client.get(bootstrap).send().await.unwrap().status(),
        StatusCode::NOT_FOUND,
        "bootstrap URL must be one-use"
    );

    let request = |path: &str| format!("{origin}{path}");
    let page = client
        .get(request("/?desktop=1"))
        .header(header::COOKIE, &cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(page.status(), StatusCode::OK);
    assert!(
        page.headers()[header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .starts_with("text/html")
    );
    let foreign = client
        .post(request("/api/desktop/mobile/enable"))
        .header(header::COOKIE, &cookie)
        .header(header::ORIGIN, "https://untrusted.invalid")
        .send()
        .await
        .unwrap();
    assert_eq!(foreign.status(), StatusCode::FORBIDDEN);
    let status = client
        .get(request("/api/desktop/mobile"))
        .header(header::COOKIE, &cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(status.status(), StatusCode::OK);
    assert_eq!(
        status.json::<serde_json::Value>().await.unwrap()["enabled"],
        false
    );

    let enabled = client
        .post(request("/api/desktop/mobile/enable"))
        .header(header::COOKIE, &cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(enabled.status(), StatusCode::OK);
    assert_eq!(enabled.headers()[header::CACHE_CONTROL], "no-store");
    let pairing: serde_json::Value = enabled.json().await.unwrap();
    assert_eq!(pairing["status"]["enabled"], true);
    assert!(pairing.get("pairing_url").is_none());
    assert!(pairing.get("token").is_none());
    let width = pairing["width"].as_u64().unwrap() as usize;
    let modules = pairing["modules"].as_array().unwrap();
    assert!(width > 0 && modules.len() == width * width);
    assert!(modules.iter().any(|module| module == true));
    assert!(modules.iter().any(|module| module == false));

    let disabled = client
        .post(request("/api/desktop/mobile/disable"))
        .header(header::COOKIE, &cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(disabled.status(), StatusCode::NO_CONTENT);
    let status: serde_json::Value = client
        .get(request("/api/desktop/mobile"))
        .header(header::COOKIE, &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(status["enabled"], false);
    assert_eq!(status["connected"], false);

    fixture
        .child
        .stdin
        .take()
        .unwrap()
        .shutdown()
        .await
        .unwrap();
    assert!(
        tokio::time::timeout(STARTUP_TIMEOUT, fixture.child.wait())
            .await
            .unwrap()
            .unwrap()
            .success()
    );
}
