//! Opt-in smoke coverage against a real, preinstalled language server.
//! This is intentionally ignored in the deterministic unit suite.
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{Value, json};
use willdeep_core::{ApprovalMode, ToolCall, ToolRegistry};

struct Workspace(PathBuf);

impl Workspace {
    fn new() -> Self {
        let root =
            std::env::temp_dir().join(format!("willdeep-lsp-smoke-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).expect("create private smoke workspace");
        Self(root)
    }

    fn write(&self, path: &str, text: &str) -> PathBuf {
        let path = self.0.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).expect("create smoke fixture directory");
        std::fs::write(&path, text).expect("write smoke fixture");
        path
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_dir_all(&self.0) {
            eprintln!(
                "remove private LSP smoke workspace {}: {error}",
                self.0.display()
            );
        }
    }
}

async fn query(registry: &ToolRegistry, arguments: Value) -> Value {
    let output = registry
        .execute(&ToolCall {
            id: uuid::Uuid::new_v4().to_string(),
            name: "lsp".into(),
            arguments: arguments.to_string(),
        })
        .await
        .expect("real TypeScript LSP query");
    serde_json::from_str(&output).expect("structured LSP result")
}

#[tokio::test]
#[ignore = "requires an explicitly selected run and a trusted external TypeScript language server"]
async fn real_typescript_definition_references_symbols_and_overlay_refresh() {
    smoke_typescript_project(true).await;
}

#[tokio::test]
#[ignore = "requires an explicitly selected run and a trusted external TypeScript language server"]
async fn real_typescript_inferred_project_cross_file_queries() {
    smoke_typescript_project(false).await;
}

#[tokio::test]
#[ignore = "requires an explicitly selected run and a trusted external TypeScript language server; never installs dependencies"]
async fn real_typescript_rename_preview_cross_file_string_key_and_utf16() {
    let workspace = Workspace::new();
    let library = "export const item = { oldKey: 1 };\nexport const unrelated = 'oldKey';\n";
    let caller = "import { item } from './library';\nconst emoji = '😀'; item['oldKey']; item.oldKey;\nexport const unrelated = 'oldKey';\n";
    std::fs::write(workspace.0.join("library.ts"), library).unwrap();
    std::fs::write(workspace.0.join("main.ts"), caller).unwrap();
    std::fs::write(workspace.0.join("tsconfig.json"),
        r#"{"compilerOptions":{"strict":true,"module":"commonjs","moduleResolution":"node"},"include":["*.ts"]}"#).unwrap();
    let registry = ToolRegistry::new(&workspace.0, ApprovalMode::FullAccess).unwrap();
    let preview = query(
        &registry,
        json!({
            "operation":"rename_preview","path":"library.ts","line":0,
            "character":library.find("oldKey").unwrap(),"new_name":"newKey","timeout_seconds":60,
        }),
    )
    .await;
    assert_eq!(preview["status"], "preview", "{preview}");
    assert_eq!(preview["file_count"], 2, "{preview}");
    assert_eq!(preview["files_touched"], json!([]));
    assert_eq!(
        std::fs::read_to_string(workspace.0.join("library.ts")).unwrap(),
        library
    );
    assert_eq!(
        std::fs::read_to_string(workspace.0.join("main.ts")).unwrap(),
        caller
    );
    let result = registry
        .execute(&ToolCall {
            id: "typescript-rename-apply".into(),
            name: "file_changes".into(),
            arguments: json!({"operation":"apply","preview_id":preview["preview_id"]}).to_string(),
        })
        .await
        .expect("apply real TypeScript rename preview");
    let receipt: Value = serde_json::from_str(&result).unwrap();
    assert_eq!(receipt["status"], "applied", "{receipt}");
    let mut touched: Vec<_> = receipt["files_touched"]
        .as_array()
        .unwrap()
        .iter()
        .map(|value| value.as_str().unwrap())
        .collect();
    touched.sort_unstable();
    assert_eq!(touched, ["library.ts", "main.ts"]);
    assert_eq!(
        std::fs::read_to_string(workspace.0.join("library.ts")).unwrap(),
        "export const item = { newKey: 1 };\nexport const unrelated = 'oldKey';\n"
    );
    assert_eq!(
        std::fs::read_to_string(workspace.0.join("main.ts")).unwrap(),
        "import { item } from './library';\nconst emoji = '😀'; item['newKey']; item.newKey;\nexport const unrelated = 'oldKey';\n"
    );
    // Use the real trusted compiler as an independent verifier of both files.
    let mut compiler = tokio::process::Command::new("tsc");
    compiler
        .args(["--noEmit", "--project", "tsconfig.json"])
        .current_dir(&workspace.0)
        .env_remove("NODE_OPTIONS")
        .env_remove("NODE_PATH")
        .kill_on_drop(true);
    let output = tokio::time::timeout(std::time::Duration::from_secs(30), compiler.output())
        .await
        .expect("TypeScript compiler deadline")
        .expect("start trusted preinstalled tsc");
    assert!(
        output.status.success(),
        "renamed TypeScript project failed type checking: {}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[tokio::test]
#[ignore = "requires explicitly selected execution and trusted external TypeScript language server and compiler; never installs dependencies"]
async fn real_typescript_diagnostics_invalidate_and_recover_with_document_versions() {
    let workspace = Workspace::new();
    let path = workspace.0.join("main.ts");
    let invalid = "export const value: number = 'wrong type';\n";
    let valid = "export const value: number = 42;\n";
    std::fs::write(&path, invalid).unwrap();
    std::fs::write(
        workspace.0.join("tsconfig.json"),
        r#"{"compilerOptions":{"strict":true,"noEmit":true},"include":["*.ts"]}"#,
    )
    .unwrap();
    let registry = ToolRegistry::new(&workspace.0, ApprovalMode::FullAccess).unwrap();
    let mut previous_version = 0;
    let mut previous_snapshot = Value::Null;
    for (text, expect_error) in [(invalid, true), (valid, false), (invalid, true)] {
        std::fs::write(&path, text).unwrap();
        let report = query(
            &registry,
            json!({"operation":"diagnostics","path":"main.ts","timeout_seconds":30}),
        )
        .await;
        let version = report["document"]["lsp_version"].as_i64().unwrap();
        assert!(version > previous_version, "{report}");
        assert_ne!(report["document"]["version"], previous_snapshot, "{report}");
        let errors: Vec<_> = report["results"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|item| item["severity"] == 1)
            .collect();
        assert_eq!(!errors.is_empty(), expect_error, "{report}");
        if expect_error {
            assert!(errors.iter().any(|item| item["code"] == 2322), "{report}");
            assert_eq!(report["diagnostics"]["clean"], false, "{report}");
        } else if report["diagnostics"]["version_verified"] == true {
            assert_eq!(report["diagnostics"]["clean"], true, "{report}");
        } else {
            assert!(report["diagnostics"]["clean"].is_null(), "{report}");
        }
        if report["diagnostics"]["transport"] == "push"
            && report["diagnostics"]["version_verified"] == true
        {
            assert_eq!(
                report["diagnostics"]["published_version"], version,
                "{report}"
            );
        }
        for item in report["results"].as_array().unwrap() {
            assert_eq!(item["version"], report["document"]["version"], "{report}");
            assert_eq!(item["lsp_version"], version, "{report}");
        }
        previous_version = version;
        previous_snapshot = report["document"]["version"].clone();
    }
}

async fn assert_typescript_status_without_starting(registry: &ToolRegistry, path: &str) -> Value {
    let status = query(registry, json!({"operation":"status","path":path})).await;
    assert_eq!(
        status["servers"][0]["dependency"]["available"], true,
        "{status}"
    );
    assert_eq!(
        status["servers"][0]["configuration_check"]["valid"], true,
        "{status}"
    );
    assert_eq!(
        status["servers"][0]["runtime"]["state"], "not_started",
        "status must not spawn a server: {status}"
    );
    status
}

async fn assert_typescript_definition(
    registry: &ToolRegistry,
    path: &str,
    caller: &str,
    expected: &str,
) {
    // These fixtures use ASCII identifiers; byte and UTF-16 positions coincide.
    let definition = query(
        registry,
        json!({
            "operation":"definition","path":path,"line":1,
            "character":caller.lines().nth(1).unwrap().find("selected").unwrap(),
            "timeout_seconds":60,
        }),
    )
    .await;
    let results = definition["results"].as_array().unwrap();
    assert_eq!(results.len(), 1, "{definition}");
    assert_eq!(results[0]["path"], expected, "{definition}");
}

#[tokio::test]
#[ignore = "requires explicitly selected execution and a trusted preinstalled TypeScript language server; never installs dependencies"]
async fn real_typescript_vite_solution_references_use_app_and_node_configs() {
    let workspace = Workspace::new();
    let app = "import { selected } from '@app/library';\nexport const appValue = selected;\n";
    let node = "import { selected } from '@build/library';\nexport const buildValue = selected;\n";
    workspace.write(
        "tsconfig.json",
        r#"{"files":[],"references":[{"path":"./tsconfig.app.json"},{"path":"./tsconfig.node.json"}]}"#,
    );
    workspace.write(
        "tsconfig.app.json",
        r#"{"compilerOptions":{"strict":true,"noEmit":true,"module":"ESNext","moduleResolution":"bundler","baseUrl":".","paths":{"@app/*":["src/*"]}},"include":["src"]}"#,
    );
    workspace.write(
        "tsconfig.node.json",
        r#"{"compilerOptions":{"strict":true,"noEmit":true,"module":"ESNext","moduleResolution":"bundler","baseUrl":".","paths":{"@build/*":["scripts/*"]}},"include":["vite.config.ts","scripts"]}"#,
    );
    workspace.write("src/library.ts", "export const selected = 'app';\n");
    workspace.write("src/main.ts", app);
    workspace.write("scripts/library.ts", "export const selected = 'node';\n");
    workspace.write("vite.config.ts", node);
    let registry = ToolRegistry::new(&workspace.0, ApprovalMode::FullAccess).unwrap();
    assert_typescript_status_without_starting(&registry, "src/main.ts").await;
    assert_typescript_status_without_starting(&registry, "vite.config.ts").await;
    for (path, caller, target) in [
        ("src/main.ts", app, "src/library.ts"),
        ("vite.config.ts", node, "scripts/library.ts"),
    ] {
        assert_typescript_definition(&registry, path, caller, target).await;
        let references = query(
            &registry,
            json!({
                "operation":"references","path":target,"line":0,
                "character":"export const ".len(),"timeout_seconds":60,
            }),
        )
        .await;
        assert!(
            references["results"]
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item["path"] == path),
            "{references}"
        );
    }
}

#[tokio::test]
#[ignore = "requires explicitly selected execution and a trusted preinstalled TypeScript language server; never installs dependencies"]
async fn real_typescript_local_extends_arbitrary_filename_changes_alias_definition() {
    let workspace = Workspace::new();
    let caller = "import { selected } from '@selected/library';\nexport const result = selected;\n";
    workspace.write(
        "tsconfig.json",
        r#"{"extends":"./config/project.options.json","include":["src","actual","alternate"]}"#,
    );
    workspace.write(
        "config/project.options.json",
        r#"{"extends":"./deep/compiler.settings.json","compilerOptions":{"strict":true,"noEmit":true}}"#,
    );
    // baseUrl belongs to the declaring file, two directories below the root.
    // Neither inherited filename is discoverable as a tsconfig*.json file.
    let base = "config/deep/compiler.settings.json";
    workspace.write(
        base,
        r#"{"compilerOptions":{"module":"commonjs","moduleResolution":"node","baseUrl":"../..","paths":{"@selected/*":["actual/*"]}}}"#,
    );
    workspace.write("src/main.ts", caller);
    workspace.write("actual/library.ts", "export const selected = 'first';\n");
    workspace.write(
        "alternate/library.ts",
        "export const selected = 'second';\n",
    );
    workspace.write(
        "config/deep/actual/library.ts",
        "export const selected = 'incorrect baseUrl origin';\n",
    );
    let registry = ToolRegistry::new(&workspace.0, ApprovalMode::FullAccess).unwrap();
    let before = assert_typescript_status_without_starting(&registry, "src/main.ts").await;
    assert_typescript_definition(&registry, "src/main.ts", caller, "actual/library.ts").await;

    // Editing only a reachable arbitrary config must invalidate the cached host.
    workspace.write(
        base,
        r#"{"compilerOptions":{"module":"commonjs","moduleResolution":"node","baseUrl":"../..","paths":{"@selected/*":["alternate/*"]}}}"#,
    );
    let after = query(
        &registry,
        json!({"operation":"status","path":"src/main.ts"}),
    )
    .await;
    assert_eq!(
        after["servers"][0]["configuration_check"]["valid"], true,
        "{after}"
    );
    assert_ne!(
        before["servers"][0]["configuration_check"]["fingerprint"],
        after["servers"][0]["configuration_check"]["fingerprint"],
        "changing an inherited arbitrary config must change the profile: {after}"
    );
    assert_typescript_definition(&registry, "src/main.ts", caller, "alternate/library.ts").await;
}

#[cfg(unix)]
#[tokio::test]
#[ignore = "requires explicitly selected execution and a trusted preinstalled TypeScript language server; never installs dependencies"]
async fn real_typescript_unrelated_native_scratch_symlink_does_not_refuse_workspace() {
    let workspace = Workspace::new();
    let external = Workspace::new();
    let native = external.write("libsmoke.so.0", "owned inert native-library fixture\n");
    std::fs::create_dir_all(workspace.0.join(".claude/scratch")).unwrap();
    std::os::unix::fs::symlink(&native, workspace.0.join(".claude/scratch/libsmoke.so.0")).unwrap();
    let caller = "import { selected } from './library';\nexport const result = selected;\n";
    workspace.write("src/main.ts", caller);
    workspace.write("src/library.ts", "export const selected = 'inside';\n");
    workspace.write(
        "tsconfig.json",
        r#"{"compilerOptions":{"strict":true,"module":"commonjs","moduleResolution":"node"},"include":["src"]}"#,
    );
    let registry = ToolRegistry::new(&workspace.0, ApprovalMode::FullAccess).unwrap();
    assert_typescript_status_without_starting(&registry, "src/main.ts").await;
    assert_typescript_definition(&registry, "src/main.ts", caller, "src/library.ts").await;
    assert_eq!(
        std::fs::read_to_string(&native).unwrap(),
        "owned inert native-library fixture\n"
    );
}

async fn assert_typescript_configuration_rejected_before_launch(
    workspace: &Workspace,
    expected: &[&str],
) {
    let launches = Arc::new(AtomicUsize::new(0));
    let observed = launches.clone();
    let registry = ToolRegistry::new(&workspace.0, ApprovalMode::FullAccess)
        .unwrap()
        .with_approval_reporter(move |_| {
            observed.fetch_add(1, Ordering::SeqCst);
        });
    // FullAccess reports every command gate without consulting a model. No gate
    // reached means rejection preceded process launch, not just cache cleanup.
    for attempted_query in [false, true] {
        if attempted_query {
            let error = registry
                .execute(&ToolCall {
                    id: uuid::Uuid::new_v4().to_string(),
                    name: "lsp".into(),
                    arguments: json!({
                        "operation":"definition","path":"src/main.ts","line":0,
                        "character":"export const ".len(),"timeout_seconds":60,
                    })
                    .to_string(),
                })
                .await
                .expect_err("unsafe configuration must not produce an LSP result")
                .to_string();
            for fragment in expected {
                assert!(error.contains(fragment), "expected {fragment:?}: {error}");
            }
        }
        let status = query(
            &registry,
            json!({"operation":"status","path":"src/main.ts"}),
        )
        .await;
        assert_eq!(
            status["servers"][0]["dependency"]["available"], true,
            "{status}"
        );
        assert_eq!(
            status["servers"][0]["configuration_check"]["valid"], false,
            "{status}"
        );
        let reason = status["servers"][0]["configuration_check"]["reason"]
            .as_str()
            .unwrap();
        for fragment in expected {
            assert!(reason.contains(fragment), "expected {fragment:?}: {status}");
        }
        assert_eq!(
            status["servers"][0]["runtime"]["state"], "not_started",
            "unsafe configuration must be rejected before starting a server: {status}"
        );
        assert_eq!(
            launches.load(Ordering::SeqCst),
            0,
            "server command gate reached: {status}"
        );
    }
}

#[tokio::test]
#[ignore = "requires explicitly selected execution and a trusted preinstalled TypeScript language server; never installs dependencies"]
async fn real_typescript_deep_referenced_and_extended_plugins_rejected_before_launch() {
    for referenced in [false, true] {
        let workspace = Workspace::new();
        workspace.write("src/main.ts", "export const selected = 1;\n");
        if referenced {
            workspace.write(
                "tsconfig.json",
                r#"{"files":[],"references":[{"path":"./projects/app"}]}"#,
            );
            workspace.write(
                "projects/app/tsconfig.json",
                r#"{"extends":"../../config/project.options.json","include":["../../src"]}"#,
            );
        } else {
            workspace.write(
                "tsconfig.json",
                r#"{"extends":"./config/project.options.json","include":["src"]}"#,
            );
        }
        workspace.write(
            "config/project.options.json",
            r#"{"extends":"./deep/compiler.settings.json"}"#,
        );
        workspace.write(
            "config/deep/compiler.settings.json",
            r#"{"compilerOptions":{"plugins":[{"name":"lsp-smoke-plugin-must-not-load"}]}}"#,
        );
        assert_typescript_configuration_rejected_before_launch(
            &workspace,
            &["plugins", "compiler.settings.json"],
        )
        .await;
    }
}

#[tokio::test]
#[ignore = "requires explicitly selected execution and a trusted preinstalled TypeScript language server; never installs dependencies"]
async fn real_typescript_outside_workspace_references_rejected_before_launch() {
    for absolute in [false, true] {
        let workspace = Workspace::new();
        let external = Workspace::new();
        external.write("tsconfig.json", r#"{"include":["*.ts"]}"#);
        external.write("external.ts", "export const external = 1;\n");
        workspace.write("src/main.ts", "export const selected = 1;\n");
        workspace.write(
            "tsconfig.json",
            r#"{"files":[],"references":[{"path":"./projects/app"}]}"#,
        );
        let outside = if absolute {
            external
                .0
                .join("tsconfig.json")
                .to_string_lossy()
                .into_owned()
        } else {
            format!(
                "../../../{}/tsconfig.json",
                external.0.file_name().unwrap().to_string_lossy()
            )
        };
        workspace.write(
            "projects/app/tsconfig.json",
            &json!({"include":["../../src"],"references":[{"path":outside}]}).to_string(),
        );
        let boundary_reason = if absolute {
            "relative workspace-local"
        } else {
            "escapes workspace"
        };
        assert_typescript_configuration_rejected_before_launch(
            &workspace,
            &["projects/app/tsconfig.json", boundary_reason],
        )
        .await;
    }
}

async fn smoke_typescript_project(configured: bool) {
    let workspace = Workspace::new();
    let library = "export function greet(name: string): string { return name; }\n";
    let caller = "import { greet } from './library';\nexport const output = greet('hello');\n";
    std::fs::write(workspace.0.join("library.ts"), library).unwrap();
    std::fs::write(workspace.0.join("main.ts"), caller).unwrap();
    if configured {
        std::fs::write(
            workspace.0.join("tsconfig.json"),
            r#"{"compilerOptions":{"strict":true,"module":"commonjs","moduleResolution":"node"},"include":["*.ts"]}"#,
        )
        .unwrap();
    }
    let registry = ToolRegistry::new(&workspace.0, ApprovalMode::FullAccess).unwrap();
    let status = query(&registry, json!({"operation":"status","path":"main.ts"})).await;
    assert_eq!(
        status["servers"][0]["dependency"]["available"], true,
        "{status}"
    );
    assert_eq!(
        status["servers"][0]["runtime"]["state"], "not_started",
        "status must not spawn a server"
    );

    let definition = query(
        &registry,
        json!({
            "operation":"definition","path":"main.ts","line":1,
            "character":caller.lines().nth(1).unwrap().find("greet").unwrap(),"timeout_seconds":30,
        }),
    )
    .await;
    assert!(
        definition["results"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["path"] == "library.ts"),
        "{definition}"
    );
    let references = query(
        &registry,
        json!({
            "operation":"references","path":"library.ts","line":0,
            "character":library.find("greet").unwrap(),"timeout_seconds":30,
        }),
    )
    .await;
    assert!(
        references["results"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["path"] == "main.ts"),
        "{references}"
    );
    let symbols = query(
        &registry,
        json!({"operation":"symbols","path":"library.ts","timeout_seconds":30}),
    )
    .await;
    assert!(
        symbols["results"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["name"] == "greet"),
        "{symbols}"
    );

    // Both files have now been opened. Refresh a previously opened overlay while
    // querying the other file, rather than trusting the server's stale buffer.
    std::fs::write(
        workspace.0.join("library.ts"),
        "\n\nexport function greet(name: string): string { return name; }\n",
    )
    .unwrap();
    let refreshed = query(
        &registry,
        json!({
            "operation":"definition","path":"main.ts","line":1,
            "character":caller.lines().nth(1).unwrap().find("greet").unwrap(),"timeout_seconds":30,
        }),
    )
    .await;
    assert!(
        refreshed["results"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| { item["path"] == "library.ts" && item["range"]["start"]["line"] == 2 }),
        "{refreshed}"
    );
    drop(registry);
}
