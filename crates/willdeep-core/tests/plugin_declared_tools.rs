//! 端到端自证：`examples/plugin-declared-tools` 这个示例插件声明工具注入内置工具集。
//!
//! 装进临时家目录 → 审批 + 启用 → 声明工具 `plugin__willdeep-tools-demo__greet`
//! 出现在每回合工具表里 → 调用落到示例插件自己的 MCP 服务并返回问候语。

use std::path::Path;
use std::sync::Arc;

use willdeep_core::plugin::test_support::{python_available, scratch_home};
use willdeep_core::plugin::{DeclaredToolSource, PluginChatTools, PluginDeclaredTools, PluginHost};

/// 示例插件所在目录（相对本测试文件）。
fn example_plugin_root() -> std::path::PathBuf {
    let here = Path::new(env!("CARGO_MANIFEST_DIR"));
    here.join("../../examples/plugin-declared-tools")
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).expect("create destination");
    for entry in std::fs::read_dir(from).expect("read source") {
        let entry = entry.expect("entry");
        let dest = to.join(entry.file_name());
        if entry.file_type().expect("type").is_dir() {
            copy_dir(&entry.path(), &dest);
        } else {
            std::fs::copy(entry.path(), dest).expect("copy file");
        }
    }
}

#[tokio::test]
async fn example_plugin_declared_tool_appears_and_runs() {
    if !python_available() {
        eprintln!("skipping: python3 unavailable");
        return;
    }
    let home = scratch_home("example-declared");
    // 示例插件包落在 <home>/plugins/<id>/<version>/。
    let root = home
        .join("plugins")
        .join("willdeep-tools-demo")
        .join("0.1.0");
    copy_dir(&example_plugin_root(), &root);

    // 未启用：什么都不注入。
    let chat = Arc::new(PluginChatTools::new(&home).without_gateway());
    let source = PluginDeclaredTools::new(chat);
    assert!(source.definitions().is_empty());

    // 审批 + 启用。
    let setup = PluginHost::discover(&home).expect("discover example plugin");
    setup
        .approve("willdeep-tools-demo", 1)
        .await
        .expect("approve");
    setup
        .set_enabled("willdeep-tools-demo", true)
        .await
        .expect("write")
        .expect("enabled");

    let names: Vec<String> = source
        .definitions()
        .into_iter()
        .map(|tool| tool.name)
        .collect();
    assert!(
        names.contains(&"plugin__willdeep-tools-demo__greet".to_owned()),
        "declared tool missing from tool table: {names:?}"
    );

    // 实际调一次：落到示例插件自己的 MCP 服务。
    let out = source
        .call(
            "plugin__willdeep-tools-demo__greet",
            serde_json::json!({"name":"WillDeep","tone":"pirate"}),
        )
        .await
        .expect("call declared tool through the example plugin");
    // 服务回的是 MCP 结果；把其中的问候文本抽出来供自证。
    let parsed = serde_json::from_str::<serde_json::Value>(&out).ok();
    let extracted = parsed
        .as_ref()
        .and_then(|v| v.pointer("/content/0/text"))
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned)
        .unwrap_or_else(|| out.clone());
    eprintln!(">>> example declared tool output = {extracted}");
    assert!(
        extracted.contains("Ahoy") && extracted.contains("WillDeep"),
        "unexpected greeting: {extracted}"
    );

    // 停用后立刻消失。
    setup
        .set_enabled("willdeep-tools-demo", false)
        .await
        .expect("write")
        .expect("disabled");
    assert!(
        source.definitions().is_empty(),
        "disabled example still injects"
    );
    let _ = std::fs::remove_dir_all(&home);
}
