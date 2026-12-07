// @vitest-environment jsdom
import { useRef } from "react";
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { SessionSidebarResize } from "./SessionSidebarResize";
import { messages } from "./i18n";
import {
  clampSidebarWidth, keyboardSidebarWidth, restoreSidebarWidth, sidebarMaximum,
  SESSION_SIDEBAR_STORAGE_KEY,
} from "./sessionSidebarWidth";

let availableWidth = 1050;
let resizeCallback: (() => void) | undefined;
const chatRender = vi.fn();
function Chat() { chatRender(); return <main className="conversation-with-schedules">Conversation</main>; }
function Fixture({ hidden = false }: { hidden?: boolean }) {
  const sidebarRef = useRef<HTMLDivElement>(null);
  return <div className="chat-workspace">
    <nav className="plugin-rail" />
    <div id="chat-session-sidebar" ref={sidebarRef} />
    <SessionSidebarResize sidebarRef={sidebarRef} hidden={hidden} messages={messages["zh-CN"]} />
    <Chat />
  </div>;
}
const sidebar = () => document.getElementById("chat-session-sidebar")!;
const width = () => sidebar().style.getPropertyValue("--session-sidebar-width");
const separator = () => screen.getByRole("separator");
const pointer = (clientX: number, pointerId = 1) => ({ clientX, pointerId, button: 0, isPrimary: true });

beforeEach(() => {
  availableWidth = 1050;
  resizeCallback = undefined;
  localStorage.clear();
  chatRender.mockClear();
  vi.stubGlobal("innerWidth", 1120);
  class TestPointerEvent extends MouseEvent {
    readonly pointerId: number;
    readonly isPrimary: boolean;
    constructor(type: string, init: PointerEventInit = {}) {
      super(type, init);
      this.pointerId = init.pointerId ?? 1;
      this.isPrimary = init.isPrimary ?? true;
    }
  }
  vi.stubGlobal("PointerEvent", TestPointerEvent);
  vi.stubGlobal("ResizeObserver", class {
    constructor(callback: () => void) { resizeCallback = callback; }
    observe() {}
    disconnect() {}
  });
  vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockImplementation(function (this: HTMLElement) {
    const current = Number.parseInt(sidebar()?.style.getPropertyValue("--session-sidebar-width") || "260", 10);
    const elementWidth = this.id === "chat-session-sidebar" ? current
      : this.classList.contains("conversation-with-schedules") ? availableWidth - current : availableWidth;
    return { x: 0, y: 0, top: 0, right: elementWidth, bottom: 800, left: 0, width: elementWidth, height: 800, toJSON() {} };
  });
});
afterEach(() => { cleanup(); vi.restoreAllMocks(); vi.unstubAllGlobals(); });

describe("width policy", () => {
  it.each([null, "", " ", "NaN", "Infinity", "{}", "219", "481", "-1"])("rejects invalid stored width %s", (value) => {
    expect(restoreSidebarWidth(value)).toBe(260);
  });
  it("restores valid widths and enforces panel/chat bounds", () => {
    expect(restoreSidebarWidth("340")).toBe(340);
    expect(restoreSidebarWidth("340.6")).toBe(341);
    expect(sidebarMaximum(1200)).toBe(480);
    expect(sidebarMaximum(700)).toBe(380);
    expect(sidebarMaximum(500)).toBe(220);
    expect(clampSidebarWidth(900, 380)).toBe(380);
    expect(clampSidebarWidth(0)).toBe(220);
    expect(keyboardSidebarWidth("Tab", 260, 480)).toBeNull();
  });
});

it("exposes a named vertical separator and restores a remembered width", () => {
  localStorage.setItem(SESSION_SIDEBAR_STORAGE_KEY, "350");
  render(<Fixture />);
  expect(width()).toBe("350px");
  expect(separator().getAttribute("aria-label")).toBe(messages["zh-CN"].sidebarResize);
  expect(separator().getAttribute("aria-orientation")).toBe("vertical");
  expect(separator().getAttribute("aria-controls")).toBe(sidebar().id);
  expect(separator().getAttribute("aria-valuenow")).toBe("350");
});

it("supports arrows, Home/End, and double-click reset with persistent widths", () => {
  render(<Fixture />);
  fireEvent.keyDown(separator(), { key: "ArrowRight" });
  expect(width()).toBe("270px");
  fireEvent.keyDown(separator(), { key: "ArrowLeft" });
  expect(width()).toBe("260px");
  fireEvent.keyDown(separator(), { key: "Home" });
  expect(width()).toBe("220px");
  fireEvent.keyDown(separator(), { key: "ArrowLeft" });
  expect(width()).toBe("220px");
  fireEvent.keyDown(separator(), { key: "End" });
  expect(width()).toBe("480px");
  fireEvent.doubleClick(separator());
  expect(width()).toBe("260px");
  expect(localStorage.getItem(SESSION_SIDEBAR_STORAGE_KEY)).toBe("260");
});

it("drags the actual width without rendering chat or saving until release", () => {
  render(<Fixture />);
  const capture = vi.fn();
  separator().setPointerCapture = capture;
  fireEvent.pointerDown(separator(), pointer(300));
  expect(capture).toHaveBeenCalledWith(1);
  fireEvent.pointerMove(window, pointer(400));
  expect(width()).toBe("360px");
  expect(separator().getAttribute("aria-valuenow")).toBe("360");
  expect(localStorage.getItem(SESSION_SIDEBAR_STORAGE_KEY)).toBeNull();
  fireEvent.pointerMove(window, pointer(1000, 2));
  expect(width()).toBe("360px");
  fireEvent.pointerUp(window, pointer(430));
  expect(width()).toBe("390px");
  expect(localStorage.getItem(SESSION_SIDEBAR_STORAGE_KEY)).toBe("390");
  expect(document.body.classList.contains("session-sidebar-resizing")).toBe(false);
  expect(chatRender).toHaveBeenCalledTimes(1);
  expect(document.querySelector<HTMLElement>(".plugin-rail")?.style.width).toBe("");
});

it.each(["pointercancel", "lostpointercapture", "escape", "blur"])("rolls back canceled drag on %s", (reason) => {
  localStorage.setItem(SESSION_SIDEBAR_STORAGE_KEY, "300");
  render(<Fixture />);
  fireEvent.pointerDown(separator(), pointer(300));
  fireEvent.pointerMove(window, pointer(600));
  expect(width()).toBe("480px");
  if (reason === "escape") fireEvent.keyDown(window, { key: "Escape" });
  else if (reason === "blur") fireEvent.blur(window);
  else fireEvent(window, new PointerEvent(reason, pointer(600)));
  expect(width()).toBe("300px");
  expect(localStorage.getItem(SESSION_SIDEBAR_STORAGE_KEY)).toBe("300");
  expect(document.body.classList.contains("session-sidebar-resizing")).toBe(false);
  fireEvent.pointerUp(window, pointer(600));
  expect(width()).toBe("300px");
});

it("clamps to actual available space and restores preference when space returns", () => {
  localStorage.setItem(SESSION_SIDEBAR_STORAGE_KEY, "480");
  render(<Fixture />);
  availableWidth = 700;
  act(() => resizeCallback?.());
  expect(width()).toBe("380px");
  expect(separator().getAttribute("aria-valuemax")).toBe("380");
  expect(localStorage.getItem(SESSION_SIDEBAR_STORAGE_KEY)).toBe("480");
  availableWidth = 1050;
  fireEvent.resize(window);
  expect(width()).toBe("480px");
});

it("disables resize on mobile and cancels a drag when entering mobile layout", () => {
  render(<Fixture />);
  fireEvent.pointerDown(separator(), pointer(300));
  fireEvent.pointerMove(window, pointer(500));
  vi.stubGlobal("innerWidth", 375);
  fireEvent.resize(window);
  expect(separator().tabIndex).toBe(-1);
  expect(document.body.classList.contains("session-sidebar-resizing")).toBe(false);
  fireEvent.pointerDown(separator(), pointer(300));
  fireEvent.pointerMove(window, pointer(600));
  fireEvent.keyDown(separator(), { key: "End" });
  expect(width()).toBe("260px");
  expect(localStorage.getItem(SESSION_SIDEBAR_STORAGE_KEY)).toBeNull();
});

it("cleans up on hide or unmount, and restores the preference on show", () => {
  const { rerender, unmount } = render(<Fixture />);
  fireEvent.keyDown(separator(), { key: "ArrowRight" });
  fireEvent.pointerDown(separator(), pointer(300));
  fireEvent.pointerMove(window, pointer(400));
  rerender(<Fixture hidden />);
  expect(screen.queryByRole("separator")).toBeNull();
  expect(width()).toBe("");
  expect(document.body.classList.contains("session-sidebar-resizing")).toBe(false);
  rerender(<Fixture />);
  expect(width()).toBe("270px");
  fireEvent.pointerDown(separator(), pointer(300));
  unmount();
  expect(document.body.classList.contains("session-sidebar-resizing")).toBe(false);
  expect(localStorage.getItem(SESSION_SIDEBAR_STORAGE_KEY)).toBe("270");
});

it("falls back safely when storage access or writes throw", () => {
  vi.spyOn(Storage.prototype, "getItem").mockImplementation(() => { throw new DOMException("disabled", "SecurityError"); });
  vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => { throw new DOMException("full", "QuotaExceededError"); });
  const { rerender } = render(<Fixture />);
  expect(width()).toBe("260px");
  fireEvent.keyDown(separator(), { key: "ArrowRight" });
  expect(width()).toBe("270px");
  rerender(<Fixture hidden />);
  rerender(<Fixture />);
  expect(width()).toBe("270px");
});

it("ignores non-primary pointers and non-left mouse buttons", () => {
  render(<Fixture />);
  fireEvent.pointerDown(separator(), { ...pointer(300), button: 2 });
  fireEvent.pointerMove(window, pointer(500));
  expect(width()).toBe("260px");
  fireEvent.pointerDown(separator(), { ...pointer(300), isPrimary: false });
  fireEvent.pointerMove(window, pointer(500));
  expect(width()).toBe("260px");
});
