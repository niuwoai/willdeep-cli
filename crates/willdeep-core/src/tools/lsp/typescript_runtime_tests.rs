use super::*;
use crate::tools::lsp::tests::Fixture;

#[tokio::test(flavor = "current_thread")]
async fn blocking_preparation_timeout_keeps_permit_and_cleans_abandoned_runtime() {
    use std::time::Duration;
    let fixture = Fixture::new();
    fixture.write("workspace/tsconfig.json", "{}");
    let graph = crate::tools::lsp::typescript_config::inspect(&fixture.root.join("workspace"))
        .await
        .unwrap();
    let trusted = trusted(&fixture);
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let mut work = Box::pin(run_blocking(move || {
        let owned = RestrictedRuntime::build(&trusted, &graph)?;
        started_tx
            .send(owned.directory.clone())
            .map_err(|_| "test startup receiver closed".to_owned())?;
        release_rx
            .recv_timeout(Duration::from_secs(5))
            .map_err(|e| format!("test blocking operation was not released: {e}"))?;
        Ok(owned)
    }));
    let directory = tokio::select! {
        started = started_rx => started.unwrap(),
        result = &mut work => panic!("blocking operation finished before release: {}", result.err().unwrap_or_default()),
        _ = tokio::time::sleep(Duration::from_secs(5)) => panic!("blocking operation did not start"),
    };
    assert!(directory.exists());
    // On the sole Tokio thread, the timeout must remain responsive while the
    // worker is blocked. Dropping this future also abandons its owned result.
    assert!(
        tokio::time::timeout(Duration::from_millis(30), work)
            .await
            .is_err()
    );
    let mut follow = Box::pin(run_blocking(|| Ok(())));
    assert!(
        tokio::time::timeout(Duration::from_millis(30), follow.as_mut())
            .await
            .is_err(),
        "timed-out work released its blocking slot too early"
    );
    assert!(
        directory.exists(),
        "unfinished construction was cleaned too early"
    );
    release_tx.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(5), follow)
        .await
        .unwrap()
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while directory.exists() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("abandoned RestrictedRuntime output was not cleaned");
}

#[test]
fn manifest_version_cannot_trigger_a_runtime_selection_downgrade() {
    for version in ["5.3.3", "5.7.0-dev.20261118", "6.0.0+build.1"] {
        assert!(supported_version(version), "rejected {version}");
    }
    for version in [
        "",
        "invalid",
        "4.9.5",
        "5.3",
        "+5.3.3",
        "05.3.3",
        "5.3.3-",
        "5.3.3-01",
        "5.3.3+",
        "5.3.3+build+again",
        "5.3.3-rc?bad",
    ] {
        assert!(!supported_version(version), "accepted {version}");
    }
}

fn trusted(fixture: &Fixture) -> TrustedTypeScript {
    fixture.write("installed/lib/typescript.js", "// trusted compiler");
    fixture.write("installed/lib/tsserver.js", "// trusted server");
    fixture.write("installed/package.json", r#"{"version":"5.3.3"}"#);
    TrustedTypeScript::resolve(
        &fixture.root.join("installed/lib"),
        &fixture.root.join("workspace"),
    )
    .unwrap()
}

#[tokio::test]
async fn private_entry_pins_runtime_and_is_owned_until_guard_drop() {
    let fixture = Fixture::new();
    fixture.write("workspace/tsconfig.json", "{}");
    let graph = crate::tools::lsp::typescript_config::inspect(&fixture.root.join("workspace"))
        .await
        .unwrap();
    let trusted = trusted(&fixture);
    let owned = RestrictedRuntime::build(&trusted, &graph).unwrap();
    assert!(!owned.directory.starts_with(&graph.root));
    let directory = owned.directory.clone();
    let entry = std::fs::read_to_string(owned.entry()).unwrap();
    assert!(entry.contains(&serde_json::to_string(&trusted.runtime).unwrap()));
    assert!(entry.contains("require('./host.cjs').start(ts, manifest)"));
    assert!(entry.contains("TS_ETW_MODULE_PATH"));
    assert!(entry.contains(&serde_json::to_string(&owned.violation()).unwrap()));
    assert_eq!(owned.violation().parent().unwrap(), owned.state_directory());
    let package: serde_json::Value =
        serde_json::from_slice(&std::fs::read(directory.join("package.json")).unwrap()).unwrap();
    assert_eq!(package["version"], "5.3.3");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&directory).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            std::fs::metadata(owned.state_directory())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        assert_eq!(
            std::fs::metadata(owned.entry())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }
    assert!(owned.verify_boundary().is_ok());
    std::fs::write(owned.violation(), "TypeScript host boundary: escape").unwrap();
    assert!(
        owned
            .verify_boundary()
            .unwrap_err()
            .contains("query result discarded")
    );
    drop(owned);
    assert!(!directory.exists());
}

#[tokio::test]
async fn host_state_grant_preserves_original_policy_network_and_exact_roots() {
    use crate::sandbox::NetworkPolicy;
    let fixture = Fixture::new();
    fixture.write("workspace/tsconfig.json", "{}");
    fixture.write("workspace/narrow/source.ts", "export {};");
    fixture.write("external-grant/keep", "preserve");
    let graph = crate::tools::lsp::typescript_config::inspect(&fixture.root.join("workspace"))
        .await
        .unwrap();
    let owned = RestrictedRuntime::build(&trusted(&fixture), &graph).unwrap();
    let state = owned.state_directory();
    assert_eq!(state.canonicalize().unwrap(), state);
    for policy in [
        SandboxPolicy::WorkspaceWrite,
        SandboxPolicy::ReadOnly,
        SandboxPolicy::Off,
    ] {
        for network in [NetworkPolicy::Allow, NetworkPolicy::Deny] {
            let original = SandboxSpec::new(
                policy,
                [
                    graph.root.join("narrow"),
                    fixture.root.join("external-grant"),
                ],
            )
            .with_network(network);
            let before = serde_json::to_value(&original).unwrap();
            let scoped = owned.sandbox_for_host(&original).unwrap();
            assert_eq!(serde_json::to_value(&original).unwrap(), before);
            assert_eq!(scoped.policy, original.policy);
            assert_eq!(scoped.network, original.network);
            let mut expected = original.writable_roots.clone();
            if policy == SandboxPolicy::WorkspaceWrite {
                expected.push(state.clone());
            }
            assert_eq!(scoped.writable_roots, expected);
            // The added root can never cover the workspace, executable host,
            // package manifest or temporary parent. Existing narrow grants stay narrow.
            for protected in [
                &graph.root,
                &owned.directory,
                &owned.entry(),
                &owned.directory.join("lib/host.cjs"),
                &owned.directory.join("package.json"),
                &std::env::temp_dir().canonicalize().unwrap(),
            ] {
                assert!(
                    !scoped
                        .writable_roots
                        .iter()
                        .any(|root| protected.starts_with(root)),
                    "grant widened to {}",
                    protected.display()
                );
            }
            assert_eq!(
                owned.sandbox_for_host(&scoped).unwrap().writable_roots,
                scoped.writable_roots
            );
        }
    }
}

#[tokio::test]
#[ignore = "requires an available OS sandbox and an absolute trusted WILLDEEP_TEST_NODE; run explicitly"]
async fn real_os_fence_scopes_host_state_marker_without_widening_original_policy() {
    let fixture = Fixture::new();
    fixture.write("workspace/tsconfig.json", "{}");
    fixture.write("external/keep", "preserve external content");
    let graph = crate::tools::lsp::typescript_config::inspect(&fixture.root.join("workspace"))
        .await
        .unwrap();
    let requested_node = PathBuf::from(std::env::var_os("WILLDEEP_TEST_NODE").expect(
        "set WILLDEEP_TEST_NODE to an absolute trusted Node executable outside the fixture",
    ));
    assert!(
        requested_node.is_absolute(),
        "trusted Node path must be absolute"
    );
    let node = requested_node
        .canonicalize()
        .expect("resolve trusted Node executable");
    assert!(
        node.is_file() && !node.starts_with(&fixture.root),
        "Node must be a trusted file outside the test fixture"
    );
    assert!(
        crate::sandbox::available(),
        "real OS sandbox is unavailable; regression was not run"
    );
    let owned = RestrictedRuntime::build(&trusted(&fixture), &graph).unwrap();
    let original = SandboxSpec::new(SandboxPolicy::WorkspaceWrite, [graph.root.clone()])
        .with_network(crate::sandbox::NetworkPolicy::Deny);
    let before = serde_json::to_value(&original).unwrap();
    let scoped = owned.sandbox_for_host(&original).unwrap();
    assert_eq!(scoped.network, crate::sandbox::NetworkPolicy::Deny);
    assert!(!scoped.allows_network());
    let driver = fixture.root.join("driver/check.cjs");
    let protected = [
        owned.entry(),
        owned.directory.join("lib/host.cjs"),
        owned.directory.join("package.json"),
        driver.clone(),
        fixture.root.join("external/keep"),
    ];
    let settings = json!({
        "host":owned.directory.join("lib/host.cjs"),
        "manifest":{"root":graph.root,"library":fixture.root.join("installed/lib"),"files":[],"violation":owned.violation()},
        "protected":protected,
    });
    fixture.write("driver/check.cjs", &format!(r#"'use strict';
const fs = require('node:fs');
const assert = require('node:assert/strict');
const settings = {};
const denied = error => ['EACCES','EPERM','EROFS'].includes(error.code);
const marker = settings.manifest.violation;
const mode = process.argv[2];
for (const file of settings.protected) {{
    assert.throws(() => fs.writeFileSync(file, 'must never be written'), denied, `unexpected writable file: ${{file}}`);
}}
if (mode === 'baseline') {{
    assert.throws(() => fs.writeFileSync(marker, 'ungranted marker'), denied);
    assert.equal(fs.existsSync(marker), false);
}} else {{
    assert.equal(mode, 'scoped');
    const boundary = require(settings.host).createHost({{sys:{{useCaseSensitiveFileNames:true}}}}, settings.manifest);
    assert.throws(() => boundary.reject('OS fence regression'), /TypeScript host boundary: OS fence regression/);
    assert.equal(fs.readFileSync(marker, 'utf8'), 'TypeScript host boundary: OS fence regression');
}}
process.stdout.write(JSON.stringify({{mode, marker:fs.existsSync(marker), protectedDenied:settings.protected.length}}));
"#, serde_json::to_string(&settings).unwrap()));
    let contents: Vec<_> = protected
        .iter()
        .map(|file| std::fs::read(file).unwrap())
        .collect();
    for (mode, sandbox) in [("baseline", &original), ("scoped", &scoped)] {
        #[cfg(windows)]
        let command = format!(
            "& '{}' '{}' '{mode}'",
            node.to_string_lossy().replace('\'', "''"),
            driver.to_string_lossy().replace('\'', "''")
        );
        #[cfg(not(windows))]
        let command = format!(
            "exec '{}' '{}' '{mode}'",
            node.to_string_lossy().replace('\'', "'\\''"),
            driver.to_string_lossy().replace('\'', "'\\''")
        );
        let mut child =
            crate::execution::shell(&command, sandbox).expect("construct real OS sandbox");
        child
            .current_dir(&graph.root)
            .kill_on_drop(true)
            .env_remove("NODE_OPTIONS")
            .env_remove("NODE_PATH");
        let output = tokio::time::timeout(std::time::Duration::from_secs(10), child.output())
            .await
            .expect("OS fence probe timed out")
            .expect("start real OS sandbox");
        assert!(
            output.status.success(),
            "{mode} OS fence probe failed: status={} stderr={}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
        let result: serde_json::Value =
            serde_json::from_slice(&output.stdout).expect("Node OS fence probe JSON");
        assert_eq!(result["mode"], mode);
        assert_eq!(result["marker"], mode == "scoped");
        assert_eq!(result["protectedDenied"], protected.len());
        if mode == "baseline" {
            assert!(owned.verify_boundary().is_ok());
        }
    }
    for (file, expected) in protected.iter().zip(contents) {
        assert_eq!(
            std::fs::read(file).unwrap(),
            expected,
            "protected file changed: {}",
            file.display()
        );
    }
    assert_eq!(serde_json::to_value(&original).unwrap(), before);
    let error = owned.verify_boundary().unwrap_err();
    assert!(
        error.contains("OS fence regression") && error.contains("query result discarded"),
        "{error}"
    );
}

#[tokio::test]
async fn same_size_same_mtime_runtime_change_fails_before_generating_a_host() {
    let fixture = Fixture::new();
    fixture.write("workspace/tsconfig.json", "{}");
    let graph = crate::tools::lsp::typescript_config::inspect(&fixture.root.join("workspace"))
        .await
        .unwrap();
    let trusted = trusted(&fixture);
    let before = std::fs::metadata(&trusted.runtime).unwrap();
    fixture.write("installed/lib/typescript.js", "// changed compiler");
    std::fs::File::options()
        .write(true)
        .open(&trusted.runtime)
        .unwrap()
        .set_times(std::fs::FileTimes::new().set_modified(before.modified().unwrap()))
        .unwrap();
    let after = std::fs::metadata(&trusted.runtime).unwrap();
    assert_eq!(before.len(), after.len());
    assert_eq!(before.modified().unwrap(), after.modified().unwrap());
    assert!(
        RestrictedRuntime::build(&trusted, &graph)
            .err()
            .unwrap()
            .contains("changed after selection")
    );
}

#[cfg(unix)]
#[test]
fn trusted_runtime_symlinks_cannot_select_workspace_code() {
    use std::os::unix::fs::symlink;
    let fixture = Fixture::new();
    fixture.write("workspace/typescript.js", "// workspace code");
    fixture.write("installed/lib/tsserver.js", "// trusted server");
    fixture.write("installed/package.json", r#"{"version":"5.3.3"}"#);
    symlink(
        fixture.root.join("workspace/typescript.js"),
        fixture.root.join("installed/lib/typescript.js"),
    )
    .unwrap();
    assert!(
        TrustedTypeScript::resolve(
            &fixture.root.join("installed/lib"),
            &fixture.root.join("workspace")
        )
        .is_err()
    );
}

#[tokio::test]
async fn cleanup_never_recursively_removes_unowned_contents() {
    let fixture = Fixture::new();
    fixture.write("workspace/tsconfig.json", "{}");
    let graph = crate::tools::lsp::typescript_config::inspect(&fixture.root.join("workspace"))
        .await
        .unwrap();
    let owned = RestrictedRuntime::build(&trusted(&fixture), &graph).unwrap();
    let directory = owned.directory.clone();
    let state = owned.state_directory();
    std::fs::write(directory.join("unowned"), "preserve").unwrap();
    std::fs::write(state.join("unowned"), "preserve state content").unwrap();
    std::fs::write(owned.violation(), "owned marker").unwrap();
    drop(owned);
    assert_eq!(
        std::fs::read_to_string(directory.join("unowned")).unwrap(),
        "preserve"
    );
    assert_eq!(
        std::fs::read_to_string(state.join("unowned")).unwrap(),
        "preserve state content"
    );
    assert!(!state.join("violation").exists());
    assert!(!directory.join("lib").exists());
    // The test owns these fixture files too; production Drop intentionally does not.
    std::fs::remove_file(directory.join("unowned")).unwrap();
    std::fs::remove_file(state.join("unowned")).unwrap();
    std::fs::remove_dir(state).unwrap();
    std::fs::remove_dir(directory).unwrap();
}
