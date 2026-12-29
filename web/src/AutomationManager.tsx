import { useEffect, useState } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import {
  Activity, Check, ExternalLink, FolderGit2, FolderOpen, GitBranch, MessageSquarePlus, Play, Plus, RefreshCw,
  ScanSearch, Search, ShieldCheck, Sparkles, Trash2,
} from "lucide-react";
import { AutomationApproval } from "./AutomationApproval";
import { AutomationConfirmDialog, type ConfirmDialogRequest } from "./AutomationConfirmDialog";
import { AutomationHistory } from "./AutomationHistory";
import { AutomationSettings } from "./AutomationSettings";
import { automationDetail, automationStatus, automationText, type Translation } from "./automationMessages";
import {
  briefFields, claimed, currentDecision, decisionFor, isActive, newAutomation, repositoryLink, safeText, verificationMode,
  type AutomationConfig, type AutomationOverview, type AvailableSkill, type AvailableWorkspace,
  type Binding, type Decision, type Item, type Operate, type TrackedProject, type View,
} from "./automationTypes";
import { createRequestId } from "./requestId";
import type { Language } from "./i18n";
import type { ScheduleWorkspace } from "./scheduleTypes";
import { scheduleJson, ScheduleRequestError } from "./scheduleTypes";
import type { WorkspaceAccess } from "./accessModes";
import { failureKey, useAutomation } from "./useAutomation";
import "./automations.css";

type ManagerProps = {
  workspace: string;
  workspaces: (ScheduleWorkspace & { access?: WorkspaceAccess })[];
  language: Language;
  onDirty: (value: boolean) => void;
  onPickFolder?: () => Promise<string | null>;
};

const overviewEndpoint = "/api/automations/overview";
const globalEndpoint = "/api/automations/global";
const localRequest = { credentials: "same-origin", redirect: "error", cache: "no-store" } as const;

type GlobalMutation =
  | { action: "add_project"; path: string }
  | { action: "remove_project"; workspace_id: string }
  | { action: "save_global"; skills: string[] };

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

function deliveryTargetLabel(target: "local" | "push" | "pr", t: Translation) {
  if (target === "local") return t("targetLocal");
  if (target === "push") return t("targetPush");
  return t("targetPr");
}

function CommentComposer({ item, binding, disabled, stale, onPost, t }: {
  item: Item; binding: Binding; disabled: boolean; stale: boolean;
  onPost: (body: string) => void; t: Translation;
}) {
  const defaultDraft = item.comment_draft?.trim() ?? "";
  const [body, setBody] = useState(defaultDraft);
  const commentLink = item.comment?.url && item.comment.url.startsWith(`https://${binding.host}/${binding.repo}/issues/${item.issue.number}`)
    ? item.comment.url
    : undefined;
  return <div className="auto-comment-box">
    {item.comment && <div className="auto-comment-status">
      <span className={`auto-comment-badge${item.comment.current ? " is-current" : ""}`}>
        {item.comment.current ? t("commentPostedBadge") : t("commentOutdatedBadge")}
      </span>
      {commentLink && <a href={commentLink} target="_blank" rel="noopener noreferrer">{t("viewComment")} <ExternalLink size={13} /></a>}
    </div>}
    <label className="auto-comment-field">
      {t("commentDraftLabel")}
      <textarea rows={3} value={body} disabled={disabled || stale} onChange={(event) => setBody(event.target.value)} />
    </label>
    <div className="schedule-actions">
      <button type="button" className="auto-primary" disabled={disabled || stale || !body.trim()} onClick={() => onPost(body.trim())}>
        <MessageSquarePlus size={14} />{item.comment ? t("repostComment") : t("postComment")}
      </button>
    </div>
  </div>;
}

function Inbox({ view, t, disabled, readOnly, operate, select, askConfirm }: {
  view: View; t: Translation; disabled: boolean; readOnly: boolean; operate: Operate;
  select: (selection: { decision: Decision; binding: Binding }) => void;
  askConfirm: (request: ConfirmDialogRequest) => void;
}) {
  const { items, config, binding } = view;
  if (!config || !binding) return <p className="auto-note">{t("bindFirst")}</p>;
  if (!items.length) return <p className="auto-note">{t("emptyInbox")}</p>;
  const target = config.delivery_target ?? "local";
  return items.map((item) => {
    const decision = decisionFor(item, config.revision);
    const taken = item.issue.blocked || claimed(view.runs, item.issue.number);
    const stale = item.base_sha !== binding.base_sha;
    return <details className="auto-entry" key={`${item.issue.number}-${item.fingerprint}-${config.revision}`}>
      <summary>
        <strong>#{item.issue.number}</strong> <bdi>{safeText(item.issue.title)}</bdi>{" "}
        <span className="auto-state" data-state={item.classification}>{t(taken ? "taken" : item.classification)}</span>
        {item.comment?.current && <span className="auto-comment-badge is-current">{t("commentPostedBadge")}</span>}
      </summary>
      <div className="auto-detail">
        <Brief item={item} binding={binding} t={t} />
        {stale && <p className="auto-caution">{t("changedBase")}</p>}
        {item.classification === "needs-human" && !taken && (
          <CommentComposer
            item={item}
            binding={binding}
            disabled={disabled || readOnly || isActive(view.scan?.status ?? "")}
            stale={stale}
            t={t}
            onPost={(body) => operate({ action: "comment", ...decision, body })}
          />
        )}
        <div className="schedule-actions">
          {!taken && !stale && item.classification === "ready" && (
            <button
              type="button"
              className="auto-primary"
              disabled={disabled || readOnly}
              onClick={() => askConfirm({
                title: t("quickRepairTitle"),
                message: t("quickRepairConfirm").replace("{target}", deliveryTargetLabel(target, t)).replace("{mode}", t(`verify_${verificationMode(config)}`)),
                confirmLabel: t("quickRepair"),
                cancelLabel: t("cancelAction"),
                tone: "primary",
                onConfirm: () => operate({
                  action: "approve",
                  ...decision,
                  approval: {
                    autonomous: true,
                    files: [],
                    test_files: [],
                    command: [],
                    expected_failure: "",
                    allow_push: target !== "local",
                    allow_pr: target === "pr",
                    exclusive_writer: target !== "local",
                  },
                }),
              })}
            >
              <Play size={14} />{t("quickRepair")}
            </button>
          )}
          {!taken && !stale && item.classification === "ready" && (
            <button disabled={disabled || readOnly} onClick={() => select({ decision, binding })}>
              {t("reviewTask")}
            </button>
          )}
          <button className="auto-stop" disabled={disabled || stale} onClick={() => askConfirm({
            title: t("confirmRejectTitle"),
            message: `#${item.issue.number} ${t("rejectConfirm")}`,
            confirmLabel: t("rejectTask"),
            cancelLabel: t("cancelAction"),
            tone: "danger",
            onConfirm: () => operate({ action: "reject", ...decision }),
          })}>{t("rejectTask")}</button>
        </div>
      </div>
    </details>;
  });
}

function pipelineIndex(stage: string): number {
  switch (stage) {
    case "fetch": return 0;
    case "triage": return 1;
    case "batchPlanning": return 3;
    case "comment": return 2;
    case "deliver":
    case "approved":
    case "checkout":
    case "planning":
    case "fallback":
    case "implement":
    case "repair":
    case "regression":
    case "test":
    case "verification": return 3;
    case "review":
    case "verified": return 4;
    case "push":
    case "create_pr":
    case "pr":
    case "ci":
    case "check_ci":
    case "awaiting_ci":
    case "merge": return 6;
    case "completed": return 5;
    default: return 0;
  }
}

function LivePipeline({ view, language, t }: { view: View; language: Language; t: Translation }) {
  const activeRun = view.runs.find((run) => isActive(run.status) || run.status === "awaiting_ci");
  const latestRun = activeRun ?? [...view.runs].sort((a, b) => b.updated_at - a.updated_at)[0];
  const scan = view.scan;
  const scanActive = scan ? isActive(scan.status) : false;
  if (!scanActive && !activeRun && !(scan?.steps?.length)) return null;

  const focusRun = activeRun ?? (!scanActive && latestRun && (!scan || latestRun.updated_at >= scan.updated_at) ? latestRun : undefined);
  const currentStage = focusRun ? (focusRun.stage || focusRun.status) : (scan?.stage || scan?.status || "fetch");
  const running = focusRun ? isActive(focusRun.status) : scanActive;
  const hasComment = scan?.steps?.some(step => step.stage === "comment");
  const batches = scan?.steps?.filter(step => step.stage === "batchPlanning" && step.message.startsWith("Batch ")) ?? [];
  const end = focusRun?.approval.allow_pr ? t("stageShip") : focusRun?.approval.allow_push ? t("targetPush") : t("targetLocal");
  const steps = focusRun ? [t("stageImplement"), t("stageReview"), end, ...(focusRun.merged || (focusRun.automatic && view.config?.auto_merge && focusRun.revision === view.config.revision) ? [t("merge")] : [])]
    : [t("stageFetch"), t("stageTriage"), ...(hasComment ? [t("stageComment")] : []), ...(batches.length || currentStage === "batchPlanning" ? [t("batchPlanning")] : [])];
  const completed = (focusRun?.status ?? scan?.status) === "completed";
  const activeIdx = completed ? steps.length : focusRun
    ? Math.max(0, pipelineIndex(currentStage) - 3)
    : Math.min(steps.length - 1, pipelineIndex(currentStage));
  const headline = focusRun
    ? `${(focusRun.numbers ?? [focusRun.number]).map(n => "#" + n).join(", ")} · ${automationStatus(language, focusRun.stage || focusRun.status)}${focusRun.message ? ` · ${automationDetail(t, focusRun.message)}` : ""}`
    : `${scan?.current_issue ? `#${scan.current_issue} · ` : ""}${automationStatus(language, scan?.stage || scan?.status || "running")}${scan?.message ? ` · ${automationDetail(t, scan.message)}` : ""}`;
  const timeline = focusRun ? focusRun.events : (scan?.steps ?? []).filter(step => !batches.includes(step));

  return <section className={`auto-pipeline${running ? " is-running" : ""}`} aria-label={t("livePipeline")}>
    <div className="auto-pipeline-head">
      <div className="auto-pipeline-title">
        <span className={`auto-pipeline-dot${running ? " is-pulsing" : ""}`} aria-hidden="true" />
        <strong>{t("livePipeline")}</strong>
        <span className="auto-pipeline-headline">{headline}</span>
      </div>
    </div>
    <ol className="auto-pipeline-steps">
      {steps.map((label, idx) => {
        const done = idx < activeIdx;
        const current = idx === activeIdx && (running || focusRun?.status === "awaiting_ci");
        return <li key={label} className={`auto-pipeline-step${done ? " is-done" : ""}${current ? " is-current" : ""}`}>
          <span className="auto-pipeline-num">{done ? <Check size={11} /> : idx + 1}</span>
          <span>{label}</span>
        </li>;
      })}
    </ol>
    {batches.length > 0 && <details className="auto-pipeline-log" open={batches.length <= 3}>
      <summary>{t("batchPlan")} ({batches.length})</summary>
      <ol>{batches.map(step => <li key={step.message}>{automationDetail(t, step.message)}</li>)}</ol>
    </details>}
    {timeline.length > 0 && <details className="auto-pipeline-log" open={running}>
      <summary>{t("recentSteps")} ({timeline.length})</summary>
      <ol className="auto-events">
        {timeline.slice(-8).reverse().map((event, i) => (
          <li key={`${event.at}-${event.stage}-${i}`}>
            <time>{new Date(event.at * 1000).toLocaleTimeString(language)}</time>
            <div><strong>{automationStatus(language, event.stage)}</strong> {automationDetail(t, event.message)}</div>
          </li>
        ))}
      </ol>
    </details>}
  </section>;
}

function Scan({ view, language, disabled, operate, askConfirm }: {
  view: View; language: Language; disabled: boolean; operate: Operate;
  askConfirm: (request: ConfirmDialogRequest) => void;
}) {
  const { scan, config } = view;
  const t = automationText(language);
  if (!config) return null;
  return <div className="auto-scan">
    {(config.auto_comment || config.auto_deliver) && <p className="auto-caution">{[config.auto_comment && t("autoComment"), config.auto_deliver && deliveryTargetLabel(config.delivery_target ?? "local", t)].filter(Boolean).join(" · ")}</p>}
    <div><span>{t(config.enabled ? "scheduled" : "manual")}</span>{scan && <><span className="auto-state" data-state={scan.status}>{automationStatus(language, scan.status)}</span><time>{new Date(scan.updated_at * 1000).toLocaleString(language)}</time>{scan.message && <p className="auto-note">{automationDetail(t, scan.message)}</p>}</>}</div>
    <div className="schedule-actions">
      {scan && isActive(scan.status) ? <button className="auto-stop" disabled={disabled || scan.status === "cancelling"} onClick={() => askConfirm({
        title: t("confirmStopScanTitle"),
        message: t("scanCancel"),
        confirmLabel: t("stopScan"),
        cancelLabel: t("cancelAction"),
        tone: "danger",
        onConfirm: () => operate({ action: "cancel_scan", scan_id: scan.id }),
      })}>{t("stopScan")}</button> : <>
        <button className="auto-primary" disabled={disabled} onClick={() => operate({ action: "scan", revision: config.revision, restart: false })}><ScanSearch size={16} />{scan?.next_page ? t("nextPage").replace("{n}", String(scan.next_page)) : t("scan")}</button>
        {!!scan?.next_page && <button disabled={disabled} onClick={() => askConfirm({
          title: t("confirmRestartScanTitle"),
          message: t("restartConfirm"),
          confirmLabel: t("restart"),
          cancelLabel: t("cancelAction"),
          tone: "danger",
          onConfirm: () => operate({ action: "scan", revision: config.revision, restart: true }),
        })}>{t("restart")}</button>}
      </>}
    </div>
  </div>;
}

function Repository({ project, projects, workspaces, language, onDirty, choose, onRemove, onRevoked, removing }: {
  project: TrackedProject;
  projects: TrackedProject[];
  workspaces: (ScheduleWorkspace & { access?: WorkspaceAccess })[];
  language: Language;
  onDirty: (value: boolean) => void;
  choose: (path: string) => void;
  onRemove: (project: TrackedProject) => void;
  onRevoked: (workspace: string) => void;
  removing: boolean;
}) {
  const workspace = project.workspace;
  const t = automationText(language);
  const [section, setSection] = useState<"inbox" | "history" | "config" | null>(null);
  const [draft, setDraft] = useState<AutomationConfig | null>(null);
  const [selection, setSelection] = useState<{ decision: Decision; binding: Binding } | null>(null);
  const [confirmRequest, setConfirmRequest] = useState<ConfirmDialogRequest | null>(null);
  const workspaceReadOnly = workspaces.find((entry) => entry.path === workspace)?.access === "read_only" || !project.writable;
  const clear = () => { setDraft(null); setSelection(null); };
  const { query, mutation, error, disabled, readOnly, operate, retry, uncertain } = useAutomation(workspace, workspaceReadOnly, (action) => {
    clear();
    if (action === "approve") setSection("history");
    if (action === "save" || action === "scan") setSection("inbox");
  });
  const loadError = query.error && failureKey(query.error, false);
  useEffect(() => {
    if (loadError === "denied") onRevoked(workspace);
  }, [loadError, onRevoked, workspace]);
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
  const runAfterDiscard = (next: () => void) => {
    if (mutation.isPending) return;
    const proceed = () => { clear(); mutation.reset(); next(); };
    if (!dirty) { proceed(); return; }
    setConfirmRequest({
      title: t("confirmDiscardTitle"),
      message: t("discardDraft"),
      confirmLabel: t("confirmDiscardAction"),
      cancelLabel: t("cancelAction"),
      tone: "danger",
      onConfirm: proceed,
    });
  };
  const item = view?.items.find((entry) => entry.issue.number === selection?.decision.number);
  const stale = error === "stale" || (draft && draft.revision !== (view?.config?.revision ?? 0)) || (selection && (!view || !currentDecision(view, selection.decision) || !item || item.issue.blocked || item.classification !== "ready" || claimed(view.runs, item.issue.number) || JSON.stringify(selection.binding) !== JSON.stringify(binding)));
  const refresh = async () => { if ((await query.refetch()).isSuccess) { if (stale || uncertain) clear(); mutation.reset(); } };
  const busy = disabled || !!stale || removing;
  return <>
    <div className="auto-repo-header">
      <div><p className="auto-kicker"><FolderGit2 size={15} />{t("selectedProject")}</p><h2>{binding ? `${binding.host}/${binding.repo}` : project.name || workspace.split(/[\\/]/).pop()}</h2><p className="auto-repo-meta"><code>{workspace}</code>{binding && <><span><GitBranch size={14} />{binding.branch}</span><span>{t("identity")} <bdi>{binding.login}</bdi></span></>}</p></div>
      <div className="auto-repo-controls">
        {projects.length > 1 && <label className="auto-project-select">{t("choose")}<select value={workspace} disabled={mutation.isPending} onChange={(event) => { const next = event.target.value; runAfterDiscard(() => choose(next)); }}>{projects.map((entry) => <option key={entry.workspace_id} value={entry.workspace}>{entry.name || entry.workspace.split(/[\\/]/).pop()}</option>)}</select></label>}
        <button type="button" className="auto-refresh" disabled={query.isFetching || mutation.isPending} onClick={() => void refresh()}><RefreshCw size={14} />{t("refresh")}</button>
        <button type="button" className="auto-remove-btn" disabled={mutation.isPending || removing} onClick={() => runAfterDiscard(() => setConfirmRequest({
          title: t("confirmRemoveTitle"),
          message: t("removeProjectConfirm"),
          confirmLabel: t("removeProject"),
          cancelLabel: t("cancelAction"),
          tone: "danger",
          onConfirm: () => onRemove(project),
        }))}><Trash2 size={14} />{t("removeProject")}</button>
      </div>
    </div>
    {query.isPending && <p role="status">{t("loading")}</p>}
    {loadError && <p role="alert">{t(loadError)}</p>}
    {view && <>
      {readOnly && <p className="schedule-notice" role="status">{t("workspaceReadOnly")}</p>}
      <nav className="schedule-filter-tabs" aria-label={t("automations")}>
        {(["inbox", "history", "config"] as const).map((key) => <button key={key} className="schedule-filter-tab" aria-pressed={tab === key} disabled={mutation.isPending} onClick={() => { if (tab !== key) runAfterDiscard(() => setSection(key)); }}>{t(key)}{key !== "config" && <span className="schedule-filter-count">{key === "inbox" ? view.items.length : view.runs.length}</span>}</button>)}
      </nav>
      {mutation.isPending && <p role="status">{t("working")}</p>}
      {mutation.isSuccess && <p role="status">{t(mutation.variables.action === "save" ? "saved" : mutation.variables.action === "reject" ? "rejected" : mutation.variables.action === "comment" ? "commentPosted" : "accepted")}</p>}
      {error && error !== "stale" && <p role="alert">{t(error)} {retry && !stale && <button onClick={retry}>{t("retrySame")}</button>}</p>}
      {stale && <p role="alert">{t("stale")} <button disabled={query.isFetching} onClick={() => void refresh()}>{t("recheck")}</button></p>}
      <LivePipeline view={view} language={language} t={t} />
      {tab === "config" && <AutomationSettings remotes={view.git_remotes} programs={view.verification_programs} workspace={workspace} config={config} t={t} readOnly={readOnly} pending={busy} onChange={setDraft} onSave={() => operate({ action: "save", config })} />}
      {tab === "inbox" && !selection && <><Scan view={view} language={language} disabled={busy} operate={operate} askConfirm={setConfirmRequest} /><Inbox view={view} t={t} readOnly={readOnly} disabled={busy} operate={operate} select={setSelection} askConfirm={setConfirmRequest} /></>}
      {selection && !stale && item && binding && <><h2>#{item.issue.number} <bdi>{safeText(item.issue.title)}</bdi></h2><details><summary>{t("scope")}</summary><Brief item={item} binding={binding} t={t} /></details><p>{t("base")} <code>{item.base_sha}</code></p><AutomationApproval config={config} binding={selection.binding} programs={view.verification_programs} decision={selection.decision} t={t} disabled={busy || readOnly} operate={operate} onBack={() => runAfterDiscard(() => {})} /></>}
      {tab === "history" && <AutomationHistory onSettings={() => setSection("config")} view={view} language={language} readOnly={readOnly} disabled={busy} operate={operate} />}
    </>}
    <AutomationConfirmDialog request={confirmRequest} onCancel={() => setConfirmRequest(null)} />
  </>;
}

function GlobalSkillsPanel({ available, selected, saving, saved, error, onSave, onDirty, t }: {
  available: AvailableSkill[];
  selected: string[];
  saving: boolean;
  saved: boolean;
  error: string | null;
  onSave: (skills: string[]) => void;
  onDirty: (dirty: boolean) => void;
  t: Translation;
}) {
  const [draft, setDraft] = useState<string[] | null>(null);
  const [filter, setFilter] = useState("");
  const current = draft ?? selected;
  const dirty = draft !== null && JSON.stringify(draft) !== JSON.stringify(selected);

  useEffect(() => {
    onDirty(dirty);
    return () => onDirty(false);
  }, [dirty, onDirty]);

  useEffect(() => {
    if (saved) setDraft(null);
  }, [saved]);

  const toggle = (identifier: string) => {
    const next = current.includes(identifier)
      ? current.filter((item) => item !== identifier)
      : [...current, identifier];
    setDraft(next);
  };

  const query = filter.trim().toLocaleLowerCase();
  const visible = available.filter((skill) =>
    !query
    || skill.identifier.toLocaleLowerCase().includes(query)
    || skill.name.toLocaleLowerCase().includes(query)
    || skill.description.toLocaleLowerCase().includes(query),
  );

  return <section className="auto-skills-panel">
    <div className="auto-section-heading">
      <div>
        <h2><Sparkles size={17} />{t("globalSkillsTitle")}</h2>
        <p>{t("globalSkillsHint")}</p>
      </div>
      <span className="auto-skills-count">{t("globalSkillsSelected").replace("{n}", String(current.length))}</span>
    </div>
    {available.length > 5 && <input
      className="auto-skills-filter"
      type="search"
      value={filter}
      placeholder={t("filterSkills")}
      aria-label={t("filterSkills")}
      onChange={(event) => setFilter(event.target.value)}
    />}
    {available.length === 0 ? <p className="auto-note">{t("noAvailableSkills")}</p> : <div className="auto-skills-grid">
      {visible.map((skill) => {
        const checked = current.includes(skill.identifier);
        return <label key={skill.identifier} className={`auto-skill-card${checked ? " is-selected" : ""}`}>
          <input type="checkbox" checked={checked} disabled={saving} onChange={() => toggle(skill.identifier)} />
          <span className="auto-skill-body">
            <span className="auto-skill-head">
              <strong>{skill.name}</strong>
              {skill.builtin && <span className="auto-skill-badge">{t("builtinBadge")}</span>}
            </span>
            <code>{skill.identifier}</code>
            {skill.description && <small>{skill.description}</small>}
          </span>
        </label>;
      })}
    </div>}
    {error && <p role="alert">{error}</p>}
    {saved && !dirty && <p role="status">{t("globalSkillsSaved")}</p>}
    <div className="auto-skills-actions">
      <button type="button" className="auto-primary" disabled={saving || !dirty} onClick={() => onSave(current)}>{t("saveGlobalSkills")}</button>
    </div>
  </section>;
}

function AddProjectPanel({ candidates, pending, error, onPickFolder, onAdd, onCancel, t }: {
  candidates: AvailableWorkspace[];
  pending: boolean;
  error: string | null;
  onPickFolder?: () => Promise<string | null>;
  onAdd: (path: string) => void;
  onCancel: () => void;
  t: Translation;
}) {
  const [path, setPath] = useState("");
  const [candidateFilter, setCandidateFilter] = useState("");
  const pick = async () => {
    if (!onPickFolder || pending) return;
    const picked = await onPickFolder();
    if (picked) {
      setPath(picked);
      onAdd(picked);
    }
  };
  const query = candidateFilter.trim().toLocaleLowerCase();
  const visibleCandidates = query
    ? candidates.filter((candidate) =>
      candidate.name.toLocaleLowerCase().includes(query)
      || candidate.path.toLocaleLowerCase().includes(query),
    )
    : candidates;
  return <section className="auto-add-panel" aria-label={t("addGitProjectTitle")}>
    <div className="auto-add-header">
      <div>
        <h2><FolderGit2 size={18} />{t("addGitProjectTitle")}</h2>
        <p className="auto-note">{t("addGitProjectHint")}</p>
      </div>
      <button type="button" onClick={onCancel} disabled={pending}>{t("cancelAction")}</button>
    </div>
    <form className="auto-add-form" onSubmit={(event) => {
      event.preventDefault();
      if (path.trim() && !pending) onAdd(path.trim());
    }}>
      <label className="auto-add-field">
        {t("folderPathLabel")}
        <input
          value={path}
          disabled={pending}
          placeholder={t("folderPathPlaceholder")}
          onChange={(event) => setPath(event.target.value)}
        />
      </label>
      <div className="auto-add-buttons">
        {onPickFolder && <button type="button" disabled={pending} onClick={() => void pick()}><FolderOpen size={15} />{t("pickFolder")}</button>}
        <button type="submit" className="auto-primary" disabled={pending || !path.trim()}><Plus size={15} />{t("addAction")}</button>
      </div>
    </form>
    {error && <p role="alert">{error}</p>}
    {candidates.length > 0 && <div className="auto-candidates">
      <div className="auto-candidates-header">
        <p className="auto-candidates-title">{t("registeredGitRepos")}</p>
        <div className="auto-candidates-search">
          <Search size={14} aria-hidden="true" />
          <input
            className="auto-candidates-filter"
            type="search"
            value={candidateFilter}
            disabled={pending}
            placeholder={t("searchRegisteredGitRepos")}
            aria-label={t("searchRegisteredGitRepos")}
            onChange={(event) => setCandidateFilter(event.target.value)}
          />
        </div>
      </div>
      {visibleCandidates.length === 0 ? (
        <p className="auto-note auto-candidates-empty" role="status">{t("noMatchingGitRepos")}</p>
      ) : (
        <div className="auto-candidates-list">
          {visibleCandidates.map((candidate) => (
            <button key={candidate.id} type="button" className="auto-candidate-item" disabled={pending} onClick={() => onAdd(candidate.path)}>
              <FolderGit2 size={14} />
              <span><strong>{candidate.name}</strong><small>{candidate.path}</small></span>
              <Plus size={14} />
            </button>
          ))}
        </div>
      )}
    </div>}
  </section>;
}

function ProjectRail({ projects, revoked, selected, skillCount, onSelect, onAddClick, t }: {
  projects: TrackedProject[];
  revoked: ReadonlySet<string>;
  selected: string;
  skillCount: number;
  onSelect: (path: string) => void;
  onAddClick: () => void;
  t: Translation;
}) {
  return <aside className="auto-project-rail" aria-label={t("projects")}>
    <div className="auto-rail-heading">
      <span>{t("projects")} <em className="auto-rail-count">{projects.length}</em></span>
      <button type="button" className="auto-rail-add" aria-label={t("addProject")} title={t("addProject")} onClick={onAddClick}><Plus size={14} /></button>
    </div>
    <button type="button" className={`auto-project-item${selected === "all" ? " active" : ""}`} aria-pressed={selected === "all"} onClick={() => onSelect("all")}><span className="auto-project-mark"><Activity size={15} /></span><span><strong>{t("allProjects")}</strong><small>{t("portfolioView")}</small></span></button>
    <button type="button" className={`auto-project-item${selected === "skills" ? " active" : ""}`} aria-pressed={selected === "skills"} onClick={() => onSelect("skills")}><span className="auto-project-mark"><Sparkles size={15} /></span><span><strong>{t("globalSkills")}</strong><small>{t("globalSkillsSelected").replace("{n}", String(skillCount))}</small></span><em>{skillCount}</em></button>
    {projects.map((project) => {
      const hidden = revoked.has(project.workspace);
      return <button key={project.workspace_id} type="button" className={`auto-project-item${selected === project.workspace ? " active" : ""}`} aria-pressed={selected === project.workspace} onClick={() => onSelect(project.workspace)}><span className="auto-project-mark"><FolderGit2 size={15} /></span><span><strong>{project.name}</strong><small>{hidden ? t("denied") : project.view?.binding ? `${project.view.binding.host}/${project.view.binding.repo}` : t("unbound")}</small></span><em>{hidden ? 0 : (project.view?.items.length ?? 0)}</em></button>;
    })}
  </aside>;
}

function Portfolio({ projects, language, onSelectProject, onAddClick }: {
  projects: TrackedProject[];
  language: Language;
  onSelectProject: (workspace: string) => void;
  onAddClick: () => void;
}) {
  const t = automationText(language);
  const ready = projects.reduce((count, project) => count + (project.view?.items.length ?? 0), 0);
  const active = projects.reduce((count, project) => count + (project.view?.runs.filter((run) => isActive(run.status)).length ?? 0), 0);
  const configured = projects.filter((project) => project.view?.config).length;
  return <section className="auto-portfolio">
    <header className="auto-portfolio-hero"><div><p className="auto-kicker"><Activity size={15} />{t("portfolioView")}</p><h1>{t("titleDelivery")}</h1><p>{t("portfolioIntro")}</p></div><div className="auto-portfolio-signal"><ShieldCheck size={18} /><span>{t("readOnlyDefault")}</span></div></header>
    <div className="auto-stat-strip"><div><strong>{projects.length}</strong><span>{t("projectCount")}</span></div><div><strong>{ready}</strong><span>{t("inboxCount")}</span></div><div><strong>{active}</strong><span>{t("activeCount")}</span></div><div><strong>{configured}</strong><span>{t("configuredCount")}</span></div></div>
    {projects.length === 0 ? <div className="auto-empty-state">
      <FolderGit2 size={28} />
      <h2>{t("emptyProjectsTitle")}</h2>
      <p className="auto-note">{t("emptyProjectsHint")}</p>
      <button type="button" className="auto-primary" onClick={onAddClick}><Plus size={15} />{t("addProject")}</button>
    </div> : <section className="auto-overview-section"><div className="auto-section-heading"><div><h2>{t("projectOverview")}</h2><p>{t("projectOverviewHint")}</p></div></div><div className="auto-project-grid">{projects.map((project) => <article key={project.workspace_id} className="auto-overview-card" onClick={() => onSelectProject(project.workspace)}><div className="auto-overview-card-top"><span className="auto-project-mark"><FolderGit2 size={16} /></span><span className="auto-health" /></div><h3>{project.name}</h3><p>{project.view?.binding ? `${project.view.binding.host}/${project.view.binding.repo}` : t("unbound")}</p><div className="auto-card-metrics"><span><b>{project.view?.items.length ?? 0}</b>{t("todoShort")}</span><span><b>{project.view?.runs.length ?? 0}</b>{t("runShort")}</span><span><b>{project.view?.config?.enabled ? "ON" : "—"}</b>{t("scheduleShort")}</span></div></article>)}</div></section>}
  </section>;
}

export function AutomationManager(props: ManagerProps) {
  const t = automationText(props.language);
  const local = location.protocol === "http:" && /^(localhost|127(?:\.\d{1,3}){3}|\[::1\])$/.test(location.hostname);
  if (!local) return <section className="auto-manager"><p role="alert">{t("localOnlyWeb")}</p></section>;
  return <AutomationProjects {...props} />;
}

function AutomationProjects({ workspace, workspaces, language, onDirty, onPickFolder }: ManagerProps) {
  const t = automationText(language);
  const client = useQueryClient();
  const [selection, setSelection] = useState<string>();
  const [adding, setAdding] = useState(false);
  const [revoked, setRevoked] = useState<ReadonlySet<string>>(() => new Set());
  const markRevoked = (path: string) => setRevoked((current) => current.has(path) ? current : new Set([...current, path]));

  const overviewQuery = useQuery({
    queryKey: ["automations-overview"],
    retry: false,
    gcTime: 0,
    queryFn: ({ signal }) => scheduleJson<AutomationOverview>(overviewEndpoint, { ...localRequest, signal }),
    refetchInterval: 15_000,
  });

  const globalMutation = useMutation({
    retry: false,
    gcTime: 0,
    networkMode: "always",
    mutationFn: (payload: GlobalMutation) =>
      scheduleJson<AutomationOverview>(globalEndpoint, {
        ...localRequest,
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ ...payload, request_id: createRequestId() }),
      }),
    onSuccess: (next, variables) => {
      client.setQueryData(["automations-overview"], next);
      if (variables.action === "add_project") {
        setAdding(false);
        if (next.added_workspace) setSelection(next.added_workspace);
      } else if (variables.action === "remove_project") {
        setSelection("all");
      }
    },
  });

  const projects = overviewQuery.data?.projects ?? [];
  const availableSkills = overviewQuery.data?.available_skills ?? [];
  const selectedSkills = overviewQuery.data?.global?.skills ?? [];
  const availableWorkspaces = overviewQuery.data?.available_workspaces ?? [];

  const defaultSelected = projects.some((project) => project.workspace === workspace)
    ? workspace
    : "all";
  const selected = selection && (selection === "all" || selection === "skills" || projects.some((p) => p.workspace === selection))
    ? selection
    : defaultSelected;
  const current = projects.find((project) => project.workspace === selected);

  const select = (path: string) => {
    if (path !== selected) {
      onDirty(false);
      setSelection(path);
    }
    setAdding(false);
  };

  const addError = globalMutation.isError && globalMutation.variables?.action === "add_project"
    ? (globalMutation.error instanceof ScheduleRequestError && globalMutation.error.status === 400
      ? t("notGitRepo")
      : t(failureKey(globalMutation.error, true)))
    : null;

  const skillError = globalMutation.isError && globalMutation.variables?.action === "save_global"
    ? t(failureKey(globalMutation.error, true))
    : null;

  const loadError = overviewQuery.error && failureKey(overviewQuery.error, false);

  return <section className="auto-manager">
    <div className="auto-shell">
      <ProjectRail
        projects={projects}
        revoked={revoked}
        selected={selected}
        skillCount={selectedSkills.length}
        onSelect={select}
        onAddClick={() => { globalMutation.reset(); setAdding(true); }}
        t={t}
      />
      <main className="auto-main">
        {overviewQuery.isPending && <p role="status">{t("loading")}</p>}
        {loadError && <p role="alert">{t(loadError)}</p>}
        {adding && <AddProjectPanel
          candidates={availableWorkspaces}
          pending={globalMutation.isPending}
          error={addError}
          onPickFolder={onPickFolder}
          onAdd={(path) => globalMutation.mutate({ action: "add_project", path })}
          onCancel={() => { globalMutation.reset(); setAdding(false); }}
          t={t}
        />}
        {!adding && !loadError && !overviewQuery.isPending && (
          selected === "skills" ? <GlobalSkillsPanel
            available={availableSkills}
            selected={selectedSkills}
            saving={globalMutation.isPending && globalMutation.variables?.action === "save_global"}
            saved={globalMutation.isSuccess && globalMutation.variables?.action === "save_global"}
            error={skillError}
            onSave={(skills) => globalMutation.mutate({ action: "save_global", skills })}
            onDirty={onDirty}
            t={t}
          /> : selected === "all" ? <>
            <Portfolio
              projects={projects}
              language={language}
              onSelectProject={select}
              onAddClick={() => { globalMutation.reset(); setAdding(true); }}
            />
            <GlobalSkillsPanel
              available={availableSkills}
              selected={selectedSkills}
              saving={globalMutation.isPending && globalMutation.variables?.action === "save_global"}
              saved={globalMutation.isSuccess && globalMutation.variables?.action === "save_global"}
              error={skillError}
              onSave={(skills) => globalMutation.mutate({ action: "save_global", skills })}
              onDirty={onDirty}
              t={t}
            />
          </> : current ? <Repository
            key={current.workspace_id}
            project={current}
            projects={projects}
            workspaces={workspaces}
            language={language}
            onDirty={onDirty}
            choose={select}
            onRemove={(project) => globalMutation.mutate({ action: "remove_project", workspace_id: project.workspace_id })}
            onRevoked={markRevoked}
            removing={globalMutation.isPending && globalMutation.variables?.action === "remove_project"}
          /> : null
        )}
      </main>
    </div>
  </section>;
}
