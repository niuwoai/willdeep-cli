use super::*;
use uuid::Uuid;
use willdeep_runtime_protocol::session_maintenance::*;

pub(super) fn proposed_hint(language: Language) -> &'static str {
    language.text(
        "有会话维护提议。当前轮结束后，用 /session maintenance 查看并确认。",
        "Session maintenance proposed. After this turn ends, review it with /session maintenance.",
        "セッションのメンテナンスが提案されました。ターン終了後に /session maintenance で確認してください。",
    )
}

fn action_label(language: Language, action: MaintenanceAction) -> &'static str {
    match action {
        MaintenanceAction::Compress => language.text(
            "压缩当前会话",
            "Compress this conversation",
            "このセッションを圧縮",
        ),
        MaintenanceAction::Archive => language.text(
            "归档当前会话（不删除历史）",
            "Archive this conversation (keep history)",
            "このセッションをアーカイブ（履歴は保持）",
        ),
    }
}

fn render_pending(language: Language, proposals: &[MaintenanceProposal]) -> String {
    if proposals.is_empty() {
        return language
            .text(
                "没有待处理的维护提议",
                "No pending maintenance proposals",
                "保留中のメンテナンス提案はありません",
            )
            .into();
    }
    proposals
        .iter()
        .map(|proposal| {
            let action = action_label(language, proposal.action);
            let id = proposal.id;
            match proposal.status {
                MaintenanceState::Applying => format!(
                    "{action} · {}\n/session maintenance dismiss {id}",
                    language.text(
                        "上次确认没有回执，请先检查会话状态",
                        "Previous confirmation has no receipt; check the conversation first",
                        "前回の確認結果が不明です。先にセッションを確認してください"
                    )
                ),
                _ => format!(
                    "{action}\n/session maintenance confirm {id}\n/session maintenance dismiss {id}"
                ),
            }
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

pub(super) async fn handle(
    arguments: &str,
    app: &App,
    session: &Session,
    runtime: &TuiRuntime,
) -> Result<String> {
    let language = app.language;
    let session_id = session.id;
    let result =
        match arguments.split_whitespace().collect::<Vec<_>>().as_slice() {
            [] => {
                let proposals = crate::daemon::runtime_operation(
                    &runtime.home,
                    LIST,
                    serde_json::json!(ListMaintenanceParams { session_id }),
                    None,
                )
                .await?;
                return Ok(render_pending(
                    language,
                    &serde_json::from_value::<Vec<MaintenanceProposal>>(proposals)?,
                ));
            }
            [verb @ ("confirm" | "dismiss"), id] => {
                if *verb == "confirm"
                    && (app.running || app.queued_prompts.iter().any(|item| item.remote.is_none()))
                {
                    return Ok(language
                        .text(
                            "当前轮仍在运行或有待发消息，未执行会话维护。",
                            "Maintenance was not run: this turn or queued input is still pending.",
                            "進行中または送信待ちのため、メンテナンスは実行されませんでした。",
                        )
                        .into());
                }
                let proposal_id = Uuid::parse_str(id).context("Invalid maintenance proposal ID")?;
                let operation = if *verb == "confirm" { CONFIRM } else { DISMISS };
                crate::daemon::runtime_operation(
                    &runtime.home,
                    operation,
                    serde_json::json!(ActOnMaintenanceParams {
                        session_id,
                        proposal_id
                    }),
                    None,
                )
                .await?
            }
            _ => return Ok(language
                .text(
                    "用法：/session maintenance [confirm <提议ID> | dismiss <提议ID>]",
                    "Usage: /session maintenance [confirm <proposal-id> | dismiss <proposal-id>]",
                    "使い方: /session maintenance [confirm <提案ID> | dismiss <提案ID>]",
                )
                .into()),
        };
    let proposal: MaintenanceProposal = serde_json::from_value(result)?;
    Ok(match proposal.status {
        MaintenanceState::CompressionQueued { .. } => language.text(
            "压缩已排队，完成后会显示结果。",
            "Compression queued. Its result will appear when it finishes.",
            "圧縮をキューに追加しました。完了後に結果が表示されます。",
        ),
        MaintenanceState::Archived => language.text(
            "会话已归档，历史仍保留。",
            "Conversation archived; its history is retained.",
            "セッションをアーカイブしました。履歴は保持されています。",
        ),
        MaintenanceState::Dismissed => language.text(
            "维护提议已关闭。",
            "Maintenance proposal dismissed.",
            "メンテナンス提案を却下しました。",
        ),
        _ => language.text(
            "维护尚未完成。",
            "Maintenance is not complete.",
            "メンテナンスは完了していません。",
        ),
    }
    .into())
}
