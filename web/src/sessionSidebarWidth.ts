export const SESSION_SIDEBAR_DEFAULT = 260;
export const SESSION_SIDEBAR_MIN = 220;
export const SESSION_SIDEBAR_MAX = 480;
export const SESSION_CHAT_MIN = 320;
export const SESSION_SIDEBAR_STORAGE_KEY = "willdeep.session-sidebar-width";
export const SESSION_DESKTOP_BREAKPOINT = 768;
const KEYBOARD_STEP = 10;

export function sidebarMaximum(availableWidth: number): number {
  return Math.max(SESSION_SIDEBAR_MIN, Math.min(SESSION_SIDEBAR_MAX, availableWidth - SESSION_CHAT_MIN));
}

export function clampSidebarWidth(width: number, maximum = SESSION_SIDEBAR_MAX): number {
  return Math.round(Math.max(SESSION_SIDEBAR_MIN, Math.min(maximum, width)));
}

export function restoreSidebarWidth(value: string | null): number {
  if (!value?.trim()) return SESSION_SIDEBAR_DEFAULT;
  const width = Number(value);
  return Number.isFinite(width) && width >= SESSION_SIDEBAR_MIN && width <= SESSION_SIDEBAR_MAX
    ? Math.round(width) : SESSION_SIDEBAR_DEFAULT;
}

export function keyboardSidebarWidth(key: string, width: number, maximum: number): number | null {
  switch (key) {
    case "ArrowLeft": return clampSidebarWidth(width - KEYBOARD_STEP, maximum);
    case "ArrowRight": return clampSidebarWidth(width + KEYBOARD_STEP, maximum);
    case "Home": return SESSION_SIDEBAR_MIN;
    case "End": return maximum;
    default: return null;
  }
}
