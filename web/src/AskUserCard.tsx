import type { Messages } from "./i18n";
import "./askUserCard.css";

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

export function AskUserCard({ items, messages: t }: { items: AskUserEntry[]; messages: Messages }) {
  if (items.length === 0) return null;
  return (
    <section className="ask-user-card" aria-label={t.askUserCardLabel}>
      <ul className="ask-user-card-list">
        {items.map((item) => {
          const answerText = item.answer?.trim() ?? "";
          let answerNode: string;
          let answerClass = "ask-user-card-answer";
          if (item.status === "answered") {
            if (answerText) {
              answerNode = answerText;
            } else {
              answerNode = t.askUserEmptyAnswer;
              answerClass += " is-empty";
            }
          } else if (item.status === "pending") {
            answerNode = t.askUserPending;
            answerClass += " is-pending";
          } else if (item.status === "skipped") {
            answerNode = t.askUserSkipped;
            answerClass += " is-skipped";
          } else {
            answerNode = t.askUserFailed;
            answerClass += " is-failed";
          }
          return (
            <li key={item.id} className="ask-user-card-item" data-status={item.status}>
              <p className="ask-user-card-question">{item.question}</p>
              <p className={answerClass}>{answerNode}</p>
            </li>
          );
        })}
      </ul>
    </section>
  );
}
