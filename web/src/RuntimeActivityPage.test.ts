// @vitest-environment jsdom
import { afterEach, expect, it, vi } from "vitest";
import activitySource from "../../crates/willdeep-cli/assets/willdeep-runtime-activity/ui/activity.js?raw";
import indexSource from "../../crates/willdeep-cli/assets/willdeep-runtime-activity/ui/index.html?raw";
import stringsSource from "../../crates/willdeep-cli/assets/willdeep-runtime-activity/ui/strings.js?raw";

type Approval = { id: string; title: string; summary: string };

const approval = (overrides: Partial<Approval> = {}): Approval => ({
  id: "gate-1",
  title: "Run `cargo test`?",
  summary: "crates/willdeep-cli",
  ...overrides,
});

const snapshot = (approvals: Approval[]) => ({
  attention: {
    total: 1,
    items: [{
      workspace: "/host/current",
      project: "willdeep-rs",
      session_id: "session-1",
      active_turn_id: null,
      title: "Upgrade blocked",
      statuses: ["waiting_approval"],
      reasons: [{ status: "waiting_approval", failure_domain: null, exit_code: null }],
      approvals,
    }],
  },
  session: null,
});

function boot(data: unknown, controls = true) {
  document.body.innerHTML = new DOMParser().parseFromString(indexSource, "text/html").body.innerHTML;
  const read = vi.fn(async () => data);
  const openAttention = vi.fn(async () => ({ ok: true }));
  const resolveApproval = vi.fn(async () => ({ ok: true }));
  (window as unknown as { willdeep: unknown }).willdeep = {
    getContext: () => ({ locale: "en" }),
    runtimeActivity: controls
      ? { read, openAttention, resolveApproval }
      : { read, openAttention },
  };
  // The page polls every 12s; the tests drive it explicitly instead.
  vi.spyOn(window, "setInterval").mockReturnValue(0);
  new Function(`${stringsSource}\n${activitySource}`)();
  return { read, resolveApproval, openAttention };
}

async function control(gateID: string, decision: "allow_once" | "deny") {
  return vi.waitFor(() => {
    const button = document.querySelector<HTMLButtonElement>(
      `button[data-gate="${gateID}"][data-decision="${decision}"]`
    );
    expect(button).not.toBeNull();
    return button as HTMLButtonElement;
  });
}

const text = (id: string) => document.getElementById(id)?.textContent;

afterEach(() => {
  vi.restoreAllMocks();
  document.body.replaceChildren();
});

it("requires an in-page confirmation and never calls window.confirm", async () => {
  const confirm = vi.spyOn(window, "confirm");
  const { resolveApproval } = boot(snapshot([approval()]));
  const allow = await control("gate-1", "allow_once");
  const panel = document.getElementById("approval-confirm") as HTMLElement;
  expect(panel.hidden).toBe(true);

  allow.click();
  expect(panel.hidden).toBe(false);
  expect(text("approval-confirm-heading")).toBe("Approve this action");
  expect(text("approval-confirm-summary")).toBe("crates/willdeep-cli");
  expect(document.getElementById("approval-confirm-allow")?.hidden).toBe(false);
  expect(document.getElementById("approval-confirm-deny")?.hidden).toBe(true);
  // Opening the confirmation is not a decision: nothing is sent yet.
  expect(resolveApproval).not.toHaveBeenCalled();

  document.getElementById("approval-confirm-allow")?.click();
  await vi.waitFor(() => expect(resolveApproval).toHaveBeenCalledWith("gate-1", "allow_once"));
  await vi.waitFor(() => expect(text("feedback")).toBe("Resolved"));
  expect(panel.hidden).toBe(true);
  expect(confirm).not.toHaveBeenCalled();
});

it("confirms a denial from the same panel without offering approval", async () => {
  const { resolveApproval } = boot(snapshot([approval()]));
  (await control("gate-1", "deny")).click();
  expect(text("approval-confirm-heading")).toBe("Deny this action");
  expect(document.getElementById("approval-confirm-deny")?.hidden).toBe(false);
  expect(document.getElementById("approval-confirm-allow")?.hidden).toBe(true);

  document.getElementById("approval-confirm-deny")?.click();
  await vi.waitFor(() => expect(resolveApproval).toHaveBeenCalledWith("gate-1", "deny"));
  await vi.waitFor(() => expect(text("feedback")).toBe("Resolved"));
});

it("reports a disappeared gate, a revoked permission, and a generic failure", async () => {
  const { resolveApproval } = boot(snapshot([approval()]));

  resolveApproval.mockRejectedValueOnce(new Error("runtimeActivityGateGone"));
  (await control("gate-1", "allow_once")).click();
  document.getElementById("approval-confirm-allow")?.click();
  await vi.waitFor(() =>
    expect(text("feedback")).toBe("That approval is no longer pending. Refresh and try again."));
  expect(document.getElementById("refresh")?.hidden).toBe(false);

  resolveApproval.mockRejectedValueOnce(new Error("runtimeActivityDenied"));
  (await control("gate-1", "allow_once")).click();
  document.getElementById("approval-confirm-allow")?.click();
  await vi.waitFor(() =>
    expect(text("feedback")).toBe("Runtime activity access changed. Review the plugin and current workspace, then refresh."));
  expect(document.getElementById("refresh")?.hidden).toBe(false);

  resolveApproval.mockRejectedValueOnce(new Error("network down"));
  (await control("gate-1", "allow_once")).click();
  document.getElementById("approval-confirm-allow")?.click();
  await vi.waitFor(() =>
    expect(text("feedback")).toBe("Could not resolve that approval. Refresh and try again."));
  expect((document.getElementById("approval-confirm") as HTMLElement).hidden).toBe(true);
});

it("renders no approval controls when the host bridge lacks the capability", async () => {
  boot(snapshot([approval()]), false);
  await vi.waitFor(() =>
    expect(document.querySelector("button[data-session]")).not.toBeNull());
  expect(document.querySelector("button[data-gate]")).toBeNull();
});
