// @vitest-environment jsdom
import { expect, it, vi } from "vitest";
import { GateSync, observeGates } from "./gateSync";
import type { RuntimeActivity } from "./RuntimeSidebar";

const ready: RuntimeActivity = { gates: ["a", "b"].map(id => ({ id, task_id: id, kind: "approval", description: "confirm", always_allow_available: false })), tasks: [], artifacts: [], agents: [], tools: [], attention_count: 2 };

it("cannot resurrect a resolved gate from a slow poll or an older snapshot", () => {
  const sync = new GateSync();
  const slow = sync.request();
  sync.close("a");
  expect(sync.snapshot(slow, ready)).toBeNull();
  const next = sync.request();
  const visible = sync.snapshot(next, ready)!;
  expect(visible.gates.map(g => g.id)).toEqual(["b"]);
  expect(visible.attention_count).toBe(1);
  sync.snapshot(sync.request(), { ...ready, gates: [] });
  expect(sync.snapshot(next, ready)).toBeNull();
});

it("requests current state on reconnect and unsubscribes on navigation", () => {
  const refresh = vi.fn();
  const stop = observeGates(refresh);
  window.dispatchEvent(new Event("online"));
  expect(refresh).toHaveBeenCalledTimes(1);
  stop();
  window.dispatchEvent(new Event("focus"));
  expect(refresh).toHaveBeenCalledTimes(1);
});

it("rejects an earlier partial snapshot once a turn settles, including during a failed refresh", () => {
  const sync = new GateSync();
  const partial: RuntimeActivity = {
    ...ready, gates: [], attention_count: 1,
    attention_sessions: [{
      session_id: "readme", title: "优化终端软件 README", active_turn_id: null,
      reasons: [{ status: "partial", exit_code: null, failure_domain: null }],
    }],
  };
  const pending = sync.request();
  sync.invalidate();
  expect(sync.snapshot(pending, partial)).toBeNull();
  const settled = sync.snapshot(sync.request(), { ...partial, attention_sessions: [] })!;
  expect(settled.attention_count).toBe(0);
  expect(settled.attention_sessions).toEqual([]);
  expect(sync.snapshot(pending, partial)).toBeNull();
});

it("counts sessions and removes only confirmed gate reasons without hiding another blocker", () => {
  const sync = new GateSync();
  const task = { id: "a", turn_id: "turn", session_id: "a", status: "running", agent_id: null, profile: null, elapsed_seconds: 1, exit_code: null, failure_domain: null };
  const approval = { status: "waiting_approval", exit_code: null, failure_domain: null } as const;
  const question = { ...approval, status: "waiting_answer" } as const;
  const partial = { ...approval, status: "partial" } as const;
  const blocked = { ...approval, status: "failed", exit_code: 1 } as const;
  const activity: RuntimeActivity = {
    ...ready, tasks: [task, { ...task, id: "b" }],
    gates: [...ready.gates, { kind: "question", id: "q", task_id: "a", question: "Continue?", options: [], multi_select: false }],
    attention_sessions: [
      { session_id: "a", title: "One", active_turn_id: "turn", reasons: [approval, question, partial, blocked] },
      { session_id: "b", title: "Two", active_turn_id: null, reasons: [approval] },
    ],
  };
  sync.close("a");
  expect(sync.visible(activity).attention_sessions).toEqual(activity.attention_sessions);
  sync.close("b");
  const remaining = sync.visible(activity);
  expect(remaining.attention_count).toBe(2);
  expect(remaining.attention_sessions?.[0].reasons).toEqual([question, partial, blocked]);
  expect(remaining.attention_sessions?.[1].reasons).toEqual([approval]);
  sync.close("q");
  expect(sync.visible(activity).attention_sessions?.[0].reasons).toEqual([partial, blocked]);
  const onlyGates = { ...activity, attention_sessions: activity.attention_sessions?.map(item => ({ ...item, reasons: [approval] })) };
  expect(sync.visible(onlyGates).attention_count).toBe(1);
  expect(sync.visible(onlyGates).attention_sessions?.map(item => item.session_id)).toEqual(["b"]);
});
