import type { RuntimeActivity } from "./RuntimeSidebar";

// Ignore older responses even if an earlier poll completes after a decision.
// Only already accepted snapshots advance the watermark, so a failed refresh
// cannot starve a slower successful poll.
export class GateSync {
  private next = 0;
  private accepted = 0;
  private closed = new Set<string>();

  request() { return ++this.next; }

  snapshot(ticket: number, activity: RuntimeActivity) {
    if (ticket < this.accepted) return null;
    this.accepted = ticket;
    return this.visible(activity);
  }

  // A terminal event or workspace switch makes every earlier poll obsolete,
  // even if the first request for the new state fails.
  invalidate() {
    this.accepted = ++this.next;
  }

  close(id: string) {
    this.invalidate();
    this.closed.add(id);
    if (this.closed.size > 512) this.closed.delete(this.closed.values().next().value!);
  }

  visible(activity: RuntimeActivity) {
    const gates = activity.gates.filter(({ id }) => !this.closed.has(id));
    const removed = activity.gates.length - gates.length;
    const sessions = activity.attention_sessions;
    if (!sessions) {
      // Older runtimes only supplied a gate count.
      return removed ? { ...activity, gates, attention_count: Math.max(0, activity.attention_count - removed) } : activity;
    }
    if (!removed && sessions.length === activity.attention_count) return activity;

    // The badge counts sessions, not gates. Only retire a reason when every
    // gate of that kind in this session is known to have been answered here.
    // Gates are session-scoped, while the attention list spans the workspace.
    const owner = new Map(activity.tasks.map(task => [task.id, task.session_id]));
    const visible = sessions.flatMap(session => {
      const related = activity.gates.filter(gate => owner.get(gate.task_id) === session.session_id);
      const reasons = session.reasons.filter(reason => {
        if (reason.status !== "waiting_approval" && reason.status !== "waiting_answer") return true;
        const kind = reason.status === "waiting_approval" ? "approval" : "question";
        const matches = related.filter(gate => gate.kind === kind);
        return !matches.length || matches.some(gate => !this.closed.has(gate.id));
      });
      return reasons.length ? [{ ...session, reasons }] : [];
    });
    return { ...activity, gates, attention_sessions: visible, attention_count: visible.length };
  }
}

// Only a refresh hint crosses tabs. It never authorizes or dismisses a gate.
export function observeGates(refresh: () => void) {
  const wake = () => { if (!document.hidden) refresh(); };
  window.addEventListener("focus", wake);
  window.addEventListener("online", wake);
  document.addEventListener("visibilitychange", wake);
  const channel = openChannel();
  if (channel) channel.onmessage = wake;
  return () => {
    window.removeEventListener("focus", wake);
    window.removeEventListener("online", wake);
    document.removeEventListener("visibilitychange", wake);
    channel?.close();
  };
}

function openChannel() {
  try { return new BroadcastChannel("willdeep-gate-refresh"); }
  catch { return null; }
}

export function notifyGates() {
  const channel = openChannel();
  try { channel?.postMessage("refresh"); }
  catch { /* Normal polling remains available in restricted web views. */ }
  finally { channel?.close(); }
}
