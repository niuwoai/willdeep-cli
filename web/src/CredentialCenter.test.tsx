// @vitest-environment jsdom
import { StrictMode } from "react";
import { act, cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { CredentialCenter, CredentialRequests } from "./CredentialCenter";

const target = { service: "Acme", origin: "https://api.example.org" };
const request = { ...target, id: "req-1", purpose: "Generate a preview" };
const secret = "private-API-KEY-&-?=123";
const getUrl = "/api/credentials?pending=1";
const api = "/api/credentials";
const success = () => new Response(null, { status: 204 });
const status = (pending = [request], persistent = true) => Response.json({ persistent, pending });
const list = (configured = false, persistent = true) =>
  Response.json({ persistent, services: [{ ...target, configured }], pending: [] });
const button = (name: string) => screen.getByRole("button", { name });
const click = (name: string) => fireEvent.click(button(name));
const keyField = () => screen.getByLabelText("API key") as HTMLInputElement;
const enterKey = () => fireEvent.change(keyField(), { target: { value: secret } });
const advance = (ms = 0) => act(async () => { await vi.advanceTimersByTimeAsync(ms); });
const respond = (handler: (url: string, init: RequestInit) => Promise<Response>) => {
  const mock = vi.fn(handler);
  vi.stubGlobal("fetch", mock);
  return mock;
};

beforeEach(() => {
  HTMLDialogElement.prototype.showModal = function () { this.open = true; };
  HTMLDialogElement.prototype.close = function () { this.open = false; };
});
afterEach(() => {
  cleanup();
  window.history.replaceState({}, "", "/");
  vi.useRealTimers();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

describe("credential management", () => {
  it("loads only on demand, never shows stored values and confirms each change for the selected origin", async () => {
    let configured = false;
    const writes: unknown[] = [];
    const mock = respond(async (url, init) => {
      if (!init.body) return list(configured);
      const body = JSON.parse(String(init.body));
      writes.push(body);
      configured = body.action === "save";
      return success();
    });
    render(<CredentialCenter language="en" />);
    expect(mock).not.toHaveBeenCalled();
    click("Service credentials");
    fireEvent.click(await screen.findByRole("button", { name: "Add" }));
    expect(screen.getByText(target.origin)).toBeTruthy();
    expect(screen.queryByRole("textbox")).toBeNull();
    expect(keyField().type).toBe("password");
    expect(keyField().autocomplete).toBe("off");
    expect(document.activeElement).toBe(keyField());
    enterKey();
    click("Save on this device");
    fireEvent.click(await screen.findByRole("button", { name: "Update" }));
    expect(keyField().value).toBe("");
    expect(writes).toEqual([{ action: "save", ...target, value: secret }]);
    fireEvent.change(keyField(), { target: { value: "replacement" } });
    click("Confirm update");
    fireEvent.click(await screen.findByRole("button", { name: "Delete" }));
    expect(screen.queryByLabelText("API key")).toBeNull();
    expect(writes.length).toBe(2);
    click("Cancel");
    click("Delete");
    click("Confirm deletion");
    await screen.findByText("Not configured");
    expect(writes.slice(1)).toEqual([
      { action: "save", ...target, value: "replacement" },
      { action: "delete", ...target },
    ]);
    expect(mock.mock.calls.every(([url]) => url === api)).toBe(true);
    fireEvent.keyDown(button("Close"), { key: "Escape" });
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it.each([false, true])("lists destinations without claiming a key status when storage is unavailable (configured=%s)", async configured => {
    respond(async () => list(configured, false));
    render(<CredentialCenter language="en" />);
    click("Service credentials");
    await screen.findByText(/Storage is unavailable/);
    expect(screen.getByText(target.service)).toBeTruthy();
    expect(screen.getByText(target.origin)).toBeTruthy();
    expect(screen.queryByText("Saved")).toBeNull();
    expect(screen.queryByText("Not configured")).toBeNull();
    expect(within(screen.getByRole("group")).queryByRole("button")).toBeNull();
  });

  it("shows only a localized local-device error for HTTP 403", async () => {
    respond(async () => new Response(secret, { status: 403 }));
    render(<CredentialCenter language="zh-CN" />);
    click("服务密钥");
    expect((await screen.findByRole("alert")).textContent).toBe("仅可在本机管理密钥。");
    expect(document.body.textContent).not.toContain(secret);
  });

  it("keeps metadata and keys out of error messages, clears the input and recovers without storing", async () => {
    let broken = true;
    respond(async (_url, init) => {
      if (init.body) return new Response(secret, { status: 500 });
      if (broken) throw new Error(secret);
      return list();
    });
    render(<CredentialCenter language="en" />);
    click("Service credentials");
    await screen.findByText("Could not load services.");
    broken = false;
    click("Retry");
    fireEvent.click(await screen.findByRole("button", { name: "Add" }));
    click("Save on this device");
    expect(screen.getByRole("alert").textContent).toBe("Enter a key.");
    enterKey();
    click("Save on this device");
    expect(keyField().value).toBe("");
    await screen.findByText("Action failed. Please try again.");
    expect(document.body.textContent).not.toContain(secret);
    expect(keyField().value).toBe("");
    click("Cancel");
    expect(screen.getByRole("button", { name: "Add" })).toBeTruthy();
  });
});

describe("private credential requests", () => {
  beforeEach(() => { vi.useFakeTimers(); });

  it("uses one pending poll, protects both requests and posts a masked value once without chat or storage", async () => {
    const mock = respond(async (_url, init) => init.body ? success() : status());
    const storage = vi.spyOn(Storage.prototype, "setItem");
    const keyboard = vi.fn();
    const paste = vi.fn();
    render(<StrictMode><div onKeyDown={keyboard} onPaste={paste}>
      <CredentialCenter language="en" /><CredentialRequests language="en" />
    </div></StrictMode>);
    await advance();
    expect(mock).toHaveBeenCalledTimes(1);
    expect(mock.mock.calls[0][0]).toBe(getUrl);
    const dialog = screen.getByRole("dialog", { name: "Authorize credential use" });
    expect(within(dialog).getByText(request.purpose)).toBeTruthy();
    expect(within(dialog).getByText(target.origin)).toBeTruthy();
    expect((screen.getByRole("checkbox") as HTMLInputElement).checked).toBe(false);
    const field = keyField();
    fireEvent.keyDown(field, { key: "k", ctrlKey: true });
    fireEvent.paste(field, { clipboardData: { getData: () => secret } });
    expect(keyboard).not.toHaveBeenCalled();
    expect(paste).not.toHaveBeenCalled();
    enterKey();
    await advance(2000);
    expect(field).toBe(keyField());
    expect(field.value).toBe(secret);
    expect(document.body.innerHTML).not.toContain(secret);
    click("Use once");
    expect(field.value).toBe("");
    await advance(4000);
    expect(screen.queryByRole("dialog")).toBeNull();
    const posts = mock.mock.calls.filter(([, init]) => init.method === "POST");
    expect(posts).toHaveLength(1);
    const [url, options] = posts[0];
    expect(url).toBe(api);
    expect(new Headers(options.headers).get("content-type")).toBe("application/json");
    expect(JSON.parse(String(options.body))).toEqual({ action: "provide", id: request.id, value: secret, remember: false });
    for (const [path, init] of mock.mock.calls) {
      expect(path).not.toContain(secret);
      expect(init).toMatchObject({ mode: "same-origin", credentials: "same-origin", redirect: "error", cache: "no-store", referrerPolicy: "no-referrer" });
      expect(new Headers(init.headers).get("X-WillDeep-Credentials")).toBe("1");
    }
    expect(storage).not.toHaveBeenCalled();
  });

  it("requires explicit opt-in to remember, and never carries input or consent to the next request", async () => {
    const next = { ...request, id: "req-2", service: "Other" };
    const mock = respond(async (_url, init) => init.body ? success() : status([request, next]));
    render(<CredentialRequests language="en" />);
    await advance();
    enterKey();
    fireEvent.click(screen.getByRole("checkbox"));
    click("Save and use");
    await advance();
    await advance(2000);
    expect(screen.getByText("Other")).toBeTruthy();
    expect(keyField().value).toBe("");
    expect((screen.getByRole("checkbox") as HTMLInputElement).checked).toBe(false);
    enterKey();
    fireEvent.keyDown(keyField(), { key: "Escape" });
    await advance();
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(mock.mock.calls.filter(([, init]) => init.body).map(([, init]) => JSON.parse(String(init.body)))).toEqual([
      { action: "provide", id: request.id, value: secret, remember: true },
      { action: "cancel", id: next.id },
    ]);
  });

  it.each([[true, false], [false, true]])("permits only one use when persistent=%s and can_remember=%s", async (persistent, canRemember) => {
    const mock = respond(async (_url, init) => init.body ? success() : Response.json({
      persistent, pending: [{ ...request, can_remember: canRemember }],
    }));
    render(<CredentialRequests language="en" />);
    await advance();
    expect(screen.getByText(/Storage is unavailable/)).toBeTruthy();
    expect(screen.queryByRole("checkbox")).toBeNull();
    enterKey();
    click("Use once");
    await advance();
    expect(JSON.parse(String(mock.mock.calls[1][1].body))).toEqual({
      action: "provide", id: request.id, value: secret, remember: false,
    });
  });

  it("revokes prior consent if the pending request becomes single-use", async () => {
    let canRemember = true;
    const mock = respond(async (_url, init) => init.body ? success() : Response.json({
      persistent: true, pending: [{ ...request, can_remember: canRemember }],
    }));
    render(<CredentialRequests language="en" />);
    await advance();
    fireEvent.click(screen.getByRole("checkbox"));
    enterKey();
    canRemember = false;
    await advance(2000);
    expect(screen.queryByRole("checkbox")).toBeNull();
    expect(keyField().value).toBe("");
    enterKey();
    click("Use once");
    await advance();
    expect(JSON.parse(String(mock.mock.calls[2][1].body)).remember).toBe(false);
  });

  it("does not submit an expired request, offers one-time use without persistent storage", async () => {
    let pending = [request];
    const mock = respond(async () => status(pending, false));
    render(<CredentialRequests language="ja" />);
    await advance();
    expect(button("今回のみ使用")).toBeTruthy();
    expect(screen.queryByRole("checkbox")).toBeNull();
    const input = screen.getByLabelText("API キー") as HTMLInputElement;
    fireEvent.change(input, { target: { value: secret } });
    pending = [];
    await advance(2000);
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(input.value).toBe("");
    expect(mock.mock.calls.every(([, init]) => !init.body)).toBe(true);
  });

  it("does not interrupt the manager and stops listening on unmount", async () => {
    const mock = respond(async url => url === api ? list() : status());
    const { unmount } = render(<><CredentialCenter language="en" /><CredentialRequests language="en" /></>);
    click("Service credentials");
    await advance();
    expect(screen.getAllByRole("dialog")).toHaveLength(1);
    expect(screen.getByRole("dialog", { name: "Service credentials" })).toBeTruthy();
    click("Close");
    await advance(2000);
    expect(screen.getByRole("dialog", { name: "Authorize credential use" })).toBeTruthy();
    const count = mock.mock.calls.length;
    unmount();
    await advance(10000);
    expect(mock).toHaveBeenCalledTimes(count);
  });

  it("clears on a failed cancellation, allows closing and does not repeat the prompt", async () => {
    const mock = respond(async (_url, init) => init.body ? new Response(secret, { status: 500 }) : status());
    render(<CredentialRequests language="en" />);
    await advance();
    const input = keyField();
    enterKey();
    click("Cancel");
    await advance();
    expect(input.value).toBe("");
    expect(screen.getByRole("alert").textContent).toContain("Cancellation could not be confirmed");
    expect(document.body.innerHTML).not.toContain(secret);
    click("Close");
    await advance(4000);
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(mock.mock.calls.filter(([, init]) => init.body).map(([, init]) => JSON.parse(String(init.body)))).toEqual([
      { action: "cancel", id: request.id },
    ]);
  });

  it("pauses while hidden and never overlaps a pending poll on resume", async () => {
    const visibility = vi.spyOn(document, "hidden", "get").mockReturnValue(true);
    let resolve!: (value: Response) => void;
    const mock = respond(() => new Promise<Response>(done => { resolve = done; }));
    render(<CredentialRequests language="en" />);
    await advance(10000);
    expect(mock).not.toHaveBeenCalled();
    visibility.mockReturnValue(false);
    fireEvent(document, new Event("visibilitychange"));
    await advance();
    fireEvent(document, new Event("visibilitychange"));
    await advance(5000);
    expect(mock).toHaveBeenCalledTimes(1);
    await act(async () => resolve(status()));
    expect(keyField()).toBeTruthy();
  });

  it.each(["/share/guest", "/share.html", "/plugin-host/example/page.html"])("never calls the API from %s", async path => {
    window.history.replaceState({}, "", path);
    const mock = respond(async () => status());
    render(<><CredentialCenter language="en" /><CredentialRequests language="en" /></>);
    await advance(5000);
    expect(mock).not.toHaveBeenCalled();
    expect(screen.queryByRole("button")).toBeNull();
  });
});

it("confirms an inline key migration without fetching or resending the key", async () => {
  const writes: unknown[] = [];
  respond(async (_url, init) => {
    if (!init.body) return Response.json({ persistent: true, services: [{ ...target, configured: writes.length > 0, inline: !writes.length }] });
    writes.push(JSON.parse(String(init.body)));
    return success();
  });
  render(<CredentialCenter language="en" />);
  click("Service credentials");
  fireEvent.click(await screen.findByRole("button", { name: "Move to local vault" }));
  expect(screen.queryByLabelText("API key")).toBeNull();
  expect(writes).toEqual([]);
  click("Move to local vault");
  await screen.findByText("Saved");
  expect(writes).toEqual([{ action: "migrate", ...target }]);
});
