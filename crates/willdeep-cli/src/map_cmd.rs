use std::fmt::Write;
use std::path::Path;

use willdeep_core::code_map::{self, CodeMap, Kind};

use crate::{Cli, i18n::Language};

#[derive(Clone, Debug, clap::Args)]
pub(crate) struct MapArgs {
    /// Exact message, symbol, or workspace-relative path:line[:column].
    #[arg(required = true, num_args = 1..)]
    query: Vec<String>,
    /// Maximum number of locations (capped at 24).
    #[arg(long, default_value_t = code_map::DEFAULT_LIMIT)]
    limit: usize,
    /// Print one machine-readable object.
    #[arg(long)]
    json: bool,
}

pub(crate) async fn run(args: MapArgs, cli: &Cli) -> anyhow::Result<()> {
    let root = cli.workspace.as_deref().unwrap_or(Path::new("."));
    let result = code_map::lookup(root, &args.query.join(" "), args.limit).await?;
    if args.json || cli.json {
        println!("{}", serde_json::to_string(&result)?);
    } else {
        println!("{}", render(&result, crate::administrative_language(cli)?));
    }
    Ok(())
}

pub(crate) async fn interactive(root: &Path, query: &str, language: Language) -> String {
    match code_map::lookup(root, query, code_map::DEFAULT_LIMIT).await {
        Ok(map) => format!("System: {}", render(&map, language)),
        Err(error) => format!("Error: /map · {error}"),
    }
}

fn render(map: &CodeMap, lang: Language) -> String {
    let mut out = format!(
        "{} · {} {}",
        lang.text("代码定位", "Code map", "コード検索"),
        map.files_scanned,
        lang.text("个源码文件", "source files", "ソースファイル")
    );
    if map.partial {
        out.push_str(lang.text(" · 仅扫描部分源码", " · partial scan", " · 一部のみ検索"));
    }
    if map.more_results {
        out.push_str(lang.text(
            " · 已省略部分结果",
            " · more results omitted",
            " · 一部の結果を省略",
        ));
    }
    if map.hits.is_empty() {
        out.push_str(lang.text(
            "\n未找到匹配项。请核对大小写或相对路径。",
            "\nNo matches. Check case or the relative path.",
            "\n一致なし。大文字・小文字または相対パスを確認してください。",
        ));
    }
    for hit in &map.hits {
        let label = match hit.kind {
            Kind::Match => lang.text("命中", "Match", "一致"),
            Kind::Definition => lang.text("定义", "Definition", "定義"),
            Kind::Call => lang.text("调用", "Call", "呼出"),
            Kind::Reference => lang.text("引用", "Reference", "参照"),
            Kind::Test => lang.text("测试", "Test", "テスト"),
        };
        let _ = write!(out, "\n{label}  {}:{}", hit.path, hit.line);
        if let Some(name) = &hit.enclosing
            && hit.kind != Kind::Definition
        {
            let _ = write!(out, "  {name}");
        }
        if let Some(via) = &hit.via {
            let _ = write!(out, " → {via}");
        }
        let _ = write!(out, "\n      {}", hit.snippet);
    }
    out
}
