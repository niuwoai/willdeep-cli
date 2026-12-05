// @vitest-environment jsdom
import { ChakraProvider, defaultSystem } from "@chakra-ui/react";
import { act, cleanup, render, waitFor } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { messages } from "./i18n";
import { PluginPage } from "./PluginPage";
import { RUNTIME_ACTIVITY_PLUGIN_ID, type PluginDestinationView, type PluginView } from "./plugins";

const destination: PluginDestinationView = {
  id: "runtime-activity", qualified_id: `${RUNTIME_ACTIVITY_PLUGIN_ID}:runtime-activity`, title: "Runtime Activity",
  icon: null, main_page: "runtime-activity.main", page_runtime: "localWeb", page_url: "about:blank", page_server: null,
  sidebar: null, toolbar_commands: [], default_pinned: true, pinned_order: null, show_in_rail: null,
};
const plugin: PluginView = {
  id: RUNTIME_ACTIVITY_PLUGIN_ID, name: destination.title, version: "1.0.0", description: null, source: "shared",
  enabled: true, approval_gap: null, permissions: ["runtime.activity.read"], inferred_permissions: [], mcp_servers: [],
  settings: [], unsupported: [], file_pickers: [], destinations: [destination], commands: [], menus: {},
};
const noop = () => undefined;

function page(overrides: Partial<Parameters<typeof PluginPage>[0]> = {}) {
  return <ChakraProvider value={defaultSystem}>
    <PluginPage plugin={plugin} destination={destination} messages={messages.en} locale="en" colorScheme="light"
      workspace="/host/current" sessionId="current-session" selectedItemId={null} onSelectItem={noop} onNavigate={noop}
      onOpenPluginCenter={noop} busy={false} onChatText={noop} onOpenSession={noop} onOpenAttentionSession={noop}
      {...overrides} />
  </ChakraProvider>;
}

function send(source: Window, type: string, requestID: string, payload: Record<string, unknown> = {}) {
  return act(async () => {
    window.dispatchEvent(new MessageEvent("message", {
      source,
      data: { __willdeep: 1, type, requestID, ...payload },
    }));
  });
}

const freshAttention = () => new Response(JSON.stringify({
  attention: { total: 1, items: [{
    session_id: "pending-session", active_turn_id: "host-turn", title: "Approval", statuses: ["waiting_approval"],
    reasons: [{ status: "waiting_approval", failure_domain: null, exit_code: null }],
  }] },
  session: null,
}));
const agentRuns = () => new Response(JSON.stringify({
  runs: [{ id: "run-1", label: "inspect", status: "completed", reason: "spawn", usage: { total_tokens: 12, model_calls: 1 } }],
  next_after_sequence: null,
}));
const workflowRuns = () => new Response(JSON.stringify({
  runs: { total: 1, items: [{ id: "workflow-1", definition_id: "nightly", status: "running" }] },
}));

function routedFetch() {
  return vi.fn(async (input: RequestInfo | URL) => {
    const url = String(input);
    if (url.endsWith("/runtime-activity/agent-runs")) return agentRuns();
    if (url.endsWith("/runtime-activity/workflows")) return workflowRuns();
    return freshAttention();
  });
}

function replyFor(reply: { mock: { calls: unknown[][] } }, requestID: string) {
  return reply.mock.calls
    .map((call) => call[0] as { requestID?: string })
    .find((message) => message.requestID === requestID);
}

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

it("reads the host scope, omits the turn ID, and opens only a freshly authorized attention session", async () => {
  const fetch = vi.fn(async () => freshAttention());
  vi.stubGlobal("fetch", fetch);
  const open = vi.fn();
  const view = render(page({ onOpenAttentionSession: open }));
  const iframe = view.container.querySelector("iframe")!;
  expect(iframe.getAttribute("sandbox")).toBe("allow-scripts");
  const frame = iframe.contentWindow!;
  const reply = vi.spyOn(frame, "postMessage").mockImplementation(noop);

  await send(window, "runtimeActivityRead", "foreign-source");
  expect(fetch).not.toHaveBeenCalled();
  await send(frame, "runtimeActivityRead", "read", { workspace: "/foreign", sessionID: "foreign-session" });
  expect(fetch).toHaveBeenCalledExactlyOnceWith(`/api/plugins/${RUNTIME_ACTIVITY_PLUGIN_ID}/runtime-activity`,
    expect.objectContaining({ body: JSON.stringify({ workspace: "/host/current", session: "current-session" }) }));
  expect(reply).toHaveBeenCalledWith(expect.objectContaining({ requestID: "read", result: {
    attention: { total: 1, items: [{
      session_id: "pending-session", title: "Approval", statuses: ["waiting_approval"],
      reasons: [{ status: "waiting_approval", failure_domain: null, exit_code: null }],
      current: false,
    }] },
    session: null,
  } }), "*");

  await send(frame, "runtimeActivityOpenAttention", "forged", { sessionID: "other-session" });
  expect(open).not.toHaveBeenCalled();
  expect(fetch).toHaveBeenCalledTimes(1);
  fetch.mockResolvedValueOnce(new Response(JSON.stringify({ error: "runtimeActivityDenied" }), { status: 403 }));
  await send(frame, "runtimeActivityOpenAttention", "revoked", { sessionID: "pending-session" });
  expect(open).not.toHaveBeenCalled();
  await send(frame, "runtimeActivityRead", "restore");
  await send(frame, "runtimeActivityOpenAttention", "open", { sessionID: "pending-session", activeTurnId: "forged-turn" });
  expect(open).toHaveBeenCalledExactlyOnceWith("pending-session", "host-turn");
});

it("reads agent run and workflow history with the host scope and surfaces denials", async () => {
  const fetch = routedFetch();
  vi.stubGlobal("fetch", fetch);
  const view = render(page());
  const frame = view.container.querySelector("iframe")!.contentWindow!;
  const reply = vi.spyOn(frame, "postMessage").mockImplementation(noop);
  const base = `/api/plugins/${RUNTIME_ACTIVITY_PLUGIN_ID}/runtime-activity`;

  await send(window, "runtimeActivityAgentRuns", "foreign-runs", { agentID: "agent-1" });
  expect(fetch).not.toHaveBeenCalled();

  await send(frame, "runtimeActivityAgentRuns", "runs", {
    agentID: "agent-1", workspace: "/foreign", sessionID: "foreign-session", afterSequence: 9,
  });
  expect(fetch).toHaveBeenCalledExactlyOnceWith(`${base}/agent-runs`, expect.objectContaining({
    body: JSON.stringify({ workspace: "/host/current", session: "current-session", agent_id: "agent-1", after_sequence: 9 }),
  }));
  expect(replyFor(reply, "runs")).toMatchObject({
    result: { runs: [expect.objectContaining({ id: "run-1" })], next_after_sequence: null },
  });

  await send(frame, "runtimeActivityAgentRuns", "missing-agent");
  expect(replyFor(reply, "missing-agent")).toMatchObject({ error: "runtimeActivityScopeDenied" });
  expect(fetch).toHaveBeenCalledTimes(1);

  await send(frame, "runtimeActivityWorkflows", "workflows", { workspace: "/foreign", sessionID: "foreign-session" });
  expect(fetch).toHaveBeenCalledTimes(2);
  expect(fetch).toHaveBeenLastCalledWith(`${base}/workflows`, expect.objectContaining({
    body: JSON.stringify({ workspace: "/host/current", session: "current-session" }),
  }));
  expect(replyFor(reply, "workflows")).toMatchObject({ result: { runs: { total: 1 } } });

  fetch.mockResolvedValueOnce(new Response(JSON.stringify({ error: "runtimeActivityDenied" }), { status: 403 }));
  await send(frame, "runtimeActivityAgentRuns", "denied", { agentID: "agent-1" });
  expect(replyFor(reply, "denied")).toMatchObject({ error: "runtimeActivityDenied" });

  fetch.mockResolvedValueOnce(new Response("{}", { status: 503 }));
  await send(frame, "runtimeActivityWorkflows", "offline");
  expect(replyFor(reply, "offline")).toMatchObject({ error: "runtimeActivityUnavailable" });
});

it("drops in-flight results on workspace changes and rejects the stale frame", async () => {
  let finish: (response: Response) => void = noop;
  const fetch = vi.fn(() => new Promise<Response>((resolve) => { finish = resolve; }));
  vi.stubGlobal("fetch", fetch);
  const open = vi.fn();
  const view = render(page({ onOpenAttentionSession: open }));
  const formerFrame = view.container.querySelector("iframe")!.contentWindow!;
  const formerReply = vi.spyOn(formerFrame, "postMessage").mockImplementation(noop);
  await send(formerFrame, "runtimeActivityRead", "old");
  view.rerender(page({ workspace: "/host/next", sessionId: null, onOpenAttentionSession: open }));
  const nextFrame = view.container.querySelector("iframe")!.contentWindow!;
  const nextReply = vi.spyOn(nextFrame, "postMessage").mockImplementation(noop);
  await act(async () => { finish(freshAttention()); });
  expect(formerReply.mock.calls.some(([message]) => message.requestID === "old")).toBe(false);
  expect(nextReply.mock.calls.some(([message]) => message.requestID === "old")).toBe(false);
  await send(formerFrame, "runtimeActivityOpenAttention", "stale", { sessionID: "pending-session" });
  await send(nextFrame, "runtimeActivityOpenAttention", "unseen", { sessionID: "pending-session" });
  await waitFor(() => expect(nextReply).toHaveBeenCalledWith(expect.objectContaining({ requestID: "unseen", error: "runtimeActivityDenied" }), "*"));
  expect(open).not.toHaveBeenCalled();
});
