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
  attention: { total: 1, items: [{ session_id: "pending-session", active_turn_id: "host-turn", title: "Approval", statuses: ["waiting_approval"] }] },
  session: null,
}));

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
    attention: { total: 1, items: [{ session_id: "pending-session", title: "Approval", statuses: ["waiting_approval"], current: false }] },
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
