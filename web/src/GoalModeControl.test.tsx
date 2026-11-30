// @vitest-environment jsdom
import { useState } from "react";
import { cleanup, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, expect, it } from "vitest";
import { GoalModeControl } from "./GoalModeControl";
import { messages } from "./i18n";

const t = messages["zh-CN"];

function Harness({ initialGoal = "", initiallyEnabled = false }: { initialGoal?: string; initiallyEnabled?: boolean }) {
  const [preference, setPreference] = useState({ goal: initialGoal, enabled: initiallyEnabled });
  return <GoalModeControl {...preference} messages={t} onChange={(goal, enabled) => setPreference({ goal, enabled })} />;
}

afterEach(cleanup);

it("开启目标模式后只读显示目标，不提供编辑框", async () => {
  const user = userEvent.setup();
  render(<Harness initialGoal="我的目标" />);
  const toggle = screen.getByRole("checkbox", { name: t.goalMode });
  expect(screen.queryByText("我的目标")).toBeNull();
  expect(screen.queryByRole("textbox")).toBeNull();
  await user.click(toggle);
  expect(screen.getByText("我的目标")).toBeTruthy();
  expect(screen.queryByRole("textbox")).toBeNull();
  await user.click(toggle);
  expect(screen.queryByText("我的目标")).toBeNull();
});

it("点开后看到完整目标，仍然改不了", async () => {
  const user = userEvent.setup();
  const statement = "第一行\n第二行";
  render(<Harness initialGoal={statement} initiallyEnabled />);
  const bar = document.querySelector(".goal-bar");
  expect(bar?.classList.contains("expanded")).toBe(false);
  await user.click(screen.getByRole("button", { name: t.goalBarExpand }));
  expect(document.querySelector(".goal-bar")?.classList.contains("expanded")).toBe(true);
  expect(screen.getByText(statement, { normalizer: (text) => text })).toBeTruthy();
  expect(screen.queryByRole("textbox")).toBeNull();
  await user.click(screen.getByRole("button", { name: t.goalBarCollapse }));
  expect(document.querySelector(".goal-bar")?.classList.contains("expanded")).toBe(false);
});

it("没有目标时只留开关", () => {
  render(<Harness initiallyEnabled />);
  expect(screen.queryByText(t.goalBarLabel)).toBeNull();
  expect(screen.queryByRole("textbox")).toBeNull();
});
