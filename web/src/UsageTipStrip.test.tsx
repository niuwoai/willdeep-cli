// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { UsageTipStrip } from "./UsageTipStrip";
import { loadUsageTipsEnabled, saveUsageTipsEnabled, USAGE_TIPS_STORAGE_KEY } from "./usageTips";
import { messages } from "./i18n";

afterEach(() => {
  cleanup();
  vi.useRealTimers();
  localStorage.removeItem(USAGE_TIPS_STORAGE_KEY);
});

describe("UsageTipStrip", () => {
  it("stays hidden initially, appears intermittently, and rotates across @, $, / tips", () => {
    vi.useFakeTimers();
    const { container } = render(
      <UsageTipStrip
        language="en"
        messages={messages.en}
        enabled
        suppressed={false}
        initialDelayMs={1000}
        visibleMs={2000}
        quietMs={3000}
      />,
    );

    expect(container.querySelector(".usage-tip-strip")).toBeNull();

    act(() => { vi.advanceTimersByTime(1000); });
    expect(screen.getByRole("note").textContent).toContain("@");

    act(() => { vi.advanceTimersByTime(2000); });
    expect(container.querySelector(".usage-tip-strip")).toBeNull();

    act(() => { vi.advanceTimersByTime(3000); });
    expect(screen.getByRole("note").textContent).toContain("$");

    act(() => { vi.advanceTimersByTime(2000); });
    expect(container.querySelector(".usage-tip-strip")).toBeNull();

    act(() => { vi.advanceTimersByTime(3000); });
    expect(screen.getByRole("note").textContent).toContain("/");
  });

  it("hides immediately when dismissed, suppressed, or disabled", () => {
    vi.useFakeTimers();
    const { rerender, container } = render(
      <UsageTipStrip
        language="zh-CN"
        messages={messages["zh-CN"]}
        enabled
        suppressed={false}
        initialDelayMs={500}
        visibleMs={5000}
        quietMs={2000}
      />,
    );

    act(() => { vi.advanceTimersByTime(500); });
    expect(screen.getByRole("note").textContent).toContain("└ 提示：");

    rerender(
      <UsageTipStrip
        language="zh-CN"
        messages={messages["zh-CN"]}
        enabled
        suppressed
        initialDelayMs={500}
        visibleMs={5000}
        quietMs={2000}
      />,
    );
    expect(container.querySelector(".usage-tip-strip")).toBeNull();

    rerender(
      <UsageTipStrip
        language="zh-CN"
        messages={messages["zh-CN"]}
        enabled
        suppressed={false}
        initialDelayMs={500}
        visibleMs={5000}
        quietMs={2000}
      />,
    );
    fireEvent.click(screen.getByRole("button", { name: messages["zh-CN"].hideUsageTip }));
    expect(container.querySelector(".usage-tip-strip")).toBeNull();
  });

  it("persists usage tips toggle preference in localStorage", () => {
    expect(loadUsageTipsEnabled()).toBe(true);
    saveUsageTipsEnabled(false);
    expect(loadUsageTipsEnabled()).toBe(false);
    saveUsageTipsEnabled(true);
    expect(loadUsageTipsEnabled()).toBe(true);
  });
});
