// MCP 服务表单的草稿与提交体。与组件分开放，页面和测试共用同一套拆分规则。

import type { McpDraft, McpServerView } from "./McpServers";

export type { McpDraft };

export function emptyDraft(): McpDraft {
  return {
    name: "", transport: "stdio", command: "", args: "", env: "", url: "", headers: "",
    auth: "none", token: "", bearer_token_env: "", oauthClientId: "", oauthClientSecretEnv: "", oauthScopes: "",
    enabled: true,
  };
}

export function serverToDraft(server: McpServerView): McpDraft {
  return {
    name: server.name,
    transport: server.transport,
    command: server.command ?? "",
    args: server.args.join(" "),
    env: "",
    url: server.url ?? "",
    headers: "",
    auth: server.auth,
    token: "",
    bearer_token_env: server.bearer_token_env ?? "",
    oauthClientId: server.oauth_client_id ?? "",
    oauthClientSecretEnv: server.oauth_client_secret_env ?? "",
    oauthScopes: (server.oauth_scopes ?? []).join(" "),
    enabled: server.enabled,
  };
}

/// 表单是几行纯文本，接口要的是结构化字段。
export function draftToRequest(draft: McpDraft): Record<string, unknown> {
  const body: Record<string, unknown> = { name: draft.name.trim() };
  if (draft.enabled === false) body.enabled = false;
  if (draft.transport === "stdio") {
    body.command = draft.command.trim();
    body.args = splitWords(draft.args);
    body.env = Object.fromEntries(lines(draft.env).map((line) => {
      const at = line.indexOf("=");
      return at < 0 ? [line, ""] : [line.slice(0, at).trim(), line.slice(at + 1)];
    }));
  } else {
    body.url = draft.url.trim();
    body.headers = Object.fromEntries(lines(draft.headers).map((line) => {
      const at = line.indexOf(":");
      return at < 0 ? [line, ""] : [line.slice(0, at).trim(), line.slice(at + 1).trim()];
    }));
    if (draft.auth === "token") body.token = draft.token;
    if (draft.auth === "bearer_token_env") body.bearer_token_env = draft.bearer_token_env.trim();
    if (draft.auth === "oauth") {
      body.oauth = true;
      body.oauth_client_id = draft.oauthClientId.trim() || null;
      body.oauth_client_secret_env = draft.oauthClientSecretEnv.trim() || null;
      body.oauth_scopes = splitWords(draft.oauthScopes);
    }
  }
  return body;
}

/// 编辑已有服务时，留空的 token / env / headers 保留后端已存的值，避免回显或误清空凭据。
export function draftToUpdateRequest(draft: McpDraft, original: McpServerView): Record<string, unknown> {
  const body = draftToRequest(draft);
  delete body.name;
  body.enabled = draft.enabled;
  if (draft.transport === "stdio") {
    if (draft.env.trim().length === 0 && original.env.length > 0) {
      body.preserve_env = true;
    }
  } else {
    if (draft.headers.trim().length === 0 && original.headers.length > 0) {
      body.preserve_headers = true;
    }
    if (draft.auth === "token" && draft.token.trim().length === 0 && original.token_set) {
      delete body.token;
      body.preserve_token = true;
    }
  }
  return body;
}

function lines(value: string) {
  return value.split("\n").map((line) => line.trim()).filter((line) => line.length > 0);
}

function splitWords(value: string) {
  return value.split(/\s+/).map((word) => word.trim()).filter((word) => word.length > 0);
}
