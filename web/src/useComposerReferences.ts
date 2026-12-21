import { useEffect, useRef, useState } from "react";

export type Reference = { kind: "peer" | "external" | "mcp" | "agent" | "file"; name: string; value: string };
export function referenceQuery(text: string, cursor: number) {
  const match = text.slice(0, cursor).match(/(?:^|\s)@([^\s@"]*)$/u);
  if (!match) return;
  const suffix = text.slice(cursor).match(/^[^\s@"]*/u)?.[0] ?? "";
  return { start: cursor - match[1].length - 1, end: cursor + suffix.length, cursor, query: match[1] };
}

export type ReferenceStatus = "ready" | "loading" | "failed";
const SEARCH_DELAY_MS = 150;
export function useComposerReferences(workspace: string, sessionId: string, prompt: string, loadFailed: string, onError: (error: string) => void) {
  const [query, setQuery] = useState<(NonNullable<ReturnType<typeof referenceQuery>> & { text: string }) | undefined>();
  const [entries, setEntries] = useState<Reference[]>([]);
  const [selected, setSelected] = useState(0);
  const [status, setStatus] = useState<ReferenceStatus>("ready");
  const generation = useRef(0);
  const timer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  function dismiss() {
    generation.current++;
    clearTimeout(timer.current);
    setQuery(undefined);
    setEntries([]);
    setStatus("ready");
  }
  useEffect(() => {
    generation.current++;
    clearTimeout(timer.current);
    setQuery(undefined);
    setEntries([]);
    setStatus("ready");
    const epoch = generation; const pendingTimer = timer;
    return () => { epoch.current++; clearTimeout(pendingTimer.current); };
  }, [workspace, sessionId]);
  function update(text: string, cursor: number) {
    const next = referenceQuery(text, cursor);
    const ticket = ++generation.current;
    clearTimeout(timer.current);
    setQuery(next && workspace ? { ...next, text } : undefined);
    setSelected(0);
    setEntries([]);
    setStatus(next && workspace ? "loading" : "ready");
    if (!next || !workspace) return;
    timer.current = setTimeout(() => {
      const session = sessionId ? `&session=${encodeURIComponent(sessionId)}` : "";
      void fetch(`/api/composer?workspace=${encodeURIComponent(workspace)}&reference_query=${encodeURIComponent(next.query)}${session}`)
        .then(async (response) => {
          if (!response.ok) throw new Error(String(response.status));
          return await response.json() as { references: Reference[] };
        }).then((data) => {
          if (ticket === generation.current) { setEntries(data.references); setStatus("ready"); }
        }).catch((error: unknown) => {
          if (ticket === generation.current) {
            setStatus("failed");
            onError(`${loadFailed}: ${error instanceof Error ? error.message : String(error)}`);
          }
        });
    }, SEARCH_DELAY_MS);
  }
  return { query: query?.text === prompt ? query : undefined, entries, selected, status, setSelected, update, dismiss };
}

