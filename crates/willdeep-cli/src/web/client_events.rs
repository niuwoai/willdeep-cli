//! 把 Runtime 输出投影成浏览器事件。
//!
//! 只带界面要显示的字段。模型名仅在事件自己带了的时候传下去，没有记录就留空。
use super::*;

pub(super) fn client_event(
    value: serde_json::Value,
    language: Language,
) -> Option<serde_json::Value> {
    let kind = value.get("type")?.as_str()?;
    if matches!(kind, "provider_retry_started" | "subagent_retry_started") {
        return Some(
            serde_json::json!({"type":kind,"label":language.text("正在重试", "Retrying", "再試行中")}),
        );
    }
    if kind == "assistant_text_delta" {
        let mut event = serde_json::json!({"type":kind,"text":value.get("text")?.as_str()?});
        // 模型名只在事件确实带了时才往下传；旧 Runtime 没有这个字段，留空。
        if let Some(model) = value
            .get("model")
            .and_then(|model| model.as_str())
            .map(str::trim)
            .filter(|model| !model.is_empty())
            && let Some(object) = event.as_object_mut()
        {
            object.insert(
                "model".to_owned(),
                serde_json::Value::String(model.to_owned()),
            );
        }
        return Some(event);
    }
    // 思维链增量与正文增量一样只带文本；前端做灰色「思考中」尾巴行，正文一来就隐藏。
    if kind == "reasoning_delta" {
        return Some(serde_json::json!({"type":kind,"text":value.get("text")?.as_str()?}));
    }
    if kind == "subagent_retry_wait" {
        let id = value.get("id")?.as_str()?.parse::<uuid::Uuid>().ok()?;
        let attempt = value.get("attempt")?.as_u64()?;
        let delay = value.get("delay_ms")?.as_u64()?;
        return Some(serde_json::json!({
            "type":kind, "id":id, "attempt":attempt, "delay_ms":delay,
            "label":format!("{} {} · {} {attempt} · {}s",
                language.text("子 Agent", "Subagent", "サブエージェント"),
                &id.to_string()[..8],
                language.text("等待重试", "Waiting to retry", "再試行を待機中"),
                delay.div_ceil(1000)),
        }));
    }
    if kind == "provider_retry_wait" {
        let delay = value
            .get("delay_ms")
            .and_then(|value| value.as_u64())
            .unwrap_or_default();
        return Some(serde_json::json!({
            "type":kind,
            "label":format!("{} · {}s", language.text("等待重试", "Waiting to retry", "再試行を待機中"), delay.div_ceil(1000)),
        }));
    }
    if matches!(kind, "usage_snapshot" | "subagent_usage") {
        return None;
    }
    let label = match kind {
        "turn_started" => {
            let turn = value.get("turn").and_then(|v| v.as_u64()).unwrap_or(1);
            match language {
                Language::ZhCn => format!("正在思考 · 第 {turn} 轮"),
                Language::En => format!("Thinking · turn {turn}"),
                Language::Ja => format!("思考中 · 第 {turn} ターン"),
            }
        }
        "model_request_started" => language
            .text("等待模型回复", "Waiting for model", "モデルの応答待ち")
            .to_owned(),
        "tool_requested" | "tool_completed"
            if value.get("name").and_then(|v| v.as_str()) == Some("run_command") =>
        {
            let action = if kind == "tool_requested" {
                language.text("正在执行命令", "Running command", "コマンド実行中")
            } else if value.get("is_error").and_then(|v| v.as_bool()) == Some(true) {
                language.text("命令失败", "Command failed", "コマンド失敗")
            } else {
                language.text("已执行命令", "Ran command", "コマンド実行済み")
            };
            match value
                .get("detail")
                .and_then(|v| v.as_str())
                .filter(|v| !v.is_empty())
            {
                Some(detail) => format!("{action}: {detail}"),
                None => action.to_owned(),
            }
        }
        "tool_requested" => format!(
            "{} {}",
            language.text("正在使用", "Using", "使用中"),
            value.get("name").and_then(|v| v.as_str()).unwrap_or("tool")
        ),
        "tool_completed" => format!(
            "{} {}",
            if value
                .get("is_error")
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
            {
                language.text("执行失败", "Failed", "実行失敗")
            } else {
                language.text("已完成", "Finished", "完了")
            },
            value.get("name").and_then(|v| v.as_str()).unwrap_or("tool")
        ),
        "compression_started" => language
            .text(
                "正在压缩上下文",
                "Compressing context",
                "コンテキストを圧縮中",
            )
            .to_owned(),
        "compression_completed" => language
            .text(
                "上下文压缩完成",
                "Context compressed",
                "コンテキストを圧縮しました",
            )
            .to_owned(),
        "usage" => language
            .text("正在整理结果", "Preparing result", "結果を整理中")
            .to_owned(),
        "route_decided" => language
            .text(
                "已选择执行路径",
                "Route selected",
                "実行ルートを選択しました",
            )
            .to_owned(),
        "verification_state_changed" => {
            let status = value
                .get("status")
                .and_then(|v| v.as_str())
                .unwrap_or("degraded");
            let summary = value
                .get("summary")
                .and_then(|v| v.as_str())
                .filter(|v| !v.is_empty());
            let label = if matches!(status, "degraded" | "unavailable") {
                match (language, summary) {
                    (Language::ZhCn, Some(detail)) => {
                        format!("工作区 Git 验证异常，已进入只读模式：{detail}")
                    }
                    (Language::En, Some(detail)) => {
                        format!("Workspace Git verification degraded (read-only): {detail}")
                    }
                    (Language::Ja, Some(detail)) => {
                        format!("ワークスペースの Git 検証が異常です（読み取り専用）：{detail}")
                    }
                    _ => language
                        .text(
                            "工作区 Git 验证异常，已进入只读模式",
                            "Workspace Git verification degraded (read-only)",
                            "ワークスペースの Git 検証が異常です（読み取り専用）",
                        )
                        .to_owned(),
                }
            } else {
                language
                    .text(
                        "工作区 Git 验证已恢复",
                        "Workspace Git verification recovered",
                        "ワークスペースの Git 検証が復旧しました",
                    )
                    .to_owned()
            };
            return Some(serde_json::json!({
                "type": kind,
                "label": label,
                "status": status,
                "can_read": value.get("can_read").and_then(|v| v.as_bool()).unwrap_or(true),
                "can_write": value.get("can_write").and_then(|v| v.as_bool()).unwrap_or(!matches!(status, "degraded" | "unavailable")),
                "can_verify": value.get("can_verify").and_then(|v| v.as_bool()).unwrap_or(status == "ready"),
                "summary": summary.unwrap_or_default(),
                "issues": value.get("issues").cloned().unwrap_or_else(|| serde_json::json!([])),
                "total_issues": value.get("total_issues").and_then(|v| v.as_u64()).unwrap_or(0),
            }));
        }
        "model_fallback" => language
            .text(
                "正在切换备用模型",
                "Switching to fallback model",
                "代替モデルに切り替え中",
            )
            .to_owned(),
        "background_wait" => language
            .text(
                "等待后台任务完成",
                "Waiting for background tasks",
                "バックグラウンドタスクを待機中",
            )
            .to_owned(),
        "turn_preempted" => language
            .text(
                "正在应用新指令",
                "Applying new instruction",
                "新しい指示を適用中",
            )
            .to_owned(),
        "background_shell_started" => language
            .text(
                "后台命令已启动",
                "Background command started",
                "バックグラウンドコマンドを開始しました",
            )
            .to_owned(),
        "background_shell_completed" => language
            .text(
                "后台命令已完成",
                "Background command finished",
                "バックグラウンドコマンドが完了しました",
            )
            .to_owned(),
        "subagent_queued" => language
            .text(
                "子代理已排队",
                "Subagent queued",
                "サブエージェントを待機列に追加",
            )
            .to_owned(),
        "subagent_started" => language
            .text(
                "子代理已启动",
                "Subagent started",
                "サブエージェントを開始しました",
            )
            .to_owned(),
        "subagent_completed" => language
            .text(
                "子代理已完成",
                "Subagent finished",
                "サブエージェントが完了しました",
            )
            .to_owned(),
        "subagent_turn_started" => {
            let turn = value.get("turn").and_then(|v| v.as_u64()).unwrap_or(1);
            match language {
                Language::ZhCn => format!("子代理正在思考 · 第 {turn} 轮"),
                Language::En => format!("Subagent thinking · turn {turn}"),
                Language::Ja => format!("サブエージェントが思考中 · 第 {turn} ターン"),
            }
        }
        "subagent_tool_requested" => language
            .text(
                "子代理正在使用工具",
                "Subagent using tool",
                "サブエージェントがツールを使用中",
            )
            .to_owned(),
        "subagent_tool_completed" => language
            .text(
                "子代理工具已完成",
                "Subagent tool finished",
                "サブエージェントのツールが完了しました",
            )
            .to_owned(),
        "subagent_verdict" => language
            .text(
                "子代理验收完成",
                "Subagent verification finished",
                "サブエージェントの検証が完了しました",
            )
            .to_owned(),
        "goal_continuation_injected" => language
            .text("继续推进目标", "Continuing goal", "目標の実行を継続中")
            .to_owned(),
        "goal_budget_limited" => language
            .text(
                "目标预算已达上限",
                "Goal budget reached",
                "目標の予算上限に達しました",
            )
            .to_owned(),
        "completed" => return Some(value),
        "workflow_updated" => {
            return Some(serde_json::json!({"type":kind, "workflow":value.get("workflow")}));
        }
        "assistant_text" => {
            let thought = value
                .get("text")
                .and_then(|v| v.as_str())
                .unwrap_or_default();
            let mut event =
                serde_json::json!({"type":"thought","text":super::truncate(thought,240)});
            if let Some(model) = value
                .get("model")
                .and_then(|model| model.as_str())
                .map(str::trim)
                .filter(|model| !model.is_empty())
                && let Some(object) = event.as_object_mut()
            {
                object.insert(
                    "model".to_owned(),
                    serde_json::Value::String(model.to_owned()),
                );
            }
            return Some(event);
        }
        _ => kind.to_owned(),
    };
    Some(serde_json::json!({
        "type":kind,
        "label":label,
        // 这一步具体在干什么。摘要在 `tool_detail` 那边就收敛并打码过了，这里
        // 只负责原样带出去——界面把它显示成一行淡色小字。
        "detail":(value.get("name").and_then(|item| item.as_str()) != Some("run_command"))
            .then(|| value.get("detail").and_then(|item| item.as_str())).flatten(),
        "id":value.get("id").and_then(|item| item.as_str()),
        "name":value.get("name").and_then(|item| item.as_str()),
        "is_error":value.get("is_error").and_then(|item| item.as_bool()),
        "plan_update":value.get("plan_update"),
        "ask_user":value.get("ask_user"),
        "child_proposal_id":(kind == "tool_completed" && value["name"] == "start_session" && value["is_error"] == false)
            .then(|| value["child_proposal_id"].as_str()?.parse::<uuid::Uuid>().ok()).flatten(),
    }))
}
