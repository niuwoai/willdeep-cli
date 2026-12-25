// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { DesktopUpdateBanner, type DesktopUpdateEventDetail } from "./DesktopUpdateBanner";
import { messages } from "./i18n";

afterEach(() => {
  cleanup();
});

function emitUpdate(detail: DesktopUpdateEventDetail) {
  act(() => {
    window.dispatchEvent(new CustomEvent("willdeep-desktop-update", { detail }));
  });
}

describe("DesktopUpdateBanner", () => {
  it("renders available update with action, progress, and dismisses cleanly", () => {
    const onInstall = vi.fn();
    const { container } = render(
      <DesktopUpdateBanner messages={messages.en} enabled onInstall={onInstall} />,
    );
    expect(container.firstChild).toBeNull();

    emitUpdate({
      status: "available",
      version: "0.199.0",
      notes: "Auto-update support\nMore details",
      interactive: false,
    });
    expect(screen.getByRole("status").textContent).toContain("v0.199.0");
    expect(screen.getByRole("status").textContent).toContain("Auto-update support");

    fireEvent.click(screen.getByRole("button", { name: messages.en.desktopUpdateInstall }));
    expect(onInstall).toHaveBeenCalledTimes(1);

    emitUpdate({
      status: "downloading",
      version: "0.199.0",
      progress: 48,
      interactive: true,
    });
    expect(screen.getByRole("status").textContent).toContain("48%");

    emitUpdate({
      status: "error",
      message: "network timeout",
      interactive: true,
    });
    expect(screen.getByRole("alert").textContent).toContain("network timeout");

    fireEvent.click(screen.getByRole("button", { name: messages.en.close }));
    expect(container.firstChild).toBeNull();
  });

  it("stays hidden when disabled (plain browser mode)", () => {
    const { container } = render(
      <DesktopUpdateBanner messages={messages["zh-CN"]} enabled={false} />,
    );
    emitUpdate({ status: "available", version: "0.199.0", interactive: true });
    expect(container.firstChild).toBeNull();
  });
});
