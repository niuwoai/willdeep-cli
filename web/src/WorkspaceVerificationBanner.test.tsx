// @vitest-environment jsdom
import { render, screen, fireEvent, waitFor, cleanup } from "@testing-library/react";
import { describe, expect, it, vi, afterEach } from "vitest";
import { WorkspaceVerificationBanner } from "./WorkspaceVerificationBanner";
import type { WorkspaceVerificationStatus } from "./workspaceVerificationApi";

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

const degradedFixture: WorkspaceVerificationStatus = {
  status: "degraded",
  can_read: true,
  can_write: false,
  can_verify: false,
  summary: "broken_worktree at `.scratch/fix-cpu-toolbridge`: referenced Git directory no longer exists",
  issues: [
    {
      kind: "broken_worktree",
      path: ".scratch/fix-cpu-toolbridge",
      diagnostic: "referenced Git directory no longer exists",
      recoverable: true,
    },
  ],
  total_issues: 3,
};

describe("WorkspaceVerificationBanner", () => {
  it("shows degraded status, expands details, and recovers on Recheck", async () => {
    const recovered: WorkspaceVerificationStatus = {
      status: "ready",
      can_read: true,
      can_write: true,
      can_verify: true,
      summary: "verification ready (diff-1234)",
      issues: [],
      total_issues: 0,
    };
    const fetchMock = vi
      .spyOn(globalThis, "fetch")
      .mockResolvedValueOnce(
        new Response(JSON.stringify(recovered), {
          status: 200,
          headers: { "content-type": "application/json" },
        }),
      );
    const onUpdated = vi.fn();
    const onDismiss = vi.fn();

    render(
      <WorkspaceVerificationBanner
        workspace="/tmp/demo-project"
        language="zh-CN"
        status={degradedFixture}
        onUpdated={onUpdated}
        onDismissRecovered={onDismiss}
      />,
    );

    expect(screen.getByText("工作区 Git 验证异常，已进入只读模式")).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: "查看详情" }));
    expect(screen.getByText(".scratch/fix-cpu-toolbridge")).toBeTruthy();
    expect(screen.getByText("另有 2 项未展开异常")).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: "重新检查" }));
    await waitFor(() => {
      expect(onUpdated).toHaveBeenCalledWith(recovered);
    });
    expect(fetchMock).toHaveBeenCalledWith(
      "/api/workspaces/verification-status",
      expect.objectContaining({
        method: "POST",
        body: JSON.stringify({ path: "/tmp/demo-project" }),
      }),
    );
  });

  it("renders dismissible recovered notice in English", () => {
    const onDismiss = vi.fn();
    render(
      <WorkspaceVerificationBanner
        workspace="/tmp/demo-project"
        language="en"
        status={{
          status: "ready",
          can_read: true,
          can_write: true,
          can_verify: true,
          summary: "verification ready",
          issues: [],
          total_issues: 0,
        }}
        onUpdated={vi.fn()}
        onDismissRecovered={onDismiss}
      />,
    );

    expect(screen.getByText(/Workspace Git verification recovered/i)).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Dismiss" }));
    expect(onDismiss).toHaveBeenCalledTimes(1);
  });
});
