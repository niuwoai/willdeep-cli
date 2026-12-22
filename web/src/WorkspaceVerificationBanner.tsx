import { useState } from "react";
import { AlertTriangle, CheckCircle2, ChevronDown, ChevronUp, RefreshCw, X } from "lucide-react";
import type { Language } from "./i18n";
import {
  isDegradedVerificationStatus,
  recheckWorkspaceVerification,
  type WorkspaceVerificationStatus,
} from "./workspaceVerificationApi";
import "./workspaceVerificationBanner.css";

type BannerCopy = {
  degradedTitle: string;
  degradedHint: string;
  recoveredTitle: string;
  recheck: string;
  rechecking: string;
  showDetails: string;
  hideDetails: string;
  omittedIssues: (count: number) => string;
  dismiss: string;
  recheckFailed: string;
};

function bannerText(language: Language): BannerCopy {
  if (language === "zh-CN") {
    return {
      degradedTitle: "工作区 Git 验证异常，已进入只读模式",
      degradedHint: "仍可正常提问、查看代码和诊断问题；修复 Git 后点击重新检查或发送下一条消息即可自动恢复。",
      recoveredTitle: "工作区 Git 验证已恢复，原有写入与验证能力已重新启用。",
      recheck: "重新检查",
      rechecking: "检查中…",
      showDetails: "查看详情",
      hideDetails: "收起详情",
      omittedIssues: (count) => `另有 ${count} 项未展开异常`,
      dismiss: "关闭提示",
      recheckFailed: "重新检查失败",
    };
  }
  if (language === "ja") {
    return {
      degradedTitle: "ワークスペースの Git 検証に異常があるため読み取り専用モードです",
      degradedHint: "質問・コード閲覧・診断は引き続き可能です。Git を修復後、再チェックまたは次のメッセージ送信で自動復旧します。",
      recoveredTitle: "ワークスペースの Git 検証が復旧し、通常機能が再有効化されました。",
      recheck: "再チェック",
      rechecking: "確認中…",
      showDetails: "詳細を表示",
      hideDetails: "詳細を隠す",
      omittedIssues: (count) => `他 ${count} 件の異常`,
      dismiss: "閉じる",
      recheckFailed: "再チェックに失敗しました",
    };
  }
  return {
    degradedTitle: "Workspace Git verification degraded (read-only mode)",
    degradedHint: "You can still chat, inspect code, and diagnose issues. Repair Git, then click Recheck or send your next message to recover automatically.",
    recoveredTitle: "Workspace Git verification recovered; normal write and verification capabilities restored.",
    recheck: "Recheck",
    rechecking: "Checking…",
    showDetails: "Details",
    hideDetails: "Hide details",
    omittedIssues: (count) => `${count} more issue(s) omitted`,
    dismiss: "Dismiss",
    recheckFailed: "Recheck failed",
  };
}

export function WorkspaceVerificationBanner({
  workspace,
  language,
  status,
  onUpdated,
  onDismissRecovered,
}: {
  workspace: string;
  language: Language;
  status: WorkspaceVerificationStatus | null;
  onUpdated: (next: WorkspaceVerificationStatus) => void;
  onDismissRecovered: () => void;
}) {
  const [checking, setChecking] = useState(false);
  const [expanded, setExpanded] = useState(false);
  const [checkError, setCheckError] = useState("");

  if (!status) return null;
  const degraded = isDegradedVerificationStatus(status.status);
  const copy = bannerText(language);

  async function handleRecheck() {
    if (checking) return;
    setChecking(true);
    setCheckError("");
    try {
      const next = await recheckWorkspaceVerification(workspace || undefined);
      onUpdated(next);
    } catch (error) {
      setCheckError(error instanceof Error ? error.message : copy.recheckFailed);
    } finally {
      setChecking(false);
    }
  }

  if (!degraded) {
    return (
      <div className="workspace-verification-banner recovered" role="status">
        <div className="workspace-verification-header">
          <div className="workspace-verification-title-row">
            <CheckCircle2 size={15} aria-hidden="true" />
            <div className="workspace-verification-copy">
              <strong>{copy.recoveredTitle}</strong>
            </div>
          </div>
          <div className="workspace-verification-actions">
            <button type="button" aria-label={copy.dismiss} title={copy.dismiss} onClick={onDismissRecovered}>
              <X size={13} aria-hidden="true" />
            </button>
          </div>
        </div>
      </div>
    );
  }

  const issues = status.issues ?? [];
  const omitted = Math.max(0, (status.total_issues ?? issues.length) - issues.length);

  return (
    <div className="workspace-verification-banner degraded" role="status">
      <div className="workspace-verification-header">
        <div className="workspace-verification-title-row">
          <AlertTriangle size={15} aria-hidden="true" />
          <div className="workspace-verification-copy">
            <strong>{copy.degradedTitle}</strong>
            <p>{status.summary || copy.degradedHint}</p>
            {status.summary && <p>{copy.degradedHint}</p>}
          </div>
        </div>
        <div className="workspace-verification-actions">
          {issues.length > 0 && (
            <button type="button" onClick={() => setExpanded((current) => !current)}>
              {expanded ? <ChevronUp size={13} aria-hidden="true" /> : <ChevronDown size={13} aria-hidden="true" />}
              <span>{expanded ? copy.hideDetails : copy.showDetails}</span>
            </button>
          )}
          <button type="button" disabled={checking} onClick={() => { void handleRecheck(); }}>
            <RefreshCw size={13} aria-hidden="true" className={checking ? "workspace-verification-spin" : undefined} />
            <span>{checking ? copy.rechecking : copy.recheck}</span>
          </button>
        </div>
      </div>
      {checkError && <p className="workspace-verification-error" role="alert">{copy.recheckFailed}: {checkError}</p>}
      {expanded && issues.length > 0 && (
        <ul className="workspace-verification-details">
          {issues.map((issue, index) => (
            <li key={`${issue.kind}-${issue.path ?? index}`}>
              <code>{issue.kind}</code>
              {issue.path && <code>{issue.path}</code>}
              <span>{issue.diagnostic || issue.reason || ""}</span>
            </li>
          ))}
          {omitted > 0 && <li>{copy.omittedIssues(omitted)}</li>}
        </ul>
      )}
    </div>
  );
}
