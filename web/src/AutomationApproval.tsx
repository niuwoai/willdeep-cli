import { useState } from "react";
import { ShieldCheck } from "lucide-react";
import type { Translation } from "./automationMessages";
import { parseArgv, paths, safePath, safeText, validFailure, type Approval, type AutomationConfig, type Binding, type Decision, type Operate } from "./automationTypes";

export function Permissions({ approval, config, binding, t }: {
  approval: Approval; config?: AutomationConfig; binding: Binding | null; t: Translation;
}) {
  const external = config && Object.values(config.roles).some((route) => route.executor !== "builtin");
  return <div className="auto-grant">
    <h3><ShieldCheck size={16} />{t("authorized")}</h3>
    <dl className="auto-facts">
      {binding && <><dt>{t("target")}</dt><dd>{binding.host}/{binding.repo} <code>{binding.branch}</code> ({binding.login})</dd></>}
      <dt>{t("files")}</dt><dd><code>{safeText(approval.files.join("\n"))}</code></dd>
      <dt>{t("tests")}</dt><dd><code>{safeText(approval.test_files.join("\n"))}</code></dd>
      <dt>{t("command")}</dt><dd><code>{safeText(JSON.stringify(approval.command))}</code></dd>
      <dt>{t("signature")}</dt><dd><code>{safeText(approval.expected_failure)}</code></dd>
      <dt>{t("remote")}</dt><dd>{approval.allow_push ? t("push") : t("localOnly")}{approval.allow_pr && ` · ${t("openPR")}`}</dd>
      {config && <>
        <dt>{t("baseline")}</dt><dd>{t(config.approval)} · {t(`${config.approval}Note`)}</dd>
        <dt>{t("repairs")}</dt><dd>{config.max_repairs}</dd>
        <dt>{t("timeout")}</dt><dd>{config.timeout_secs}</dd>
        <dt>{t("tokens")}</dt><dd>{config.token_budget || t("noCap")}</dd>
      </>}
    </dl>
    {external && <p className="auto-caution">{t("externalNote")}</p>}
    <p>{t("limits")}</p>
  </div>;
}

export function AutomationApproval({ config, binding, programs, decision, t, disabled, operate, onBack }: {
  config: AutomationConfig; binding: Binding; programs?: string[]; decision: Decision; t: Translation;
  disabled: boolean; operate: Operate; onBack: () => void;
}) {
  // Only operator input can populate a grant. A brief is never an executable default.
  const [allowed, setAllowed] = useState("");
  const [tests, setTests] = useState("");
  const [argv, setArgv] = useState("");
  const [failure, setFailure] = useState("");
  const [push, setPush] = useState(false);
  const [pr, setPr] = useState(false);
  const [exclusive, setExclusive] = useState(false);
  const [review, setReview] = useState<Approval | null>(null);
  const files = paths(allowed);
  const testFiles = paths(tests);
  const command = parseArgv(argv, programs);
  const badPaths = files.length > 16 || !files.every(safePath);
  const subset = testFiles.every((path) => files.includes(path));
  const hasCode = testFiles.length > 0 && testFiles.length < files.length;
  const valid = !badPaths && hasCode && subset && command && validFailure(failure) && (!push || exclusive);
  if (review) return <div>
    <Permissions approval={review} binding={binding} config={config} t={t} />
    <div className="schedule-actions">
      <button disabled={disabled} onClick={() => setReview(null)}>{t("returnEdit")}</button>
      <button className="auto-primary" disabled={disabled} onClick={() => operate({ action: "approve", ...decision, approval: review })}>{t("approve")}</button>
    </div>
  </div>;
  return <form autoComplete="off" onSubmit={(event) => {
    event.preventDefault();
    if (disabled || !valid || !command) return;
    setReview({ files, test_files: testFiles, command, expected_failure: failure.trim(), allow_push: push, allow_pr: pr, exclusive_writer: exclusive });
  }}>
    <fieldset disabled={disabled}>
      <h3>{t("reviewTask")}</h3>
      <p className="auto-note">{t("filesNote")}</p>
      <div className="schedule-fields">
        <label>{t("files")}<textarea required rows={4} spellCheck={false} value={allowed} onChange={(event) => setAllowed(event.target.value)} /></label>
        <label>{t("tests")}<textarea required rows={4} spellCheck={false} value={tests} onChange={(event) => setTests(event.target.value)} /></label>
        {badPaths && <small role="alert" className="schedule-wide">{t("pathError")}</small>}
        {!subset && <small role="alert" className="schedule-wide">{t("subset")}</small>}
        {subset && !hasCode && <small className="schedule-wide">{t("missingCode")}</small>}
        <label className="schedule-wide">{t("command")}<input required spellCheck={false} value={argv} onChange={(event) => setArgv(event.target.value)} /></label>
        <small className="schedule-wide">{t("argv")}</small>
        {programs && <small className="schedule-wide">{programs.length ? `${t("runners")} ${programs.join(", ")}` : t("noRunner")}</small>}
        {argv && !command && <small role="alert" className="schedule-wide">{t("badCommand")}</small>}
        <label className="schedule-wide">{t("signature")}<input required value={failure} onChange={(event) => setFailure(event.target.value)} /></label>
        {failure && !validFailure(failure) && <small role="alert" className="schedule-wide">{t("badFailure")}</small>}
      </div>
      <label className="auto-check"><input type="checkbox" checked={push} onChange={(event) => {
        setPush(event.target.checked); setPr(false); setExclusive(false);
      }} />{t("push")}</label>
      <label className="auto-check"><input type="checkbox" checked={pr} disabled={!push} onChange={(event) => setPr(event.target.checked)} />{t("openPR")}</label>
      {push && <label className="auto-check"><input type="checkbox" checked={exclusive} required onChange={(event) => setExclusive(event.target.checked)} />{t("exclusive")}</label>}
      <p className="auto-caution">{t("trust")}</p>
      <div className="schedule-actions">
        <button type="button" onClick={onBack}>{t("back")}</button>
        <button className="auto-primary" disabled={!valid} type="submit">{t("inspect")}</button>
      </div>
    </fieldset>
  </form>;
}
