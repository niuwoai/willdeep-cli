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

  close(id: string) {
    this.accepted = ++this.next;
    this.closed.add(id);
    if (this.closed.size > 512) this.closed.delete(this.closed.values().next().value!);
  }

  visible(activity: RuntimeActivity) {
    const gates = activity.gates.filter(({ id }) => !this.closed.has(id));
    const removed = activity.gates.length - gates.length;
    return removed ? { ...activity, gates, attention_count: Math.max(0, activity.attention_count - removed) } : activity;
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
