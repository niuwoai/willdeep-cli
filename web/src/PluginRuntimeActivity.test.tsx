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
  enabled: true, approval_gap: null,
  permissions: ["runtime.activity.read", "runtime.activity.control"],
  inferred_permissions: [], mcp_servers: [],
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
  attention: { total: 2, items: [
    {
      workspace: "/host/current", project: "Host", session_id: "pending-session",
      active_turn_id: "host-turn", title: "Approval", statuses: ["waiting_approval"],
      reasons: [{ status: "waiting_approval", failure_domain: null, exit_code: null }],
      approvals: [{ id: "gate-1", title: "Run `cargo test`?", summary: "crates/willdeep-cli" }],
    },
    {
      workspace: "/host/other", project: "Other", session_id: "other-project-session",
      active_turn_id: null, title: "Answer", statuses: ["waiting_answer"],
      reasons: [{ status: "waiting_answer", failure_domain: null, exit_code: null }],
    },
  ] },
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
  expect(replyFor(reply, "read")).toMatchObject({ result: {
    attention: { total: 2, items: [
      {
        workspace: "/host/current", project: "Host", session_id: "pending-session", title: "Approval",
        statuses: ["waiting_approval"],
        reasons: [{ status: "waiting_approval", failure_domain: null, exit_code: null }],
        approvals: [{ id: "gate-1", title: "Run `cargo test`?", summary: "crates/willdeep-cli" }],
        current: false,
      },
      {
        workspace: "/host/other", project: "Other", session_id: "other-project-session", title: "Answer",
        statuses: ["waiting_answer"], current: false,
      },
    ] },
    session: null,
  } });

  await send(frame, "runtimeActivityOpenAttention", "forged", { sessionID: "other-session" });
  expect(open).not.toHaveBeenCalled();
  expect(fetch).toHaveBeenCalledTimes(1);
  fetch.mockResolvedValueOnce(new Response(JSON.stringify({ error: "runtimeActivityDenied" }), { status: 403 }));
  await send(frame, "runtimeActivityOpenAttention", "revoked", { sessionID: "pending-session" });
  expect(open).not.toHaveBeenCalled();
  await send(frame, "runtimeActivityRead", "restore");
  await send(frame, "runtimeActivityOpenAttention", "open", { sessionID: "pending-session", activeTurnId: "forged-turn" });
  expect(open).toHaveBeenCalledExactlyOnceWith("pending-session", "host-turn", "/host/current");
  await send(frame, "runtimeActivityOpenAttention", "other-project", { sessionID: "other-project-session" });
  expect(open).toHaveBeenLastCalledWith("other-project-session", null, "/host/other");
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

it("resolves only gates from the last read and sends no page-supplied scope", async () => {
  const fetch = vi.fn(async (...[input]: [RequestInfo | URL, (RequestInit | undefined)?]) => {
    const url = String(input);
    if (url.includes("/approvals/")) return new Response(null, { status: 204 });
    return freshAttention();
  });
  vi.stubGlobal("fetch", fetch);
  const view = render(page());
  const frame = view.container.querySelector("iframe")!.contentWindow!;
  const reply = vi.spyOn(frame, "postMessage").mockImplementation(noop);
  const base = `/api/plugins/${RUNTIME_ACTIVITY_PLUGIN_ID}/runtime-activity`;

  await send(frame, "runtimeActivityResolveApproval", "before-read", { gateID: "gate-1", decision: "allow_once" });
  expect(replyFor(reply, "before-read")).toMatchObject({ error: "runtimeActivityDenied" });

  await send(frame, "runtimeActivityRead", "read");
  await send(frame, "runtimeActivityResolveApproval", "approve", {
    gateID: "gate-1", decision: "allow_once", workspace: "/foreign", sessionID: "foreign-session",
  });
  await waitFor(() => expect(replyFor(reply, "approve")).toMatchObject({ result: { ok: true } }));
  const resolveCall = fetch.mock.calls.find(([url]) => String(url).includes("/approvals/gate-1/resolve"));
  expect(resolveCall?.[0]).toBe(`${base}/approvals/gate-1/resolve`);
  expect(resolveCall?.[1]).toMatchObject({ body: JSON.stringify({ decision: "allow_once" }) });
  expect(fetch.mock.calls.filter(([url]) => String(url).endsWith("/runtime-activity")).length).toBeGreaterThanOrEqual(2);

  await send(frame, "runtimeActivityResolveApproval", "bad-decision", { gateID: "gate-1", decision: "always_allow" });
  expect(replyFor(reply, "bad-decision")).toMatchObject({ error: "runtimeActivityDenied" });
  await send(frame, "runtimeActivityResolveApproval", "forged-gate", { gateID: "gate-2", decision: "deny" });
  expect(replyFor(reply, "forged-gate")).toMatchObject({ error: "runtimeActivityDenied" });
});

it("reports a gate that disappeared and requires the control permission", async () => {
  let reads = 0;
  const fetch = vi.fn(async (input: RequestInfo | URL) => {
    const url = String(input);
    if (url.includes("/approvals/")) return new Response(null, { status: 204 });
    reads += 1;
    return reads === 1
      ? freshAttention()
      : new Response(JSON.stringify({ attention: { total: 0, items: [] }, session: null }));
  });
  vi.stubGlobal("fetch", fetch);
  const view = render(page());
  const frame = view.container.querySelector("iframe")!.contentWindow!;
  const reply = vi.spyOn(frame, "postMessage").mockImplementation(noop);
  await send(frame, "runtimeActivityRead", "read");
  await send(frame, "runtimeActivityResolveApproval", "gone", { gateID: "gate-1", decision: "allow_once" });
  await waitFor(() => expect(replyFor(reply, "gone")).toMatchObject({ error: "runtimeActivityGateGone" }));
  expect(fetch.mock.calls.some(([url]) => String(url).includes("/approvals/"))).toBe(false);
  cleanup();

  const readOnly = vi.fn(async (url: string) => {
    void url;
    return freshAttention();
  });
  vi.stubGlobal("fetch", readOnly);
  const guarded = render(page({ plugin: { ...plugin, permissions: ["runtime.activity.read"] } }));
  const guardedFrame = guarded.container.querySelector("iframe")!.contentWindow!;
  const guardedReply = vi.spyOn(guardedFrame, "postMessage").mockImplementation(noop);
  await send(guardedFrame, "runtimeActivityRead", "read");
  await send(guardedFrame, "runtimeActivityResolveApproval", "no-control", { gateID: "gate-1", decision: "allow_once" });
  expect(replyFor(guardedReply, "no-control")).toMatchObject({ error: "runtimeActivityDenied" });
  expect(readOnly.mock.calls.some(([url]) => String(url).includes("/approvals/"))).toBe(false);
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
