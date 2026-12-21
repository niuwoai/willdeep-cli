import { useEffect, useState } from "react";
import { useQueries } from "@tanstack/react-query";
import { Activity, ExternalLink, FolderGit2, GitBranch, RefreshCw, ScanSearch, ShieldCheck } from "lucide-react";
import { AutomationApproval } from "./AutomationApproval";
import { AutomationHistory } from "./AutomationHistory";
import { AutomationSettings } from "./AutomationSettings";
import { automationStatus, automationText, type Translation } from "./automationMessages";
import {
  briefFields, claimed, currentDecision, decisionFor, isActive, newAutomation, repositoryLink, safeText,
  type AutomationConfig, type Binding, type Decision, type Item, type Operate, type View,
} from "./automationTypes";
import type { Language } from "./i18n";
import type { ScheduleWorkspace } from "./scheduleTypes";
import { scheduleJson } from "./scheduleTypes";
import type { WorkspaceAccess } from "./accessModes";
import { failureKey, useAutomation } from "./useAutomation";
import "./automations.css";

type ManagerProps = { workspace: string; workspaces: (ScheduleWorkspace & { access?: WorkspaceAccess })[]; language: Language; onDirty: (value: boolean) => void };
const endpoint = "/api/automations";
const localRequest = { mode: "same-origin", redirect: "error", cache: "no-store" } as const;

type ProjectSnapshot = { workspace: string; name: string; view?: View; loading: boolean; error: boolean };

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
  view: View; t: Translation; disabled: boolean; readOnly: boolean; operate: Operate; select: (selection: { decision: Decision; binding: Binding }) => void;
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
          <button className="auto-stop" disabled={disabled || stale} onClick={() => { if (window.confirm(`#${item.issue.number} ${t("rejectConfirm")}`)) operate({ action: "reject", ...decision }); }}>{t("rejectTask")}</button>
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
    <div><span>{t(config.enabled ? "scheduled" : "manual")}</span>{scan && <><span className="auto-state" data-state={scan.status}>{automationStatus(language, scan.status)}</span><time>{new Date(scan.updated_at * 1000).toLocaleString(language)}</time>{scan.message && <p className="auto-note">{safeText(scan.message)}</p>}</>}</div>
    <div className="schedule-actions">
      {scan && isActive(scan.status) ? <button className="auto-stop" disabled={disabled || scan.status === "cancelling"} onClick={() => { if (window.confirm(t("scanCancel"))) operate({ action: "cancel_scan", scan_id: scan.id }); }}>{t("stopScan")}</button> : <>
        <button className="auto-primary" disabled={disabled} onClick={() => operate({ action: "scan", revision: config.revision, restart: false })}><ScanSearch size={16} />{scan?.next_page ? t("nextPage").replace("{n}", String(scan.next_page)) : t("scan")}</button>
        {!!scan?.next_page && <button disabled={disabled} onClick={() => { if (window.confirm(t("restartConfirm"))) operate({ action: "scan", revision: config.revision, restart: true }); }}>{t("restart")}</button>}
      </>}
    </div>
  </div>;
}

function Repository({ workspace, workspaces, language, onDirty, choose }: ManagerProps & { choose: (path: string) => void }) {
  const t = automationText(language);
  const [section, setSection] = useState<"inbox" | "history" | "config" | null>(null);
  const [draft, setDraft] = useState<AutomationConfig | null>(null);
  const [selection, setSelection] = useState<{ decision: Decision; binding: Binding } | null>(null);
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
  const discard = () => { if (mutation.isPending || (dirty && !window.confirm(t("discardDraft")))) return false; clear(); mutation.reset(); return true; };
  const item = view?.items.find((entry) => entry.issue.number === selection?.decision.number);
  const stale = error === "stale" || (draft && draft.revision !== (view?.config?.revision ?? 0)) || (selection && (!view || !currentDecision(view, selection.decision) || !item || item.issue.blocked || item.classification !== "ready" || claimed(view.runs, item.issue.number) || JSON.stringify(selection.binding) !== JSON.stringify(binding)));
  const refresh = async () => { if ((await query.refetch()).isSuccess) { if (stale || uncertain) clear(); mutation.reset(); } };
  const busy = disabled || !!stale;
  return <>
    <div className="auto-repo-header">
      <div><p className="auto-kicker"><FolderGit2 size={15} />{t("selectedProject")}</p><h2>{binding ? `${binding.host}/${binding.repo}` : workspace.split(/[\\/]/).pop()}</h2><p className="auto-repo-meta"><code>{workspace}</code>{binding && <><span><GitBranch size={14} />{binding.branch}</span><span>{t("identity")} <bdi>{binding.login}</bdi></span></>}</p></div>
      <div className="auto-repo-controls"><label className="auto-project-select">{t("choose")}<select value={workspace} disabled={mutation.isPending} onChange={(event) => { if (discard()) choose(event.target.value); }}>{workspaces.map((entry) => <option key={entry.id} value={entry.path}>{entry.name || entry.path.split(/[\\/]/).pop()}</option>)}</select></label><button className="auto-refresh" disabled={query.isFetching || mutation.isPending} onClick={() => void refresh()}><RefreshCw size={14} />{t("refresh")}</button></div>
    </div>
    {query.isPending && <p role="status">{t("loading")}</p>}
    {loadError && <p role="alert">{t(loadError)}</p>}
    {view && <>
      {readOnly && <p className="schedule-notice" role="status">{t("workspaceReadOnly")}</p>}
      <nav className="schedule-filter-tabs" aria-label={t("automations")}>
        {(["inbox", "history", "config"] as const).map((key) => <button key={key} className="schedule-filter-tab" aria-pressed={tab === key} disabled={mutation.isPending} onClick={() => { if (tab !== key && discard()) setSection(key); }}>{t(key)}{key !== "config" && <span className="schedule-filter-count">{key === "inbox" ? view.items.length : view.runs.length}</span>}</button>)}
      </nav>
      {mutation.isPending && <p role="status">{t("working")}</p>}
      {mutation.isSuccess && <p role="status">{t(mutation.variables.action === "save" ? "saved" : mutation.variables.action === "reject" ? "rejected" : "accepted")}</p>}
      {error && error !== "stale" && <p role="alert">{t(error)} {retry && !stale && <button onClick={retry}>{t("retrySame")}</button>}</p>}
      {stale && <p role="alert">{t("stale")} <button disabled={query.isFetching} onClick={() => void refresh()}>{t("recheck")}</button></p>}
      {tab === "config" && <AutomationSettings workspace={workspace} config={config} t={t} readOnly={readOnly} pending={busy} onChange={setDraft} onSave={() => operate({ action: "save", config })} />}
      {tab === "inbox" && !selection && <><Scan view={view} language={language} disabled={busy} operate={operate} /><Inbox view={view} t={t} readOnly={readOnly} disabled={busy} operate={operate} select={setSelection} /></>}
      {selection && !stale && item && binding && <><h2>#{item.issue.number} <bdi>{safeText(item.issue.title)}</bdi></h2><details><summary>{t("scope")}</summary><Brief item={item} binding={binding} t={t} /></details><p>{t("base")} <code>{item.base_sha}</code></p><AutomationApproval config={config} binding={selection.binding} programs={view.verification_programs} decision={selection.decision} t={t} disabled={busy || readOnly} operate={operate} onBack={discard} /></>}
      {tab === "history" && <AutomationHistory view={view} language={language} readOnly={readOnly} disabled={busy} operate={operate} />}
    </>}
  </>;
}

function ProjectRail({ projects, selected, onSelect, t }: { projects: ProjectSnapshot[]; selected: string; onSelect: (path: string) => void; t: Translation }) {
  return <aside className="auto-project-rail" aria-label={t("projects")}>
    <div className="auto-rail-heading"><span>{t("projects")}</span><span>{projects.length}</span></div>
    <button className={`auto-project-item${selected === "all" ? " active" : ""}`} aria-pressed={selected === "all"} onClick={() => onSelect("all")}><span className="auto-project-mark"><Activity size={15} /></span><span><strong>{t("allProjects")}</strong><small>{t("portfolioView")}</small></span></button>
    {projects.map((project) => <button key={project.workspace} className={`auto-project-item${selected === project.workspace ? " active" : ""}`} aria-pressed={selected === project.workspace} onClick={() => onSelect(project.workspace)}><span className="auto-project-mark"><FolderGit2 size={15} /></span><span><strong>{project.name}</strong><small>{project.error ? t("loadFailed") : project.view?.binding ? `${project.view.binding.host}/${project.view.binding.repo}` : t(project.loading ? "loading" : "unbound")}</small></span><em>{project.view?.items.length ?? 0}</em></button>)}
  </aside>;
}

function Portfolio({ projects, language }: { projects: ProjectSnapshot[]; language: Language }) {
  const t = automationText(language);
  const ready = projects.reduce((count, project) => count + (project.view?.items.length ?? 0), 0);
  const active = projects.reduce((count, project) => count + (project.view?.runs.filter((run) => isActive(run.status)).length ?? 0), 0);
  const configured = projects.filter((project) => project.view?.config).length;
  return <section className="auto-portfolio">
    <header className="auto-portfolio-hero"><div><p className="auto-kicker"><Activity size={15} />{t("portfolioView")}</p><h1>{t("portfolioTitle")}</h1><p>{t("portfolioIntro")}</p></div><div className="auto-portfolio-signal"><ShieldCheck size={18} /><span>{t("readOnlyDefault")}</span></div></header>
    <div className="auto-stat-strip"><div><strong>{projects.length}</strong><span>{t("projectCount")}</span></div><div><strong>{ready}</strong><span>{t("inboxCount")}</span></div><div><strong>{active}</strong><span>{t("activeCount")}</span></div><div><strong>{configured}</strong><span>{t("configuredCount")}</span></div></div>
    <section className="auto-overview-section"><div className="auto-section-heading"><div><h2>{t("projectOverview")}</h2><p>{t("projectOverviewHint")}</p></div></div><div className="auto-project-grid">{projects.map((project) => <article key={project.workspace} className="auto-overview-card"><div className="auto-overview-card-top"><span className="auto-project-mark"><FolderGit2 size={16} /></span><span className={`auto-health ${project.error ? "is-error" : project.loading ? "is-loading" : ""}`} /></div><h3>{project.name}</h3><p>{project.error ? t("loadFailed") : project.view?.binding ? `${project.view.binding.host}/${project.view.binding.repo}` : project.loading ? t("loading") : t("unbound")}</p><div className="auto-card-metrics"><span><b>{project.view?.items.length ?? 0}</b>{t("todoShort")}</span><span><b>{project.view?.runs.length ?? 0}</b>{t("runShort")}</span><span><b>{project.view?.config?.enabled ? "ON" : "—"}</b>{t("scheduleShort")}</span></div></article>)}</div></section>
  </section>;
}

export function AutomationManager(props: ManagerProps) {
  const t = automationText(props.language);
  const local = location.protocol === "http:" && /^(localhost|127(?:\.\d{1,3}){3}|\[::1\])$/.test(location.hostname);
  if (!local) return <section className="auto-manager"><p role="alert">{t("localOnlyWeb")}</p></section>;
  if (!props.workspaces.length) return <section className="auto-manager"><h1>{t("titleDelivery")}</h1><p>{t("noWorkspace")}</p></section>;
  return <AutomationProjects {...props} />;
}

function AutomationProjects({ workspace, workspaces, language, onDirty }: ManagerProps) {
  const t = automationText(language);
  // Deep links can mount before the conversation's workspace is restored.
  // Follow that initial selection until the user picks a project or the overview.
  const [selection, setSelected] = useState<string>();
  const selected = selection ?? (workspace || "all");
  const queries = useQueries({ queries: workspaces.map((project) => ({ queryKey: ["automations", project.path], retry: false, gcTime: 0, queryFn: ({ signal }: { signal: AbortSignal }) => scheduleJson<View>(`${endpoint}?${new URLSearchParams({ workspace: project.path })}`, { ...localRequest, signal }), refetchInterval: 15_000 })) });
  const projects: ProjectSnapshot[] = workspaces.map((project, index) => ({ workspace: project.path, name: project.name || project.path.split(/[\\/]/).pop() || project.path, view: queries[index]?.data, loading: queries[index]?.isPending ?? false, error: queries[index]?.isError ?? false }));
  const current = projects.find((project) => project.workspace === selected);
  const select = (path: string) => { if (path !== selected) { onDirty(false); setSelected(path); } };
  const showPortfolio = selected === "all";
  return <section className="auto-manager">
    {workspaces.length === 0 ? <><h1>{t("titleDelivery")}</h1><p>{t("noWorkspace")}</p></> : <div className="auto-shell">
      <ProjectRail projects={projects} selected={selected} onSelect={select} t={t} />
      <main className="auto-main">{showPortfolio ? <Portfolio projects={projects} language={language} /> : current ? <Repository workspace={current.workspace} workspaces={workspaces} language={language} onDirty={onDirty} choose={select} /> : null}</main>
    </div>}
  </section>;
}
