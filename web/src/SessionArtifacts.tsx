import { useEffect, useRef, useState } from "react";
import { useInfiniteQuery } from "@tanstack/react-query";
import { Archive, Download, FileJson, FileText, Images, ImageOff, Play, RefreshCw, X } from "lucide-react";
import type { Language } from "./i18n";
import { TaskFilePreview, type TaskFile } from "./SessionArtifactFile";
import "./sessionArtifacts.css";

const labels = {
  "zh-CN": {
    title: "产物", close: "关闭产物栏", refresh: "刷新产物", loading: "正在读取产物…",
    empty: "这次会话还没有产物", hint: "这里会显示已保存的任务文件、生成的图片和交付的成片。",
    task: "任务", materials: "中间产物", final: "交付文件", zip: "下载本任务全部文件和历史版本", production: "成片交付", gallery: "会话图片",
    truncated: "仅显示前 256 KB，下载可查看全文。", textOnly: "PDF 文字预览",
    error: "无法读取产物，请刷新重试。", partial: "部分成片暂时无法读取。", failed: "预览不可用",
    image: "图片", episode: "第 {n} 集", manifest: "交付清单", records: "制作记录",
    download: "下载", dismiss: "关闭预览", more: "显示更多", open: "预览",
  },
  en: {
    title: "Artifacts", close: "Close artifacts", refresh: "Refresh artifacts", loading: "Loading artifacts…",
    empty: "No artifacts yet", hint: "Saved task files, generated images and finished videos appear here.",
    task: "Task", materials: "Materials", final: "Deliverable", zip: "Download all task files and versions", production: "Video delivery", gallery: "Session images",
    truncated: "Showing the first 256 KB. Download for the full text.", textOnly: "PDF text preview",
    error: "Could not load artifacts. Refresh to retry.", partial: "Some videos are unavailable.", failed: "Preview unavailable",
    image: "Image", episode: "Episode {n}", manifest: "Delivery manifest", records: "Production records",
    download: "Download", dismiss: "Close preview", more: "Show more", open: "Preview",
  },
  ja: {
    title: "成果物", close: "成果物を閉じる", refresh: "成果物を更新", loading: "成果物を読み込み中…",
    empty: "まだ成果物はありません", hint: "保存済みのファイル、生成した画像、納品済みの動画がここに表示されます。",
    task: "タスク", materials: "中間成果物", final: "納品ファイル", zip: "全ファイルとすべての版をダウンロード", production: "動画の納品", gallery: "セッションの画像",
    truncated: "先頭の 256 KB のみ表示しています。全文はダウンロードしてください。", textOnly: "PDF テキストプレビュー",
    error: "成果物を読み込めません。更新してください。", partial: "一部の動画を読み込めません。", failed: "プレビューできません",
    image: "画像", episode: "第 {n} 話", manifest: "納品リスト", records: "制作記録",
    download: "ダウンロード", dismiss: "プレビューを閉じる", more: "さらに表示", open: "プレビュー",
  },
};

type Entry = { id: string; size: number; created: number } & (
  | { kind: "image"; width: number; height: number }
  | { kind: "video"; order: number }
  | { kind: "manifest" | "records" }
  | TaskFile
);
type Page = { items: Entry[]; total: number; partial: boolean };
type Labels = typeof labels.en;

const uuid = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/;
function validTaskFile(entry: TaskFile) {
  if (typeof entry.name !== "string" || entry.name.length > 220 || entry.name.startsWith(".")
    || entry.name.includes("/") || entry.name.includes("\\") || entry.name.includes(":")
    || /[\p{Cc}\u202a-\u202e\u2066-\u2069]/u.test(entry.name)
    || !Number.isSafeInteger(entry.version) || entry.version < 1 || entry.size > 32 * 1024 * 1024
    || typeof entry.intermediate !== "boolean") return false;
  const ext = entry.name.split(".").at(-1)?.toLowerCase() ?? "";
  if (!entry.name.includes(".") || !ext) return false;
  switch (entry.preview) {
    case "text": return ["md", "txt", "html", "htm", "csv", "tsv", "json", "srt", "vtt", "ass"].includes(ext);
    case "pdf": return ext === "pdf";
    case "image": return ["png", "jpg", "jpeg", "webp"].includes(ext);
    case "audio": return ["mp3", "wav", "m4a", "ogg"].includes(ext);
    case "download": return ["zip", "docx", "xlsx", "pptx", "odt", "ods", "odp"].includes(ext);
    default: return false;
  }
}

function validEntry(entry: Entry) {
  if (!entry || typeof entry.id !== "string" || !Number.isSafeInteger(entry.size)
    || !Number.isSafeInteger(entry.created) || entry.size < 0) return false;
  if (entry.kind === "file") return uuid.test(entry.id) && typeof entry.task === "string"
    && uuid.test(entry.task) && validTaskFile(entry);
  if (entry.kind === "image") return uuid.test(entry.id) && entry.width > 0 && entry.height > 0;
  const [workflow, selector, ...extra] = entry.id.split("/");
  if (!uuid.test(workflow) || extra.length) return false;
  if (entry.kind === "video") return Number.isInteger(entry.order) && entry.order >= 1 && entry.order <= 80
    && selector === "episode-" + entry.order;
  return (entry.kind === "manifest" || entry.kind === "records") && selector === entry.kind;
}

async function loadPage(session: string, offset: number, signal: AbortSignal) {
  const response = await fetch("/api/sessions/" + encodeURIComponent(session) + "/artifacts?offset=" + offset, { signal });
  if (!response.ok) throw new Error("Artifact listing unavailable");
  const page: Page = await response.json();
  if (!page || !Array.isArray(page.items) || !page.items.every(validEntry) || !Number.isSafeInteger(page.total)) {
    throw new Error("Invalid artifact listing");
  }
  return page;
}

function assetUrl(session: string, entry: Entry, view: "preview" | "thumbnail" | "download") {
  const id = encodeURIComponent(session);
  if (entry.kind === "file") return "/api/sessions/" + id + "/artifacts/files/" + entry.id;
  if (entry.kind === "image") {
    return "/api/sessions/" + id + "/artifacts/" + entry.id + (view === "preview" ? "" : "?" + view + "=true");
  }
  return "/plugin-production/" + entry.id + "?session=" + id + (view === "download" ? "&download=true" : "");
}

function name(entry: Entry, t: Labels) {
  if (entry.kind === "file") return entry.name;
  if (entry.kind === "image") return t.image + " · " + entry.id.slice(0, 6);
  return entry.kind === "video" ? t.episode.replace("{n}", String(entry.order)) : t[entry.kind];
}

function size(bytes: number) {
  if (bytes < 1024) return bytes + " B";
  return bytes < 1048576 ? Math.ceil(bytes / 1024) + " KB" : (bytes / 1048576).toFixed(1) + " MB";
}

export function SessionArtifactsToggle({ language, open, onToggle }: {
  language: Language; open: boolean; onToggle: () => void;
}) {
  const title = labels[language].title;
  return <button type="button" className="desktop-toolbar-button session-artifacts-toggle"
    aria-expanded={open} aria-controls="session-artifacts" title={title} aria-label={title} onClick={onToggle}>
    <Images size={17} /><span>{title}</span>
  </button>;
}

type AssetProps = { session: string; entry: Entry; t: Labels };

function SaveArtifact({ session, entry, t }: AssetProps) {
  const label = t.download + " · " + name(entry, t);
  return <a className="desktop-toolbar-button session-artifact-save" download={entry.kind === "file" ? entry.name : true} href={assetUrl(session, entry, "download")}
    aria-label={label} title={label}><Download size={16} /></a>;
}

function MediaPreview({ session, entry, t, onClose }: AssetProps & { onClose: () => void }) {
  const dialog = useRef<HTMLDialogElement>(null);
  const [failed, setFailed] = useState(false);
  const title = name(entry, t);
  useEffect(() => {
    const node = dialog.current;
    node?.showModal();
    return () => { if (node?.open) node.close(); };
  }, []);
  return <dialog ref={dialog} aria-label={title} className="session-artifact-lightbox"
    onCancel={(event) => { event.preventDefault(); onClose(); }}
    onKeyDown={(event) => event.stopPropagation()}
    onClick={(event) => { if (event.target === event.currentTarget) onClose(); }}>
    <header><strong>{title}</strong><span>{size(entry.size)}</span>
      <SaveArtifact session={session} entry={entry} t={t} />
      <button className="desktop-toolbar-button" type="button" aria-label={t.dismiss} title={t.dismiss} onClick={onClose}><X size={18} /></button>
    </header>
    <div className="session-artifact-stage">
      {failed ? <p role="alert">{t.failed}</p> : entry.kind === "file"
        ? <TaskFilePreview url={assetUrl(session, entry, "preview")} entry={entry} t={t} />
        : entry.kind === "image"
        ? <img alt={title} src={assetUrl(session, entry, "preview")} onError={() => setFailed(true)} />
        : <video controls playsInline preload="metadata" src={assetUrl(session, entry, "preview")} onError={() => setFailed(true)} />}
    </div>
  </dialog>;
}

function AssetCard({ session, entry, t, language, onOpen }: AssetProps & { language: Language; onOpen: () => void }) {
  const [failed, setFailed] = useState(false);
  const title = name(entry, t);
  const date = new Date(entry.created);
  const media = entry.kind === "image" || entry.kind === "video";
  return <li className={"session-artifact-card " + entry.kind}>
    {media ? <button type="button" className="session-artifact-preview" title={title} aria-label={t.open + " · " + title}
      aria-haspopup="dialog" onClick={onOpen}>
      {entry.kind === "image" ? failed ? <ImageOff aria-label={t.failed} size={22} /> :
        <img loading="lazy" decoding="async" src={assetUrl(session, entry, "thumbnail")} alt={title} onError={() => setFailed(true)} />
        : <><Play size={24} fill="currentColor" /><span>MP4</span></>}
    </button> : entry.kind === "file"
      ? entry.preview === "download" ? <Archive className="session-artifact-file" size={21} />
        : <FileText className="session-artifact-file" size={20} />
      : <FileJson className="session-artifact-file" size={21} />}
    <div className="session-artifact-info">
      {entry.kind === "file" && entry.preview !== "download"
        ? <button className="session-artifact-name" type="button" aria-haspopup="dialog" aria-label={t.open + " · " + title}
          title={title} onClick={onOpen}>{title}</button>
        : <strong title={title}>{title}</strong>}
      <small>{entry.kind === "file" && <>{entry.intermediate ? t.materials : t.final} · v{entry.version} · </>}{entry.kind === "image" && entry.width + " × " + entry.height + " · "}{size(entry.size)}</small>
      <small>{date.toLocaleString(language, { month: "short", day: "numeric", hour: "2-digit", minute: "2-digit" })}</small>
    </div>
    <SaveArtifact session={session} entry={entry} t={t} />
  </li>;
}

type Props = { session: string; language: Language; busy: boolean; onClose: () => void };

export function SessionArtifactsPanel(props: Props) {
  return <SessionGallery key={props.session} {...props} />;
}

function SessionGallery({ session, language, busy, onClose }: Props) {
  const t = labels[language];
  const [selected, setSelected] = useState<string | null>(null);
  const panel = useRef<HTMLElement>(null);
  const wasBusy = useRef(busy);
  const query = useInfiniteQuery({
    queryKey: ["session-artifacts", session],
    initialPageParam: 0,
    queryFn: ({ signal, pageParam }) => loadPage(session, pageParam, signal),
    getNextPageParam: (last, pages) => {
      const offset = pages.reduce((n, page) => n + page.items.length, 0);
      return last.items.length && offset < last.total ? offset : undefined;
    },
    gcTime: 0, retry: false, refetchInterval: busy ? 10_000 : false,
  });
  const { refetch } = query;
  useEffect(() => {
    if (wasBusy.current && !busy) void refetch();
    wasBusy.current = busy;
  }, [busy, refetch]);
  useEffect(() => {
    const previous = document.activeElement;
    panel.current?.focus({ preventScroll: true });
    return () => { if (previous instanceof HTMLElement) previous.focus({ preventScroll: true }); };
  }, []);
  // A revoked workspace can invalidate a previously successful refetch.
  const pages = query.isError ? [] : query.data?.pages ?? [];
  const entries = [...new Map(pages.flatMap((page) => page.items).map((item) => [item.id, item])).values()];
  const active = entries.find((item) => item.id === selected);
  const groups = new Map<string, Entry[]>();
  for (const entry of entries) {
    const key = entry.kind === "file" ? "task-" + entry.task
      : entry.kind === "image" ? "images" : "video-" + entry.id.split("/")[0];
    const group = groups.get(key);
    if (group) group.push(entry);
    else groups.set(key, [entry]);
  }
  return <>
    <button type="button" className="desktop-changes-backdrop" onClick={onClose} aria-label={t.close} />
    <aside className="desktop-changes session-artifacts" id="session-artifacts" aria-label={t.title} tabIndex={-1} ref={panel}
      onKeyDown={(event) => { if (event.key === "Escape") onClose(); }}>
      <header className="desktop-changes-heading">
        <Images size={16} /><h2>{t.title} {pages[0] && <span>{pages[0].total}</span>}</h2>
        <button className="desktop-toolbar-button" type="button" disabled={query.isFetching} onClick={() => void query.refetch()} title={t.refresh} aria-label={t.refresh}><RefreshCw size={15} /></button>
        <button className="desktop-toolbar-button" type="button" onClick={onClose} title={t.close} aria-label={t.close}><X size={17} /></button>
      </header>
      <div className="desktop-changes-body">
        {query.isPending && <p className="desktop-changes-message" role="status">{t.loading}</p>}
        {query.isError && <p className="desktop-changes-message" role="alert">{t.error}</p>}
        {pages.some((page) => page.partial) && <p className="desktop-changes-message" role="status">{t.partial}</p>}
        {!entries.length && query.isSuccess && <div className="session-artifacts-empty"><Images size={29} strokeWidth={1.4} />
          <strong>{t.empty}</strong><p>{t.hint}</p></div>}
        {Array.from(groups, ([key, items]) => {
          const first = items[0];
          const title = first.kind === "file" ? t.task + " · " + first.task.slice(0, 8)
            : first.kind === "image" ? t.gallery : t.production + " · " + first.id.slice(0, 8);
          return <section key={key} className="session-artifact-group" aria-label={title}>
            <header><h3>{title}</h3>
              {first.kind === "file" && <a className="desktop-toolbar-button" download
                href={"/api/sessions/" + encodeURIComponent(session) + "/artifacts/tasks/" + first.task + "/archive"}
                title={t.zip} aria-label={t.zip + " · " + first.task.slice(0, 8)}><Archive size={14} />ZIP</a>}
            </header>
            <ul className="session-artifact-grid">{items.map((item) =>
              <AssetCard key={item.id} entry={item} session={session} t={t} language={language} onOpen={() => setSelected(item.id)} />)}</ul>
          </section>;
        })}
        {query.hasNextPage && <button className="desktop-toolbar-button session-artifacts-more" type="button"
          disabled={query.isFetching} onClick={() => void query.fetchNextPage()}>{t.more}</button>}
      </div>
      {active && <MediaPreview entry={active} t={t} session={session} onClose={() => setSelected(null)} />}
    </aside>
  </>;
}
