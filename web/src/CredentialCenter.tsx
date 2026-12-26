import { useEffect, useId, useLayoutEffect, useRef, useState, type ReactNode } from "react";
import { createPortal } from "react-dom";
import { KeyRound, LockKeyhole, ShieldCheck, Trash2, X } from "lucide-react";
import type { Language } from "./i18n";
import "./CredentialCenter.css";

const zh = {
  migrate: "迁移到本地密钥库", inline: "配置文件明文", migration: "验证本地密钥库写入后，将从当前配置移除明文密钥。已有备份保持不变。",
  title: "服务密钥", request: "授权使用密钥", key: "密钥", cancel: "取消", close: "关闭", retry: "重试",
  intro: "密钥按服务和地址分别保存。已保存的内容不会回显。",
  private: "请核对目标地址。密钥不会写入聊天记录。",
  remember: "在本机保存，替换该地址已有的密钥", once: "仅本次使用", rememberUse: "保存并使用",
  saved: "已保存", missing: "未配置", add: "添加", update: "更新", remove: "删除",
  addTitle: "添加密钥", updateTitle: "更新密钥", removeTitle: "删除密钥",
  save: "保存到本机", replace: "确认更新", confirmRemove: "确认删除",
  overwrite: "更新后，后续请求将使用新密钥。", confirm: "删除后，下次使用此服务时需要重新输入密钥。",
  transient: "当前环境不支持保存密钥，授权时可仅使用一次。", empty: "本地密钥库暂无可管理的服务。Magpie 和 Ollama 的上游密钥由本机网关管理，环境变量请在启动环境中修改。",
  cancelError: "无法确认请求已取消。密钥输入已清空。",
  loading: "正在读取服务…", working: "正在处理…", local: "仅可在本机管理密钥。",
  error: "操作未完成，请重试。", loadError: "无法读取服务列表。", required: "请输入密钥。",
};
const en: typeof zh = {
  migrate: "Move to local vault", inline: "Inline key", migration: "After verifying the local vault entry, WillDeep will remove the key from this configuration. Existing backups are unchanged.",
  title: "Service credentials", request: "Authorize credential use", key: "API key", cancel: "Cancel", close: "Close", retry: "Retry",
  intro: "Keys are saved separately for each service and origin. Saved values are never displayed.",
  private: "Check the destination. Your key stays out of chat history.",
  remember: "Save on this device, replacing any key for this origin", once: "Use once", rememberUse: "Save and use",
  saved: "Saved", missing: "Not configured", add: "Add", update: "Update", remove: "Delete",
  addTitle: "Add key", updateTitle: "Update key", removeTitle: "Delete key",
  save: "Save on this device", replace: "Confirm update", confirmRemove: "Confirm deletion",
  overwrite: "Future requests will use the new key.", confirm: "You will need to enter a key the next time you use this service.",
  transient: "Storage is unavailable. You can still provide a key for a single request.", empty: "No services in the local vault. Magpie and Ollama manage upstream credentials. Change environment variables where WillDeep starts.",
  cancelError: "Cancellation could not be confirmed. The key field has been cleared.",
  loading: "Loading services…", working: "Working…", local: "Manage credentials on the local device only.",
  error: "Action failed. Please try again.", loadError: "Could not load services.", required: "Enter a key.",
};
const ja: typeof zh = {
  migrate: "ローカル保管庫へ移行", inline: "平文キー", migration: "ローカル保管庫への保存を確認してから現在の設定から平文キーを削除します。既存のバックアップは変更しません。",
  title: "サービスの認証情報", request: "キーの使用を許可", key: "API キー", cancel: "キャンセル", close: "閉じる", retry: "再試行",
  intro: "キーはサービスと接続先ごとに保存されます。保存済みの値は表示されません。",
  private: "接続先を確認してください。キーはチャット履歴に残りません。",
  remember: "この端末に保存し、同じ接続先のキーを置き換える", once: "今回のみ使用", rememberUse: "保存して使用",
  saved: "保存済み", missing: "未設定", add: "追加", update: "更新", remove: "削除",
  addTitle: "キーを追加", updateTitle: "キーを更新", removeTitle: "キーを削除",
  save: "この端末に保存", replace: "更新を確定", confirmRemove: "削除を確定",
  overwrite: "次回から新しいキーを使用します。", confirm: "削除すると次回はキーの再入力が必要です。",
  transient: "保存できない環境です。今回のみ使用できます。", empty: "保管庫に管理対象のサービスはありません。Magpie と Ollama の上流キーはゲートウェイが管理します。環境変数は起動環境で変更してください。",
  cancelError: "キャンセルを確認できません。入力したキーは消去しました。",
  loading: "読み込み中…", working: "処理中…", local: "認証情報はローカル端末でのみ管理できます。",
  error: "操作に失敗しました。もう一度お試しください。", loadError: "サービスを読み込めません。", required: "キーを入力してください。",
};
const copy = { "zh-CN": zh, en, ja };

type Props = { language: Language };
type Target = { service: string; origin: string };
type Service = Target & { configured: boolean; inline: boolean };
type Pending = Target & { id: string; purpose: string; canRemember: boolean };
type Action =
  | { action: "provide"; id: string; value: string; remember: boolean }
  | { action: "cancel"; id: string }
  | ({ action: "save"; value: string } & Target)
  | ({ action: "migrate" | "delete" } & Target);
type Edit = { kind: "request"; item: Pending } | { kind: "save" | "migrate" | "delete"; item: Service };

const endpoint = "/api/credentials";
const header = { "X-WillDeep-Credentials": "1" };
const localOnly: RequestInit = {
  mode: "same-origin", credentials: "same-origin", redirect: "error", cache: "no-store", referrerPolicy: "no-referrer",
};

// Never run in plugin frames or the guest share application. The server also
// checks the loopback origin and the custom header on every request.
function hostPage() {
  return window.self === window.top && ["/", "/index.html"].includes(window.location.pathname);
}

function target(value: unknown): value is Target {
  return !!value && typeof value === "object"
    && "service" in value && typeof value.service === "string" && !!value.service
    && "origin" in value && typeof value.origin === "string" && !!value.origin;
}

async function readStatus(pendingOnly: boolean, signal: AbortSignal) {
  if (!hostPage()) throw 403;
  const res = await fetch(endpoint + (pendingOnly ? "?pending=1" : ""), { ...localOnly, headers: header, signal: AbortSignal.any([signal, AbortSignal.timeout(10_000)]) });
  if (!res.ok) throw res.status;
  const data = await res.json();
  const persistent = data.persistent === true;
  const list: unknown = pendingOnly ? data.pending : data.services;
  if (!Array.isArray(list)) throw new Error();
  // Retain only metadata, and never a full server response or error body.
  const services: Service[] = [];
  const pending: Pending[] = [];
  for (const item of list) {
    if (!target(item)) throw new Error();
    const { service, origin } = item;
    if (pendingOnly && "id" in item && typeof item.id === "string" && item.id && "purpose" in item && typeof item.purpose === "string") {
      // Older servers only advertise the global storage capability.
      const canRemember = persistent && (!("can_remember" in item) || item.can_remember === true);
      pending.push({ service, origin, id: item.id, purpose: item.purpose, canRemember });
    } else if (!pendingOnly && "configured" in item && typeof item.configured === "boolean") {
      services.push({ service, origin, configured: item.configured, inline: "inline" in item && item.inline === true });
    } else throw new Error();
  }
  return { persistent, services, pending };
}

async function post(action: Action, signal: AbortSignal) {
  if (!hostPage()) throw 403;
  return fetch(endpoint, {
    ...localOnly, method: "POST", headers: { ...header, "Content-Type": "application/json" },
    body: JSON.stringify(action), signal: AbortSignal.any([signal, AbortSignal.timeout(15_000)]),
  });
}

function Modal({ title, children, onClose, closeLabel, busy = false }: {
  title: string; children: ReactNode; onClose: () => void; closeLabel: string; busy?: boolean;
}) {
  const id = useId();
  const ref = useRef<HTMLDialogElement>(null);
  useLayoutEffect(() => {
    const element = ref.current!;
    element.showModal();
    element.querySelector("input")?.focus();
    return () => element.close();
  }, []);
  return createPortal(<dialog ref={ref} aria-labelledby={id} className="credential-dialog"
    onCancel={event => { event.preventDefault(); if (!busy) onClose(); }}
    onKeyDown={event => {
      event.stopPropagation();
      if (event.key === "Escape" && !event.nativeEvent.isComposing) {
        event.preventDefault();
        if (!busy) onClose();
      }
    }}
    onKeyUp={event => event.stopPropagation()} onPaste={event => event.stopPropagation()}
    onInput={event => event.stopPropagation()} onChange={event => event.stopPropagation()}>
    <header>
      <LockKeyhole size={18} aria-hidden="true" />
      <h2 id={id}>{title}</h2>
      <button type="button" disabled={busy} aria-label={closeLabel} onClick={onClose}><X size={17} aria-hidden="true" /></button>
    </header>
    {children}
  </dialog>, document.body);
}

function Destination({ item }: { item: Target }) {
  return <div className="credential-target">
    <strong><bdi>{item.service}</bdi></strong>
    <bdi dir="ltr">{item.origin}</bdi>
  </div>;
}

// Only the uncontrolled input and the outgoing request contain the value.
// In particular, it never enters the composer, React state or a mutation cache.
function CredentialDialog({ language, edit, persistent, onDone }: Props & {
  edit: Edit; persistent: boolean; onDone: (changed: boolean) => void;
}) {
  const t = copy[language];
  const input = useRef<HTMLInputElement>(null);
  const saving = useRef<AbortController | null>(null);
  const [remember, setRemember] = useState(false);
  const [busy, setBusy] = useState(false);
  const [failure, setFailure] = useState<"error" | "local" | "required" | "cancelError" | null>(null);
  const { service, origin } = edit.item;
  const removing = edit.kind === "delete";
  const migrating = edit.kind === "migrate";
  const update = edit.kind === "save" && edit.item.configured;
  const save = persistent && remember;
  const title = migrating ? t.migrate : edit.kind === "request" ? t.request : removing ? t.removeTitle : update ? t.updateTitle : t.addTitle;
  const action = migrating ? t.migrate : edit.kind === "request" ? (save ? t.rememberUse : t.once) : removing ? t.confirmRemove : update ? t.replace : t.save;

  useLayoutEffect(() => {
    const field = input.current;
    return () => {
      if (field) field.value = "";
      saving.current?.abort();
    };
  }, []);

  function submit(cancel: boolean) {
    if (saving.current) return;
    const field = input.current;
    if (!cancel && field && !field.value.trim()) {
      setFailure("required");
      field.focus();
      return;
    }
    if (cancel && edit.kind !== "request") { onDone(false); return; }
    const controller = new AbortController();
    saving.current = controller;
    setBusy(true);
    if (!cancel) setFailure(null);
    const data: Action = edit.kind === "request" ? (cancel
      ? { action: "cancel", id: edit.item.id }
      : { action: "provide", id: edit.item.id, value: field!.value, remember: save })
      : migrating ? { action: "migrate", service, origin } : removing ? { action: "delete", service, origin } : { action: "save", service, origin, value: field!.value };
    if (field) field.value = "";
    void post(data, controller.signal).then(response => {
      if (response.status !== 204) throw response.status;
      if (!controller.signal.aborted) onDone(true);
    }).catch((error: unknown) => {
      if (controller.signal.aborted) return;
      setFailure(cancel ? "cancelError" : error === 403 ? "local" : "error");
      saving.current = null;
      setBusy(false);
      setRemember(false);
    });
  }

  if (failure === "cancelError") return <Modal title={title} closeLabel={t.close} onClose={() => onDone(false)} busy={busy}>
    <div className="credential-list">
      <p role="alert">{t.cancelError}</p>
      <button type="button" disabled={busy} onClick={() => submit(true)}>{t.retry}</button>
    </div>
  </Modal>;

  return <Modal title={title} closeLabel={t.close} onClose={() => submit(true)} busy={busy}>
    <form autoComplete="off" onSubmit={event => { event.preventDefault(); event.stopPropagation(); submit(false); }}>
      <Destination item={edit.item} />
      {edit.kind === "request" && <p className="credential-purpose"><bdi>{edit.item.purpose}</bdi></p>}
      {migrating ? <p>{t.migration}</p> : removing ? <p>{t.confirm}</p> : <>
        <label className="credential-field">{t.key}
          <input ref={input} type="password" autoComplete="off" autoCapitalize="none" autoCorrect="off"
            data-1p-ignore="true" data-lpignore="true" spellCheck={false} disabled={busy} aria-invalid={failure === "required"} />
        </label>
        <p className="credential-info"><ShieldCheck size={16} aria-hidden="true" />{t.private}</p>
        {update && <p>{t.overwrite}</p>}
        {edit.kind === "request" && (persistent
          ? <label className="credential-remember"><input type="checkbox" checked={save} disabled={busy}
              onChange={event => setRemember(event.currentTarget.checked)} />{t.remember}</label>
          : <p>{t.transient}</p>)}
      </>}
      {failure && <p role="alert">{t[failure]}</p>}
      <footer>
        <button type="button" disabled={busy} onClick={() => submit(true)}>{t.cancel}</button>
        <button type="submit" disabled={busy} className={removing ? "credential-danger" : "credential-primary"}>{busy ? t.working : action}</button>
      </footer>
    </form>
  </Modal>;
}

export function CredentialCenter({ language }: Props) {
  const t = copy[language];
  const [open, setOpen] = useState(false);
  const [edit, setEdit] = useState<Edit | null>(null);
  const [data, setData] = useState<{ services: Service[]; persistent: boolean } | null>(null);
  const [failure, setFailure] = useState<"local" | "loadError" | null>(null);
  const [revision, setRevision] = useState(0);
  useEffect(() => {
    if (!open) return;
    const controller = new AbortController();
    void readStatus(false, controller.signal).then(status => {
      if (!controller.signal.aborted) setData(status);
    }).catch((error: unknown) => {
      if (!controller.signal.aborted) setFailure(error === 403 ? "local" : "loadError");
    });
    return () => controller.abort();
  }, [open, revision]);

  function refresh() {
    setData(null);
    setFailure(null);
    setRevision(n => n + 1);
  }
  if (!hostPage()) return null;
  return <>
    <button type="button" className="credential-entry" aria-label={t.title} title={t.title} aria-haspopup="dialog"
      onClick={() => { refresh(); setOpen(true); }}><KeyRound size={17} aria-hidden="true" /></button>
    {open && !edit && <Modal title={t.title} closeLabel={t.close} onClose={() => setOpen(false)}>
      <div className="credential-list">
        {failure ? <><p role="alert">{t[failure]}</p><button type="button" onClick={refresh}>{t.retry}</button></>
          : !data ? <p role="status">{t.loading}</p> : <>
            <p>{data.persistent ? t.intro : t.transient}</p>
            {data.services.length === 0 && <p>{t.empty}</p>}
            {data.services.map(item => <div key={JSON.stringify([item.service, item.origin])} className="credential-row" role="group" aria-label={item.service + " · " + item.origin}>
              <Destination item={item} />
              {data.persistent && <>
                <span>{item.inline ? t.inline : item.configured ? t.saved : t.missing}</span>
                <button type="button" onClick={() => setEdit({ kind: item.inline ? "migrate" : "save", item })}>{item.inline ? t.migrate : item.configured ? t.update : t.add}</button>
                {item.configured && <button type="button" className="credential-remove" aria-label={t.remove} title={t.remove}
                  onClick={() => setEdit({ kind: "delete", item })}><Trash2 size={15} aria-hidden="true" /></button>}
              </>}
            </div>)}
          </>}
      </div>
    </Modal>}
    {edit && <CredentialDialog language={language} edit={edit} persistent={!!data?.persistent}
      onDone={changed => { setEdit(null); if (changed) refresh(); }} />}
  </>;
}

// Mount once in the host shell, including while viewing a sandboxed plugin.
// Poll only the metadata route. It does not read the local credential vault.
export function CredentialRequests({ language }: Props) {
  const [current, setCurrent] = useState<Pending | null>(null);
  const answered = useRef(new Set<string>());
  useEffect(() => {
    if (!hostPage()) return;
    const controller = new AbortController();
    let timer: number;
    let fetching = false;
    function schedule(delay: number) {
      window.clearTimeout(timer);
      if (!document.hidden && !controller.signal.aborted) timer = window.setTimeout(poll, delay);
    }
    async function poll() {
      if (fetching || document.hidden || !hostPage()) return;
      fetching = true;
      let delay = 2000;
      try {
        const { pending } = await readStatus(true, controller.signal);
        if (controller.signal.aborted || document.hidden) return;
        for (const id of answered.current) {
          if (!pending.some(item => item.id === id)) answered.current.delete(id);
        }
        const blocked = document.querySelector("dialog[open], [role=dialog][aria-modal=true]");
        setCurrent(previous => pending.find(entry => entry.id === previous?.id)
          ?? (blocked ? null : pending.find(entry => !answered.current.has(entry.id)) ?? null));
      } catch (error) {
        if (error === 403) {
          if (!controller.signal.aborted) setCurrent(null);
          return;
        }
        delay = 10_000;
      } finally {
        fetching = false;
      }
      schedule(delay);
    }
    const visibility = () => schedule(0);
    document.addEventListener("visibilitychange", visibility);
    schedule(0);
    return () => {
      controller.abort();
      window.clearTimeout(timer);
      document.removeEventListener("visibilitychange", visibility);
    };
  }, []);
  if (!current || !hostPage()) return null;
  const item = current;
  return <CredentialDialog key={JSON.stringify([item.id, item.service, item.origin, item.purpose, item.canRemember])}
    language={language} edit={{ kind: "request", item }} persistent={item.canRemember}
    onDone={() => { answered.current.add(item.id); setCurrent(null); }} />;
}
