// @vitest-environment jsdom
import { ChakraProvider, defaultSystem } from "@chakra-ui/react";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, expect, it, vi } from "vitest";
import { PluginCenter } from "./PluginCenter";
import { messages } from "./i18n";
import { pluginInstallMessages } from "./pluginInstallMessages";
import type { PluginView } from "./plugins";

const t = messages["zh-CN"];
const copy = pluginInstallMessages["zh-CN"];
const builtin: PluginView = {
  id: "willdeep-demo", name: "Demo", version: "1.0.0", description: null, source: "shared", builtin: true, enabled: true,
  permissions: [], inferred_permissions: [], unsupported: [], destinations: [], commands: [], settings: [], menus: {},
  approval_gap: null, digest: "original", file_pickers: [], mcp_servers: [],
};
const replaced: PluginView = {
  ...builtin, overrides_builtin: true, approval_gap: { reason: "digest-changed", detail: null }, digest: "replacement",
};
const receipt = {
  action: "replaced", id: builtin.id, version: builtin.version, previous_version: builtin.version, builtin: true,
};

function center(props: Partial<Parameters<typeof PluginCenter>[0]> = {}) {
  return (
    <ChakraProvider value={defaultSystem}>
      <PluginCenter
        plugins={[builtin]} failures={[]} messages={t} language="zh-CN" installAvailable reviewAvailable
        reviewFetching={false} onChanged={async () => {}} {...props}
      />
    </ChakraProvider>
  );
}

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

it("installs a ZIP directly, prevents duplicate actions, and requires review for a same-version override", async () => {
  let finish!: (response: Response) => void;
  const fetch = vi.fn(() => new Promise<Response>((resolve) => { finish = resolve; }));
  vi.stubGlobal("fetch", fetch);
  const changed = vi.fn(async () => { view.rerender(center({ plugins: [replaced] })); });
  const view = render(center({ onChanged: changed }));
  const picker = view.container.querySelector<HTMLInputElement>('input[type="file"]')!;
  expect(picker.accept).toBe(".zip");
  const open = vi.spyOn(picker, "click");
  const button = screen.getByRole<HTMLButtonElement>("button", { name: copy.zip });
  fireEvent.click(button);
  expect(open).toHaveBeenCalledOnce();
  const file = new File(["bytes"], "demo.ZIP");
  fireEvent.change(picker, { target: { files: [file] } });
  expect(button.disabled).toBe(true);
  expect(screen.getByText(copy.pending)).toBeTruthy();
  expect(fetch).toHaveBeenCalledWith("/api/plugins/install/zip", expect.objectContaining({
    method: "POST", headers: { "content-type": "application/zip" }, body: file, redirect: "error",
  }));
  finish(Response.json(receipt));
  expect(await screen.findByText(copy.override)).toBeTruthy();
  expect(screen.getByText(copy.sources.shared)).toBeTruthy();
  expect((await screen.findByRole("status")).textContent).toContain(copy.actions.replaced);
  expect(screen.getByText(copy.review)).toBeTruthy();
  expect(screen.getByRole("button", { name: t.pluginApprove })).toBeTruthy();
  fireEvent.click(screen.getByRole("button", { name: copy.show }));
  expect(document.activeElement?.id).toBe("plugin-card-" + builtin.id);
  expect(changed).toHaveBeenCalledOnce();
  expect(fetch).toHaveBeenCalledOnce();
});

it("accepts GitHub repository and ZIP links and clears the field on success", async () => {
  const fetch = vi.fn(async () => Response.json({ ...receipt, action: "upgraded", version: "1.1.0" }));
  vi.stubGlobal("fetch", fetch);
  render(center());
  const input = screen.getByRole<HTMLInputElement>("textbox", { name: copy.github });
  for (const url of ["acme/demo", "github.com/acme/demo/", "https://www.github.com/acme/demo", "https://github.com/acme/demo", "https://github.com/acme/demo/releases/download/v1.1.0/plugin.zip",
    "https://github.com/acme/demo/archive/refs/heads/main.zip", "https://codeload.github.com/acme/demo/zip/refs/tags/v1"]) {
    fireEvent.change(input, { target: { value: "  " + url + " " } });
    fireEvent.click(screen.getByRole("button", { name: copy.submit }));
    await waitFor(() => expect(input.value).toBe(""));
    expect(fetch).toHaveBeenLastCalledWith("/api/plugins/install/github", expect.objectContaining({
      method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify({ url }),
    }));
  }
  expect(screen.getByRole("status").textContent).toContain("1.0.0 → 1.1.0");
});

it("blocks unsafe links and invalid or oversized packages before sending bytes", async () => {
  const fetch = vi.fn();
  vi.stubGlobal("fetch", fetch);
  const view = render(center());
  const input = screen.getByRole("textbox", { name: copy.github });
  for (const value of ["https://github.com.example.com/a/b", "https://user:password@github.com/a/b", "http://github.com/a/b", "https://github.com/a/b?token=test"]) {
    fireEvent.change(input, { target: { value } });
    fireEvent.click(screen.getByRole("button", { name: copy.submit }));
    expect(screen.getByRole("alert").textContent).toBe(copy.errors.invalid_url);
  }
  const picker = view.container.querySelector('input[type="file"]')!;
  for (const file of [{ name: "bad.exe", size: 20 }, { name: "empty.zip", size: 0 }, { name: "big.zip", size: 64 * 1024 * 1024 + 1 }]) {
    fireEvent.change(picker, { target: { files: [file] } });
    expect(screen.getByRole("alert").textContent).toBe(file.name === "big.zip" ? copy.errors.too_large : copy.errors.invalid_package);
  }
  expect(fetch).not.toHaveBeenCalled();
});

it("reports a safe localized error, preserves the address for keyboard retry and handles plain HTTP errors", async () => {
  const fetch = vi.fn()
    .mockResolvedValueOnce(Response.json({ code: "downgrade", error: "private detail" }, { status: 409 }))
    .mockResolvedValueOnce(new Response("too large", { status: 413 }))
    .mockResolvedValueOnce(Response.json({ ...receipt, action: "unchanged" }));
  vi.stubGlobal("fetch", fetch);
  const user = userEvent.setup();
  render(center());
  const input = screen.getByRole<HTMLInputElement>("textbox", { name: copy.github });
  await user.type(input, "owner/plugin{Enter}");
  expect((await screen.findByRole("alert")).textContent).toBe(copy.errors.downgrade);
  expect(input.value).toBe("owner/plugin");
  await user.type(input, "{Enter}");
  expect((await screen.findByRole("alert")).textContent).toBe(copy.errors.too_large);
  await user.type(input, "{Enter}");
  expect((await screen.findByRole("status")).textContent).toContain(copy.actions.unchanged);
  expect(screen.queryByRole("alert")).toBeNull();
});

it("only offers restoration for an override, with a separate confirmation", async () => {
  const fetch = vi.fn(async () => Response.json({ removed: true }));
  vi.stubGlobal("fetch", fetch);
  const changed = vi.fn(async () => {});
  const view = render(center());
  expect(screen.getByText(copy.builtin)).toBeTruthy();
  expect(screen.queryByRole("button", { name: t.pluginRemove })).toBeNull();
  expect(screen.queryByRole("button", { name: copy.restore })).toBeNull();
  view.rerender(center({ plugins: [replaced], onChanged: changed }));
  fireEvent.click(screen.getByRole("button", { name: copy.restore }));
  expect(screen.getByText(copy.restoreHint)).toBeTruthy();
  expect(fetch).not.toHaveBeenCalled();
  fireEvent.click(screen.getByRole("button", { name: copy.restoreConfirm }));
  await waitFor(() => expect(changed).toHaveBeenCalledOnce());
  expect(fetch).toHaveBeenCalledWith("/api/plugins/willdeep-demo", { method: "DELETE" });
});

it("hides installation and restoration off-host, and disables installs when the review list needs a refresh", () => {
  const view = render(center({ plugins: [replaced], installAvailable: false }));
  expect(screen.getByText(copy.localOnly)).toBeTruthy();
  expect(screen.queryByRole("button", { name: copy.restore })).toBeNull();
  expect(screen.queryByRole("button", { name: copy.zip })).toBeNull();
  expect(screen.queryByRole("textbox", { name: copy.github })).toBeNull();
  view.rerender(center({ reviewAvailable: false }));
  expect(screen.getByText(copy.listFailed)).toBeTruthy();
  expect(screen.getByRole<HTMLButtonElement>("button", { name: copy.zip }).disabled).toBe(true);
  expect(screen.getByRole("button", { name: t.pluginRefreshReview })).toBeTruthy();
});

it("shows a dedicated settings entry in the plugin list instead of expanding fields inline", () => {
  const configurable: PluginView = {
    ...builtin,
    id: "video-studio",
    name: "Video Studio",
    settings: [
      {
        id: "videoProvider",
        type: "enum",
        title: "视频服务商",
        description: "选择视频服务商",
        default_value: "tsingfly",
        options: ["青蜂 Hub", "自定义"],
        option_values: ["tsingfly", "custom"],
        configured: true,
        value: "tsingfly",
      },
      {
        id: "videoApiKey",
        type: "secret",
        title: "视频 API Key",
        description: null,
        default_value: null,
        options: [],
        configured: true,
        value: null,
      },
    ],
  };
  render(center({ plugins: [builtin, configurable] }));
  // List view should NOT expand individual setting fields inline.
  expect(screen.queryByLabelText("视频服务商")).toBeNull();
  expect(screen.queryByLabelText("视频 API Key")).toBeNull();
  // Only the plugin with settings shows the settings entry below its card.
  expect(screen.getByText(t.pluginSettingsEntry)).toBeTruthy();
  expect(screen.getByText(t.pluginSettingsCount.replace("{count}", "2"))).toBeTruthy();
  fireEvent.click(screen.getByRole("button", { name: t.pluginSettingsOpen }));
  // Clicking the entry opens that plugin's dedicated settings view.
  expect(screen.getByLabelText("视频服务商")).toBeTruthy();
  expect(screen.getByLabelText("视频 API Key")).toBeTruthy();
  expect(screen.getByRole("button", { name: `← ${t.pluginSettingsBack}` })).toBeTruthy();
  // Clicking back returns to the plugin list.
  fireEvent.click(screen.getByRole("button", { name: `← ${t.pluginSettingsBack}` }));
  expect(screen.queryByLabelText("视频服务商")).toBeNull();
  expect(screen.getByRole("button", { name: t.pluginSettingsOpen })).toBeTruthy();
});
