// @vitest-environment jsdom
import { afterEach, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { ChakraProvider, defaultSystem } from "@chakra-ui/react";
import { messages } from "./i18n";
import type { RuntimeActivity, RuntimeAgent, AgentTeamSummary } from "./RuntimeSidebar";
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
const child: RuntimeAgent = {
  id: "child", parent_id: "root", label: "review", background: true, profile: "reader",
  model: null, status: "working", current_turn: 1, current_tool: null, total_tokens: 42,
  elapsed_seconds: 1, finished_seconds_ago: null, worktree_branch: null, dedicated_worktree: false,
};

function panel(team: AgentTeamSummary, agent = child) {
  const activity: RuntimeActivity = { tools: [], artifacts: [], tasks: [], agents: [agent], gates: [], attention_count: 0, teams: [team] };
  return <ChakraProvider value={defaultSystem}><SessionAgentTeam activity={activity} messages={t} language="zh-CN"
    workspace="/selected" session="session" onClose={vi.fn()} /></ChakraProvider>;
}

afterEach(() => { cleanup(); vi.unstubAllGlobals(); });

it("主任务从运行到结束，面板始终只提供查看和关闭操作", () => {
  const send = vi.fn();
  vi.stubGlobal("fetch", send);
  const view = render(panel(fixture));
  const team = within(screen.getByRole("complementary", { name: t.agentTeam }));
  for (const status of ["working", "queued", "done", "interrupted"]) {
    const profiles = status === "working" ? fixture.read_only_profiles : undefined;
    view.rerender(panel({ ...fixture, read_only_profiles: profiles }, { ...child, status }));
    expect(team.getByText(new RegExp(t.teamUsage))).toBeTruthy();
    expect(team.queryByRole("textbox")).toBeNull();
    expect(team.queryByRole("combobox")).toBeNull();
    expect(team.getAllByRole("button")).toEqual([
      team.getByRole("button", { name: t.close }),
      team.getByRole("button", { name: t.details }),
    ]);
  }
  expect(send).not.toHaveBeenCalled();
});

it("没有当前会话的团队时展示空状态，隐藏其他会话的 Agent", () => {
  render(panel({ ...fixture, parent_session_id: "another" }));
  expect(screen.getByText(t.agentTeamEmpty)).toBeTruthy();
  expect(screen.queryByText("review")).toBeNull();
  expect(screen.queryByRole("button", { name: t.details })).toBeNull();
});

it("所有 Agent 已结束并折叠后仍可查看详情和运行历史", async () => {
  const send = vi.fn(async () => Response.json({ runs: [], next_after_sequence: null }));
  vi.stubGlobal("fetch", send);
  render(panel({ ...fixture, read_only_profiles: undefined }, { ...child, status: "done", finished_seconds_ago: 600 }));
  fireEvent.click(screen.getByRole("button", { name: t.showAgentHistory }));
  fireEvent.click(screen.getByRole("button", { name: t.details }));
  expect(screen.getByText(t.agentDetails)).toBeTruthy();
  fireEvent.click(screen.getByRole("button", { name: t.runHistory }));
  expect(await screen.findByText(t.noRunHistory)).toBeTruthy();
  expect(send).toHaveBeenCalledExactlyOnceWith("/api/runtime/agents/child/runs?workspace=%2Fselected", { cache: "no-store" });
});
