import { expect, it } from "vitest";
import { replayToolState } from "./replayTools";
import { messages } from "./i18n";

it("does not label a suspended question or approval as failed after reconnect", () => {
  for (const name of ["ask_user", "run_command"]) {
    const state = replayToolState(false, name, messages["zh-CN"]);
    expect(state.status).toBe("pending");
    expect(state.label).not.toContain(messages["zh-CN"].interrupted);
  }
});

it("keeps completed historical tools completed", () => {
  expect(replayToolState(true, "ask_user", messages.en)).toEqual({ label: "Done ask_user", status: "done" });
});

it("uses the redacted command summary for completed and pending replay", () => {
  const t = messages["zh-CN"];
  expect(replayToolState(true, "run_command", t, "git status …")).toEqual({ label: "已执行命令: git status …", status: "done" });
  expect(replayToolState(false, "run_command", t, "git status …")).toEqual({ label: "命令结果待确认: git status …", status: "pending" });
  expect(replayToolState(true, "run_command", t)).toEqual({ label: "已执行命令", status: "done" });
});
