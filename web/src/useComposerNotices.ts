import { useCallback, useEffect, useState } from "react";

const SELECTION_MS = 4000;
const RECEIPT_MS = 6000;

export type ComposerNotice = {
  sessionId: string;
  text: string;
  kind: "selection" | "sending" | "saved" | "failed" | "retained";
};

export function useComposerNotices(sessionId: string) {
  const [notice, setNotice] = useState<ComposerNotice | null>(null);
  const showSelectionNotice = useCallback((text: string) => {
    setNotice({ sessionId, text, kind: "selection" });
  }, [sessionId]);

  useEffect(() => { setNotice(null); }, [sessionId]);
  useEffect(() => {
    if (!notice || notice.kind === "sending") return;
    const timer = window.setTimeout(() => {
      setNotice(current => current === notice ? null : current);
    }, notice.kind === "selection" ? SELECTION_MS : RECEIPT_MS);
    return () => window.clearTimeout(timer);
  }, [notice]);

  return { notice: notice?.sessionId === sessionId ? notice : null, showSelectionNotice, setNotice };
}
