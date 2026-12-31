import { useMutation } from "@tanstack/react-query";
import { CircleCheck, CircleAlert, Hand, MessageSquarePlus, Play, Stethoscope } from "lucide-react";
import { useState } from "react";
import { Permissions } from "./AutomationApproval";
import { AutomationConfirmDialog } from "./AutomationConfirmDialog";
import type { Translation } from "./automationMessages";
import { canGuide, canResume, canTakeOver, maxGuidance, safeText, type Operate, type Run, type View } from "./automationTypes";
import { createRequestId } from "./requestId";
import { scheduleJson } from "./scheduleTypes";

const executors = ["builtin", "codex", "agy", "claude"] as const;
type Report = {
  git: boolean;
  gh: boolean;
  login: "ok" | "unverified" | "mismatch" | "skipped";
  executors: Partial<Record<typeof executors[number], boolean>>;
};

function Result({ name, ok, hint, t }: { name: string; ok: boolean; hint: string; t: Translation }) {
  const Icon = ok ? CircleCheck : CircleAlert;
  return <li className={ok ? "is-ok" : "auto-caution"}>
    <Icon size={15} aria-hidden /><strong>{name}</strong><span>{ok ? t("toolReady") : hint}</span>
  </li>;
}

export function Diagnostics({ workspace, t }: { workspace: string; t: Translation }) {
  const check = useMutation({
    retry: false, gcTime: 0, networkMode: "always",
    mutationFn: () => scheduleJson<Report>("/api/automations", {
      method: "POST", credentials: "same-origin", redirect: "error", cache: "no-store",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ action: "diagnose", workspace, request_id: createRequestId() }),
    }),
  });
  const report = check.data;
  return <section className="auto-diagnostics" aria-label={t("diagnostics")}>
    <button type="button" disabled={check.isPending} onClick={() => check.mutate()}>
      <Stethoscope size={15} />{t(check.isPending ? "diagnosing" : "diagnostics")}
    </button>
    {check.isError && <span role="alert">{t("diagnoseFailed")}</span>}
    {report && <div role="status">
      <ul>
        <Result t={t} name={t("gitTool")} ok={report.git} hint={t("gitLaunch")} />
        <Result t={t} name={t("ghTool")} ok={report.gh} hint={t("ghLaunch")} />
        <Result t={t} name={t("ghLogin")} ok={report.login === "ok"} hint={t(report.login === "mismatch" ? "wrongLogin" : report.login === "skipped" ? "loginSkipped" : "loginFailed")} />
        {executors.map(name => report.executors[name] !== undefined &&
          <Result key={name} t={t} name={t(name)} ok={!!report.executors[name]} hint={t("executorMissing")} />)}
      </ul>
      <small>{t("diagnoseScope")}</small>
      <button type="button" onClick={() => check.reset()}>{t("hideReport")}</button>
    </div>}
  </section>;
}

type Props = { view: View; run: Run; t: Translation; operate: Operate; disabled: boolean; readOnly: boolean; quick?: boolean };

export function Intervention({ view, run, t, operate, disabled, readOnly, quick }: Props) {
  const [form, setForm] = useState<"guide" | "resume" | "takeover" | "release" | null>(null);
  const [text, setText] = useState("");
  const config = view.config;
  if (!config || readOnly) return null;
  const held = run.status === "manual_hold";
  const take = canTakeOver(view, run);
  const resume = quick && canResume(run) && run.revision === config.revision;
  const guide = canGuide(view, run);
  if (!held && !take && !resume && !guide) return null;
  const fields = { run_id: run.id, generation: run.generation, revision: config.revision };
  const remaining = maxGuidance - (run.guidance_length ?? 0) - (run.guidance_length ? 1 : 0);
  const guidance = text.trim();
  const valid = guidance && [...guidance].length <= remaining && safeText(guidance) === guidance;
  const close = () => setForm(null);
  const confirm = () => {
    if (disabled) return;
    if (form === "guide" && guide && valid) operate({ ...fields, action: "resume", guidance });
    else if (form === "resume" && resume) operate({ ...fields, action: "resume" });
    else if (form === "takeover" && take) operate({ ...fields, action: "takeover" });
    else if (form === "release" && held) operate({ ...fields, action: "release" });
    close();
  };
  const title = t(held ? "releaseHold" : "takeover");
  const numbers = (run.numbers ?? [run.number]).map(n => "#" + n).join(", ");
  return <div className="auto-intervention">
    {held && <div className="auto-held">
      <strong>{t("manual_hold")}</strong>
      {run.worktree ? <><span>{t("retainedTree")}</span><code>{run.worktree}</code></>
        : <span>{t("noTree")}</span>}
    </div>}
    {(form === "guide" && guide) || (form === "resume" && resume) ? <>
      {form === "guide" && <>
        <label>{t("guideText")}<textarea value={text} rows={3} onChange={event => setText(event.target.value)}
          placeholder={t("guideExample")} disabled={disabled} /></label>
        <p className="auto-note">{t("guideNote").replace("{limit}", String(remaining))}</p>
        {guidance && !valid && <p className="auto-caution">{t("guideInvalid")}</p>}
      </>}
      <Permissions approval={run.approval} binding={view.binding} config={config} t={t} />
      <p className="auto-caution">{t("resumeNote")} {run.automatic && config.auto_merge && t("autoMerge")}</p>
      <div className="schedule-actions">
        <button onClick={close}>{t("back")}</button>
        <button className="auto-primary" disabled={disabled || (form === "guide" && !valid)} onClick={confirm}>
          {t(form === "guide" ? "guideConfirm" : "resumeConfirm")}
        </button>
      </div>
    </> : <div className="schedule-actions">
      {resume && <button className="auto-primary" disabled={disabled} onClick={() => setForm("resume")}><Play size={14} />{t("continueRun")}</button>}
      {guide && <button disabled={disabled || remaining < 1} onClick={() => setForm("guide")}><MessageSquarePlus size={14} />{t("guideRun")}</button>}
      {(take || held) && <button disabled={disabled} onClick={() => setForm(held ? "release" : "takeover")}><Hand size={14} />{title}</button>}
    </div>}
    <AutomationConfirmDialog request={!disabled && ((form === "takeover" && take) || (form === "release" && held)) ? {
      title, message: [view.binding?.repo, numbers, t(held ? "releaseNote" : "takeoverNote")].join(" · "),
      confirmLabel: title, cancelLabel: t("cancelAction"), tone: "primary", onConfirm: confirm,
    } : null} onCancel={close} />
  </div>;
}
