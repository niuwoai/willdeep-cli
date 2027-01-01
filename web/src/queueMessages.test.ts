import { expect, it } from "vitest";
import { queueText, runningInputFeedback } from "./queueMessages";
import type { RuntimeActivity } from "./RuntimeSidebar";

it("progress feedback reports missing evidence and never borrows another session's tools or gate", () => {
  const activity: RuntimeActivity = {
    tools: [{ id: "tool", session_id: "other", turn_id: null, task_id: "task", agent_id: "agent", name: "private_tool", status: "running", started_at_ms: 1, completed_at_ms: null }],
    tasks: [{ id: "task", session_id: "other", turn_id: null, agent_id: "agent", status: "waiting_approval", profile: null, elapsed_seconds: 1, exit_code: null, failure_domain: null }],
    gates: [{ kind: "approval", id: "gate", task_id: "task", description: "other session's operation", always_allow_available: false }],
    artifacts: [], agents: [], attention_count: 1,
  };
  for (const language of ["zh-CN", "en", "ja"] as const) {
    expect(runningInputFeedback(activity, "current", language)).toEqual({ gateId: undefined, text: queueText("noProgress", language) });
  }
});

it("快捷键需要已有会话时提供本地化说明", () => {
  for (const language of ["zh-CN", "en", "ja"] as const) {
    expect(queueText("enqueueNeedsSession", language).length).toBeGreaterThan(0);
  }
});
