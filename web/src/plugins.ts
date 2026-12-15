// 插件宿主的前端契约。
//
// 后端 `crates/willdeep-cli/src/plugin_web.rs` 是这些形状的唯一来源；这里的
// 类型是它的镜像，字段名保持 snake_case，不做一层没必要的改名映射。

export type PluginSidebarView = { id: string; mode: "sessionList" | "declarative" | "none" };

export type PluginCommandView = {
  id: string;
  title: string;
  icon: string | null;
  /** `unsupported`：清单里声明了、但本宿主还没实现的 Host Command。 */
  handler: "host" | "mcpTool" | "navigate" | "unsupported";
};

export type PluginDestinationView = {
  id: string;
  qualified_id: string;
  title: string;
  icon: string | null;
  main_page: string;
  page_runtime: "localWeb" | "mcpApp" | "declarative" | "unknown";
  page_url: string | null;
  /** mcpApp 页面所属的 MCP 服务；页面自报的服务名一律不认，只用这一个。 */
  page_server: string | null;
  sidebar: PluginSidebarView | null;
  toolbar_commands: PluginCommandView[];
  default_pinned: boolean;
  pinned_order: number | null;
  /// 用户对左栏入口的选择。null 表示没表过态，按 default_pinned。
  show_in_rail: boolean | null;
};

/** 一条由浏览器选文件的命令：`accept` 直接给文件框，`max_bytes` 用来在上传前拦超大文件。 */
export type PluginFilePickerView = { command: string; accept: string; max_bytes: number };

export type PluginSettingView = {
  id: string;
  type: "string" | "number" | "boolean" | "enum" | "secret";
  title: string;
  description: string | null;
  default_value: string | null;
  options: string[];
  option_values?: string[];
  value: string | null;
  configured: boolean;
};

export type ApprovalGapView = { reason: string; detail: string | null };

export type PluginView = {
  id: string;
  name: string;
  version: string;
  description: string | null;
  source: string;
  builtin?: boolean;
  overrides_builtin?: boolean;
  enabled: boolean;
  approval_gap: ApprovalGapView | null;
  permissions: string[];
  inferred_permissions: string[];
  mcp_servers: string[];
  destinations: PluginDestinationView[];
  commands: PluginCommandView[];
  menus: Record<string, string[]>;
  settings: PluginSettingView[];
  /** 本宿主还不认识的清单词汇：`permission:x` / `hostAction:y` / `menu:z`。 */
  unsupported: string[];
  /** 要由浏览器弹文件框、而不是让 MCP 服务弹原生框的命令。 */
  file_pickers: PluginFilePickerView[];
  /** 插件中心批准前会获取与所展示清单一致的摘要。 */
  digest?: string;
};

// An upgrade from another window may keep both the destination and version.
// Never carry a frame, pending settings or an uninstall confirmation to new bytes.
export function pluginRevision(plugin: PluginView) {
  return JSON.stringify([plugin.id, plugin.source, plugin.version, plugin.digest]);
}

export type PluginFailureView = { path: string; reason: string };
export type PluginsResponse = { plugins: PluginView[]; failures: PluginFailureView[]; install_available?: boolean };

export type PluginInstallResult = {
  id: string;
  version: string;
  previous_version: string | null;
  action: "installed" | "upgraded" | "replaced" | "unchanged";
  builtin: boolean;
};

/** 升级等待重新审批期间，保留用户的启用设置，但暂停插件贡献的运行入口。 */
export function isPluginRunnable(plugin: PluginView): boolean {
  return plugin.enabled && plugin.approval_gap === null;
}

export type DeclarativeComponent = {
  id: string;
  kind: string;
  titleKey?: string;
  subtitleKey?: string;
  systemImage?: string;
  value?: string;
  progress?: number;
  command?: string;
  contextCommands?: string[];
  arguments?: Record<string, string>;
  children?: DeclarativeComponent[];
};

export type SidebarDocument = {
  document: { schemaVersion: number; components: DeclarativeComponent[] };
  degraded: string | null;
  strings: Record<string, string>;
};

export type CommandResponse = {
  kind: "host" | "navigate" | "tool";
  action?: string;
  destination?: string;
  result?: unknown;
};

/** 页面上下文，字段名与 macOS 宿主的 AgentPluginDestinationContext 一致。 */
export type DestinationContext = {
  destinationID: string;
  selectedItemID: string | null;
  workspaceReference: string | null;
  sessionReference: string | null;
  locale: string;
  colorScheme: string;
};

export class PluginRequestError extends Error {
  constructor(readonly status: number, message: string, readonly code?: string) {
    super(message);
  }
}

async function request<T>(url: string, init?: RequestInit): Promise<T> {
  const response = await fetch(url, init);
  const text = await response.text();
  if (!response.ok) {
    // A request-size limit may reject a ZIP before the JSON handler runs.
    let failure: { error?: string; code?: string } | null = null;
    try { failure = JSON.parse(text); } catch { /* HTTP status is enough */ }
    throw new PluginRequestError(response.status, failure?.error ?? response.statusText, failure?.code);
  }
  return (text ? JSON.parse(text) : {}) as T;
}

function jsonBody(body: unknown): RequestInit {
  return { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify(body) };
}

export function fetchPlugins(locale: string, review = false) {
  const suffix = review ? "&review=true" : "";
  return request<PluginsResponse>(`/api/plugins?locale=${encodeURIComponent(locale)}${suffix}`);
}

export function installPlugin(source: File | string) {
  const options = { mode: "same-origin", redirect: "error", cache: "no-store" } as const;
  if (typeof source === "string") {
    return request<PluginInstallResult>("/api/plugins/install/github", { ...options, ...jsonBody({ url: source.trim() }) });
  }
  return request<PluginInstallResult>("/api/plugins/install/zip", {
    ...options, method: "POST", headers: { "content-type": "application/zip" }, body: source,
  });
}

export function approvePlugin(pluginId: string, review: { version: string; source: string; digest: string }) {
  return request(`/api/plugins/${encodeURIComponent(pluginId)}/approve`, jsonBody(review));
}

/// `visible` 传 null 是撤销选择，回到插件清单的默认值。
export function setPluginRail(pluginId: string, visible: boolean | null) {
  return request(`/api/plugins/${encodeURIComponent(pluginId)}/rail`, jsonBody({ visible }));
}

export function setPluginEnabled(pluginId: string, enabled: boolean) {
  return request<{ enabled: boolean; approval_gap: ApprovalGapView | null }>(
    `/api/plugins/${encodeURIComponent(pluginId)}/enabled`,
    jsonBody({ enabled })
  );
}

export function setPluginSetting(pluginId: string, key: string, value: string | null) {
  return request(
    `/api/plugins/${encodeURIComponent(pluginId)}/settings/${encodeURIComponent(key)}`,
    jsonBody({ value })
  );
}

export function uninstallPlugin(pluginId: string) {
  return request(`/api/plugins/${encodeURIComponent(pluginId)}`, { method: "DELETE" });
}

export function fetchSidebar(pluginId: string, sidebarId: string, locale: string) {
  return request<SidebarDocument>(
    `/api/plugins/${encodeURIComponent(pluginId)}/sidebars/${encodeURIComponent(sidebarId)}?locale=${encodeURIComponent(locale)}`
  );
}

export function executePluginCommand(pluginId: string, commandId: string, args: unknown) {
  return request<CommandResponse>(
    `/api/plugins/${encodeURIComponent(pluginId)}/commands/${encodeURIComponent(commandId)}`,
    jsonBody({ arguments: args ?? {} })
  );
}

export function callPluginTool(pluginId: string, server: string, tool: string, args: unknown) {
  return request<unknown>(
    `/api/plugins/${encodeURIComponent(pluginId)}/mcp/call`,
    jsonBody({ server, tool, arguments: args ?? {} })
  );
}

export function readPluginResource(pluginId: string, server: string, uri: string) {
  return request<unknown>(
    `/api/plugins/${encodeURIComponent(pluginId)}/mcp/resource`,
    jsonBody({ server, uri })
  );
}

export function pluginProviders(pluginId: string) {
  return request<{ providers: unknown[] }>(`/api/plugins/${encodeURIComponent(pluginId)}/ai/providers`);
}

export function pluginComplete(pluginId: string, payload: unknown) {
  return request<{ text: string; model: string; providerID: string; toolCalls: unknown[] }>(
    `/api/plugins/${encodeURIComponent(pluginId)}/ai/complete`,
    jsonBody(payload)
  );
}

export function pluginCancel(pluginId: string, streamID: string) {
  return request<{ cancelled: boolean }>(
    `/api/plugins/${encodeURIComponent(pluginId)}/ai/cancel`,
    jsonBody({ streamID })
  );
}

export function pluginGenerateImage(pluginId: string, payload: unknown) {
  return request<{ mediaURL: string; filePath: string; model: string; providerID: string }>(
    `/api/plugins/${encodeURIComponent(pluginId)}/ai/image`,
    jsonBody(payload)
  );
}

export function pluginSkills(pluginId: string) {
  return request<{ skills: unknown[] }>(`/api/plugins/${encodeURIComponent(pluginId)}/skills`);
}

/** fs.list / read / search / write / patch。越界与权限都由宿主判，这里只转发。 */
export function pluginFs(pluginId: string, action: string, payload: unknown) {
  return request<Record<string, unknown>>(
    `/api/plugins/${encodeURIComponent(pluginId)}/fs/${encodeURIComponent(action)}`,
    jsonBody(payload)
  );
}

export function pluginRunProcess(pluginId: string, command: string, confirmed: boolean) {
  return request<{ summary: string; output: string; exitCode: number; truncated: boolean }>(
    `/api/plugins/${encodeURIComponent(pluginId)}/process/run`,
    jsonBody({ command, confirmed })
  );
}

export function pluginFetch(pluginId: string, payload: unknown) {
  return request<{ status: number; headers: Record<string, string>; body: string; truncated: boolean }>(
    `/api/plugins/${encodeURIComponent(pluginId)}/net/fetch`,
    jsonBody(payload)
  );
}

/**
 * 效果发生在浏览器里、但「准不准」由宿主判的那几条：剪贴板、通知、
 * 把文本递给主 Agent、订阅宿主事件、打开会话。宿主只回准不准。
 */
export const RUNTIME_ACTIVITY_PLUGIN_ID = "willdeep-runtime-activity";
export const RUNTIME_ACTIVITY_PERMISSION = "runtime.activity.read";
export const RUNTIME_ACTIVITY_CONTROL_PERMISSION = "runtime.activity.control";

type RuntimeAttentionReason = {
  status: string;
  failure_domain: string | null;
  exit_code: number | null;
};

export type RuntimeActivityApproval = {
  id: string;
  /** Redacted tool/action title from the Runtime, never raw arguments. */
  title: string;
  summary: string;
};

export type RuntimeAttentionRow = {
  /** Registered project root. The host uses it to keep the item scoped. */
  workspace: string;
  project: string;
  session_id: string;
  active_turn_id: string | null;
  title: string | null;
  statuses: string[];
  /** Optional for older hosts; carries failure domain and exit code when present. */
  reasons?: RuntimeAttentionReason[];
  approvals?: RuntimeActivityApproval[];
};

type RuntimeActivitySnapshot = {
  attention: { total: number; items: RuntimeAttentionRow[] };
  session: unknown;
};

export async function readPluginRuntimeActivity(workspace: string | null, sessionId: string | null) {
  try {
    return await request<RuntimeActivitySnapshot>(`/api/plugins/${RUNTIME_ACTIVITY_PLUGIN_ID}/runtime-activity`, {
      ...jsonBody({ workspace, session: sessionId }),
      signal: AbortSignal.timeout(10_000),
    });
  } catch (error) {
    throw runtimeActivityError(error);
  }
}

/**
 * Resolve one approval that the page already displayed. The page sends only the
 * gate id and the decision; Rust reverses the gate to its Workspace and Session
 * and re-reads the snapshot before resolving it.
 */
export async function resolvePluginRuntimeActivityApproval(
  pluginId: string,
  gateId: string,
  decision: "allow_once" | "deny"
) {
  try {
    return await request<{ ok?: true }>(
      `/api/plugins/${encodeURIComponent(pluginId)}/runtime-activity/approvals/${encodeURIComponent(gateId)}/resolve`,
      {
        ...jsonBody({ decision }),
        signal: AbortSignal.timeout(10_000),
      }
    );
  } catch (error) {
    throw runtimeActivityError(error);
  }
}

/**
 * Agent run history and workflow history are separate read-only routes. The
 * page cannot choose a workspace or session: the host inserts the ones it
 * already validated, and Rust re-checks the agent/session ownership.
 */
export async function readPluginRuntimeActivityAgentRuns(
  workspace: string,
  sessionId: string,
  agentId: string,
  afterSequence?: number | null
) {
  try {
    return await request<{ runs: unknown[]; next_after_sequence: number | null }>(
      `/api/plugins/${RUNTIME_ACTIVITY_PLUGIN_ID}/runtime-activity/agent-runs`,
      {
        ...jsonBody({ workspace, session: sessionId, agent_id: agentId, after_sequence: afterSequence ?? null }),
        signal: AbortSignal.timeout(10_000),
      }
    );
  } catch (error) {
    throw runtimeActivityError(error);
  }
}

export async function readPluginRuntimeActivityWorkflows(workspace: string, sessionId: string) {
  try {
    return await request<{ runs: { total: number; items: unknown[] } }>(
      `/api/plugins/${RUNTIME_ACTIVITY_PLUGIN_ID}/runtime-activity/workflows`,
      {
        ...jsonBody({ workspace, session: sessionId }),
        signal: AbortSignal.timeout(10_000),
      }
    );
  } catch (error) {
    throw runtimeActivityError(error);
  }
}

function runtimeActivityError(error: unknown) {
  if (error instanceof PluginRequestError && [400, 401, 403].includes(error.status)) {
    return new Error("runtimeActivityDenied", { cause: error });
  }
  if (error instanceof PluginRequestError && error.status === 404) {
    return new Error("runtimeActivityGateGone", { cause: error });
  }
  return new Error("runtimeActivityUnavailable", { cause: error });
}

export function pluginHostAction(pluginId: string, action: string, payload: unknown) {
  return request<Record<string, unknown>>(
    `/api/plugins/${encodeURIComponent(pluginId)}/host/${encodeURIComponent(action)}`,
    jsonBody(payload)
  );
}

/**
 * 上传前先按宿主给的同一份规则把一遍：文件框的 `accept` 用户可以绕过去
 * （「所有文件」），几百 MB 的文件也没必要传完才被服务端拒。回错误码，
 * 与服务端同名；`null` 表示可以传。服务端照样再核一遍。
 */
export function filePickerRejection(
  file: { name: string; size: number },
  picker: Pick<PluginFilePickerView, "accept" | "max_bytes">
): string | null {
  const dot = file.name.lastIndexOf(".");
  const extension = dot > 0 ? file.name.slice(dot).toLowerCase() : "";
  if (!extension || !picker.accept.split(",").includes(extension)) return "unsupportedFileType";
  if (file.size === 0 || file.size > picker.max_bytes) return "invalidSize";
  return null;
}

/**
 * 浏览器选好的文件上传到宿主，回服务端绝对路径。
 *
 * 请求体就是文件本身，不转 base64：导入的音乐能到 200 MiB，服务端边收边落盘。
 * `commandId` 决定服务端按哪条命令的类型白名单与大小上限来收。
 */
export function uploadPluginFile(pluginId: string, commandId: string, file: File) {
  const query = new URLSearchParams({ command: commandId, name: file.name });
  return request<{ path: string; mediaURL: string; byteSize: number }>(
    `/api/plugins/${encodeURIComponent(pluginId)}/files?${query}`,
    { method: "POST", headers: { "content-type": "application/octet-stream" }, body: file }
  );
}

export function readPluginStorage(pluginId: string, key?: string) {
  const suffix = key === undefined ? "" : `?key=${encodeURIComponent(key)}`;
  return request<{ value?: unknown; keys?: string[] }>(
    `/api/plugins/${encodeURIComponent(pluginId)}/storage${suffix}`
  );
}

export function writePluginStorage(pluginId: string, key: string, value: string | null) {
  return request(`/api/plugins/${encodeURIComponent(pluginId)}/storage`, jsonBody({ key, value }));
}

/** 结构化存储（`window.willdeep.storage.*`）：值是任意 JSON，与垫片分开存。 */
export function writePluginStore(pluginId: string, key: string, json: unknown | null) {
  return request(
    `/api/plugins/${encodeURIComponent(pluginId)}/storage`,
    jsonBody({ key, scope: "store", json })
  );
}

export function clearPluginStorage(pluginId: string) {
  return request(`/api/plugins/${encodeURIComponent(pluginId)}/storage`, { method: "DELETE" });
}

/** localWeb 页面的 iframe 地址；mcpApp / declarative 页面由宿主渲染文档。 */
export function pageUrl(plugin: PluginView, destination: PluginDestinationView): string | null {
  if (destination.page_runtime === "localWeb") return destination.page_url;
  if (destination.page_runtime === "mcpApp") {
    return `/plugin-page/${encodeURIComponent(plugin.id)}/${encodeURIComponent(destination.main_page)}`;
  }
  return null;
}

/**
 * 目的地排序：清单默认固定的排在前面，其次是用户后来放进左栏的，其余按用户钉的顺序，
 * 最后按标题。入口栏最多展示 5 个，其余留在插件菜单。
 *
 * 左栏入口看 `show_in_rail`：用户表过态就以它为准，没表过态才退回 `default_pinned`。
 */
export const MAX_PINNED_DESTINATIONS = 5;

export function shownInRail(destination: PluginDestinationView): boolean {
  return destination.show_in_rail ?? destination.default_pinned;
}

export function orderedDestinations(plugins: PluginView[]): Array<{ plugin: PluginView; destination: PluginDestinationView }> {
  const items = plugins
    .filter(isPluginRunnable)
    .flatMap((plugin) => plugin.destinations.map((destination) => ({ plugin, destination })));
  return items.sort((left, right) => {
    if (left.destination.default_pinned !== right.destination.default_pinned) {
      return left.destination.default_pinned ? -1 : 1;
    }
    if (shownInRail(left.destination) !== shownInRail(right.destination)) {
      return shownInRail(left.destination) ? -1 : 1;
    }
    const leftOrder = left.destination.pinned_order ?? Number.MAX_SAFE_INTEGER;
    const rightOrder = right.destination.pinned_order ?? Number.MAX_SAFE_INTEGER;
    if (leftOrder !== rightOrder) return leftOrder - rightOrder;
    return left.destination.title.localeCompare(right.destination.title);
  });
}
