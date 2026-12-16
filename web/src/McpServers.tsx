// 配置页里的 MCP 服务管理。
//
// 新增、修改和删除都落到 `$WILLDEEP_HOME/.mcp/<name>.toml`，和 `willdeep mcp add` 写的是同一处。
// 变更后立即刷新列表并探测连接状态，下一轮对话自动生效，无需重启 runtime；
// 只有凭据走环境变量时，变量必须已在启动 runtime 的环境里。页面拿回来的名单里没有 token 明文。

import { useState } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import type { Messages } from "./i18n";
import { draftToRequest, draftToUpdateRequest, emptyDraft, serverToDraft } from "./mcpServerDraft";
import "./intake.css";

export type McpServerView = {
  name: string;
  transport: "stdio" | "http";
  command: string | null;
  args: string[];
  env: string[];
  url: string | null;
  headers: string[];
  auth: "none" | "token" | "bearer_token_env" | "oauth";
  token_set: boolean;
  bearer_token_env: string | null;
  oauth_client_id: string | null;
  oauth_client_secret_env?: string | null;
  oauth_scopes?: string[];
  startup_timeout_seconds: number;
  enabled: boolean;
};

export type McpServerList = { servers: McpServerView[]; skipped: string[] };

export type McpRefreshResult = {
  name: string;
  ok: boolean;
  tool_count: number;
  tools: string[];
  message: string | null;
};

type RefreshStatus = {
  pending: boolean;
  ok?: boolean;
  toolCount?: number;
  message?: string | null;
};

export type McpDraft = {
  name: string;
  transport: "stdio" | "http";
  command: string;
  args: string;
  env: string;
  url: string;
  headers: string;
  auth: "none" | "token" | "bearer_token_env" | "oauth";
  token: string;
  bearer_token_env: string;
  oauthClientId: string;
  oauthClientSecretEnv: string;
  oauthScopes: string;
  enabled: boolean;
};

const listKey = ["desktop-mcp-servers"];

export function McpServers({ messages: t }: { messages: Messages }) {
  const client = useQueryClient();
  const list = useQuery({
    queryKey: listKey,
    queryFn: ({ signal }) => readList(signal),
    retry: false,
  });
  const [draft, setDraft] = useState<McpDraft | null>(null);
  const [editing, setEditing] = useState<McpServerView | null>(null);
  const [error, setError] = useState("");
  const [refreshStates, setRefreshStates] = useState<Record<string, RefreshStatus>>({});

  async function refreshServerNow(name: string) {
    setRefreshStates((prev) => ({ ...prev, [name]: { pending: true } }));
    try {
      const result = await refreshServer(name);
      setRefreshStates((prev) => ({
        ...prev,
        [name]: {
          pending: false,
          ok: result.ok,
          toolCount: result.tool_count,
          message: result.message,
        },
      }));
    } catch (reason) {
      setRefreshStates((prev) => ({
        ...prev,
        [name]: {
          pending: false,
          ok: false,
          message: reason instanceof Error ? reason.message : String(reason),
        },
      }));
    }
  }

  const add = useMutation({
    mutationFn: (body: McpDraft) => postServer(body),
    onSuccess: async (saved, submitted) => {
      setDraft(null);
      setEditing(null);
      setError("");
      await client.invalidateQueries({ queryKey: listKey });
      const targetName = saved?.name || submitted.name.trim();
      if (targetName && submitted.enabled !== false) {
        void refreshServerNow(targetName);
      }
    },
    onError: (reason: Error) => setError(reason.message),
  });
  const update = useMutation({
    mutationFn: ({ body, original }: { body: McpDraft; original: McpServerView }) => putServer(body, original),
    onSuccess: async (saved, { original }) => {
      setDraft(null);
      setEditing(null);
      setError("");
      await client.invalidateQueries({ queryKey: listKey });
      void refreshServerNow(saved?.name || original.name);
    },
    onError: (reason: Error) => setError(reason.message),
  });
  const remove = useMutation({
    mutationFn: (name: string) => deleteServer(name),
    onSuccess: async (_data, name) => {
      setError("");
      if (editing?.name === name) {
        setEditing(null);
        setDraft(null);
      }
      setRefreshStates((prev) => {
        if (!(name in prev)) return prev;
        const next = { ...prev };
        delete next[name];
        return next;
      });
      await client.invalidateQueries({ queryKey: listKey });
    },
    onError: (reason: Error) => setError(reason.message),
  });

  const saving = add.isPending || update.isPending;

  return <main className="mcp-page">
    <h1>{t.mcpServersTitle}</h1>
    <p>{t.mcpServersIntro}</p>
    <p className="mcp-note">{t.mcpServersEnvNote}</p>
    {list.isLoading && <p>{t.mcpServersLoading}</p>}
    {list.isError && <p role="alert">{t.mcpServersLoadFailed}</p>}
    {error && <p role="alert">{error}</p>}
    {list.data && list.data.skipped.length > 0 && <p role="alert">{t.mcpServersSkipped}: {list.data.skipped.join("; ")}</p>}
    {list.data && <ul className="cli-options">
      {list.data.servers.map((server) => {
        const status = refreshStates[server.name];
        return (
          <li key={server.name}>
            <span className="mcp-server-summary">
              <code>{server.name}</code>
              <small>{describe(server, t)}</small>
              {status && <small className={status.ok === false ? "mcp-refresh-error" : "mcp-refresh-status"}>{describeRefresh(status, t)}</small>}
            </span>
            <div className="mcp-server-row-actions">
              <button
                type="button"
                disabled={Boolean(status?.pending)}
                onClick={() => void refreshServerNow(server.name)}
              >{status?.pending ? t.mcpServersRefreshing : t.mcpServersRefresh}</button>
              <button
                type="button"
                disabled={saving || remove.isPending}
                onClick={() => {
                  setError("");
                  setEditing(server);
                  setDraft(serverToDraft(server));
                }}
              >{t.mcpServersEdit}</button>
              <button
                type="button"
                disabled={remove.isPending}
                onClick={() => {
                  if (window.confirm(t.mcpServersRemoveConfirm.replace("{name}", server.name))) remove.mutate(server.name);
                }}
              >{t.mcpServersRemove}</button>
            </div>
          </li>
        );
      })}
      {list.data.servers.length === 0 && <li>{t.mcpServersEmpty}</li>}
    </ul>}
    {draft
      ? <ServerForm
          draft={draft}
          editing={editing}
          busy={saving}
          messages={t}
          onChange={setDraft}
          onSubmit={() => {
            if (editing) update.mutate({ body: draft, original: editing });
            else add.mutate(draft);
          }}
          onCancel={() => { setDraft(null); setEditing(null); }}
        />
      : <button type="button" onClick={() => { setError(""); setEditing(null); setDraft(emptyDraft()); }}>{t.mcpServersAdd}</button>}
  </main>;
}

function describe(server: McpServerView, t: Messages) {
  const where = server.transport === "http" ? server.url ?? "" : [server.command, ...server.args].filter(Boolean).join(" ");
  const auth = server.auth === "token"
    ? t.mcpServersAuthToken
    : server.auth === "bearer_token_env"
      ? t.mcpServersAuthBearer.replace("{name}", server.bearer_token_env ?? "")
      : server.auth === "oauth"
        ? t.mcpServersAuthOauth
        : t.mcpServersAuthNone;
  return `${server.transport === "http" ? t.mcpServersHttp : t.mcpServersStdio} · ${where} · ${auth}${server.enabled ? "" : ` · ${t.mcpServersDisabled}`}`;
}

function describeRefresh(status: RefreshStatus, t: Messages) {
  if (status.pending) return t.mcpServersRefreshing;
  if (status.ok) {
    if (status.message) return status.message;
    return t.mcpServersRefreshedTools.replace("{count}", String(status.toolCount ?? 0));
  }
  return t.mcpServersRefreshFailed.replace("{error}", status.message || "error");
}

function ServerForm({ draft, editing, busy, messages: t, onChange, onSubmit, onCancel }: {
  draft: McpDraft;
  editing: McpServerView | null;
  busy: boolean;
  messages: Messages;
  onChange: (draft: McpDraft) => void;
  onSubmit: () => void;
  onCancel: () => void;
}) {
  const set = (patch: Partial<McpDraft>) => onChange({ ...draft, ...patch });
  const keepToken = Boolean(editing?.token_set && draft.auth === "token");
  const keepEnv = Boolean(editing && editing.env.length > 0);
  const keepHeaders = Boolean(editing && editing.headers.length > 0);
  return <form className="mcp-server-form" onSubmit={(event) => { event.preventDefault(); onSubmit(); }}>
    <label>{t.mcpServersName}<input value={draft.name} required disabled={Boolean(editing)} pattern="[A-Za-z0-9_-]{1,64}" onChange={(event) => set({ name: event.target.value })} /></label>
    <fieldset>
      <legend>{t.mcpServersTransport}</legend>
      <label><input type="radio" name="transport" checked={draft.transport === "stdio"} onChange={() => set({ transport: "stdio" })} />{t.mcpServersStdio}</label>
      <label><input type="radio" name="transport" checked={draft.transport === "http"} onChange={() => set({ transport: "http" })} />{t.mcpServersHttp}</label>
    </fieldset>
    {draft.transport === "stdio"
      ? <>
          <label>{t.mcpServersCommand}<input value={draft.command} required onChange={(event) => set({ command: event.target.value })} /></label>
          <label>{t.mcpServersArgs}<input value={draft.args} placeholder={t.mcpServersArgsHint} onChange={(event) => set({ args: event.target.value })} /></label>
          <label>{t.mcpServersEnv}<input value={draft.env} placeholder={keepEnv ? t.mcpServersKeepLinesPlaceholder : "NAME=value"} onChange={(event) => set({ env: event.target.value })} /></label>
        </>
      : <>
          <label>{t.mcpServersUrl}<input value={draft.url} required type="url" onChange={(event) => set({ url: event.target.value })} /></label>
          <label>{t.mcpServersHeaders}<input value={draft.headers} placeholder={keepHeaders ? t.mcpServersKeepLinesPlaceholder : "Name: value"} onChange={(event) => set({ headers: event.target.value })} /></label>
          <p className="mcp-note">{t.mcpServersHeaderNote}</p>
          <fieldset>
            <legend>{t.mcpServersAuth}</legend>
            {(["none", "token", "bearer_token_env", "oauth"] as const).map((auth) => (
              <label key={auth}><input type="radio" name="auth" checked={draft.auth === auth} onChange={() => set({ auth })} />{authLabel(auth, t)}</label>
            ))}
          </fieldset>
          {draft.auth === "token" && <label>{t.mcpServersToken}<input type="password" value={draft.token} required={!keepToken} placeholder={keepToken ? t.mcpServersKeepSecretPlaceholder : undefined} autoComplete="off" onChange={(event) => set({ token: event.target.value })} /></label>}
          {draft.auth === "bearer_token_env" && <label>{t.mcpServersBearerEnv}<input value={draft.bearer_token_env} required pattern="[A-Za-z_][A-Za-z0-9_]*" onChange={(event) => set({ bearer_token_env: event.target.value })} /></label>}
          {draft.auth === "oauth" && <>
            <label>{t.mcpServersOauthClientId}<input value={draft.oauthClientId} onChange={(event) => set({ oauthClientId: event.target.value })} /></label>
            <label>{t.mcpServersOauthSecretEnv}<input value={draft.oauthClientSecretEnv} onChange={(event) => set({ oauthClientSecretEnv: event.target.value })} /></label>
            <label>{t.mcpServersOauthScopes}<input value={draft.oauthScopes} onChange={(event) => set({ oauthScopes: event.target.value })} /></label>
          </>}
        </>}
    {editing && (
      <label className="mcp-server-toggle">
        <input type="checkbox" checked={draft.enabled} onChange={(event) => set({ enabled: event.target.checked })} />
        <span>{t.mcpServersEnabled}</span>
      </label>
    )}
    <div className="mcp-server-actions">
      <button type="submit" disabled={busy}>{busy ? t.mcpServersSaving : t.mcpServersSave}</button>
      <button type="button" onClick={onCancel}>{t.cancel}</button>
    </div>
  </form>;
}

function authLabel(auth: McpDraft["auth"], t: Messages) {
  if (auth === "token") return t.mcpServersAuthToken;
  if (auth === "bearer_token_env") return t.mcpServersAuthBearer.replace("{name}", "");
  if (auth === "oauth") return t.mcpServersAuthOauth;
  return t.mcpServersAuthNone;
}

async function readList(signal: AbortSignal): Promise<McpServerList> {
  const response = await fetch("/api/desktop/mcp", { signal });
  if (!response.ok) throw new Error(String(response.status));
  return await response.json() as McpServerList;
}

async function postServer(draft: McpDraft): Promise<McpServerView | null> {
  const response = await fetch("/api/desktop/mcp", {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify(draftToRequest(draft)),
  });
  if (!response.ok) {
    const value = await response.json().catch(() => ({})) as { error?: string };
    throw new Error(value.error || String(response.status));
  }
  return await response.json().catch(() => null) as McpServerView | null;
}

async function putServer(draft: McpDraft, original: McpServerView): Promise<McpServerView | null> {
  const response = await fetch(`/api/desktop/mcp/${encodeURIComponent(original.name)}`, {
    method: "PUT",
    headers: { "content-type": "application/json" },
    body: JSON.stringify(draftToUpdateRequest(draft, original)),
  });
  if (!response.ok) {
    const value = await response.json().catch(() => ({})) as { error?: string };
    throw new Error(value.error || String(response.status));
  }
  return await response.json().catch(() => null) as McpServerView | null;
}

async function refreshServer(name: string): Promise<McpRefreshResult> {
  const response = await fetch(`/api/desktop/mcp/${encodeURIComponent(name)}/refresh`, { method: "POST" });
  if (!response.ok) {
    const value = await response.json().catch(() => ({})) as { error?: string };
    throw new Error(value.error || String(response.status));
  }
  return await response.json() as McpRefreshResult;
}

async function deleteServer(name: string): Promise<void> {
  const response = await fetch(`/api/desktop/mcp/${encodeURIComponent(name)}`, { method: "DELETE" });
  if (!response.ok && response.status !== 204) throw new Error(String(response.status));
}
