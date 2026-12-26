import { useCallback, useEffect, useRef, useState } from "react";
import { loadUsageTipsEnabled, saveUsageTipsEnabled } from "./usageTips";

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
