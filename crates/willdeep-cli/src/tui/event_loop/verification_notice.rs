//! Localized TUI status notice for workspace verification degradation/recovery.

use crate::i18n::Language;
use willdeep_core::VerificationState;

pub(super) fn format_verification_notice(state: &VerificationState, language: Language) -> String {
    if state.is_degraded_or_unavailable() {
        let summary = state.compact_summary();
        language.pick(
            format!(
                "⚠️ 工作区 Git 验证异常，已进入只读模式（{summary}）。仍可正常提问、查看代码和诊断问题；如需由 Agent 协助清理或临时写入，可直接告知并确认授权，修复后自动恢复。"
            ),
            format!(
                "⚠️ Workspace Git verification degraded; read-only mode active ({summary}). You can still chat, inspect code, and diagnose issues; ask the agent and confirm the prompt to temporarily unlock writes for cleanup, or repair Git to recover automatically."
            ),
            format!(
                "⚠️ ワークスペースの Git 検証に異常があるため読み取り専用モードです（{summary}）。質問・コード閲覧・診断は引き続き可能です。クリーンアップ等で一時的に書き込みを許可したい場合はエージェントに伝えて確認を承認してください。修復後は自動復旧します。"
            ),
        )
    } else {
        language
            .text(
                "工作区 Git 验证已恢复，正常能力已重新启用。",
                "Workspace Git verification recovered; normal capabilities restored.",
                "ワークスペースの Git 検証が復旧し、通常機能が再有効化されました。",
            )
            .to_owned()
    }
}
