export type DatedSession = { updated_at: number; archived: boolean; pinned_at: number | null };

export function groupSessionsByLocalDay<T extends DatedSession>(sessions: T[]): { day: number; sessions: T[] }[] {
  const groups = new Map<number, T[]>();
  for (const session of sessions) {
    if (session.archived) continue;
    const updated = new Date(session.updated_at * 1000);
    const day = new Date(updated.getFullYear(), updated.getMonth(), updated.getDate()).getTime();
    const entries = groups.get(day) ?? [];
    entries.push(session);
    groups.set(day, entries);
  }
  return [...groups.entries()].sort(([a], [b]) => b - a).map(([day, entries]) => ({
    day,
    sessions: entries.sort((a, b) => (b.pinned_at ?? 0) - (a.pinned_at ?? 0) || b.updated_at - a.updated_at),
  }));
}
