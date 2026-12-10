//! `/context`：只读地估算一轮请求把模型窗口花在哪些地方。
//!
//! 数字全部来自本地 `token_estimate`，不发模型请求；MCP 一行是各服务
//! `tools/list` 目录的大小，而不是每轮固定携带的两个网关 schema。

use super::*;
use willdeep_core::ContextUsage;

pub(super) fn matches(prompt: &str) -> bool {
    prompt.trim() == "/context"
}

pub(super) fn run(
    app: &mut App,
    agent: &willdeep_core::Agent,
    messages: &[willdeep_core::Message],
    language: Language,
) {
    match agent.context_usage(messages) {
        Ok(usage) => app.append_transcript(report(&usage, language)),
        Err(error) => app.append_transcript(format!(
            "Error: {}: {error}",
            language.text(
                "无法估算上下文用量",
                "Could not estimate context usage",
                "コンテキスト使用量を見積もれません"
            )
        )),
    }
}

pub(super) fn report(usage: &ContextUsage, language: Language) -> String {
    let heading = language.text(
        "上下文用量（本地估算）",
        "Context usage (local estimate)",
        "コンテキスト使用量（ローカル推定）",
    );
    let mut lines = vec![format!("System: {heading}")];
    lines.push(format!(
        "  {:<14} {}",
        language.text("系统提示词", "System prompt", "システムプロンプト"),
        format_token_count(usage.system_prompt)
    ));
    lines.push(format!(
        "  {:<14} {}",
        language.text("工具 schema", "Tool schemas", "ツール schema"),
        format_token_count(usage.tools)
    ));
    if !usage.mcp_servers.is_empty() {
        let detail = usage
            .mcp_servers
            .iter()
            .map(|(name, tokens)| match tokens {
                Some(tokens) => format!("{name} {}", format_token_count(*tokens)),
                None => format!(
                    "{name} {}",
                    language.text("未连接", "not connected", "未接続")
                ),
            })
            .collect::<Vec<_>>()
            .join(" · ");
        lines.push(format!(
            "  {:<14} {detail}",
            language.text("MCP 目录", "MCP catalogs", "MCP カタログ")
        ));
    }
    lines.push(format!(
        "  {:<14} {}",
        language.text("对话历史", "Conversation history", "会話履歴"),
        format_token_count(usage.history)
    ));
    lines.push(format!(
        "  {:<14} {}",
        language.text("输出预留", "Output reserve", "出力予約"),
        format_token_count(usage.output_reserve)
    ));
    lines.push(format!(
        "  {:<14} {} / {} · {} {}",
        language.text("合计", "Total", "合計"),
        format_token_count(usage.total),
        format_token_count(usage.window),
        language.text("剩余", "remaining", "残り"),
        format_token_count(usage.remaining)
    ));
    lines.push(format!(
        "  {}",
        language.text(
            "MCP 为 tools/list 目录大小；历史按当前会话原文估算（压缩后的请求会更小）；实时计划/目标/预算未计入；数字为本地估算。",
            "MCP values are tools/list catalog sizes; history uses the current transcript and may shrink after compression; live plan/goal/budget state is not included; numbers are local estimates.",
            "MCP は tools/list のカタログサイズ。履歴は現在の会話原文で、圧縮後は小さくなります。実行時の計画・目標・予算は含みません。数値はローカル推定です。"
        )
    ));
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[test]
    fn matches_only_the_context_command() {
        assert!(matches("/context"));
        assert!(!matches("/contextual"));
        assert!(!matches("/mode"));
    }

    #[test]
    fn report_lists_components_and_totals() {
        let usage = ContextUsage {
            window: 1000,
            system_prompt: 100,
            tools: 200,
            mcp_servers: BTreeMap::from([
                ("docs".to_owned(), Some(50)),
                ("offline".to_owned(), None),
            ]),
            history: 30,
            output_reserve: 400,
            total: 730,
            remaining: 270,
        };
        let text = report(&usage, Language::En);
        for fragment in [
            "System prompt",
            "Tool schemas",
            "docs 50",
            "offline not connected",
            "Conversation history",
            "Output reserve",
            "730",
            "270",
        ] {
            assert!(text.contains(fragment), "{text}");
        }
    }
}
