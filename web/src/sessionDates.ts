import { messages, type Language } from "./i18n";

// 折叠状态跟着本地自然日走，不跟着会在午夜变化的“今天 / 昨天”标签走。
export type SessionDateGroup = number;

export function groupSessionsByDate<T extends { updated_at: number }>(sessions: T[], now: Date, language: Language) {
  const today = new Date(now).setHours(0, 0, 0, 0);
  const yesterday = new Date(now.getFullYear(), now.getMonth(), now.getDate() - 1).getTime();
  const groups = new Map<SessionDateGroup, T[]>();
  for (const session of sessions) {
    const day = new Date(session.updated_at * 1000).setHours(0, 0, 0, 0);
    const entries = groups.get(day);
    if (entries) entries.push(session);
    else groups.set(day, [session]);
  }
  const monthDay = new Intl.DateTimeFormat(language, { month: "short", day: "numeric" });
  const yearMonthDay = new Intl.DateTimeFormat(language, { year: "numeric", month: "short", day: "numeric" });
  function label(day: number) {
    if (day === today) return messages[language].today;
    if (day === yesterday) return messages[language].yesterday;
    if (!Number.isFinite(day)) return messages[language].earlier;
    return (new Date(day).getFullYear() === now.getFullYear() ? monthDay : yearMonthDay).format(day);
  }
  return [...groups].sort(([a], [b]) => b - a).map(([group, entries]) => ({
    group, label: label(group), sessions: entries.sort((a, b) => b.updated_at - a.updated_at),
  }));
}
