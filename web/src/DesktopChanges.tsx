import { AppSelect } from "./AppSelect";
import { memo, useDeferredValue, useEffect, useMemo, useRef, useState } from "react";
import { useQuery } from "@tanstack/react-query";
import { ChevronLeft, ChevronRight, FileDiff, RefreshCw, X } from "lucide-react";
import type { Language } from "./i18n";
import { desktopText } from "./desktopMessages";
import { readDesktop, staleChanges, useDesktopChanges, useUntrackedPage, useWorkspaceFileDiff, type ChangeSummary, type ChangedFile, type DiffArea } from "./useDesktopChanges";
import "./desktopWorkspace.css";

type RuntimeVersion = { desktop_version: string; runtime_version: string; protocol_version: string };

export function DesktopVersions({ language, version }: { language: Language; version: string }) {
  const t = desktopText(language);
  const runtime = useQuery({
    queryKey: ["desktop-runtime-version"],
    queryFn: ({ signal }) => readDesktop<RuntimeVersion>("/api/desktop/runtime", signal),
    refetchInterval: 30_000,
  });
  return <div className="desktop-versions" title={runtime.data && t.protocolVersion.replace("{version}", runtime.data.protocol_version)}>
    {(version || runtime.data) && <span>{t.desktopVersion.replace("{version}", runtime.data?.desktop_version ?? version)}</span>}
    {runtime.isError ? <span>{t.runtimeUnavailable}</span> : runtime.data && <span>{t.runtimeVersion.replace("{version}", runtime.data.runtime_version)}</span>}
  </div>;
}

type Labels = ReturnType<typeof desktopText>;
type Selection = { path: string; area: DiffArea };
export const MAX_DISPLAY_FILES = 500;

function formatOverflow(template: string, count: number, partial?: boolean) {
  return template
    .replace("{count}", (partial ? "≥" : "") + count)
    .replace("{limit}", String(MAX_DISPLAY_FILES));
}

function fileCount(t: Labels, summary: ChangeSummary) {
  return (summary.trackedOnly ? t.trackedFiles : t.changedFiles).replace("{count}", (summary.partial ? "≥" : "") + summary.count);
}

function Lines({ additions, deletions }: { additions: number; deletions: number }) {
  return <span className="desktop-change-lines">
    <span className="desktop-change-add">+{additions}</span>
    <span className="desktop-change-remove">−{deletions}</span>
  </span>;
}

export function DesktopChangesToggle({ language, summary, open, onToggle }: {
  language: Language; summary?: ChangeSummary; open: boolean; onToggle: () => void;
}) {
  const t = desktopText(language);
  // Keep the full count and path search inside the panel. Large generated
  // trees should never turn the toolbar into an untracked-file counter.
  const compact = summary && summary.count > MAX_DISPLAY_FILES;
  const count = !summary ? "" : !compact ? fileCount(t, summary)
    : summary.trackedCount > MAX_DISPLAY_FILES ? ""
    : summary.trackedCount ? fileCount(t, { ...summary, count: summary.trackedCount, trackedOnly: true })
    : t.untracked;
  const showLines = summary && summary.trackedCount > 0;
  const label = summary
    ? [t.changes, count, ...(showLines ? [t.trackedLines, "+" + summary.additions, "−" + summary.deletions] : []), summary.partial && t.partial].filter(Boolean).join(" ")
    : t.changes;
  return <button type="button" className="desktop-toolbar-button desktop-changes-toggle" title={label} aria-label={label}
    aria-expanded={open} aria-controls="desktop-changes" onClick={onToggle}>
    <FileDiff size={16} />
    <span className={count ? "desktop-changes-label" : undefined}>{t.changeLabel}</span>
    {count && <span className="desktop-changes-count">{count}</span>}
    {showLines && <Lines {...summary} />}
  </button>;
}

function areaStats(file: ChangedFile, area: DiffArea) {
  // Older hosts reported only totals. Never assign both patches to one area.
  const single = !file.staged || !file.unstaged;
  return {
    binary: file[area === "staged" ? "staged_binary" : "unstaged_binary"] ?? (single && file.binary),
    additions: file[area === "staged" ? "staged_additions" : "unstaged_additions"] ?? (single ? file.additions : undefined),
    deletions: file[area === "staged" ? "staged_deletions" : "unstaged_deletions"] ?? (single ? file.deletions : undefined),
  };
}

type PanelProps = {
  language: Language; workspace: string; session: string;
  query: ReturnType<typeof useDesktopChanges>; onClose: () => void;
  folders?: string[]; onAddProject?: () => void;
};

// A preview never rebinds the chat, and its diffs have no session attribution.
export function DesktopChangesPanel(props: PanelProps) {
  const [preview, setPreview] = useState("");
  const paths = [...new Set([props.workspace, ...(props.folders ?? [])])];
  const selected = paths.includes(preview) && preview !== props.workspace ? preview : "";
  const other = useDesktopChanges(selected, "", 0, Boolean(selected));
  const workspace = selected || props.workspace;
  const t = desktopText(props.language);
  const controls = (selected || props.query.data?.git === false) && (paths.length > 1 || props.onAddProject) && (
    <div className="desktop-changes-summary">
      {paths.length > 1 && <>
        <label className="changes-workspace">{t.previewWorkspace}
          <AppSelect value={workspace} title={workspace} onChange={event => setPreview(event.target.value)}>
            {paths.map(path => <option value={path} key={path}>{path}</option>)}
          </AppSelect>
        </label>
        <p>{t.previewHint}</p>
      </>}
      {props.onAddProject && <button type="button" className="desktop-toolbar-button" onClick={props.onAddProject}>{t.addProject}</button>}
    </div>
  );
  return <ChangesContent {...props} key={workspace} workspace={workspace} controls={controls}
    session={selected ? "" : props.session} query={selected ? other : props.query} />;
}

function ChangesContent({ language, workspace, session, query, onClose, controls }: PanelProps & {
  controls: React.ReactNode;
}) {
  const t = desktopText(language);
  const panel = useRef<HTMLElement>(null);
  useEffect(() => {
    const previous = document.activeElement;
    panel.current?.focus({ preventScroll: true });
    return () => { if (previous instanceof HTMLElement) previous.focus({ preventScroll: true }); };
  }, []);

  const [selection, setSelection] = useState<Selection | null>(null);
  const [filter, setFilter] = useState("");
  const search = useDeferredValue(filter.trim().toLowerCase());
  const snapshot = query.data?.snapshot;
  const summary = snapshot?.summary;
  const attributed = useMemo(() => new Set(session ? query.data?.session_paths : []), [session, query.data?.session_paths]);
  const area = selection?.area;
  const file = useMemo(() => selection ? snapshot?.groups[selection.area].find((row) => row.path === selection.path) : undefined,
    [snapshot, selection]);
  const binary = file && area && areaStats(file, area).binary;
  const diff = useWorkspaceFileDiff(workspace, session, snapshot?.id, binary ? undefined : file?.path, area);
  const groups = useMemo(() => {
    if (!snapshot) return null;
    const { staged, unstaged, untracked } = snapshot.groups;
    const remote = snapshot.untrackedTotal > untracked.length;
    const matches = (row: ChangedFile) => row.path.toLowerCase().includes(search) || row.old_path?.toLowerCase().includes(search);
    return {
      staged: search ? staged.filter(matches) : staged,
      unstaged: search ? unstaged.filter(matches) : unstaged,
      untracked: !remote && search ? untracked.filter(matches) : untracked,
      remote,
    };
  }, [snapshot, search]);
  const hasTracked = groups && (groups.staged.length > 0 || groups.unstaged.length > 0);
  const hasVisibleTracked = groups && (
    (groups.unstaged.length > 0 && groups.unstaged.length <= MAX_DISPLAY_FILES)
    || (groups.staged.length > 0 && groups.staged.length <= MAX_DISPLAY_FILES)
  );
  return <>
    <button type="button" className="desktop-changes-backdrop" aria-label={t.close} onClick={onClose} />
    <aside id="desktop-changes" className="desktop-changes" aria-label={t.changes} tabIndex={-1} ref={panel}
      onKeyDown={(event) => { if (event.key === "Escape") onClose(); }}>
      <header className="desktop-changes-heading">
        <h2>{t.changes}</h2>
        <button type="button" className="desktop-toolbar-button" disabled={!workspace || query.isFetching}
          title={t.refresh} aria-label={t.refresh} onClick={() => void query.refetch()}><RefreshCw size={15} /></button>
        <button type="button" className="desktop-toolbar-button" title={t.close} aria-label={t.close} onClick={onClose}><X size={17} /></button>
      </header>
      {controls}
      {summary && <div className="desktop-changes-summary">
        <strong>{fileCount(t, summary)}</strong>
        <span>{t.trackedLines}</span><Lines {...summary} />
        {summary.partial && <p role="status"><strong>{t.partial}</strong> {t.partialHint}</p>}
        {summary.trackedOnly && <p role={query.isError ? "alert" : "status"}>
          {query.isError ? t.failedUntracked : t.loadingUntracked}
        </p>}
        {summary.count > 0 && <input type="search" aria-label={t.filter} placeholder={t.filter} value={filter}
          onChange={(event) => { setFilter(event.target.value); setSelection(null); }} />}
      </div>}
      <div className="desktop-changes-body" aria-busy={query.isFetching && !summary?.trackedOnly}>
        {!workspace && <p className="desktop-changes-message">{t.noWorkspace}</p>}
        {workspace && query.isPending && <p role="status" className="desktop-changes-message">{t.loading}</p>}
        {query.isError && !summary?.trackedOnly && <p role="alert" className="desktop-changes-message">{t.failed}</p>}
        {query.data && !query.data.git && <p className="desktop-changes-message">{t.noGit}</p>}
        {summary?.count === 0 && !summary.partial && !summary.trackedOnly && <p className="desktop-changes-message">{t.empty}</p>}
        {groups && snapshot && snapshot.summary.count > 0 && <>
          {(["unstaged", "staged"] as const).map((group) => groups[group].length > 0 && <TrackedList key={group + search}
            t={t} rows={groups[group]} area={group} search={search} partial={snapshot.summary.partial} selection={selection} attributed={attributed} onSelect={setSelection} />)}
          {!snapshot.summary.trackedOnly && <UntrackedList key={search} snapshotId={snapshot.id} t={t} workspace={workspace} session={session} updatedAt={query.dataUpdatedAt}
            search={search} partial={snapshot.summary.partial} rows={groups.untracked} remote={groups.remote} total={snapshot.untrackedTotal} showEmpty={!hasTracked} />}
          {hasVisibleTracked && !file && <p className="desktop-changes-message">{t.pickFile}</p>}
        </>}
      </div>
      {file && area && <section className="desktop-change-detail" aria-label={t.fileDiff}>
        <div className="desktop-change-title">
          <h3 title={file.path}>{file.path}</h3>
          <button type="button" className="desktop-toolbar-button" title={t.closeDiff} aria-label={t.closeDiff}
            onClick={() => setSelection(null)}><X size={14} /></button>
        </div>
        {attributed.has(file.path) && <p className="desktop-change-scope">{t.attributionScope}</p>}
        {file.staged && file.unstaged ? <div className="desktop-change-areas" role="group" aria-label={t.fileDiff}>
          <button type="button" aria-pressed={area === "staged"} onClick={() => setSelection({ path: file.path, area: "staged" })}>{t.staged}</button>
          <button type="button" aria-pressed={area === "unstaged"} onClick={() => setSelection({ path: file.path, area: "unstaged" })}>{t.unstaged}</button>
        </div> : <p className="desktop-change-scope">{t[area]}</p>}
        {binary && <p className="desktop-changes-message">{t.binary}</p>}
        {!binary && diff.isPending && <p role="status" className="desktop-changes-message">{t.loading}</p>}
        {diff.isError ? <p role="alert" className="desktop-changes-message">{staleChanges(diff.error) ? t.staleSnapshot : t.failed}</p>
          : diff.data && (diff.data.content ? <Patch key={area + file.path + snapshot?.id} t={t} content={diff.data.content} /> : <p className="desktop-changes-message">{t.noDiff}</p>)}
      </section>}
    </aside>
  </>;
}

function Pager({ t, offset, count, size, more, onPage }: {
  t: Labels; offset: number; count: number; size: number; more: boolean; onPage: (offset: number) => void;
}) {
  if (!offset && !more) return null;
  const current = Math.floor(offset / size) + 1;
  return <div className="desktop-changes-pages">
    <button type="button" aria-label={t.previous} title={t.previous} disabled={!offset}
      onClick={() => onPage(Math.max(0, offset - size))}><ChevronLeft size={15} /></button>
    <span>{current} / {Math.max(1, Math.ceil(count / size))}</span>
    <button type="button" aria-label={t.next} title={t.next} disabled={!more}
      onClick={() => onPage(offset + size)}><ChevronRight size={15} /></button>
  </div>;
}

const TrackedList = memo(function TrackedList({ t, rows, area, search, partial, selection, attributed, onSelect }: {
  t: Labels; rows: ChangedFile[]; area: DiffArea; search: string; partial: boolean; selection: Selection | null;
  attributed: Set<string>; onSelect: (next: Selection) => void;
}) {
  const title = area === "unstaged" ? t.unstagedGroup : t.staged;
  const size = 50;
  const [start, setStart] = useState(0);
  const offset = start >= rows.length ? 0 : start;
  const tooMany = rows.length > MAX_DISPLAY_FILES;
  return <section aria-label={title}>
    <div className="desktop-changes-group">
      <h3>{title} <span>{rows.length}</span></h3>
      {!tooMany && <Pager t={t} offset={offset} count={rows.length} size={size} more={offset + size < rows.length} onPage={setStart} />}
    </div>
    {tooMany
      ? <p className="desktop-changes-message">{formatOverflow(search ? t.tooManyMatches : t.tooManyFiles, rows.length, partial)}</p>
      : <ul className="desktop-changes-list">
      {rows.slice(offset, offset + size).map((row) => {
        const { binary, additions, deletions } = areaStats(row, area);
        const path = row.old_path ? row.old_path + " → " + row.path : row.path;
        return <li key={row.path}>
          <button type="button" aria-pressed={selection?.area === area && selection.path === row.path} title={path}
            onClick={() => onSelect({ path: row.path, area })}>
            <span className="desktop-change-path">{path}</span>
            {attributed.has(row.path) && <span className="desktop-change-session" title={t.fromSession} aria-label={t.fromSession}>●</span>}
            {binary ? <span>{t.binary}</span> : additions !== undefined && deletions !== undefined && <Lines additions={additions} deletions={deletions} />}
          </button>
        </li>;
      })}
    </ul>}
  </section>;
});

const UntrackedList = memo(function UntrackedList({ t, workspace, session, snapshotId, updatedAt, search, partial, rows, remote, total, showEmpty }: {
  t: Labels; workspace: string; session: string; snapshotId: string; updatedAt: number; search: string; partial: boolean;
  rows: ChangedFile[]; remote: boolean; total: number; showEmpty: boolean;
}) {
  const [start, setStart] = useState(0);
  const [ready, setReady] = useState(!search);
  // The list is keyed by search, so a new filter cancels the previous page
  // and resets its offset. Never scan a large repo on every keystroke.
  useEffect(() => {
    if (!remote || !search) return;
    const timer = window.setTimeout(() => setReady(true), 250);
    return () => window.clearTimeout(timer);
  }, [remote, search]);
  const offset = !search && start >= total ? 0 : start;
  const needsPage = remote && (offset > 0 || !!search);
  const query = useUntrackedPage(workspace, session, snapshotId, updatedAt, offset, search, needsPage && ready);
  const page = needsPage ? query.data : undefined;
  const size = remote ? Math.max(1, rows.length) : 100;
  const count = page?.count ?? (remote ? total : rows.length);
  const visible = page?.rows ?? rows.slice(offset, offset + size);
  if (needsPage && query.isError) return <p role="alert" className="desktop-changes-message">
    {staleChanges(query.error) ? t.staleSnapshot : t.failed}
  </p>;
  if (needsPage && !page) return <p role="status" className="desktop-changes-message">{t.loading}</p>;
  if (!count && !page?.partial) return showEmpty ? <p className="desktop-changes-message">{t.noMatches}</p> : null;
  const tooMany = count > MAX_DISPLAY_FILES;
  return <section aria-label={t.untracked}>
    <div className="desktop-changes-group">
      <h3>{t.untracked} <span>{count}</span></h3>
      {!tooMany && <Pager t={t} offset={page?.offset ?? offset} count={count} size={size}
        more={page?.more ?? offset + size < count} onPage={setStart} />}
    </div>
    {tooMany
      ? <p className="desktop-changes-message">{formatOverflow(search ? t.tooManyMatches : t.tooManyUntracked, count, page?.partial ?? partial)}</p>
      : <>
        <p className="desktop-change-scope">{t.pathsOnly}</p>
        {page?.partial && <p className="desktop-change-scope" role="status">{t.partial}</p>}
        <ul className="desktop-changes-list">
          {visible.map((row) => <li key={row.path} className="desktop-untracked-path">{row.path}</li>)}
        </ul>
      </>}
  </section>;
});

const Patch = memo(function Patch({ content, t }: { content: string; t: Labels }) {
  const [offset, setOffset] = useState(0);
  const size = 500;
  const lines = useMemo(() => content.replace(/\n$/, "").split("\n"), [content]);
  return <>
    <Pager t={t} offset={offset} count={lines.length} size={size} more={offset + size < lines.length} onPage={setOffset} />
    <pre key={offset} className="desktop-patch">{lines.slice(offset, offset + size).map((line, index) => {
      const kind = line.startsWith("@@") ? "hunk" : line.startsWith("+") && !line.startsWith("+++ ") ? "add" : line.startsWith("-") && !line.startsWith("--- ") ? "remove" : "";
      return <span className={kind} key={index}>{line}{"\n"}</span>;
    })}</pre>
  </>;
});
