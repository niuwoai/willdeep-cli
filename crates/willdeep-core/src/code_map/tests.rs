use std::fs;
use std::path::PathBuf;

use super::*;
use crate::{ApprovalMode, ToolCall, ToolRegistry};
use serde_json::json;

struct Project(PathBuf);

impl Project {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("map-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn write(&self, name: &str, body: &str) {
        let path = self.0.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }

    async fn map(&self, query: &str) -> CodeMap {
        lookup(&self.0, query, DEFAULT_LIMIT).await.unwrap()
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[tokio::test]
async fn trace_message_and_compiler_location_to_same_implementation_and_tests() {
    let dir = Project::new();
    dir.write(
        "src/display.rs",
        r#"impl Screen {
    pub async fn wait_for_panel(&self) {
        if let Some(events) = self.events.as_mut() {
            print!("正在加载内容…");
        }
    }
}
#[cfg(test)]
mod tests {
    #[test]
    fn checks_panel() {
        screen.wait_for_panel();
    }
}
"#,
    );
    dir.write(
        "src/main.rs",
        "fn launch() {\n    screen.wait_for_panel();\n}",
    );
    for query in ["正在加载内容", "./src/display.rs:4:19", "src/display.rs:4"] {
        let result = dir.map(query).await;
        assert!(!result.partial);
        assert_eq!(result.files_scanned, 2);
        let hits = result.hits;
        assert_eq!(
            hits.iter().map(|h| (h.kind, h.line)).collect::<Vec<_>>(),
            [
                (Kind::Match, 4),
                (Kind::Definition, 2),
                (Kind::Call, 2),
                (Kind::Test, 12)
            ]
        );
        assert_eq!(hits[0].enclosing.as_deref(), Some("wait_for_panel"));
        assert_eq!(hits[2].via.as_deref(), Some("wait_for_panel"));
        assert_eq!(hits[2].enclosing.as_deref(), Some("launch"));
        assert_eq!(hits[3].enclosing.as_deref(), Some("checks_panel"));
    }
    assert!(dir.map("src/display.rs:9999").await.hits.is_empty());
    dir.write("src/display.rs", "");
    assert!(dir.map("正在加载内容").await.hits.is_empty());
}

#[tokio::test]
async fn priority_deduplication_and_caller_to_test_link() {
    let dir = Project::new();
    dir.write(
        "a.rs",
        &format!(
            "fn load_panel() {{\n{} }}",
            "    Engine::connect_now();\n".repeat(50)
        ),
    );
    dir.write(
        "z.rs",
        "impl Engine {\n    pub(crate) fn connect_now() {}\n}",
    );
    dir.write("tests/check.rs", "fn checks() {\n    load_panel();\n}");
    dir.write(
        "other.rs",
        "fn reconnect_now() {}\nfn connect_now_later() {}",
    );
    let result = lookup(&dir.0, "Engine::connect_now()", 3).await.unwrap();
    assert!(result.more_results);
    assert_eq!(result.hits.len(), 3);
    assert_eq!(result.hits[0].kind, Kind::Definition);
    assert_eq!(result.hits[1].kind, Kind::Call);
    assert_eq!(result.hits[2].kind, Kind::Test);
    assert_eq!(result.hits[2].via.as_deref(), Some("load_panel"));
    assert_eq!(
        lookup(&dir.0, "connect_now", usize::MAX)
            .await
            .unwrap()
            .hits
            .len(),
        MAX_LIMIT
    );
    assert!(dir.map("Connect_now").await.hits.is_empty());
}

#[tokio::test]
async fn source_filters_do_not_expand_location_or_follow_links() {
    let dir = Project::new();
    let outside = Project::new();
    outside.write("external.rs", "secret");
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(outside.0.join("external.rs"), dir.0.join("link.rs")).unwrap();
        std::os::unix::fs::symlink(&outside.0, dir.0.join("nested")).unwrap();
    }
    dir.write(".gitignore", "private.rs\n");
    for file in [
        ".env",
        ".hidden.rs",
        "private.rs",
        "node_modules/pkg/index.js",
        "target/generated.rs",
        "report.txt",
    ] {
        dir.write(file, "secret");
    }
    dir.write("binary.js", "secret\0");
    dir.write("safe.rs", "fn ordinary() {}");
    let map = dir.map("secret").await;
    assert_eq!(map.files_scanned, 1);
    assert!(map.hits.is_empty());
    for query in [
        "private.rs:1",
        "../external.rs:1",
        "link.rs:1",
        "nested/external.rs:1",
    ] {
        assert!(dir.map(query).await.hits.is_empty());
    }
    assert!(lookup(&dir.0, " ", 2).await.is_err());
    assert!(lookup(&dir.0, &"x".repeat(513), 2).await.is_err());
    dir.write("too_big.rs", &"x".repeat(FILE_BYTES + 1));
    assert!(dir.map("ordinary").await.partial);
}

#[tokio::test]
async fn names_and_test_detection_across_languages() {
    for (path, code, name) in [
        (
            "src/a.ts",
            "export const openPanel = async () => {\n  throw Error('broken panel');\n}",
            "openPanel",
        ),
        (
            "src/b.go",
            "func (app *App) OpenPanel() {\n  panic(\"broken panel\")\n}",
            "OpenPanel",
        ),
        (
            "src/c.py",
            "async def open_panel():\n    raise Exception('broken panel')",
            "open_panel",
        ),
        (
            "src/d.swift",
            "private func displayPanel() {\n    print(\"broken panel\")\n}",
            "displayPanel",
        ),
    ] {
        let dir = Project::new();
        dir.write(path, code);
        dir.write("panel.spec.ts", &format!("{name}();"));
        let map = dir.map("broken panel").await;
        assert_eq!(map.hits[0].enclosing.as_deref(), Some(name), "{path}");
        assert_eq!(map.hits.last().unwrap().kind, Kind::Test, "{path}");
    }
}

#[tokio::test]
async fn read_only_tool_preserves_default_and_supports_json_map() {
    let dir = Project::new();
    dir.write(
        "testcase.rs",
        "fn find_this() {\n    print!(\"file missing\");\n}",
    );
    let tools = ToolRegistry::new(&dir.0, ApprovalMode::ReadOnly).unwrap();
    let call = |args: serde_json::Value| ToolCall {
        name: "search_files".to_owned(),
        id: "map".to_owned(),
        arguments: args.to_string(),
    };
    let result = tools
        .execute(&call(json!({"query":"FILE MISSING"})))
        .await
        .unwrap();
    assert!(result.contains("testcase.rs:2:"));
    let result = tools
        .execute(&call(json!({"mode":"map","query":"file missing"})))
        .await
        .unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&result).unwrap();
    assert_eq!(parsed["hits"][0]["line"], 2);
    assert_eq!(parsed["hits"][1]["kind"], "definition");
    assert_eq!(parsed["hits"][1]["enclosing"], "find_this");
}

#[tokio::test]
async fn diagnostics_keep_multiline_scopes_and_safe_evidence() {
    let dir = Project::new();
    dir.write("src/lib.rs", &format!(
        "pub fn check_access(\n    id: usize,\n) -> bool {{\n    // {}session denied \u{1b}[31m TOKEN=private_marker\n    false\n}}\n",
        "界".repeat(210)
    ));
    let map = dir.map("--> src/lib.rs:4:2").await;
    assert_eq!(map.hits[0].enclosing.as_deref(), Some("check_access"));
    let hits = dir.map("session denied").await.hits;
    let snippet = &hits[0].snippet;
    assert!(snippet.contains("session denied"));
    assert!(!snippet.contains("private_marker"));
    assert!(!snippet.contains('\u{1b}'));
    assert!(snippet.chars().count() <= 182);
}
