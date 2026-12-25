import { useCallback, useEffect, useRef, useState } from "react";
import { X } from "lucide-react";
import type { Language, Messages } from "./i18n";
import {
  loadUsageTipsEnabled,
  saveUsageTipsEnabled,
  USAGE_TIP_INITIAL_DELAY_MS,
  USAGE_TIP_QUIET_MS,
  USAGE_TIP_VISIBLE_MS,
  usageTipByIndex,
  usageTipCount,
  usageTipPrefix,
} from "./usageTips";
import "./usageTips.css";

export function useUsageTipsPreference() {
  const [enabled, setEnabled] = useState<boolean>(loadUsageTipsEnabled);
  const update = useCallback((next: boolean) => {
    setEnabled(next);
    saveUsageTipsEnabled(next);
  }, []);
  return [enabled, update] as const;
}

export function useAppToast() {
  const [toast, setToast] = useState<{ kind: "success" | "error"; message: string } | null>(null);
  const timer = useRef<number | null>(null);
  const show = useCallback((kind: "success" | "error", message: string) => {
    if (timer.current !== null) window.clearTimeout(timer.current);
    setToast({ kind, message });
    timer.current = window.setTimeout(() => { setToast(null); timer.current = null; }, 4500);
  }, []);
  useEffect(() => () => { if (timer.current !== null) window.clearTimeout(timer.current); }, []);
  return { toast, show, dismiss: () => setToast(null) };
}

export function AppToast({
  toast,
  closeLabel,
  onClose,
}: {
  toast: { kind: "success" | "error"; message: string } | null;
  closeLabel: string;
  onClose: () => void;
}) {
  if (!toast) return null;
  return (
    <div className={`app-toast ${toast.kind}`} role={toast.kind === "error" ? "alert" : "status"} aria-live={toast.kind === "error" ? "assertive" : "polite"}>
      <span>{toast.message}</span>
      <button type="button" className="app-toast-close" aria-label={closeLabel} title={closeLabel} onClick={onClose}>
        <X size={14} aria-hidden="true" />
      </button>
    </div>
  );
}

type Phase = "initial" | "visible" | "quiet";

type Props = {
  language: Language;
  messages: Messages;
  enabled: boolean;
  suppressed: boolean;
  initialDelayMs?: number;
  visibleMs?: number;
  quietMs?: number;
};

export function UsageTipStrip({
  language,
  messages,
  enabled,
  suppressed,
  initialDelayMs = USAGE_TIP_INITIAL_DELAY_MS,
  visibleMs = USAGE_TIP_VISIBLE_MS,
  quietMs = USAGE_TIP_QUIET_MS,
}: Props) {
  const [phase, setPhase] = useState<Phase>("initial");
  const [index, setIndex] = useState(0);

  useEffect(() => {
    if (!enabled) return;
    if (phase === "initial") {
      const timer = window.setTimeout(() => setPhase("visible"), initialDelayMs);
      return () => window.clearTimeout(timer);
    }
    if (phase === "visible") {
      const timer = window.setTimeout(() => setPhase("quiet"), visibleMs);
      return () => window.clearTimeout(timer);
    }
    const timer = window.setTimeout(() => {
      setIndex((current) => (current + 1) % usageTipCount());
      setPhase("visible");
    }, quietMs);
    return () => window.clearTimeout(timer);
  }, [enabled, phase, initialDelayMs, visibleMs, quietMs]);

  if (!enabled || suppressed || phase !== "visible") return null;

  const text = `${usageTipPrefix(language)}${usageTipByIndex(index, language)}`;

  return (
    <div className="usage-tip-strip" role="note" aria-live="off">
      <span className="usage-tip-text" title={text}>{text}</span>
      <button
        type="button"
        className="usage-tip-dismiss"
        aria-label={messages.hideUsageTip}
        title={messages.hideUsageTip}
        onClick={() => setPhase("quiet")}
      >
        <X size={12} aria-hidden="true" />
      </button>
    </div>
  );
}
