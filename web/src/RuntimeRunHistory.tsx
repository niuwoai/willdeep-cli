import { useState } from "react";
import { Button, Text, VStack } from "@chakra-ui/react";
import type { Messages } from "./i18n";
import type { AgentRun, AgentRunsPage } from "./RuntimeSidebar";

function WorkerEvidence({ run, t }: { run: AgentRun; t: Messages }) {
  const worker = run.worker;
  const reason = worker?.auto_reason;
  const key = "route_" + reason;
  const route = reason && Object.hasOwn(t, key) ? t[key as keyof Messages] : null;
  const check = worker?.verification;
  const binding = [worker?.profile, run.model, worker?.bound_tier, route].filter(Boolean).join(" · ");
  // A worker's answer and terminal status are not host evidence.
  const finished = run.status !== "queued" && run.status !== "running";
  return <>
    {worker?.executor && <Text fontSize="2xs">{worker.executor === "claude" ? "Claude Code (claude)" : worker.executor === "codex" ? "Codex CLI" : "Antigravity (agy)"}</Text>}
    {binding && <Text fontSize="2xs" overflowWrap="anywhere">{binding}</Text>}
    {finished && <Text fontSize="xs" fontWeight="medium">
      {check && (check.status === "passed" || check.status === "failed")
        ? [check.status === "passed" ? t.workerPassed : t.workerFailed, t.workerAttempts + " " + check.attempts,
          t.exitCode + " " + check.exit_code + " (" + t.workerExpected + " " + check.expected_exit_code + ")"].join(" · ")
        : t.workerUnverified}
    </Text>}
  </>;
}

export function RuntimeRunHistory({ id, onLoad, messages: t }: {
  id: string; onLoad: (id: string, after?: number) => Promise<AgentRunsPage>; messages: Messages;
}) {
  const [runs, setRuns] = useState<AgentRun[]>([]);
  const [cursor, setCursor] = useState<number | null | undefined>(undefined);
  const [loading, setLoading] = useState(false);
  const [failed, setFailed] = useState(false);
  const statuses: Record<string, string> = { queued: t.queued, running: t.working, completed: t.toolDone, failed: t.toolFailed, blocked: t.blocked, cancelled: t.cancelled, interrupted: t.interrupted, partial: t.partial };
  async function load() {
    setLoading(true); setFailed(false);
    try {
      const page = await onLoad(id, cursor ?? undefined);
      setRuns((previous) => [...previous, ...page.runs.filter((run) => !previous.some((saved) => saved.id === run.id))]);
      setCursor(page.next_after_sequence);
    } catch { setFailed(true); }
    finally { setLoading(false); }
  }
  return <VStack align="stretch" gap="1" mb="2">
    {cursor !== null && <Button size="xs" disabled={loading} onClick={() => void load()}>{loading ? t.runHistoryLoading : cursor === undefined ? t.runHistory : t.moreRuns}</Button>}
    {failed && <Text fontSize="xs" role="alert">{t.runHistoryFailure}</Text>}
    {cursor === null && runs.length === 0 && <Text fontSize="xs">{t.noRunHistory}</Text>}
    {runs.map((run) => <VStack key={run.id} align="stretch" gap="1" borderTop="1px solid" borderColor="var(--border)" py="1">
      <Text fontSize="2xs">{t.currentRun}: {run.sequence} · {statuses[run.status] ?? t.unknownValue} · {run.id}</Text>
      <Text fontSize="2xs">{t.currentRunUsage}: {run.usage.accounted_tokens} {t.tokenUnit} · {t.modelCalls}: {run.usage.model_calls}</Text>
      <WorkerEvidence run={run} t={t} />
      {run.report && <Text fontSize="xs" whiteSpace="pre-wrap" overflowWrap="anywhere">{run.report}</Text>}
    </VStack>)}
  </VStack>;
}
