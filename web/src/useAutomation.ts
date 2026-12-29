import { useRef } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { createRequestId } from "./requestId";
import { scheduleJson, ScheduleRequestError } from "./scheduleTypes";
import { canRestartBuiltin, canResume, claimed, currentDecision, isActive, type Operation, type View } from "./automationTypes";

const endpoint = "/api/automations";
const activeRefresh = 3000;
const idleRefresh = 15000;
const localRequest = { credentials: "same-origin", redirect: "error", cache: "no-store" } as const;
type Request = Operation & { workspace: string; request_id: string };

type Failure =
  | "denied"
  | "stale"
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
    if ([409, 412].includes(error.status)) return "stale";
    if (error.status === 404 || error.status === 426) return "upgrade";
    if (write && error.status < 500 && error.status !== 408) {
      return knownInvalidMessages[error.message] ?? "invalid";
    }
  }
  return write ? "uncertainRequest" : "loadFailed";
}

function matches(view: View, request: Request, readOnly: boolean) {
  const revision = view.config?.revision ?? 0;
  switch (request.action) {
    case "save": {
      const externalDelivery = (["implementation", "review", "diagnosis"] as const)
        .some((stage) => request.config.roles[stage].executor !== "builtin");
      return request.config.revision === revision && (!readOnly || !externalDelivery);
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
      if (request.action === "cancel") return isActive(run.status) || run.status === "awaiting_ci";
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
    mutationFn: async (request: Request) => {
      await client.cancelQueries({ queryKey: key });
      return scheduleJson<View>(endpoint, { ...localRequest, method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify(request) });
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
  const error = mutation.error && failureKey(mutation.error, true);
  const uncertain = error === "uncertainRequest";
  const readOnly = workspaceReadOnly || query.data?.writable === false;
  const unavailable = !query.data || query.isError || error === "denied";
  const disabled = unavailable || mutation.isPending || uncertain || error === "stale";
  const submit = (request: Request) => {
    const latest = client.getQueryData<View>(key);
    if (lock.current || unavailable || !latest || !matches(latest, request, readOnly || latest.writable === false)) return;
    lock.current = true;
    mutation.mutate(request);
  };
  const operate = (payload: Operation) => {
    if (!disabled) submit({ ...payload, workspace, request_id: createRequestId() });
  };
  const retry = uncertain && mutation.variables && !unavailable && query.data && matches(query.data, mutation.variables, readOnly)
    ? () => submit(mutation.variables) : null;
  return { query, mutation, error, disabled, readOnly, operate, retry, uncertain };
}
