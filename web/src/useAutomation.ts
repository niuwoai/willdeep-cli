import { useRef } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { createRequestId } from "./requestId";
import { scheduleJson, ScheduleRequestError } from "./scheduleTypes";
import { blockingDelivery, canGuide, canTakeOver, canRestartBuiltin, canResume, claimed, currentDecision, isActive, type Operation, type View } from "./automationTypes";

const endpoint = "/api/automations";
const activeRefresh = 3000;
const scanStopPollMs = 500;
const scanStopTimeoutMs = 10_000;
const idleRefresh = 15000;
const localRequest = { credentials: "same-origin", redirect: "error", cache: "no-store" } as const;
type Request = Operation & { workspace: string; request_id: string };
type Submission = Request & { stopScanId?: string };

function post(request: Request) {
  return scheduleJson<View>(endpoint, { ...localRequest, method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify(request) });
}

// Only stop the scan named in the user's confirmation. A concurrent scan or
// configuration change must never inherit that confirmation.
async function stopBeforeSave(request: Request, scanId: string) {
  const { workspace } = request;
  const path = endpoint + "?" + new URLSearchParams({ workspace });
  const deadline = Date.now() + scanStopTimeoutMs;
  const conflict = () => new ScheduleRequestError(409, "Scan state changed");
  try {
    let view = await post({ workspace, action: "cancel_scan", scan_id: scanId, request_id: createRequestId() });
    while (view.scan?.id === scanId && view.scan.status === "cancelling" && Date.now() < deadline) {
      await new Promise(resolve => setTimeout(resolve, scanStopPollMs));
      view = await scheduleJson<View>(path, localRequest);
    }
    if (view.scan?.id !== scanId || view.scan.status !== "cancelled" || !matches(view, request, view.writable === false)) {
      throw conflict();
    }
    return view;
  } catch (error) {
    // No save has been sent. Reload and let the user retry, without replaying a cancellation.
    if (error instanceof ScheduleRequestError && [401, 403].includes(error.status)) throw error;
    throw conflict();
  }
}

type Failure =
  | "denied"
  | "conflict"
  | "ghMissing"
  | "ghLaunch"
  | "gitLaunch"
  | "upgrade"
  | "invalid"
  | "invalidRepoMoved"
  | "invalidMultipleRemotes"
  | "invalidNoRemote"
  | "invalidGitAccess"
  | "invalidForkRemote"
  | "invalidRemoteUrl"
  | "invalidBranch"
  | "invalidGhAccess"
  | "uncertainRequest"
  | "loadFailed";

const knownInvalidMessages: Record<string, Failure> = {
  "GitHub CLI executable not found": "ghMissing",
  "Cannot launch gh": "ghLaunch",
  "Cannot launch git": "gitLaunch",
  "Git executable not found": "gitLaunch",
  "Repository moved; review remote binding": "invalidRepoMoved",
  "Select a unique GitHub remote explicitly": "invalidMultipleRemotes",
  "No Git remote configured": "invalidNoRemote",
  "Invalid remote name": "invalidGitAccess",
  "Select the workspace at the Git repository root": "invalidGitAccess",
  "git failed; check credentials, rate limits and remote state": "invalidGitAccess",
  "GitHub request failed; check credentials, rate limits and remote state": "invalidGhAccess",
  "GitHub read interrupted by a transport error": "invalidGhAccess",
  "Remote operation timed out; reconcile before retrying": "invalidGhAccess",
  "Select an explicit target remote for a fork": "invalidForkRemote",
  "Expected an SSH or HTTPS GitHub remote without credentials": "invalidRemoteUrl",
  "Ambiguous GitHub remote": "invalidRemoteUrl",
  "Select an enterprise host explicitly via GH_HOST": "invalidRemoteUrl",
  "Select a remote with a single destination": "invalidRemoteUrl",
  "Invalid target branch": "invalidBranch",
  "gh failed; check credentials, rate limits and remote state": "invalidGhAccess",
};

export function failureKey(error: Error, write: boolean): Failure {
  if (error instanceof ScheduleRequestError) {
    if ([401, 403].includes(error.status)) return "denied";
    if (Object.hasOwn(knownInvalidMessages, error.message)) return knownInvalidMessages[error.message];
    if ([409, 412].includes(error.status)) return "conflict";
    if (error.status === 404 || error.status === 426) return "upgrade";
    if (write && error.status < 500 && error.status !== 408) {
      return "invalid";
    }
  }
  return write ? "uncertainRequest" : "loadFailed";
}

function matches(view: View, request: Submission, readOnly: boolean) {
  const revision = view.config?.revision ?? 0;
  switch (request.action) {
    case "save": {
      const externalDelivery = (["implementation", "review", "diagnosis"] as const)
        .some((stage) => request.config.roles[stage].executor !== "builtin");
      const scanReady = request.stopScanId
        ? view.scan?.id === request.stopScanId && view.scan.status === "running"
        : !isActive(view.scan?.status ?? "");
      return scanReady && !blockingDelivery(view) && request.config.revision === revision && (!readOnly || !externalDelivery);
    }
    case "cancel_scan": return request.scan_id === view.scan?.id && isActive(view.scan.status);
    case "scan": return request.revision === revision && !isActive(view.scan?.status ?? "");
    case "reject": return currentDecision(view, request);
    case "comment": return !readOnly && !isActive(view.scan?.status ?? "") && currentDecision(view, request)
      && request.body.trim().length > 0 && request.base_sha === view.binding?.base_sha
      && view.items.some(item => item.issue.number === request.number && item.classification === "needs-human" && !item.issue.blocked);
    case "approve": return !readOnly && currentDecision(view, request) && request.base_sha === view.binding?.base_sha
      && !claimed(view.runs, request.number) && view.items.some((item) =>
        item.issue.number === request.number && item.classification === "ready" && !item.issue.blocked);
    default: {
      const run = view.runs.find((value) => value.id === request.run_id);
      if (!run || request.revision !== revision || run.generation !== request.generation) return false;
      if (request.action === "cancel") return run.status !== "handing_over" && (isActive(run.status) || run.status === "awaiting_ci");
      if (request.action === "takeover") return !readOnly && canTakeOver(view, run);
      if (request.action === "release") return !readOnly && run.status === "manual_hold";
      if (request.action === "resume" && request.guidance) return !readOnly && !request.restart_builtin && canGuide(view, run);
      if (request.action === "resume" && request.restart_builtin) return !readOnly && canRestartBuiltin(view, run);
      return !readOnly && run.revision === revision && (request.action === "resume" ? canResume(run) : run.status === "awaiting_ci");
    }
  }
}

export function useAutomation(workspace: string, workspaceReadOnly: boolean, onSuccess: (action: Operation["action"]) => void) {
  const client = useQueryClient();
  const key = ["automations", workspace];
  const lock = useRef(false);
  const query = useQuery({
    queryKey: key, retry: false, gcTime: 0,
    queryFn: ({ signal }) => scheduleJson<View>(`${endpoint}?${new URLSearchParams({ workspace })}`, { ...localRequest, signal }),
    refetchInterval: ({ state: { data } }) => {
      if (lock.current) return false;
      return data && (isActive(data.scan?.status ?? "") || data.runs.some((run) => isActive(run.status))) ? activeRefresh : idleRefresh;
    },
  });
  const mutation = useMutation({
    retry: false, gcTime: 0, networkMode: "always",
    mutationFn: async ({ stopScanId, ...request }: Submission) => {
      await client.cancelQueries({ queryKey: key });
      if (request.action === "save" && stopScanId) {
        const stopped = await stopBeforeSave(request, stopScanId);
        await client.cancelQueries({ queryKey: key });
        client.setQueryData(key, stopped);
      }
      return post(request);
    },
    onSuccess: async (view, request) => {
      // A focus-triggered GET may have started while the POST was pending.
      await client.cancelQueries({ queryKey: key });
      client.setQueryData(key, view);
      void client.invalidateQueries({ queryKey: ["automations-overview"] });
      onSuccess(request.action);
    },
    onError: (error) => {
      const reason = failureKey(error, true);
      console.warn("Automation request failed", reason);
      if (reason !== "uncertainRequest") void client.invalidateQueries({ queryKey: key });
    },
    onSettled: () => { lock.current = false; },
  });
  const failure = mutation.error && failureKey(mutation.error, true);
  const error: Failure | "saveConflict" | null = failure === "conflict" && mutation.variables?.action === "save" ? "saveConflict" : failure;
  const uncertain = error === "uncertainRequest";
  const readOnly = workspaceReadOnly || query.data?.writable === false;
  const unavailable = !query.data || query.isError || error === "denied";
  const disabled = unavailable || mutation.isPending || uncertain || error === "conflict" || (error === "saveConflict" && query.isFetching);
  const submit = (request: Submission) => {
    const latest = client.getQueryData<View>(key);
    if (lock.current || unavailable || !latest || !matches(latest, request, readOnly || latest.writable === false)) return;
    lock.current = true;
    mutation.mutate(request);
  };
  const operate = (payload: Operation, stopScanId?: string) => {
    if (!disabled) submit({ ...payload, workspace, request_id: createRequestId(), stopScanId });
  };
  const previous = mutation.variables && { ...mutation.variables, stopScanId: undefined };
  const retry = uncertain && previous && !unavailable && query.data && matches(query.data, previous, readOnly)
    ? () => submit(previous) : null;
  return { query, mutation, error, disabled, readOnly, operate, retry, uncertain };
}
