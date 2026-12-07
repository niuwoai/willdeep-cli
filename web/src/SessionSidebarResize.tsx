import { useLayoutEffect, useRef, useState, type RefObject } from "react";
import type { Messages } from "./i18n";
import {
  clampSidebarWidth, keyboardSidebarWidth, restoreSidebarWidth, sidebarMaximum,
  SESSION_DESKTOP_BREAKPOINT, SESSION_SIDEBAR_DEFAULT, SESSION_SIDEBAR_MAX,
  SESSION_SIDEBAR_MIN, SESSION_SIDEBAR_STORAGE_KEY,
} from "./sessionSidebarWidth";

interface ResizeController {
  begin: (event: React.PointerEvent<HTMLDivElement>) => void;
  key: (key: string) => boolean;
  reset: () => void;
}

interface Drag {
  pointerId: number;
  startX: number;
  startWidth: number;
  handle: HTMLDivElement;
}

// Only this small component renders during resize. The sidebar's CSS variable is
// local layout state: updating it never sends pointer traffic through App/chat rows.
export function SessionSidebarResize({ sidebarRef, hidden, messages }: {
  sidebarRef: RefObject<HTMLDivElement | null>;
  hidden: boolean;
  messages: Messages;
}) {
  const controller = useRef<ResizeController | null>(null);
  const preferred = useRef<number | null>(null);
  const [metrics, setMetrics] = useState({ width: SESSION_SIDEBAR_DEFAULT, maximum: SESSION_SIDEBAR_MAX, active: false });

  useLayoutEffect(() => {
    const sidebar = sidebarRef.current;
    const workspace = sidebar?.parentElement;
    const conversation = workspace?.querySelector<HTMLElement>(".conversation-with-schedules");
    if (!sidebar || !workspace || !conversation || hidden) return;

    if (preferred.current === null) {
      try {
        preferred.current = restoreSidebarWidth(window.localStorage.getItem(SESSION_SIDEBAR_STORAGE_KEY));
      } catch {
        console.debug("Session sidebar width preference unavailable", { operation: "read", fallback: SESSION_SIDEBAR_DEFAULT });
        preferred.current = SESSION_SIDEBAR_DEFAULT;
      }
    }
    let width = preferred.current;
    let maximum = SESSION_SIDEBAR_MAX;
    let active = false;
    let drag: Drag | null = null;

    const paint = (next: number) => {
      width = clampSidebarWidth(next, maximum);
      sidebar.style.setProperty("--session-sidebar-width", `${width}px`);
      setMetrics((previous) => previous.width === width && previous.maximum === maximum && previous.active === active
        ? previous : { width, maximum, active });
    };
    const remember = () => {
      preferred.current = width;
      try {
        window.localStorage.setItem(SESSION_SIDEBAR_STORAGE_KEY, String(width));
      } catch {
        console.debug("Session sidebar width preference kept in memory", { operation: "write" });
      }
    };
    const finish = (commit: boolean) => {
      if (!drag) return;
      const previous = drag;
      drag = null;
      document.body.classList.remove("session-sidebar-resizing");
      if (commit) remember(); else paint(previous.startWidth);
      if (previous.handle.hasPointerCapture?.(previous.pointerId)) previous.handle.releasePointerCapture(previous.pointerId);
    };
    const measure = () => {
      active = window.innerWidth >= SESSION_DESKTOP_BREAKPOINT;
      if (!active) finish(false);
      // Both widths are measured from the actual layout, excluding the fixed rail
      // and any visible changes panel, rather than guessing their dimensions.
      const available = sidebar.getBoundingClientRect().width + conversation.getBoundingClientRect().width;
      maximum = sidebarMaximum(available);
      paint(drag ? width : preferred.current ?? SESSION_SIDEBAR_DEFAULT);
    };
    const move = (event: PointerEvent) => {
      if (!drag || event.pointerId !== drag.pointerId) return;
      event.preventDefault();
      paint(drag.startWidth + event.clientX - drag.startX);
    };
    const up = (event: PointerEvent) => {
      if (!drag || event.pointerId !== drag.pointerId) return;
      move(event);
      finish(true);
    };
    const cancel = (event: PointerEvent) => {
      if (drag?.pointerId === event.pointerId) finish(false);
    };
    const escape = (event: KeyboardEvent) => {
      if (event.key === "Escape" && drag) {
        event.preventDefault();
        event.stopPropagation();
        finish(false);
      }
    };
    const blur = () => finish(false);
    controller.current = {
      begin(event) {
        if (!active || event.button !== 0 || event.isPrimary === false || drag) return;
        event.preventDefault();
        event.currentTarget.focus();
        drag = { pointerId: event.pointerId, startX: event.clientX, startWidth: width, handle: event.currentTarget };
        document.body.classList.add("session-sidebar-resizing");
        event.currentTarget.setPointerCapture?.(event.pointerId);
      },
      key(key) {
        if (!active || drag) return false;
        const next = keyboardSidebarWidth(key, width, maximum);
        if (next === null) return false;
        paint(next);
        remember();
        return true;
      },
      reset() {
        if (!active) return;
        finish(false);
        paint(SESSION_SIDEBAR_DEFAULT);
        remember();
      },
    };
    measure();
    const observer = typeof ResizeObserver === "undefined" ? null : new ResizeObserver(measure);
    observer?.observe(workspace);
    observer?.observe(conversation);
    window.addEventListener("resize", measure);
    window.addEventListener("pointermove", move, { passive: false });
    window.addEventListener("pointerup", up);
    window.addEventListener("pointercancel", cancel);
    window.addEventListener("lostpointercapture", cancel);
    window.addEventListener("keydown", escape, true);
    window.addEventListener("blur", blur);
    return () => {
      finish(false);
      observer?.disconnect();
      window.removeEventListener("resize", measure);
      window.removeEventListener("pointermove", move);
      window.removeEventListener("pointerup", up);
      window.removeEventListener("pointercancel", cancel);
      window.removeEventListener("lostpointercapture", cancel);
      window.removeEventListener("keydown", escape, true);
      window.removeEventListener("blur", blur);
      sidebar.style.removeProperty("--session-sidebar-width");
      controller.current = null;
    };
  }, [sidebarRef, hidden]);

  if (hidden) return null;
  return <div role="separator" aria-orientation="vertical" aria-controls="chat-session-sidebar"
    aria-label={messages.sidebarResize} title={messages.sidebarResizeHint}
    aria-valuemin={SESSION_SIDEBAR_MIN} aria-valuemax={metrics.maximum} aria-valuenow={metrics.width}
    tabIndex={metrics.active ? 0 : -1} className="session-sidebar-resize"
    onPointerDown={(event) => controller.current?.begin(event)}
    onDoubleClick={() => controller.current?.reset()}
    onKeyDown={(event) => { if (controller.current?.key(event.key)) event.preventDefault(); }} />;
}
