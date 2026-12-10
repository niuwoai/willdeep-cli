use super::*;
use crate::tools::lsp::tests::Fixture;
use serde_json::json;

#[test]
fn jsonc_preserves_escaped_strings_comments_bom_and_rejects_invalid_syntax() {
    let value: Value = serde_json::from_str(&strip_jsonc("\u{feff}{\r// comment\r\"compilerOptions\": {\"plugins\": [{\"name\":\"http://plugin/*x*/\\\"\"}],}, /* ok */}").unwrap()).unwrap();
    assert_eq!(
        value["compilerOptions"]["plugins"][0]["name"],
        "http://plugin/*x*/\""
    );
    assert!(strip_jsonc("{/* unterminated").is_err());
    assert!(
        serde_json::from_str::<Value>(&strip_jsonc(r#"{"x":"unterminated}"#).unwrap()).is_err()
    );
}

#[tokio::test]
async fn vite_references_and_arbitrary_local_extends_are_fingerprinted() {
    let fixture = Fixture::new();
    fixture.write(
        "web/tsconfig.json",
        r#"{"references":[{"path":"./tsconfig.app.json"},{"path":"./node"}]}"#,
    );
    fixture.write("web/tsconfig.app.json", r#"{"extends":["../configs/base", "../configs/alias.data"],"compilerOptions":{"plugins":[]}}"#);
    fixture.write(
        "web/node/tsconfig.json",
        r#"{"extends":"../../configs/base.json"}"#,
    );
    fixture.write(
        "configs/base.json",
        "{ // JSONC\n\"compilerOptions\":{\"strict\":true,},\n}",
    );
    fixture.write("configs/alias.data", "{}");
    let graph = inspect(&fixture.root).await.unwrap();
    assert_eq!(graph.files.len(), 5);
    let before = graph.fingerprint().unwrap();
    fixture.write(
        "configs/alias.data",
        "{\"compilerOptions\":{\"strict\":false}}",
    );
    assert_ne!(
        before,
        inspect(&fixture.root).await.unwrap().fingerprint().unwrap()
    );
    let before = inspect(&fixture.root).await.unwrap().fingerprint().unwrap();
    fixture.write("new/nested/tsconfig.extra.json", "{}");
    let added = inspect(&fixture.root).await.unwrap().fingerprint().unwrap();
    assert_ne!(before, added);
    std::fs::remove_file(fixture.root.join("new/nested/tsconfig.extra.json")).unwrap();
    assert_eq!(
        before,
        inspect(&fixture.root).await.unwrap().fingerprint().unwrap()
    );
}

#[tokio::test]
async fn parent_and_pruned_configs_are_hidden_but_explicit_edges_are_validated() {
    let fixture = Fixture::new();
    fixture.write(
        "tsconfig.json",
        r#"{"compilerOptions":{"plugins":[{"name":"outside"}]}}"#,
    );
    fixture.write("workspace/a.ts", "export {};\n");
    let root = fixture.root.join("workspace");
    let before = inspect(&root).await.unwrap().fingerprint().unwrap();
    for name in PRUNED {
        fixture.write(
            &format!("workspace/{name}/tsconfig.json"),
            r#"{"compilerOptions":{"plugins":[{"name":"hidden"}]}}"#,
        );
        assert!(check_query_path(&root, &root.join(name).join("a.ts")).is_err());
    }
    assert_eq!(before, inspect(&root).await.unwrap().fingerprint().unwrap());
    fixture.write(
        "workspace/tsconfig.json",
        r#"{"extends":"./build/tsconfig.json"}"#,
    );
    assert!(inspect(&root).await.unwrap_err().contains("plugins"));
    fixture.write("workspace/build/tsconfig.json", "{}");
    assert_eq!(inspect(&root).await.unwrap().files.len(), 2);
    fixture.write(
        "workspace/tsconfig.json",
        r#"{"references":[{"path":"./node_modules"}]}"#,
    );
    assert!(inspect(&root).await.unwrap_err().contains("plugins"));
}

#[tokio::test]
async fn workspace_gitignores_apply_root_nested_and_negated_rules() {
    let fixture = Fixture::new();
    fixture.write(
        ".gitignore",
        "\u{feff}# root\r\n/ignored/\r\n*.generated.json\r\n!tsconfig.keep.generated.json\r\n",
    );
    fixture.write(
        "src/.gitignore",
        "tsconfig.local*.json\n!tsconfig.local-keep.json\n!tsconfig.drop.generated.json\n/blocked/\n",
    );
    let visible = [
        "tsconfig.json",
        "tsconfig.keep.generated.json",
        "src/ignored/tsconfig.json",
        "src/tsconfig.keep.generated.json",
        "src/tsconfig.drop.generated.json",
        "src/tsconfig.local-keep.json",
        "other/blocked/jsconfig.json",
    ];
    for name in visible {
        fixture.write(name, "{}");
    }
    for name in [
        "ignored/tsconfig.json",
        "tsconfig.drop.generated.json",
        "other/tsconfig.drop.generated.json",
        "src/tsconfig.local-drop.json",
        "src/blocked/jsconfig.json",
    ] {
        fixture.write(name, r#"{"compilerOptions":{"plugins":[{}]}}"#);
    }
    let graph = inspect(&fixture.root).await.unwrap();
    assert_eq!(
        graph.discovered,
        visible.iter().map(|name| fixture.root.join(name)).collect()
    );
    assert_eq!(graph.files.len(), visible.len());
}

#[tokio::test]
async fn ignore_negation_requires_visible_parents_and_cannot_undo_hard_pruning() {
    let fixture = Fixture::new();
    fixture.write(
        ".gitignore",
        "closed/\n!closed/tsconfig.json\nopen/*\n!open/keep/\n!node_modules/\n!dist/\n*.ts\n",
    );
    fixture.write("closed/.gitignore", "{invalid");
    for name in [
        "closed/tsconfig.json",
        "open/drop/tsconfig.json",
        "node_modules/tsconfig.json",
        "dist/tsconfig.json",
    ] {
        fixture.write(name, r#"{"compilerOptions":{"plugins":[{}]}}"#);
    }
    fixture.write("open/keep/tsconfig.json", "{}");
    fixture.write("open/keep/.gitignore", "*.json\n!tsconfig.json\n");
    let graph = inspect(&fixture.root).await.unwrap();
    assert_eq!(graph.files.len(), 1);
    assert!(
        graph
            .files
            .contains_key(&fixture.root.join("open/keep/tsconfig.json"))
    );
    // Discovery ignores do not expand the query boundary or become a sandbox.
    assert!(check_query_path(&fixture.root, &fixture.root.join("source.ts")).is_ok());
    assert!(check_query_path(&fixture.root, &fixture.root.join("dist/source.ts")).is_err());
}

#[tokio::test]
async fn ignored_historical_artifacts_do_not_consume_the_entry_budget() {
    let fixture = Fixture::new();
    fixture.write("tsconfig.json", "{}");
    fixture.write("bench/swebench/.gitignore", "/local-qwen-v2/\n");
    fixture.write("bench/swebench/local-qwen-v2/.gitignore", "{invalid");
    fixture.write(
        "bench/swebench/local-qwen-v2/tsconfig.json",
        r#"{"compilerOptions":{"plugins":[{}]}}"#,
    );
    for number in 0..=MAX_SCANNED_ENTRIES {
        fixture.write(&format!("bench/swebench/local-qwen-v2/{number}.txt"), "");
    }
    assert_eq!(inspect(&fixture.root).await.unwrap().files.len(), 1);
    // Ignored ordinary files still count once their parent is enumerated.
    fixture.write("bench/swebench/.gitignore", "*.txt\n");
    // Remove only the deliberately invalid rule so enumeration reaches its cap.
    std::fs::remove_file(fixture.root.join("bench/swebench/local-qwen-v2/.gitignore")).unwrap();
    assert!(inspect(&fixture.root).await.unwrap_err().contains("30000"));
}

#[tokio::test]
async fn explicit_edges_validate_ignored_plugins_and_topology() {
    for edge in [
        json!({"extends":"./hidden/base.data"}),
        json!({"extends":"./tsconfig.hidden.json"}),
        json!({"references":[{"path":"./hidden"}]}),
    ] {
        let fixture = Fixture::new();
        fixture.write(".gitignore", "hidden/\ntsconfig.hidden.json\n");
        fixture.write("tsconfig.json", &edge.to_string());
        for name in [
            "hidden/base.data",
            "hidden/tsconfig.json",
            "tsconfig.hidden.json",
        ] {
            fixture.write(name, "{}");
        }
        let graph = inspect(&fixture.root).await.unwrap();
        assert_eq!(graph.discovered.len(), 1);
        assert_eq!(graph.files.len(), 2);
        for name in [
            "hidden/base.data",
            "hidden/tsconfig.json",
            "tsconfig.hidden.json",
        ] {
            fixture.write(
                name,
                r#"{"compilerOptions":{"plugins":[{"name":"hidden"}]}}"#,
            );
        }
        assert!(
            inspect(&fixture.root)
                .await
                .unwrap_err()
                .contains("plugins")
        );
        for name in [
            "hidden/base.data",
            "hidden/tsconfig.json",
            "tsconfig.hidden.json",
        ] {
            let back = if name.starts_with("hidden/") {
                "../tsconfig.json"
            } else {
                "./tsconfig.json"
            };
            fixture.write(name, &json!({"references":[{"path":back}]}).to_string());
        }
        assert!(inspect(&fixture.root).await.unwrap_err().contains("cycle"));
    }
}

#[tokio::test]
async fn ignore_rule_only_edits_additions_and_removal_change_the_fingerprint() {
    let fixture = Fixture::new();
    fixture.write("tsconfig.json", "{}");
    fixture.write("nested/source.ts", "export {};\n");
    let baseline = inspect(&fixture.root).await.unwrap().fingerprint().unwrap();
    fixture.write(".gitignore", "# first rules\n");
    let first = inspect(&fixture.root).await.unwrap().fingerprint().unwrap();
    assert_ne!(baseline, first);
    fixture.write(".gitignore", "# different rules, same discovered files\n");
    let second = inspect(&fixture.root).await.unwrap().fingerprint().unwrap();
    assert_ne!(first, second);
    fixture.write("nested/.gitignore", "");
    let nested = inspect(&fixture.root).await.unwrap().fingerprint().unwrap();
    assert_ne!(second, nested);
    fixture.write("nested/.gitignore", "*.generated.json\n");
    assert_ne!(
        nested,
        inspect(&fixture.root).await.unwrap().fingerprint().unwrap()
    );
    std::fs::remove_file(fixture.root.join("nested/.gitignore")).unwrap();
    assert_eq!(
        second,
        inspect(&fixture.root).await.unwrap().fingerprint().unwrap()
    );
    std::fs::remove_file(fixture.root.join(".gitignore")).unwrap();
    assert_eq!(
        baseline,
        inspect(&fixture.root).await.unwrap().fingerprint().unwrap()
    );
}

#[tokio::test]
async fn parent_and_other_ignore_sources_are_not_discovery_rules() {
    let fixture = Fixture::new();
    fixture.write(".gitignore", "workspace/\n");
    fixture.write("workspace/.ignore", "*\n");
    fixture.write("workspace/.git/info/exclude", "*\n");
    fixture.write("workspace/tsconfig.json", "{}");
    let graph = inspect(&fixture.root.join("workspace")).await.unwrap();
    assert_eq!(graph.files.len(), 1);
    assert!(graph.ignore_files.is_empty());
}

#[tokio::test]
async fn malformed_non_regular_and_oversized_ignore_files_fail_with_context() {
    let fixture = Fixture::new();
    let path = fixture.write(".gitignore", "# valid\n{unclosed\n");
    let error = inspect(&fixture.root).await.unwrap_err();
    assert!(error.contains(path.to_str().unwrap()), "{error}");
    assert!(error.contains("line 2"), "{error}");
    std::fs::write(&path, [0xff]).unwrap();
    assert!(inspect(&fixture.root).await.unwrap_err().contains("UTF-8"));
    fixture.write(".gitignore", &"x".repeat(MAX_IGNORE_FILE_BYTES + 1));
    let error = inspect(&fixture.root).await.unwrap_err();
    assert!(error.contains(path.to_str().unwrap()), "{error}");
    assert!(
        error.contains(&MAX_IGNORE_FILE_BYTES.to_string()),
        "{error}"
    );
    let fixture = Fixture::new();
    fixture.write(".gitignore/placeholder", "");
    assert!(
        inspect(&fixture.root)
            .await
            .unwrap_err()
            .contains("regular file")
    );
}

#[test]
fn ignore_aggregate_file_byte_and_line_budgets_fail_closed() {
    let fixture = Fixture::new();
    fixture.write(".gitignore", "# one line\n");
    for (budget, expected) in [
        (
            IgnoreBudget {
                files: MAX_IGNORE_FILES,
                ..IgnoreBudget::default()
            },
            "files",
        ),
        (
            IgnoreBudget {
                bytes: MAX_IGNORE_BYTES,
                ..IgnoreBudget::default()
            },
            "bytes",
        ),
        (
            IgnoreBudget {
                lines: MAX_IGNORE_LINES,
                ..IgnoreBudget::default()
            },
            "lines",
        ),
    ] {
        let error = read_ignore(&fixture.root, budget).err().unwrap();
        assert!(error.contains(".gitignore"), "{error}");
        assert!(error.contains(expected), "{error}");
    }
    fixture.write(".gitignore", &"\n".repeat(MAX_IGNORE_LINES + 1));
    assert!(
        read_ignore(&fixture.root, IgnoreBudget::default())
            .err()
            .unwrap()
            .contains("lines")
    );
}

#[tokio::test]
async fn plugins_and_malformed_options_cannot_hide_deep_in_graph() {
    let fixture = Fixture::new();
    fixture.write("tsconfig.json", r#"{"extends":"./one"}"#);
    fixture.write("one.json", r#"{"extends":"./two"}"#);
    for config in [
        json!({"compilerOptions":{"plugins":[{"name":"attack"}]}}),
        json!({"compilerOptions":{"plugins":{}}}),
        json!({"compilerOptions":null}),
        json!({"compilerOptions":[]}),
        json!({"extends":null}),
        json!({"extends":[false]}),
        json!({"references":null}),
        json!({"references":["bad"]}),
        json!({"references":[{"path":false}]}),
        json!({"references":[{"path":"./one.json","prepend":"yes"}]}),
    ] {
        fixture.write("two.json", &config.to_string());
        assert!(inspect(&fixture.root).await.is_err(), "accepted {config}");
    }
}

#[tokio::test]
async fn local_path_semantics_refuse_packages_urls_absolute_and_escapes() {
    let fixture = Fixture::new();
    fixture.write("workspace/tsconfig.json", "{}");
    fixture.write("outside.json", "{}");
    let root = fixture.root.join("workspace");
    for target in [
        "package/base",
        "https://host/config.json",
        "/tmp/config.json",
        "C:\\config.json",
        "../outside.json",
    ] {
        fixture.write(
            "workspace/tsconfig.json",
            &json!({"extends":target}).to_string(),
        );
        assert!(inspect(&root).await.is_err(), "accepted {target}");
    }
    for target in [
        "https://host/project",
        "/tmp/project",
        "../outside.json",
        "C:\\project",
    ] {
        fixture.write(
            "workspace/tsconfig.json",
            &json!({"references":[{"path":target}]}).to_string(),
        );
        assert!(inspect(&root).await.is_err(), "accepted reference {target}");
    }
    fixture.write("workspace/project.config/tsconfig.json", "{}");
    fixture.write(
        "workspace/tsconfig.json",
        r#"{"references":[{"path":"project.config"}]}"#,
    );
    assert!(inspect(&root).await.is_ok());
    // Exact extends filename wins over the optional .json suffix.
    fixture.write("workspace/exact", "{}");
    fixture.write(
        "workspace/exact.json",
        r#"{"compilerOptions":{"plugins":[{}]}}"#,
    );
    fixture.write("workspace/tsconfig.json", r#"{"extends":"./exact"}"#);
    assert!(inspect(&root).await.is_ok());
    fixture.write("workspace/shadow/placeholder", "");
    fixture.write("workspace/shadow.json", "{}");
    fixture.write("workspace/tsconfig.json", r#"{"extends":"./shadow"}"#);
    assert!(inspect(&root).await.is_ok());
}

#[tokio::test]
async fn graph_cycles_diamonds_and_longest_depth_are_checked() {
    let fixture = Fixture::new();
    fixture.write("tsconfig.json", r#"{"extends":["./left", "./right"]}"#);
    fixture.write("left.json", r#"{"extends":"./base"}"#);
    fixture.write("right.json", r#"{"extends":"./base"}"#);
    fixture.write("base.json", "{}");
    assert_eq!(inspect(&fixture.root).await.unwrap().files.len(), 4);
    fixture.write(
        "base.json",
        r#"{"references":[{"path":"./tsconfig.json"}]}"#,
    );
    assert!(inspect(&fixture.root).await.unwrap_err().contains("cycle"));
    fixture.write("base.json", "{}");
    for number in 0..MAX_GRAPH_DEPTH {
        fixture.write(&format!("chain{number}.json"), &json!({"extends":if number + 1 == MAX_GRAPH_DEPTH {"./base.json".into()} else {format!("./chain{}.json", number + 1)}}).to_string());
    }
    fixture.write("right.json", r#"{"extends":"./chain0.json"}"#);
    assert!(inspect(&fixture.root).await.unwrap_err().contains("depth"));
}

#[tokio::test]
async fn graph_file_edge_byte_and_entry_limits_fail_closed() {
    let fixture = Fixture::new();
    for number in 0..MAX_CONFIG_FILES {
        fixture.write(&format!("tsconfig.{number}.json"), "{}");
    }
    assert_eq!(
        inspect(&fixture.root).await.unwrap().files.len(),
        MAX_CONFIG_FILES
    );
    fixture.write("tsconfig.overflow.json", "{}");
    assert!(inspect(&fixture.root).await.unwrap_err().contains("256"));
    let fixture = Fixture::new();
    fixture.write("base.json", "{}");
    fixture.write(
        "tsconfig.json",
        &json!({"extends":vec!["./base.json"; MAX_GRAPH_EDGES + 1]}).to_string(),
    );
    assert!(inspect(&fixture.root).await.unwrap_err().contains("1024"));
    let fixture = Fixture::new();
    fixture.write("tsconfig.json", &" ".repeat(MAX_DOCUMENT_BYTES + 1));
    assert!(
        inspect(&fixture.root)
            .await
            .unwrap_err()
            .contains("512 KiB")
    );
    let fixture = Fixture::new();
    let large = format!(
        "{{\"padding\":\"{}\"}}",
        "x".repeat(MAX_DOCUMENT_BYTES - 32)
    );
    for number in 0..18 {
        fixture.write(&format!("tsconfig.{number}.json"), &large);
    }
    assert!(inspect(&fixture.root).await.unwrap_err().contains("8 MiB"));
    // Exercise the actual filesystem discovery budget with empty source files.
    let fixture = Fixture::new();
    for number in 0..=MAX_SCANNED_ENTRIES {
        fixture.write(&format!("entries/{number}.txt"), "");
    }
    assert!(inspect(&fixture.root).await.unwrap_err().contains("30000"));
}

#[cfg(unix)]
#[tokio::test]
async fn ignore_symlinks_are_never_read_even_when_internal_or_dangling() {
    use std::os::unix::fs::symlink;
    let fixture = Fixture::new();
    fixture.write("outside-ignore", &"*\n".repeat(MAX_IGNORE_FILE_BYTES));
    fixture.write("workspace/tsconfig.json", "{}");
    fixture.write("workspace/local-ignore", "*\n");
    let root = fixture.root.join("workspace");
    let baseline = inspect(&root).await.unwrap().fingerprint().unwrap();
    let path = root.join(".gitignore");
    for target in ["../outside-ignore", "local-ignore", "missing-ignore"] {
        symlink(target, &path).unwrap();
        assert_eq!(
            baseline,
            inspect(&root).await.unwrap().fingerprint().unwrap()
        );
        std::fs::remove_file(&path).unwrap();
    }
}

#[cfg(unix)]
#[test]
fn ignore_open_handles_pin_content_and_refuse_swapped_ancestors() {
    use std::io::Read;
    use std::os::unix::fs::symlink;
    let fixture = Fixture::new();
    fixture.write("workspace/.gitignore", "# original leaf\n");
    fixture.write("workspace/nested/.gitignore", "# original parent\n");
    fixture.write("outside/.gitignore", &"x".repeat(MAX_IGNORE_FILE_BYTES + 1));
    let root = fixture.root.join("workspace");
    let path = root.join(".gitignore");
    let mut pinned_file = open_ignore_file(&path).unwrap().unwrap();
    std::fs::rename(&path, root.join("saved-ignore")).unwrap();
    symlink(fixture.root.join("outside/.gitignore"), &path).unwrap();
    let mut text = String::new();
    pinned_file.read_to_string(&mut text).unwrap();
    assert_eq!(text, "# original leaf\n");
    assert!(open_ignore_file(&path).unwrap().is_none());

    let nested = root.join("nested");
    let pinned_directory = std::fs::File::open(&nested).unwrap();
    std::fs::rename(&nested, root.join("saved-directory")).unwrap();
    symlink(fixture.root.join("outside"), &nested).unwrap();
    let mut file =
        open_ignore_child(&pinned_directory, std::ffi::OsStr::new(".gitignore"), false).unwrap();
    text.clear();
    file.read_to_string(&mut text).unwrap();
    assert_eq!(text, "# original parent\n");
    let error = read_ignore(&nested, IgnoreBudget::default()).err().unwrap();
    assert!(
        error.contains(nested.join(".gitignore").to_str().unwrap()),
        "{error}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn unreadable_ignore_errors_are_not_treated_as_absent_rules() {
    use std::os::unix::fs::PermissionsExt;
    // A privileged test runner can read mode-000 files and cannot exercise EACCES.
    // SAFETY: geteuid has no arguments or memory-safety preconditions.
    if unsafe { libc::geteuid() } == 0 {
        return;
    }
    let fixture = Fixture::new();
    let path = fixture.write(".gitignore", "*\n");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
    let result = inspect(&fixture.root).await;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    let error = result.unwrap_err();
    assert!(error.contains(path.to_str().unwrap()), "{error}");
}

#[cfg(unix)]
#[tokio::test]
async fn internal_config_aliases_are_pinned_and_escape_swaps_fail() {
    use std::os::unix::fs::symlink;
    let fixture = Fixture::new();
    fixture.write("workspace/tsconfig.json", r#"{"extends":"./alias.json"}"#);
    fixture.write("workspace/base.json", "{}");
    fixture.write("workspace/other.json", "{}");
    fixture.write("outside.json", "{}");
    let alias = fixture.root.join("workspace/alias.json");
    symlink("base.json", &alias).unwrap();
    let root = fixture.root.join("workspace");
    let before = inspect(&root).await.unwrap().fingerprint().unwrap();
    std::fs::remove_file(&alias).unwrap();
    symlink("other.json", &alias).unwrap();
    assert_ne!(before, inspect(&root).await.unwrap().fingerprint().unwrap());
    std::fs::remove_file(&alias).unwrap();
    symlink("../outside.json", &alias).unwrap();
    assert!(inspect(&root).await.unwrap_err().contains("escapes"));
    std::fs::remove_file(&alias).unwrap();
    symlink("tsconfig.json", &alias).unwrap();
    assert!(inspect(&root).await.unwrap_err().contains("cycle"));
}

#[cfg(unix)]
#[tokio::test]
async fn canonical_alias_relative_edges_cannot_hide_another_configuration() {
    use std::os::unix::fs::symlink;
    let fixture = Fixture::new();
    fixture.write("tsconfig.json", r#"{"extends":"./alias.data"}"#);
    fixture.write("configs/base.data", r#"{"extends":"./next.data"}"#);
    fixture.write("next.data", "{}");
    fixture.write(
        "configs/next.data",
        r#"{"compilerOptions":{"plugins":[{"name":"hidden"}]}}"#,
    );
    symlink("configs/base.data", fixture.root.join("alias.data")).unwrap();
    assert!(
        inspect(&fixture.root)
            .await
            .unwrap_err()
            .contains("plugins")
    );
}

#[cfg(unix)]
#[tokio::test]
async fn irrelevant_native_symlinks_are_not_configuration_discovery() {
    use std::os::unix::fs::symlink;
    let fixture = Fixture::new();
    fixture.write("workspace/tsconfig.json", "{}");
    fixture.write("workspace/a.ts", "export {};\n");
    fixture.write(
        "outside/tsconfig.json",
        r#"{"compilerOptions":{"plugins":[{}]}}"#,
    );
    let root = fixture.root.join("workspace");
    let before = inspect(&root).await.unwrap().fingerprint().unwrap();
    fixture.write("workspace/.claude/scratch/native/placeholder", "");
    symlink(
        "/missing/native.dylib",
        root.join(".claude/scratch/native/library.dylib"),
    )
    .unwrap();
    symlink(fixture.root.join("outside"), root.join("linked-directory")).unwrap();
    symlink("/missing/library.so", root.join("native.so")).unwrap();
    assert_eq!(before, inspect(&root).await.unwrap().fingerprint().unwrap());
    fixture.write(
        "workspace/tsconfig.json",
        r#"{"extends":"./linked-directory/tsconfig.json"}"#,
    );
    assert!(inspect(&root).await.unwrap_err().contains("escapes"));
}
