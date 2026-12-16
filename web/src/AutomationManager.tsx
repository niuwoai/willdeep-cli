import { useEffect, useState } from "react";
import { ExternalLink, GitBranch, RefreshCw, ScanSearch } from "lucide-react";
import { AutomationApproval } from "./AutomationApproval";
import { AutomationHistory } from "./AutomationHistory";
import { AutomationSettings } from "./AutomationSettings";
import { automationStatus, automationText, type Translation } from "./automationMessages";
import {
  briefFields, claimed, currentDecision, decisionFor, isActive, newAutomation, repositoryLink, safeText,
  type AutomationConfig, type Binding, type Decision, type Item, type Operate, type View,
} from "./automationTypes";
import { failureKey, useAutomation } from "./useAutomation";
import type { Language } from "./i18n";
import type { ScheduleWorkspace } from "./scheduleTypes";
import type { WorkspaceAccess } from "./accessModes";
import "./automations.css";

type ManagerProps = { workspace: string; workspaces: (ScheduleWorkspace & { access?: WorkspaceAccess })[]; language: Language; onDirty: (value: boolean) => void };
const sections = ["inbox", "history", "config"] as const;
type Section = typeof sections[number];
type Selection = { decision: Decision; binding: Binding };

function Brief({ item, binding, t }: { item: Item; binding: Binding | null; t: Translation }) {
  const url = repositoryLink(binding, item.issue.url, "issues", item.issue.number);
  return <>
    {url && <a href={url} target="_blank" rel="noopener noreferrer">{t("openIssue")} <ExternalLink size={14} /></a>}
    <dl className="auto-facts">
      <dt>{t("base")}</dt><dd><code>{item.base_sha}</code></dd>
      {briefFields.map((key) => <div className="auto-fact" key={key}><dt>{t(key)}</dt><dd>{safeText(item.brief[key] || t("unknown"))}</dd></div>)}
      {!!item.files.length && <><dt>{t("suggestedFiles")}</dt><dd><code>{safeText(item.files.join("\n"))}</code></dd></>}
    </dl>
  </>;
}

function Inbox({ view, t, disabled, readOnly, operate, select }: {
  view: View; t: Translation; disabled: boolean; readOnly: boolean; operate: Operate; select: (selection: Selection) => void;
}) {
  const { items, config, binding } = view;
  if (!config || !binding) return <p className="auto-note">{t("bindFirst")}</p>;
  if (!items.length) return <p className="auto-note">{t("emptyInbox")}</p>;
  return items.map((item) => {
    const decision = decisionFor(item, config.revision);
    const taken = item.issue.blocked || claimed(view.runs, item.issue.number);
    const stale = item.base_sha !== binding.base_sha;
    return <details className="auto-entry" key={`${item.issue.number}-${item.fingerprint}-${config.revision}`}>
      <summary><strong>#{item.issue.number}</strong> <bdi>{safeText(item.issue.title)}</bdi> <span className="auto-state" data-state={item.classification}>{t(taken ? "taken" : item.classification)}</span></summary>
      <div className="auto-detail">
        <Brief item={item} binding={binding} t={t} />
        {stale && <p className="auto-caution">{t("changedBase")}</p>}
        <div className="schedule-actions">
          {!taken && !stale && item.classification === "ready" && <button className="auto-primary" disabled={disabled || readOnly} onClick={() => select({ decision, binding })}>{t("reviewTask")}</button>}
          <button className="auto-stop" disabled={disabled || stale} onClick={() => {
            if (window.confirm(`#${item.issue.number} ${t("rejectConfirm")}`)) operate({ action: "reject", ...decision });
          }}>{t("rejectTask")}</button>
        </div>
      </div>
    </details>;
  });
}

function Scan({ view, language, disabled, operate }: { view: View; language: Language; disabled: boolean; operate: Operate }) {
  const { scan, config } = view;
  const t = automationText(language);
  if (!config) return null;
  return <div className="auto-scan">
    <div>
      <span>{t(config.enabled ? "scheduled" : "manual")}</span>
      {scan && <>
        <span className="auto-state" data-state={scan.status}>{automationStatus(language, scan.status)}</span>
        <time>{new Date(scan.updated_at * 1000).toLocaleString(language)}</time>
        {scan.message && <p className="auto-note">{safeText(scan.message)}</p>}
      </>}
    </div>
    <div className="schedule-actions">
      {scan && isActive(scan.status) ? <button className="auto-stop" disabled={disabled || scan.status === "cancelling"} onClick={() => {
        if (window.confirm(t("scanCancel"))) operate({ action: "cancel_scan", scan_id: scan.id });
      }}>{t("stopScan")}</button> : <>
        <button className="auto-primary" disabled={disabled} onClick={() => operate({ action: "scan", revision: config.revision, restart: false })}>
          <ScanSearch size={16} />{scan?.next_page ? t("nextPage").replace("{n}", String(scan.next_page)) : t("scan")}
        </button>
        {!!scan?.next_page && <button disabled={disabled} onClick={() => {
          if (window.confirm(t("restartConfirm"))) operate({ action: "scan", revision: config.revision, restart: true });
        }}>{t("restart")}</button>}
      </>}
    </div>
  </div>;
}

function Repository({ workspace, workspaces, language, onDirty, choose }: ManagerProps & { choose: (path: string) => void }) {
  const t = automationText(language);
  const [section, setSection] = useState<Section | null>(null);
  const [draft, setDraft] = useState<AutomationConfig | null>(null);
  const [selection, setSelection] = useState<Selection | null>(null);
  const workspaceReadOnly = workspaces.find((entry) => entry.path === workspace)?.access === "read_only";
  const clear = () => { setDraft(null); setSelection(null); };
  const { query, mutation, error, disabled, readOnly, operate, retry, uncertain } = useAutomation(workspace, workspaceReadOnly, (action) => {
    clear();
    if (action === "approve") setSection("history");
    if (action === "save") setSection("inbox");
  });
  const loadError = query.error && failureKey(query.error, false);
  const view = loadError === "denied" ? undefined : query.data;
  const binding = view?.binding;
  const tab = section ?? (view?.config ? "inbox" : "config");
  const config = draft ?? view?.config ?? newAutomation();
  const dirty = !!(draft || selection || uncertain || mutation.isPending);
  useEffect(() => {
    onDirty(dirty);
    if (!dirty) return;
    const warn = (event: BeforeUnloadEvent) => { event.preventDefault(); event.returnValue = true; };
    window.addEventListener("beforeunload", warn);
    return () => { window.removeEventListener("beforeunload", warn); onDirty(false); };
  }, [dirty, onDirty]);
  const discard = () => {
    if (mutation.isPending || (dirty && !window.confirm(t("discardDraft")))) return false;
    clear(); mutation.reset(); return true;
  };
  const item = view?.items.find((entry) => entry.issue.number === selection?.decision.number);
  const stale = error === "stale" || (draft && draft.revision !== (view?.config?.revision ?? 0)) ||
    (selection && (!view || !currentDecision(view, selection.decision) || !item || item.issue.blocked || item.classification !== "ready"
      || claimed(view.runs, item.issue.number) || JSON.stringify(selection.binding) !== JSON.stringify(binding)));
  const refresh = async () => {
    if ((await query.refetch()).isSuccess) {
      if (stale || uncertain) clear();
      mutation.reset();
    }
  };
  const busy = disabled || !!stale;
  return <>
    <div className="auto-workspace">
      <label>{t("choose")}<select value={workspace} disabled={mutation.isPending} onChange={(event) => {
        if (discard()) choose(event.target.value);
      }}>
        {workspaces.map((entry) => <option key={entry.id} value={entry.path}>{entry.name || entry.path.split(/[\\/]/).pop()}</option>)}
      </select></label>
      <button disabled={query.isFetching || mutation.isPending} onClick={() => void refresh()}><RefreshCw size={14} />{t("refresh")}</button>
    </div>
    {query.isPending && <p role="status">{t("loading")}</p>}
    {loadError && <p role="alert">{t(loadError)}</p>}
    {view && <>
      {binding && <div className="auto-binding"><strong>{binding.host}/{binding.repo}</strong><span><GitBranch size={14} />{binding.branch}</span><span>{t("identity")} <bdi>{binding.login}</bdi></span></div>}
      {readOnly && <p className="schedule-notice" role="status">{t("workspaceReadOnly")}</p>}
      <nav className="schedule-filter-tabs" aria-label={t("automations")}>
        {sections.map((key) => <button key={key} className="schedule-filter-tab" aria-pressed={tab === key} disabled={mutation.isPending} onClick={() => {
          if (tab !== key && discard()) setSection(key);
        }}>{t(key)}{key !== "config" && <span className="schedule-filter-count">{key === "inbox" ? view.items.length : view.runs.length}</span>}</button>)}
      </nav>
      {mutation.isPending && <p role="status">{t("working")}</p>}
      {mutation.isSuccess && <p role="status">{t(mutation.variables.action === "save" ? "saved" : mutation.variables.action === "reject" ? "rejected" : "accepted")}</p>}
      {error && error !== "stale" && <p role="alert">{t(error)} {retry && !stale && <button onClick={retry}>{t("retrySame")}</button>}</p>}
      {stale && <p role="alert">{t("stale")} <button disabled={query.isFetching} onClick={() => void refresh()}>{t("recheck")}</button></p>}
      {tab === "config" && <AutomationSettings workspace={workspace} config={config} t={t} readOnly={readOnly} pending={busy} onChange={setDraft} onSave={() => operate({ action: "save", config })} />}
      {tab === "inbox" && !selection && <>
        <Scan view={view} language={language} disabled={busy} operate={operate} />
        <Inbox view={view} t={t} readOnly={readOnly} disabled={busy} operate={operate} select={setSelection} />
      </>}
      {selection && !stale && item && binding && <>
        <h2>#{item.issue.number} <bdi>{safeText(item.issue.title)}</bdi></h2>
        <details><summary>{t("scope")}</summary><Brief item={item} binding={binding} t={t} /></details>
        <p>{t("base")} <code>{item.base_sha}</code></p>
        <AutomationApproval config={config} binding={binding} programs={view.verification_programs} decision={selection.decision} t={t} disabled={busy || readOnly} operate={operate} onBack={discard} />
      </>}
      {tab === "history" && <AutomationHistory view={view} language={language} readOnly={readOnly} disabled={busy} operate={operate} />}
    </>}
  </>;
}

export function AutomationManager(props: ManagerProps) {
  const { workspace, workspaces, language } = props;
  const [path, choose] = useState(workspace);
  const current = workspaces.find((entry) => entry.path === path) ?? workspaces[0];
  const t = automationText(language);
  const local = location.protocol === "http:" && /^(localhost|127(?:\.\d{1,3}){3}|\[::1\])$/.test(location.hostname);
  return <section className="auto-manager">
    <h1>{t("titleDelivery")}</h1><p className="auto-note">{t("introDelivery")}</p>
    {!local ? <p role="alert">{t("localOnlyWeb")}</p> : !current ? <p>{t("noWorkspace")}</p> :
      <Repository key={`${current.id}-${current.path}`} {...props} workspace={current.path} choose={choose} />}
  </section>;
}
