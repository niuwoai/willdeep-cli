export type VerificationIssue = {
  kind: string;
  path?: string | null;
  diagnostic?: string;
  reason?: string;
  recoverable?: boolean;
};

export type WorkspaceVerificationStatus = {
  workspace_id?: string;
  status: "ready" | "unsupported" | "degraded" | "unavailable" | string;
  can_read: boolean;
  can_write: boolean;
  can_verify: boolean;
  summary: string;
  issues: VerificationIssue[];
  total_issues: number;
};

export function isDegradedVerificationStatus(status: string | undefined | null): boolean {
  return status === "degraded" || status === "unavailable";
}

export async function recheckWorkspaceVerification(
  path?: string,
): Promise<WorkspaceVerificationStatus> {
  const response = await fetch("/api/workspaces/verification-status", {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify(path ? { path } : {}),
  });
  const body: unknown = await response.json().catch(() => null);
  if (!response.ok) {
    const detail =
      body && typeof body === "object" && "error" in body && typeof body.error === "string"
        ? body.error
        : response.statusText || "Request failed";
    throw new Error(detail);
  }
  return body as WorkspaceVerificationStatus;
}
