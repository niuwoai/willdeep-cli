use super::*;

#[test]
fn repository_links_use_the_default_head_or_the_requested_ref() {
    for (source, reference) in [
        ("example/studio-plugin", "HEAD"),
        ("github.com/example/studio-plugin/", "HEAD"),
        (
            "https://github.com/example/studio-plugin/archive/refs/tags/v2.0%2B123.zip",
            "refs/tags/v2.0%2B123",
        ),
        ("https://github.com/example/studio-plugin.git/", "HEAD"),
        (
            "https://github.com/example/studio-plugin/tree/feature/zip",
            "feature/zip",
        ),
        (
            "https://github.com/example/studio-plugin/archive/main.zip",
            "main",
        ),
        (
            "https://github.com/example/studio-plugin/archive/refs/heads/test.zip",
            "refs/heads/test",
        ),
        (
            "https://github.com/example/studio-plugin/archive/refs/tags/v2.0.zip",
            "refs/tags/v2.0",
        ),
        (
            "https://codeload.github.com/example/studio-plugin/zip/abc123",
            "abc123",
        ),
    ] {
        assert_eq!(
            source_url(source).unwrap().as_str(),
            format!("https://codeload.github.com/example/studio-plugin/zip/{reference}")
        );
    }
}

#[test]
fn rejects_untrusted_routes_and_user_supplied_credentials() {
    for source in [
        "",
        "file:///example/plugin",
        "http://github.com/example/plugin",
        "https://github.com:3000/example/plugin",
        "https://evil.github.com/example/plugin",
        "https://github.com.fake.invalid/example/plugin",
        "https://example:fake@github.com/example/plugin",
        "https://github.com@example.invalid/example/plugin",
        "https://github.com/example/plugin?token=fake",
        "https://github.com/example/plugin/archive/main.zip#fake",
        "https://github.com/example/plugin/../../org/archive/main.zip",
        "https://github.com/example/plugin/tree/%2E%2e/main",
        "https://github.com/example/plugin/tree/%2fmain",
        "https://github.com/example/plugin/archive/..zip",
        "https://github.com/example/plugin/archive/%252e%252e.zip",
        "https://github.com/example/plugin/releases/download/v1/plugin.tar",
        "https://github.com/example/plugin/issues/1",
        "https://github.com/example/plugin/tree/",
        "https://codeload.github.com/example/plugin/tar.gz/main",
        "https://release-assets.githubusercontent.com/github-production-release-asset/1/abc",
    ] {
        assert!(!valid_url(source), "{source}");
        assert!(!format!("{:#}", source_url(source).unwrap_err()).contains("fake"));
    }
}

#[test]
fn latest_release_is_pinned_to_its_repository_and_asset() {
    let latest =
        source_url("https://github.com/example/plugin/releases/latest/download/package.zip")
            .unwrap();
    let stable =
        source_url("https://github.com/example/plugin/releases/download/v1/package.zip").unwrap();
    assert_eq!(release_redirect(&latest, stable.as_str()).unwrap(), stable);
    assert_eq!(release_redirect(&latest, stable.path()).unwrap(), stable);
    for path in [
        "/other/plugin/releases/download/v1/package.zip",
        "/example/other/releases/download/v1/package.zip",
        "/example/plugin/releases/download/v1/different.zip",
        "/example/plugin/releases/download/v1/package.zip?token=fake",
        "https://github.com/example/plugin/archive/main.zip",
        "//other.invalid/example/plugin/releases/download/v1/package.zip",
    ] {
        assert!(release_redirect(&latest, path).is_err(), "{path}");
    }
}

#[test]
fn only_signed_release_asset_paths_are_accepted_and_queries_stay_private() {
    let stable =
        source_url("https://github.com/example/plugin/releases/download/v1/package.zip").unwrap();
    let cdn = "https://release-assets.githubusercontent.com/github-production-release-asset/42/9a-1b?sig=fake%2Fsignature";
    let asset = release_redirect(&stable, cdn).unwrap();
    assert_eq!(asset.as_str(), cdn);
    assert!(release_redirect(&asset, cdn).is_err());
    assert!(release_redirect(&source_url("example/plugin").unwrap(), cdn).is_err());
    for location in [
        "http://release-assets.githubusercontent.com/github-production-release-asset/42/foo?sig=fake",
        "https://objects.githubusercontent.com/arbitrary/file.zip?sig=fake",
        "https://evil.invalid/github-production-release-asset/42/foo?sig=fake",
        "https://release-assets.githubusercontent.com/github-production-release-asset/42/../file.zip?sig=fake",
        "https://release-assets.githubusercontent.com@example.invalid/github-production-release-asset/42/foo?sig=fake",
    ] {
        let error = release_redirect(&stable, location).unwrap_err();
        assert!(!format!("{error:#}").contains("fake"));
    }
}

#[tokio::test]
async fn response_limit_applies_before_and_during_streaming() {
    let known: Response = http::Response::new("12345").into();
    assert_eq!(read_zip(known, 4).await.unwrap_err().to_string(), TOO_LARGE);

    let streamed = || -> Response {
        let chunks = [Ok::<_, std::io::Error>("12"), Ok("345")];
        http::Response::new(reqwest::Body::wrap_stream(futures_util::stream::iter(
            chunks,
        )))
        .into()
    };
    assert_eq!(
        read_zip(streamed(), 4).await.unwrap_err().to_string(),
        TOO_LARGE
    );
    assert_eq!(read_zip(streamed(), 5).await.unwrap(), b"12345");
}
