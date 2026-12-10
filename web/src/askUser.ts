export type AskUserStatus = "pending" | "answered" | "skipped" | "failed";

export type AskUserTrace = {
  question: string;
  options?: string[];
  multi_select?: boolean;
  status: AskUserStatus;
  answer?: string | null;
};

export type AskUserEntry = AskUserTrace & { id: string };

/** 将一次 `ask_user` 事件原位更新进消息流；未见过时追加到末尾（保持尾部状态行仍在最底）。 */
export function upsertAskUserMessage<
  T extends { id: string; role: string; content: string; askUsers?: AskUserEntry[] },
>(messages: T[], entry: AskUserEntry, makeMessage: (entry: AskUserEntry) => T): T[] {
  let updated = false;
  const next = messages.map((message) => {
    if (message.role !== "ask_user" || !message.askUsers?.some((item) => item.id === entry.id)) {
      return message;
    }
    updated = true;
    return {
      ...message,
      askUsers: message.askUsers.map((item) => (item.id === entry.id ? entry : item)),
    };
  });
  if (updated) return next;
  const created = makeMessage(entry);
  const last = next[next.length - 1];
  if (last?.role === "status") {
    return [...next.slice(0, -1), created, last];
  }
  return [...next, created];
}
