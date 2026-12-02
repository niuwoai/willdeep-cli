import type { Messages } from "./i18n";
import type { RunStep } from "./runActivity";

/** Missing tool output can mean a live human wait; replay cannot infer failure. */
export function replayToolState(completed: boolean, name: string, t: Messages, detail?: string): Pick<RunStep, "label" | "status"> {
  if (name === "run_command") {
    const action = completed ? t.commandDone : t.commandPending;
    return { label: detail ? `${action}: ${detail}` : action, status: completed ? "done" : "pending" };
  }
  return completed
    ? { label: `${t.toolDone} ${name}`, status: "done" }
    : { label: `${t.toolResultPending} ${name}`, status: "pending" };
}
