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
