import { useEffect, useRef } from "react";
import { useQuery } from "@tanstack/react-query";

export type ChangedFile = {
  path: string;
  old_path: string | null;
  kind: "added" | "modified" | "deleted" | "renamed" | "copied" | "unmerged" | "untracked";
  staged: boolean;
  unstaged: boolean;
  additions: number;
  deletions: number;
  binary: boolean;
  staged_additions?: number;
  staged_deletions?: number;
  staged_binary?: boolean;
  unstaged_additions?: number;
  unstaged_deletions?: number;
  unstaged_binary?: boolean;
};
type Changes = {
  git: boolean;
  branch: string | null;
  snapshot: {
    id: string;
    files: ChangedFile[];
    truncated?: boolean;
    total_files?: number;
    untracked_total?: number;
    untracked_matched?: number;
    untracked_offset?: number;
    untracked_has_more?: boolean;
  } | null;
  session_paths: string[] | null;
};

const changesEndpoint = "/api/workspaces/changes";
export type DiffArea = "staged" | "unstaged";

class ChangesRequestError extends Error {
  constructor(readonly status: number) { super(String(status)); }
}

export function staleChanges(error: unknown) {
  return error instanceof ChangesRequestError && error.status === 409;
}

export async function readDesktop<T>(path: string, signal: AbortSignal): Promise<T> {
  const response = await fetch(path, { signal });
  if (!response.ok) throw new ChangesRequestError(response.status);
  return await response.json() as T;
}

export function useWorkspaceFileDiff(workspace: string, session: string, snapshot: string | undefined, path: string | undefined, area: DiffArea | undefined) {
  return useQuery({
    queryKey: ["workspace-file-diff", workspace, session, snapshot, path, area],
    queryFn: ({ signal }) => {
      const params = changesParams(workspace, session);
      params.set("snapshot_id", snapshot ?? "");
      params.set("path", path ?? "");
      params.set("area", area ?? "");
      return readDesktop<{ content: string }>(`${changesEndpoint}/file?${params}`, signal);
    },
    enabled: Boolean(snapshot && path && area),
    retry: false,
  });
}

function changesParams(workspace: string, session: string) {
  const params = new URLSearchParams({ workspace });
  if (session) params.set("session", session);
  return params;
}

// Partition only when Git returns a new snapshot. A path may have both a staged
// and an unstaged patch, or a staged deletion and an untracked replacement.
function groupChanges(snapshot: NonNullable<Changes["snapshot"]>) {
  const groups: Record<DiffArea | "untracked", ChangedFile[]> = { unstaged: [], staged: [], untracked: [] };
  const paths = snapshot.total_files == null ? new Set<string>() : undefined;
  let additions = 0;
  let deletions = 0;
  for (const file of snapshot.files) {
    paths?.add(file.path);
    if (file.kind === "untracked") {
      groups.untracked.push(file);
      continue;
    }
    if (file.staged) groups.staged.push(file);
    if (file.unstaged) groups.unstaged.push(file);
    additions += file.additions;
    deletions += file.deletions;
  }
  const summary = {
    count: snapshot.total_files ?? paths?.size ?? 0,
    additions,
    deletions,
    partial: Boolean(snapshot.truncated),
  };
  const untrackedTotal = snapshot.untracked_total ?? groups.untracked.length;
  return { id: snapshot.id, groups, summary, untrackedTotal };
}

export type ChangeSummary = ReturnType<typeof groupChanges>["summary"];

export function useDesktopChanges(workspace: string, session: string, revision: number, open: boolean) {
  const query = useQuery({
    queryKey: ["desktop-changes", workspace, session],
    queryFn: async ({ signal }) => {
      const { snapshot, ...details } = await readDesktop<Changes>(changesEndpoint + "?" + changesParams(workspace, session), signal);
      return { ...details, snapshot: snapshot && groupChanges(snapshot) };
    },
    enabled: Boolean(workspace),
    staleTime: 5000,
    gcTime: 0,
    structuralSharing: false,
    retry: false,
    refetchOnWindowFocus: true,
  });

  // Keep one snapshot for the toolbar and panel. Coalesce streaming updates
  // instead of retaining a separate, possibly large file list per revision.
  const { refetch, dataUpdatedAt } = query;
  const previous = useRef({ workspace, session, revision });
  useEffect(() => {
    const last = previous.current;
    previous.current = { workspace, session, revision };
    if (!workspace || last.workspace !== workspace || last.session !== session || last.revision === revision) return;
    const timer = window.setTimeout(() => void refetch(), 700);
    return () => window.clearTimeout(timer);
  }, [workspace, session, revision, refetch]);
  const wasOpen = useRef(open);
  useEffect(() => {
    if (workspace && open && !wasOpen.current && Date.now() - dataUpdatedAt > 5000) {
      void refetch({ cancelRefetch: false });
    }
    wasOpen.current = open;
  }, [workspace, open, refetch, dataUpdatedAt]);
  return query;
}

export function useUntrackedPage(workspace: string, session: string, snapshotId: string, updatedAt: number, offset: number, filter: string, enabled: boolean) {
  return useQuery({
    queryKey: ["untracked-paths", workspace, session, snapshotId, updatedAt, offset, filter],
    queryFn: async ({ signal }) => {
      const params = changesParams(workspace, session);
      params.set("untracked_offset", String(offset));
      if (filter) params.set("untracked_filter", filter);
      const { snapshot } = await readDesktop<Changes>(changesEndpoint + "?" + params, signal);
      if (snapshot?.id !== snapshotId) throw new ChangesRequestError(409);
      const rows = snapshot.files.filter((file) => file.kind === "untracked");
      return {
        rows,
        offset: snapshot.untracked_offset ?? offset,
        count: snapshot.untracked_matched ?? rows.length,
        more: snapshot.untracked_has_more ?? false,
        partial: snapshot.truncated,
      };
    },
    enabled,
    gcTime: 0,
    retry: false,
    refetchOnWindowFocus: false,
  });
}
