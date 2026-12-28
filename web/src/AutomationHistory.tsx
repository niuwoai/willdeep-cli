import { useState } from "react";
import { ExternalLink } from "lucide-react";
import { Permissions } from "./AutomationApproval";
import { AutomationConfirmDialog } from "./AutomationConfirmDialog";
import { automationDetail, automationStatus, automationText } from "./automationMessages";
import { canResume, isActive, repositoryLink, safeText, type Operate, type Run, type View } from "./automationTypes";
import type { Language } from "./i18n";

type HistoryProps = { view: View; language: Language; readOnly: boolean; disabled: boolean; operate: Operate };

function Delivery({ run, view, language, readOnly, disabled, operate }: HistoryProps & { run: Run }) {
  const [confirm, setConfirm] = useState<"resume" | "check_ci" | null>(null);
  const [cancelDialog, setCancelDialog] = useState(false);
  const t = automationText(language);
  const label = (value: string) => automationStatus(language, value);
  const timestamp = (time: number) => new Date(time * 1000).toLocaleString(language);
  const link = repositoryLink(view.binding, run.pr_url, "pull");
  const occurrences = new Map<string, number>();
  const eventKey = (event: Run["events"][number]) => {
    const key = `${event.at}-${event.stage}`;
    const count = (occurrences.get(key) ?? 0) + 1;
    occurrences.set(key, count);
    return `${key}-${count}`;
  };
  // Keep the original evidence in the timeline, and summarize the confirmed
  // outcome using the recorded commits rather than parsing Runtime prose.
  const outcome = () => {
    if (run.status === "completed" && run.head_sha && run.verified === run.head_sha) {
      if (run.merged) return t("merged");
      if (run.verification_mode === "skip") return t("reviewOnly");
      if (!run.pushed && !run.approval.allow_push) return t("keptLocal");
      if (run.pushed === run.head_sha && !run.approval.allow_pr) return t("pushOnly");
      if (run.pushed === run.head_sha && run.pr_url) return t("ciPassed");
    }
    return automationDetail(t, run.message);
  };
  const pending = run.status === "awaiting_ci";
  const stale = !view.config || view.config.revision !== run.revision;
  const next = canResume(run) ? "resume" : pending ? "check_ci" : null;
  const request = (action: "cancel" | "resume" | "check_ci") => {
    if (!view.config || disabled || (action !== "cancel" && (action !== next || stale))) return;
    operate({ action, revision: view.config.revision, run_id: run.id, generation: run.generation });
    setConfirm(null);
  };
  return <details className="auto-entry">
    <summary><strong>{(run.numbers ?? [run.number]).map(n => "#" + n).join(", ")}</strong> <span className="auto-state" data-state={run.status}>{label(run.status)}</span> <time>{timestamp(run.updated_at)}</time></summary>
    <div className="auto-detail">
      <p><strong>{label(run.stage)}</strong> {outcome()}</p>
      <dl className="auto-facts">
        <dt>{t("base")}</dt><dd><code>{run.base_sha}</code></dd>
        {run.branch && <><dt>{t("branch")}</dt><dd><code>{run.local_branch ?? run.branch}</code></dd></>}
        {run.local_branch && run.local_branch !== run.branch && run.approval.allow_push && <><dt>{t("remoteBranch")}</dt><dd><code>{run.branch}</code></dd></>}
        {run.head_sha && <><dt>{t("candidate")}</dt><dd><code>{run.head_sha}</code></dd></>}
        {run.verification_mode && <><dt>{t("verificationMode")}</dt><dd>{t(`verify_${run.verification_mode}`)}</dd></>}
        {run.verified && <><dt>{t(run.verification_mode === "skip" || run.verification_mode === "ci_only" ? "reviewed" : "checked")}</dt><dd><code>{safeText(run.verified)}</code></dd></>}
        {run.pushed && <><dt>{t("pushed")}</dt><dd><code>{safeText(run.pushed)}</code></dd></>}
        <dt>{t("repairCount")}</dt><dd>{run.repairs}</dd>
        <dt>{t("usedTokens")}</dt><dd>{run.tokens?.toLocaleString(language) ?? t("unknownUsage")}</dd>
        {!!run.expires && <><dt>{t("expires")}</dt><dd>{timestamp(run.expires)}</dd></>}
      </dl>
      {link && <a href={link} target="_blank" rel="noopener noreferrer">{t("viewPR")} <ExternalLink size={14} /></a>}
      {!!run.events.length && <><h3>{t("events")}</h3><ol className="auto-events">
        {run.events.map((event) => <li key={eventKey(event)}>
          <time>{timestamp(event.at)}</time><div><strong>{label(event.stage)}</strong> {automationDetail(t, event.message)}</div>
        </li>)}
      </ol></>}
      {run.status === "interrupted" && !next && <p className="auto-caution">{t("reconcile")}</p>}
      {next && stale && <p className="auto-caution">{t("stale")}</p>}
      {confirm && next === confirm && !stale && !readOnly ? <>
        <Permissions approval={run.approval} binding={view.binding} config={view.config ?? undefined} t={t} />
        <p className="auto-caution">{t(confirm === "resume" ? "resumeNote" : "ciNote")}</p>
        <div className="schedule-actions">
          <button onClick={() => setConfirm(null)}>{t("back")}</button>
          <button className="auto-primary" disabled={disabled} onClick={() => request(confirm)}>{t(confirm === "resume" ? "resumeConfirm" : "ciConfirm")}</button>
        </div>
      </> : <>
        <details><summary>{t("authorized")}</summary><Permissions approval={run.approval} binding={stale ? null : view.binding} t={t} /></details>
        <div className="schedule-actions">
          {next && !stale && <button disabled={disabled || readOnly} onClick={() => setConfirm(next)}>{t(next === "resume" ? "resumeRun" : "checkCI")}</button>}
          {(pending || (isActive(run.status) && run.status !== "cancelling")) && <button className="auto-stop" disabled={disabled} onClick={() => setCancelDialog(true)}>{t("cancelRun")}</button>}
        </div>
      </>}
      <AutomationConfirmDialog
        request={cancelDialog ? {
          title: t("confirmCancelRunTitle"),
          message: `${(run.numbers ?? [run.number]).map(n => "#" + n).join(", ")} ${t("cancelConfirm")}`,
          confirmLabel: t("cancelRun"),
          cancelLabel: t("cancelAction"),
          tone: "danger",
          onConfirm: () => request("cancel"),
        } : null}
        onCancel={() => setCancelDialog(false)}
      />
    </div>
  </details>;
}

export function AutomationHistory(props: HistoryProps) {
  const runs = [...props.view.runs].sort((a, b) => b.updated_at - a.updated_at);
  if (!runs.length) return <p className="auto-note">{automationText(props.language)("emptyRuns")}</p>;
  return runs.map((run) => <Delivery key={`${run.id}-${run.generation}-${run.status}-${props.view.config?.revision}`} run={run} {...props} />);
}
