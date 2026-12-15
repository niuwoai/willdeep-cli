// @vitest-environment jsdom
import { afterEach, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { ChakraProvider, defaultSystem } from "@chakra-ui/react";
import { messages } from "./i18n";
import type { RuntimeActivity, AgentTeamSummary } from "./RuntimeSidebar";
import { SessionAgentTeam } from "./SessionAgentTeam";

const t = messages["zh-CN"];
const usage = { model_calls: 0, unknown_usage_calls: 0, accounted_tokens: 0,
  input_tokens: null, output_tokens: null, cache_read_tokens: null, total_tokens: null, uncertain_execution: false };
const fixture: AgentTeamSummary = {
  parent_session_id: "session", policy: null, running: 0, queued: 0, completed_runs: 0, workers: [],
  usage, parent_usage: usage, child_usage: usage, auxiliary_usage: usage, compression_usage: usage, ledger_incomplete: false,
  read_only_profiles: [
    { id: "generalist", agy: false, model: "local" },
    { id: "user/checker", agy: true, model: "configured" },
  ],
};
const refresh = vi.fn(async () => {});
function panel(team: AgentTeamSummary) {
  const activity: RuntimeActivity = { tools: [], artifacts: [], tasks: [], agents: [], gates: [], attention_count: 0, teams: [team] };
  return <ChakraProvider value={defaultSystem}><SessionAgentTeam activity={activity} messages={t} language="zh-CN"
    workspace="/selected" session="session" onRefresh={refresh} onClose={vi.fn()} /></ChakraProvider>;
}

afterEach(() => { cleanup(); vi.unstubAllGlobals(); vi.clearAllMocks(); });

it("queues the active parent's configured agy specialist without sending model or executor settings", async () => {
  const send = vi.fn(async () => new Response("{}", { status: 202 }));
  vi.stubGlobal("fetch", send);
  render(panel(fixture));
  expect(screen.getByRole("option", { name: "user/checker · agy · configured" })).toBeTruthy();
  fireEvent.change(screen.getByLabelText(t.agentProfile), { target: { value: "user/checker" } });
  const field = screen.getByLabelText(t.agentTask);
  fireEvent.change(field, { target: { value: "  inspect  " } });
  fireEvent.keyDown(field, { key: "Enter", isComposing: true });
  expect(send).not.toHaveBeenCalled();
  fireEvent.click(screen.getByRole("button", { name: t.spawnAgent }));
  await waitFor(() => expect(refresh).toHaveBeenCalledOnce());
  expect(send).toHaveBeenCalledExactlyOnceWith("/api/runtime/agents/spawn", expect.objectContaining({
    body: JSON.stringify({ workspace: "/selected", session_id: "session", profile: "user/checker", prompt: "inspect" }),
  }));
});

it("never silently replaces a removed selection or dispatches to another parent", () => {
  const send = vi.fn();
  vi.stubGlobal("fetch", send);
  const view = render(panel(fixture));
  fireEvent.change(screen.getByLabelText(t.agentProfile), { target: { value: "user/checker" } });
  fireEvent.change(screen.getByLabelText(t.agentTask), { target: { value: "inspect" } });
  for (const stale of [
    { ...fixture, read_only_profiles: fixture.read_only_profiles?.slice(0, 1) },
    { ...fixture, parent_session_id: "another" },
    { ...fixture, read_only_profiles: [] },
  ]) {
    view.rerender(panel(stale));
    fireEvent.click(screen.getByRole("button", { name: t.spawnAgent }));
    fireEvent.keyDown(screen.getByLabelText(t.agentTask), { key: "Enter" });
    expect(send).not.toHaveBeenCalled();
  }
});

it("keeps the draft intact and displays a rejection without an automatic retry", async () => {
  const send = vi.fn(async () => new Response(JSON.stringify({ error: "Parent ended" }), { status: 409 }));
  vi.stubGlobal("fetch", send);
  render(panel(fixture));
  fireEvent.change(screen.getByLabelText(t.agentTask), { target: { value: "inspect" } });
  fireEvent.click(screen.getByRole("button", { name: t.spawnAgent }));
  expect((await screen.findByRole("alert")).textContent).toContain("Parent ended");
  expect(screen.getByDisplayValue("inspect")).toBeTruthy();
  expect(send).toHaveBeenCalledOnce();
});
