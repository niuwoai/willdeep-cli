import { ApprovalModeFailure } from "./approvalModeApi";
import type { WorkspaceSummary } from "./workspaceApprovalApi";

export type RuntimeProject = {
  id: string;
  name: string;
  revision: number;
  folders: WorkspaceSummary[];
};

export type ProjectList = {
  writable: boolean;
  supported?: boolean;
  projects: RuntimeProject[];
};

export type FolderCandidate = {
  candidate_id: string;
  path: string;
  name: string;
  implicit_project_name?: string;
};

export type ProjectFolderReference =
  | { workspace_id: string }
  | { candidate_id: string };

export type ProjectSave = {
  name: string;
  revision: number;
  operation_id: string;
  folders: ProjectFolderReference[];
  confirm_delete: boolean;
};

async function projectRequest<T>(url: string, init?: RequestInit): Promise<T> {
  const response = await fetch(url, init);
  const body: unknown = await response.json().catch(() => null);
  if (!response.ok) {
    const detail = body && typeof body === "object" && "error" in body && typeof body.error === "string"
      ? body.error
      : response.statusText;
    throw new ApprovalModeFailure(response.status, detail);
  }
  return body as T;
}

export function listProjects(): Promise<ProjectList> {
  return projectRequest("/api/projects");
}

export function prepareProjectFolder(path: string): Promise<ProjectPrepareResponse> {
  return projectRequest("/api/projects", {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ path }),
  });
}

export function saveProject(id: string, change: ProjectSave): Promise<ProjectSaveResponse> {
  return projectRequest(`/api/projects/${encodeURIComponent(id)}`, {
    method: "PUT",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ id, change }),
  });
}

export type ProjectPrepareResponse = {
  candidate: FolderCandidate;
};

export type ProjectSaveResponse = {
  project: RuntimeProject | null;
};
