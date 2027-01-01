// @vitest-environment jsdom
import { act, cleanup, render, renderHook, screen } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { ComposerStatus } from "./ComposerStatus";
import { messages } from "./i18n";
import { queueText } from "./queueMessages";
import { USAGE_TIP_INITIAL_DELAY_MS } from "./usageTips";
import { useComposerNotices } from "./useComposerNotices";

const t = messages["zh-CN"];
const props = { language: "zh-CN", messages: t, tipsEnabled: true, suppressTips: false } as const;
const receipt = { sessionId: "a", kind: "saved", text: queueText("saved", "zh-CN") } as const;

afterEach(() => {
  cleanup();
  vi.useRealTimers();
});

it("回执、压缩进度和使用提示共用同一行，空闲时保留播报区域", () => {
  vi.useFakeTimers();
  const view = render(<ComposerStatus {...props} notice={null} activity="" />);
  const region = screen.getByRole("status");
  const row = region.parentElement;
  expect(region.textContent).toBe("");
  act(() => vi.advanceTimersByTime(USAGE_TIP_INITIAL_DELAY_MS));
  expect(screen.getByRole("note").parentElement).toBe(row);
  view.rerender(<ComposerStatus {...props} notice={receipt} activity={t.thinking} />);
  expect(screen.queryByRole("note")).toBeNull();
  expect(region.textContent).toBe(receipt.text);
  expect(view.container.querySelector(".thinking-strip")).toBeNull();
  view.rerender(<ComposerStatus {...props} notice={null} activity={t.thinking} />);
  expect(region.textContent).toBe(t.thinking);
  expect(screen.getByRole("status")).toBe(region);
  expect(region.parentElement).toBe(row);
});

it("长错误回执保留完整的可访问文本", () => {
  const text = queueText("failed", "zh-CN").repeat(20);
  render(<ComposerStatus {...props} notice={{ ...receipt, kind: "failed", text }} activity={t.thinking} />);
  expect(screen.getByRole("status").textContent).toBe(text);
  expect(screen.getByTitle(text).closest(".failed")).toBeTruthy();
});

it("提交期间不清除状态，回执到期后恢复进度，切换会话不串用回执", () => {
  vi.useFakeTimers();
  const { result, rerender } = renderHook(id => useComposerNotices(id), { initialProps: "a" });
  act(() => result.current.setNotice({ ...receipt, kind: "sending" }));
  act(() => vi.advanceTimersByTime(10000));
  expect(result.current.notice?.kind).toBe("sending");
  act(() => result.current.setNotice(receipt));
  act(() => vi.advanceTimersByTime(6000));
  expect(result.current.notice).toBeNull();
  act(() => result.current.setNotice(receipt));
  rerender("b");
  expect(result.current.notice).toBeNull();
  rerender("a");
  expect(result.current.notice).toBeNull();
});
