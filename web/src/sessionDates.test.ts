import { expect, it } from "vitest";
import { groupSessionsByDate } from "./sessionDates";

it("uses local midnight boundaries and combines all older days in newest-first order", () => {
  const now = new Date(2026, 11, 2, 15);
  const seconds = (date: Date) => Math.floor(date.getTime() / 1000);
  const sessions = [
    { id: "oldest", updated_at: seconds(new Date(2026, 10, 28, 14)) },
    { id: "start-of-today", updated_at: seconds(new Date(2026, 11, 2)) },
    { id: "start-of-yesterday", updated_at: seconds(new Date(2026, 11, 1)) },
    { id: "latest", updated_at: seconds(now) },
    { id: "just-before-yesterday", updated_at: seconds(new Date(2026, 11, 1)) - 1 },
  ];
  expect(groupSessionsByDate(sessions, now).map(({ group, sessions: entries }) => [group, entries.map((entry) => entry.id)])).toEqual([
    ["today", ["latest", "start-of-today"]],
    ["yesterday", ["start-of-yesterday"]],
    ["earlier", ["just-before-yesterday", "oldest"]],
  ]);
});
