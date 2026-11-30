// @vitest-environment jsdom
import { cleanup, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, expect, it } from "vitest";
import { GoalModeControl } from "./GoalModeControl";
import { messages } from "./i18n";

const t = messages["zh-CN"];

afterEach(cleanup);

it("只有目标模式启用且有目标时展示只读目标", () => {
  const { rerender } = render(<GoalModeControl goal="我的目标" enabled={false} messages={t} />);
  expect(screen.queryByText("我的目标")).toBeNull();
  rerender(<GoalModeControl goal="  " enabled messages={t} />);
  expect(screen.queryByText(t.goalBarLabel)).toBeNull();
  rerender(<GoalModeControl goal="我的目标" enabled messages={t} />);
  expect(screen.getByText("我的目标")).toBeTruthy();
  expect(screen.queryByRole("checkbox")).toBeNull();
  expect(screen.queryByRole("textbox")).toBeNull();
});

it("点开后看到完整目标，仍然改不了", async () => {
  const user = userEvent.setup();
  const statement = "第一行\n第二行";
  render(<GoalModeControl goal={statement} enabled messages={t} />);
  const bar = document.querySelector(".goal-bar");
  expect(bar?.classList.contains("expanded")).toBe(false);
  await user.click(screen.getByRole("button", { name: t.goalBarExpand }));
  expect(document.querySelector(".goal-bar")?.classList.contains("expanded")).toBe(true);
  expect(screen.getByText(statement, { normalizer: (text) => text })).toBeTruthy();
  expect(screen.queryByRole("textbox")).toBeNull();
  await user.click(screen.getByRole("button", { name: t.goalBarCollapse }));
  expect(document.querySelector(".goal-bar")?.classList.contains("expanded")).toBe(false);
});
