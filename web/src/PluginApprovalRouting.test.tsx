// @vitest-environment jsdom
import { ChakraProvider, defaultSystem } from "@chakra-ui/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { App } from "./App";
import { messages } from "./i18n";
import { PluginCommandPalette } from "./PluginMenus";
import { pluginInstallMessages } from "./pluginInstallMessages";
import { menuEntries, type MenuLocation } from "./pluginMenuModel";
import type { PluginCommandView, PluginView } from "./plugins";

const command: PluginCommandView = { id: "showDetails", title: "Fixture command", icon: null, handler: "host" };
const menuLocations: MenuLocation[] = ["commandPalette", "session.context", "composer.more", "plugin.sidebar.row.context", "chat.selection"];
const plugin: PluginView = {
  id: "approval-fixture", name: "Approval fixture", version: "1.0.0", description: null, source: "shared", enabled: true,
  approval_gap: null, permissions: ["workspace.read"], inferred_permissions: [], mcp_servers: [], settings: [], unsupported: [], file_pickers: [],
  destinations: [{
    id: "home", qualified_id: "approval-fixture:home", title: "Fixture destination", icon: null,
    main_page: "home", page_runtime: "localWeb", page_url: "/plugin-host/approval-fixture/home.html", page_server: null,
    sidebar: { id: "side", mode: "declarative" }, toolbar_commands: [command], default_pinned: true, pinned_order: null, show_in_rail: null,
  }],
  commands: [command], menus: Object.fromEntries(menuLocations.map((location) => [location, [command.id]])),
};
const upgraded: PluginView = { ...plugin, version: "2.0.0", digest: "sha256:reviewed", approval_gap: { reason: "version-changed", detail: null } };
const destination = plugin.destinations[0];
const messagesEn = messages.en;

it.each(menuLocations)("only shows commands for runnable plugins in %s", (location) => {
  const disabled = { ...plugin, id: "disabled-fixture", enabled: false };
  const runnable = { ...plugin, id: "other-fixture" };
  expect(menuEntries([upgraded, disabled, runnable], location).map(({ pluginId }) => pluginId)).toEqual([runnable.id]);
});

it("keeps opening Video Studio out of the composer but in the command palette", () => {
  const openStudio = { ...command, id: "video.open" };
  const studio: PluginView = {
    ...plugin,
    id: "willdeep-video-studio",
    commands: [openStudio, command],
    menus: { "composer.more": [openStudio.id, command.id], commandPalette: [openStudio.id] },
  };
  const other = { ...studio, id: "another-video-plugin" };

  expect(menuEntries([studio, other], "composer.more").map(({ pluginId, commandId }) => [pluginId, commandId])).toEqual([
    [studio.id, command.id], [other.id, openStudio.id], [other.id, command.id],
  ]);
  expect(menuEntries([studio], "commandPalette").map(({ commandId }) => commandId)).toEqual([openStudio.id]);
});

afterEach(() => {
  cleanup();
  window.history.replaceState(null, "", "/");
  localStorage.clear();
  vi.unstubAllGlobals();
});

it("does not execute a different palette command when the selected plugin loses approval", () => {
  const other = { ...plugin, id: "other-fixture" };
  const entries = menuEntries([plugin, other], "commandPalette");
  const onRun = vi.fn();
  const onClose = vi.fn();
  const palette = (current: typeof entries) => (
    <ChakraProvider value={defaultSystem}>
      <PluginCommandPalette entries={current} messages={messagesEn} onRun={onRun} onClose={onClose} />
    </ChakraProvider>
  );
  const { rerender } = render(palette(entries));
  const input = screen.getByRole("textbox", { name: messagesEn.pluginPalette });
  rerender(palette(menuEntries([upgraded, other], "commandPalette")));
  fireEvent.keyDown(input, { key: "Enter" });
  expect(onRun).not.toHaveBeenCalled();
  fireEvent.keyDown(input, { key: "ArrowDown" });
  fireEvent.keyDown(input, { key: "Enter" });
  expect(onRun).toHaveBeenCalledWith(entries[1]);
});

it("unmounts an open plugin on upgrade and restores its entry after approval in Plugin Center", async () => {
  localStorage.setItem("willdeep.language", "en");
  window.history.replaceState(null, "", `/#plugin/${encodeURIComponent(destination.qualified_id)}`);
  let current = plugin;
  const approvePath = `/api/plugins/${plugin.id}/approve`;
  const fetchMock = vi.fn(async (path: string, init?: RequestInit) => {
    if (path === approvePath && init?.method === "POST") {
      current = { ...upgraded, approval_gap: null };
      return Response.json({});
    }
    if (path === "/api/plugins?locale=en" || path === "/api/plugins?locale=en&review=true") {
      return Response.json({ plugins: [current], failures: [] });
    }
    if (path === `/api/plugins/${plugin.id}/sidebars/side?locale=en`) {
      return Response.json({ document: { schemaVersion: 1, components: [{ id: "sidebar-label", kind: "label", value: "Fixture sidebar" }] }, degraded: null, strings: {} });
    }
    if (path === "/api/setup") return Response.json({ ready: true });
    if (path === "/api/workspaces") return Response.json([]);
    return Response.json({}, { status: 404 });
  });
  vi.stubGlobal("fetch", fetchMock);
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const { container } = render(<QueryClientProvider client={client}><ChakraProvider value={defaultSystem}><App /></ChakraProvider></QueryClientProvider>);

  await waitFor(() => expect(container.querySelector("iframe")?.title).toBe(destination.title));
  expect(await screen.findByText("Fixture sidebar")).toBeTruthy();
  expect(screen.getByRole("button", { name: command.title })).toBeTruthy();

  // Another window may have already approved an override at the same
  // version. Its iframe must still be recreated for the new package bytes.
  const originalFrame = container.querySelector("iframe");
  current = { ...plugin, digest: "sha256:other-approved-bytes" };
  await act(async () => { await client.invalidateQueries({ queryKey: ["plugins", "en"] }); });
  await waitFor(() => expect(container.querySelector("iframe")).not.toBe(originalFrame));
  expect(container.querySelector("iframe")?.title).toBe(destination.title);

  current = upgraded;
  await act(async () => { await client.invalidateQueries({ queryKey: ["plugins", "en"] }); });
  await waitFor(() => expect(window.location.hash).toBe(""));
  expect(container.querySelector("iframe")).toBeNull();
  expect(screen.queryByText("Fixture sidebar")).toBeNull();
  expect(screen.queryByRole("button", { name: command.title })).toBeNull();
  expect(screen.queryByRole("button", { name: destination.title })).toBeNull();

  fireEvent.click(screen.getByRole("button", { name: messagesEn.pluginSectionTitle }));
  fireEvent.click(screen.getByRole("button", { name: messagesEn.pluginCenter }));
  expect(screen.getByText(messagesEn.pluginGapVersionChanged)).toBeTruthy();
  expect(screen.queryByRole("button", { name: messagesEn.pluginRailShown })).toBeNull();
  expect(screen.queryByRole("button", { name: messagesEn.pluginRailHidden })).toBeNull();
  const approve = screen.getByRole<HTMLButtonElement>("button", { name: messagesEn.pluginApprove });
  await waitFor(() => expect(approve.disabled).toBe(false));
  fireEvent.click(approve);
  expect(await screen.findByRole("button", { name: messagesEn.pluginDisable })).toBeTruthy();
  expect(screen.getByRole("button", { name: messagesEn.pluginRailShown })).toBeTruthy();
  expect(fetchMock).toHaveBeenCalledWith(approvePath, {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ version: upgraded.version, source: upgraded.source, digest: upgraded.digest }),
  });
  fireEvent.click(screen.getByRole("button", { name: destination.title }));
  await waitFor(() => expect(container.querySelector("iframe")?.title).toBe(destination.title));
});

it.each([false, true])("requires another click after a stale approval (refresh fails: %s)", async (failRefresh) => {
  localStorage.setItem("willdeep.language", "en");
  const replacement = { ...upgraded, version: "3.0.0", digest: "sha256:replacement", permissions: ["workspace.write"] };
  const submissions: string[] = [];
  let reviewLoads = 0;
  let restored = !failRefresh;
  const fetchMock = vi.fn(async (path: string, init?: RequestInit) => {
    if (path === `/api/plugins/${plugin.id}/approve` && init?.method === "POST") {
      submissions.push(String(init.body));
      return submissions.length === 1
        ? Response.json({ error: "Plugin changed" }, { status: 409 })
        : Response.json({ approved: true });
    }
    if (path === "/api/plugins?locale=en&review=true") {
      reviewLoads += 1;
      if (submissions.length === 0) return Response.json({ plugins: [upgraded], failures: [] });
      if (!restored) return Response.json({ error: "Review unavailable" }, { status: 503 });
      const current = submissions.length === 1 ? replacement : { ...replacement, approval_gap: null };
      return Response.json({ plugins: [current], failures: [] });
    }
    if (path === "/api/plugins?locale=en") return Response.json({ plugins: [upgraded], failures: [] });
    if (path === "/api/setup") return Response.json({ ready: true });
    if (path === "/api/workspaces") return Response.json([]);
    return Response.json({}, { status: 404 });
  });
  vi.stubGlobal("fetch", fetchMock);
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  render(<QueryClientProvider client={client}><ChakraProvider value={defaultSystem}><App /></ChakraProvider></QueryClientProvider>);
  const approveButton = () => screen.getByRole<HTMLButtonElement>("button", { name: messagesEn.pluginApprove });
  fireEvent.click(screen.getByRole("button", { name: messagesEn.pluginSectionTitle }));
  fireEvent.click(screen.getByRole("button", { name: messagesEn.pluginCenter }));
  await waitFor(() => expect(approveButton().disabled).toBe(false));
  fireEvent.click(approveButton());
  expect((await screen.findByRole("alert")).textContent).toBe(messagesEn.pluginReviewChanged);

  if (failRefresh) {
    const refresh = await screen.findByRole("button", { name: messagesEn.pluginRefreshReview });
    expect(approveButton().disabled).toBe(true);
    fireEvent.click(approveButton());
    expect(submissions).toHaveLength(1);
    restored = true;
    fireEvent.click(refresh);
  }
  expect(await screen.findByText(replacement.version)).toBeTruthy();
  expect(screen.getByText(messagesEn.pluginPermWorkspaceWrite)).toBeTruthy();
  expect(reviewLoads).toBeGreaterThanOrEqual(failRefresh ? 3 : 2);
  expect(submissions).toHaveLength(1);
  await waitFor(() => expect(approveButton().disabled).toBe(false));
  fireEvent.click(approveButton());
  expect(await screen.findByRole("button", { name: messagesEn.pluginDisable })).toBeTruthy();
  expect(submissions.map((body) => JSON.parse(body))).toEqual(
    [upgraded, replacement].map(({ version, source, digest }) => ({ version, source, digest })),
  );
});

it("refreshes both plugin queries after installing, without auto-approving or running the new package", async () => {
  const copy = pluginInstallMessages.en;
  localStorage.setItem("willdeep.language", "en");
  window.history.replaceState(null, "", "/#plugins");
  let installed = false;
  const refreshes = new Set<string>();
  const writes: string[] = [];
  vi.stubGlobal("fetch", vi.fn(async (path: string, init?: RequestInit) => {
    if (path === "/api/plugins/install/github" && init?.method === "POST") {
      installed = true;
      return Response.json({ id: upgraded.id, version: upgraded.version, previous_version: null, action: "installed", builtin: false });
    }
    if (path.startsWith("/api/plugins/") && init?.method === "POST") writes.push(path);
    if (path.startsWith("/api/plugins?")) {
      if (installed) refreshes.add(path);
      return Response.json({ plugins: installed ? [upgraded] : [], failures: [], install_available: true });
    }
    if (path === "/api/setup") return Response.json({ ready: true });
    if (path === "/api/workspaces") return Response.json([]);
    return Response.json({}, { status: 404 });
  }));
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  render(<QueryClientProvider client={client}><ChakraProvider value={defaultSystem}><App /></ChakraProvider></QueryClientProvider>);
  await screen.findByText(messagesEn.pluginNoneInstalled);
  fireEvent.change(screen.getByRole("textbox", { name: copy.github }), { target: { value: "org/plugin" } });
  fireEvent.click(screen.getByRole("button", { name: copy.submit }));
  await screen.findByText(copy.review);
  expect(screen.getByRole("button", { name: messagesEn.pluginApprove })).toBeTruthy();
  expect(screen.queryByRole("button", { name: destination.title })).toBeNull();
  expect(refreshes).toEqual(new Set(["/api/plugins?locale=en", "/api/plugins?locale=en&review=true"]));
  expect(writes).toEqual([]);
});
