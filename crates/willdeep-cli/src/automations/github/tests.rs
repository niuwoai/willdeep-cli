use super::*;

#[cfg(unix)]
#[test]
fn tool_resolution_ignores_workspace_and_preserves_explicit_priority() {
    let dirs = [".", "tools", "/bin", "/usr/bin"].map(std::path::PathBuf::from);
    assert_eq!(
        executable("sh", dirs.into_iter()).as_deref(),
        Some(Path::new("/bin/sh"))
    );
    assert!(executable("gh", [std::path::PathBuf::from(".")].into_iter()).is_none());
    assert_eq!(
        resolve_in_path("missing-github-tool", std::ffi::OsStr::new(""))
            .unwrap_err()
            .to_string(),
        GIT_MISSING
    );
}

#[cfg(target_os = "macos")]
#[test]
fn finder_path_can_launch_installed_homebrew_gh() {
    let expected = ["/opt/homebrew/bin/gh", "/usr/local/bin/gh"]
        .into_iter()
        .map(Path::new)
        .find(|p| p.is_file());
    let Some(expected) = expected else { return };
    let path = std::ffi::OsStr::new("/usr/bin:/bin:/usr/sbin:/sbin");
    let program = resolve_in_path("gh", path).unwrap();
    assert_eq!(program, expected);
    let output = std::process::Command::new(program)
        .env("PATH", path)
        .arg("--version")
        .output()
        .unwrap();
    assert!(output.status.success() && output.stdout.starts_with(b"gh version"));
}

#[tokio::test]
async fn retries_are_bounded_and_stop_on_definitive_errors() {
    for (responses, expected, count) in [
        (vec![Ok(None), Ok(Some(42))], "42", 2),
        (vec![Ok(None), Ok(None), Ok(None)], READ_INTERRUPTED, 3),
        (vec![Err(anyhow::anyhow!(GH_FAILED))], GH_FAILED, 1),
    ] {
        let mut calls = 0;
        let mut responses = responses.into_iter();
        let result = retry_reads(
            || {
                calls += 1;
                std::future::ready(responses.next().unwrap())
            },
            &[Duration::ZERO; 2],
        )
        .await;
        assert_eq!(calls, count);
        assert_eq!(
            result.map_or_else(|e| e.to_string(), |v| v.to_string()),
            expected
        );
    }
}

#[tokio::test]
async fn remote_choices_are_names_only_and_binding_stays_explicit() -> Result<()> {
    let dir = std::env::temp_dir().join(format!("wd-remotes-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&dir)?;
    git(&dir, &["init", "-q"]).await?;
    assert_eq!(
        bind(&dir, "", "").await.unwrap_err().to_string(),
        "No Git remote configured"
    );
    for name in ["origin", "upstream"] {
        git(
            &dir,
            &[
                "remote",
                "add",
                name,
                "https://example.invalid/team/repo.git",
            ],
        )
        .await?;
    }
    assert_eq!(remote_names(&dir).await?, ["origin", "upstream"]);
    assert_eq!(
        bind(&dir, "", "").await.unwrap_err().to_string(),
        "Select a unique GitHub remote explicitly"
    );
    std::fs::remove_dir_all(dir)?;
    Ok(())
}

#[test]
fn transport_retry_is_limited_to_read_operations() {
    let read = ["api", "--hostname", "github.com", "--method", "GET", "user"];
    let post = [
        "api",
        "--hostname",
        "github.com",
        "--method",
        "POST",
        "graphql",
        "--input",
        "-",
    ];
    assert!(transport_failure(&read, None, b"Get: EOF"));
    assert!(transport_failure(
        &read,
        None,
        b"net/http: TLS handshake timeout"
    ));
    assert!(!transport_failure(
        &read,
        None,
        b"Bad credentials (HTTP 401)"
    ));
    assert!(!transport_failure(&read, None, b"HTTP 403: EOF"));
    assert!(transport_failure(
        &post,
        Some(br#"{"query":"query($x:Int){viewer{login}}"}"#),
        b"Post: EOF"
    ));
    assert!(!transport_failure(
        &post,
        Some(br#"{"query":"mutation($x:Int){}"}"#),
        b"Post: EOF"
    ));
    let mut write = post;
    write[5] = "repos/test/app/pulls";
    assert!(!transport_failure(&write, None, b"Post: EOF"));
}

pub(super) fn binding() -> Binding {
    Binding {
        host: "github.com".into(),
        repo: "test/app".into(),
        repo_id: 43,
        login: "user".into(),
        remote: "origin".into(),
        branch: "develop".into(),
        default_branch: "develop".into(),
        base_sha: "b".repeat(40),
    }
}

#[test]
fn repository_identity_is_canonical_and_host_bound() {
    for remote in [
        "git@github.com:test/app.git",
        "ssh://git@github.com/test/app",
        "https://github.com/test/app/",
    ] {
        assert_eq!(
            remote_slug(remote, None).unwrap(),
            ("github.com".into(), "test/app".into())
        );
    }
    for remote in [
        "git@other.test:test/app",
        "https://secret@github.com/test/app.git",
        "https://github.com/test/../app",
        "file:///test/app",
        "ssh://git@github.com/a/b?c",
        "https://github.com/o/r#branch",
        "git@github.com:a/b\nhttps://github.com/o/r",
    ] {
        assert!(remote_slug(remote, None).is_err());
    }
    assert!(remote_slug("git@other.test:test/app", Some("other.test")).is_ok());
}

#[test]
fn refs_and_source_paths_cannot_select_another_object() {
    assert!(valid_branch("feature/api"));
    for branch in [
        "--all",
        "x..y",
        "/",
        "x/../y",
        "topic/other#foo",
        "main?per_page=1",
        "@{1}",
        "x.lock",
    ] {
        assert!(!valid_branch(branch));
    }
    assert!(readable_path("crates/lib.rs"));
    for path in [
        "",
        ".git/HEAD",
        "config/.env",
        "credentials.json",
        "certs/client.PEM",
        "../state",
        "sub/../../file",
        "/etc/passwd",
        "file?ref=HEAD",
        "a:HEAD",
    ] {
        assert!(!readable_path(path));
    }
    let paths=paths_from_git(b"100644 blob abc\tmain.rs\x00100755 blob def\tscripts/test\x00120000 blob 123\tlink\x00160000 commit 456\tsubmodule\x00").unwrap();
    assert_eq!(paths, vec!["main.rs", "scripts/test"]);
}

#[tokio::test]
async fn replay_reads_the_original_commit_even_with_a_new_head_and_dirty_checkout() {
    let dir = std::env::temp_dir().join(format!("wd-replay-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&dir).unwrap();
    let run = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .current_dir(&dir)
            .env_remove("GIT_DIR")
            .env_remove("GIT_INDEX_FILE")
            .env_remove("GIT_WORK_TREE")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", dir.join("empty-config"))
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "fixture Git operation failed: {args:?}"
        );
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    };
    run(&["init", "-q"]);
    let file = dir.join("lib.rs");
    std::fs::write(&file, "original").unwrap();
    run(&["add", "lib.rs"]);
    run(&["commit", "-qm", "base"]);
    let mut b = binding();
    b.base_sha = run(&["rev-parse", "HEAD"]);
    std::fs::write(&file, "fixed").unwrap();
    std::fs::write(dir.join("answer.rs"), "later").unwrap();
    run(&["add", "lib.rs", "answer.rs"]);
    run(&["commit", "-qm", "newer"]);
    run(&["replace", &b.base_sha, "HEAD"]);
    std::fs::write(&file, "uncommitted").unwrap();
    let before = run(&["status", "--porcelain"]);
    assert_eq!(tree(&dir, &b).await.unwrap(), ["lib.rs"]);
    assert_eq!(source(&dir, &b, "lib.rs").await.unwrap(), "original");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "uncommitted");
    assert_eq!(run(&["status", "--porcelain"]), before);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn list_skips_pull_requests_and_fails_on_partial_rows() {
    let rows = json!([{"number":1,"pull_request":{}},{"number":2}]);
    assert_eq!(issue_numbers(&rows).unwrap(), vec![2]);
    assert!(issue_numbers(&json!([{"title":"no number"}])).is_err());
}

fn item() -> Value {
    json!({"number":8,"id":"I_8","title":"Crash","body":"Steps","state":"OPEN","updatedAt":"t1","url":"https://github.com/test/app/issues/8",
      "labels":{"pageInfo":{"hasNextPage":false},"nodes":[{"name":"bug"}]},
      "closedByPullRequestsReferences":{"pageInfo":{"hasNextPage":false},"nodes":[]},
      "comments":{"totalCount":1,"nodes":[{"id":"c1","body":"expected"}]}})
}

#[test]
fn own_pr_does_not_revoke_approval_but_others_block_delivery() {
    let mut data = item();
    let b = binding();
    let start = parse_issue(&b, 8, &data).unwrap();
    assert!(!start.blocked);
    data["closedByPullRequestsReferences"]["nodes"] =
        json!([{"number":99,"repository":{"databaseId":43}}]);
    data["updatedAt"] = json!("t2");
    let linked = parse_issue(&b, 8, &data).unwrap();
    assert_eq!(linked.fingerprint, start.fingerprint);
    assert!(linked.blocked);
    assert!(!linked.blocked_except(Some(99)));
    assert!(linked.blocked_except(Some(100)));
    data["closedByPullRequestsReferences"]["nodes"][0]["repository"]["databaseId"] = json!(44);
    assert!(parse_issue(&b, 8, &data).unwrap().blocked_except(Some(99)));
}

#[test]
fn invalid_or_edited_items_fail_closed() {
    let mut data = item();
    let b = binding();
    let fingerprint = parse_issue(&b, 8, &data).unwrap().fingerprint;
    data["comments"]["nodes"][0]["body"] = json!("new requirement");
    assert_ne!(parse_issue(&b, 8, &data).unwrap().fingerprint, fingerprint);
    data["labels"]["nodes"][0]["name"] = json!("CLAUDE");
    assert!(parse_issue(&b, 8, &data).unwrap().blocked);
    data["labels"]["nodes"] = json!([]);
    data["state"] = json!("CLOSED");
    assert!(parse_issue(&b, 8, &data).unwrap().blocked);
    data["labels"]["pageInfo"]["hasNextPage"] = json!(true);
    assert!(parse_issue(&b, 8, &data).is_err());
}
