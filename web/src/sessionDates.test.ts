import { expect, it } from "vitest";
import { groupSessionsByLocalDay } from "./sessionDates";

it("groups sessions by local calendar day without losing older or archived sessions", () => {
  const day = new Date(2026, 11, 2);
  const yesterday = new Date(2026, 11, 1);
  const seconds = (date: Date) => Math.floor(date.getTime() / 1000);
  const sessions = [
    { id: "late", updated_at: seconds(new Date(2026, 11, 2, 23)), pinned_at: null, archived: false },
    { id: "old", updated_at: seconds(yesterday), pinned_at: null, archived: false },
    { id: "pinned", updated_at: seconds(day), pinned_at: seconds(day), archived: false },
    { id: "archived", updated_at: seconds(day), pinned_at: null, archived: true },
  ];
  expect(groupSessionsByLocalDay(sessions).map(({ day: key, sessions: entries }) => [key, entries.map((entry) => entry.id)])).toEqual([
    [day.getTime(), ["pinned", "late"]],
    [yesterday.getTime(), ["old"]],
  ]);
});
