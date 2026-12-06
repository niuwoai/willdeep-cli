const dateGroups = ["today", "yesterday", "earlier"] as const;
export type SessionDateGroup = typeof dateGroups[number];

export function groupSessionsByDate<T extends { updated_at: number }>(sessions: T[], now: Date) {
  const today = new Date(now.getFullYear(), now.getMonth(), now.getDate()).getTime() / 1000;
  const yesterday = new Date(now.getFullYear(), now.getMonth(), now.getDate() - 1).getTime() / 1000;
  const groups: Record<SessionDateGroup, T[]> = { today: [], yesterday: [], earlier: [] };
  for (const session of sessions) {
    const group = session.updated_at >= today ? "today" : session.updated_at >= yesterday ? "yesterday" : "earlier";
    groups[group].push(session);
  }
  return dateGroups
    .filter((group) => groups[group].length > 0)
    .map((group) => ({ group, sessions: groups[group].sort((a, b) => b.updated_at - a.updated_at) }));
}
