import type { ProviderSettingsSnapshot } from "./ConfigurationSettings";
import type { gatewayNames, setupText } from "./setupMessages";

export type Gateway = keyof typeof gatewayNames;
export type Catalog = { name: Gateway; base: string; models: string[]; requires_key?: boolean };
export type CloudDraft = { id: string; provider: string; api: string; api_base: string; model: string };
export type InvalidField = "id" | "provider" | "api" | "api_base" | "model" | "api_key";
export type Errors = Partial<Record<InvalidField, string>>;
type Labels = ReturnType<typeof setupText>;

const KNOWN_FIELDS = new Set<InvalidField>(["id", "provider", "api", "api_base", "model", "api_key"]);

export class ProviderSaveError extends Error {
  field?: InvalidField;
  code?: string;

  constructor(message: string, field?: InvalidField, code?: string) {
    super(message);
    this.name = "ProviderSaveError";
    this.field = field;
    this.code = code;
  }
}

export function mapProviderSaveError(
  status: number,
  result: { error?: string; field?: string; code?: string } | null,
  copy: Labels,
  stale: string,
): ProviderSaveError {
  if (status === 409) return new ProviderSaveError(stale, undefined, "stale_config");
  if (status === 403) return new ProviderSaveError(copy.unsupported, undefined, "forbidden");
  const field = result?.field && KNOWN_FIELDS.has(result.field as InvalidField)
    ? (result.field as InvalidField)
    : undefined;
  const code = typeof result?.code === "string" ? result.code : undefined;
  const raw = typeof result?.error === "string" ? result.error : "";
  switch (code) {
    case "invalid_id":
      return new ProviderSaveError(copy.id, field ?? "id", code);
    case "reserved_id":
      return new ProviderSaveError(copy.reserved, field ?? "id", code);
    case "invalid_api_base":
    case "https_required":
      return new ProviderSaveError(copy.base, field ?? "api_base", code);
    case "protocol_mismatch":
    case "invalid_api":
    case "invalid_provider":
      return new ProviderSaveError(copy.mismatch, field ?? "api", code);
    case "invalid_model":
      return new ProviderSaveError(copy.model, field ?? "model", code);
    case "api_key_required":
      return new ProviderSaveError(copy.key, field ?? "api_key", code);
    case "invalid_api_key":
      return new ProviderSaveError(copy.invalidKey, field ?? "api_key", code);
    case "managed_credential":
      return new ProviderSaveError(copy.managed, field ?? "api_key", code);
    default:
      if (/Credentials|already exists/i.test(raw)) {
        return new ProviderSaveError(copy.managed, field, "managed_credential");
      }
      return new ProviderSaveError(copy.failed, field, code);
  }
}

export function defaults(provider = "openai-compatible") {
  const anthropic = provider === "anthropic";
  return { provider, api: anthropic ? "anthropic-messages" : "chat-completions",
    api_base: anthropic ? "https://api.anthropic.com" : provider === "some-im" ? "https://some.im/v1" : "https://api.openai.com/v1" };
}

function baseError(draft: CloudDraft, copy: Labels) {
  const raw = draft.api_base.trim();
  if (!/^https:\/\/[^/]/i.test(raw) || /[?#\\\s]/.test(raw)) return copy.base;
  let url: URL;
  try { url = new URL(raw); } catch { return copy.base; }
  if (url.username || url.password || !url.hostname || url.port === "0") return copy.base;
  if ((url.hostname === "api.anthropic.com" && draft.provider !== "anthropic")
    || (url.hostname === "api.openai.com" && draft.provider !== "openai-compatible")) return copy.mismatch;
}

export function validKey(key: string) {
  return /^[!-~]{1,4096}$/.test(key) && !/^Bearer$/i.test(key);
}

export function validate(draft: CloudDraft, key: string, saved: boolean, copy: Labels): Errors {
  const errors: Errors = {};
  const base = baseError(draft, copy);
  if (base && !(saved && !key && draft.api_base.startsWith("http://"))) errors.api_base = base;
  if ((draft.provider === "anthropic") !== (draft.api === "anthropic-messages")) errors.api = copy.mismatch;
  if (!draft.model.trim() || new TextEncoder().encode(draft.model.trim()).length > 256 || /\p{Cc}/u.test(draft.model)) errors.model = copy.model;
  if (!key && !saved) errors.api_key = copy.key;
  else if (key && !validKey(key)) errors.api_key = copy.invalidKey;
  if (!/^[\w-]{1,64}$/.test(draft.id)) errors.id = copy.id;
  else if (draft.id === "magpie-cli") errors.id = copy.reserved;
  return errors;
}

export const localRequest = {
  headers: { "content-type": "application/json", "X-WillDeep-Credentials": "1" },
  mode: "same-origin", credentials: "same-origin", redirect: "error", cache: "no-store", referrerPolicy: "no-referrer",
} as const;

export async function scan(type: Gateway, signal: AbortSignal | undefined, copy: Labels, auth?: { base: string; api_key: string }): Promise<Catalog> {
  const response = await fetch(`/api/setup/local/${type}`, { ...localRequest, signal,
    ...(auth && { method: "POST", body: JSON.stringify(auth) }),
  });
  if (response.status === 401) throw new Error(copy.rejected);
  if (!response.ok) throw new Error(response.status === 403 ? copy.blocked : copy.offline);
  const catalog: Catalog = await response.json();
  if (catalog.name !== type || !Array.isArray(catalog.models) || (auth && auth.base !== catalog.base)) throw new Error(copy.offline);
  return catalog;
}

export async function saveCloud(body: string, copy: Labels, stale: string): Promise<ProviderSettingsSnapshot> {
  const response = await fetch("/api/settings/providers", { ...localRequest, method: "PUT", body });
  const result = await response.json().catch(() => null);
  if (!response.ok) {
    throw mapProviderSaveError(response.status, result, copy, stale);
  }
  if (!result || !Array.isArray(result.providers) || typeof result.revision !== "string") {
    throw new ProviderSaveError(copy.failed);
  }
  return result;
}

export async function saveLocal(catalog: Catalog, model: string, revision: string, copy: Labels, stale: string, key: string) {
  const response = await fetch(`/api/setup/local/${catalog.name}`, {
    ...localRequest, method: "PUT", body: JSON.stringify({ model, revision, base: catalog.base, api_key: key || undefined }),
  });
  if (response.status === 401) throw new Error(copy.rejected);
  if (response.status === 409) {
    const conflict = await response.json().catch(() => null);
    throw new Error(conflict?.error === "gateway_profile_exists" ? copy.managed : stale);
  }
  if (response.status === 403) throw new Error(copy.blocked);
  if (response.status === 404) throw new Error(copy.offline);
  if (!response.ok) throw new Error(response.status === 400 ? copy.changed : copy.localFailed);
}
