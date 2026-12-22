import { expect, it } from "vitest";
import { groupSessionsByDate } from "./sessionDates";

const seconds = (date: Date) => Math.floor(date.getTime() / 1000);

it("groups recorded local days newest first, skipping empty days and qualifying prior years", () => {
  const now = new Date(2026, 11, 2, 15);
  const sessions = [
    { id: "last-year", updated_at: seconds(new Date(2025, 10, 28, 14)) },
    { id: "oldest", updated_at: seconds(new Date(2026, 10, 28, 14)) },
    { id: "start-of-today", updated_at: seconds(new Date(2026, 11, 2)) },
    { id: "start-of-yesterday", updated_at: seconds(new Date(2026, 11, 1)) },
    { id: "latest", updated_at: seconds(now) },
    { id: "just-before-yesterday", updated_at: seconds(new Date(2026, 11, 1)) - 1 },
  ];
  expect(groupSessionsByDate(sessions, now, "en").map(({ label, sessions: entries }) => [label, entries.map((entry) => entry.id)])).toEqual([
    ["Today", ["latest", "start-of-today"]],
    ["Yesterday", ["start-of-yesterday"]],
    ["Nov 30", ["just-before-yesterday"]],
    ["Nov 28", ["oldest"]],
    ["Nov 28, 2025", ["last-year"]],
  ]);
});

it("keeps the same collapse key across midnight and locale changes", () => {
  const entries = [{ updated_at: seconds(new Date(2026, 11, 31, 23, 59)) }];
  const [today] = groupSessionsByDate(entries, new Date(2026, 11, 31), "zh-CN");
  const [yesterday] = groupSessionsByDate(entries, new Date(2027, 0, 1), "ja");
  expect(today.label).toBe("今天");
  expect(yesterday.label).toBe("昨日");
  expect(today.group).toBe(yesterday.group);
  expect(groupSessionsByDate(entries, new Date(2027, 0, 2), "zh-CN")[0].label).toBe("2026年12月31日");
});
