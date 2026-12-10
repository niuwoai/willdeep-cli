import type { AskUserEntry } from "./askUser";
import type { Messages } from "./i18n";
import "./askUserCard.css";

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
