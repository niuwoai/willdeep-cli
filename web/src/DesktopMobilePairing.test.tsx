// @vitest-environment jsdom
import { afterEach, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { ChakraProvider, defaultSystem } from "@chakra-ui/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { DesktopMobilePairing } from "./DesktopMobilePairing";

afterEach(() => { cleanup(); vi.unstubAllGlobals(); });

it("shows an unknown state when the runtime is disconnected", async () => {
  HTMLElement.prototype.scrollIntoView = vi.fn();
  vi.stubGlobal("ResizeObserver", class { observe() {} unobserve() {} disconnect() {} });
  vi.stubGlobal("fetch", vi.fn(async () => Response.json(null)));
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  render(<ChakraProvider value={defaultSystem}><QueryClientProvider client={client}><DesktopMobilePairing language="zh-CN" /></QueryClientProvider></ChakraProvider>);
  fireEvent.click(screen.getByRole("button", { name: "绑定手机" }));
  expect(await screen.findByText("Runtime 未连接，当前状态未知")).toBeTruthy();
  expect(screen.queryByText("尚未开启手机连接")).toBeNull();
});

it("shows the pairing code only after a deliberate click and clears it on close", async () => {
  HTMLElement.prototype.scrollIntoView = vi.fn();
  vi.stubGlobal("ResizeObserver", class { observe() {} unobserve() {} disconnect() {} });
  const calls: string[] = [];
  vi.stubGlobal("fetch", vi.fn(async (path: string, init?: RequestInit) => {
    calls.push(`${init?.method}:${path}`);
    if (path.endsWith("/enable")) return Response.json({ status: { enabled: true, connected: false, phone_active: false }, width: 2, modules: [true, false, false, true] });
    return Response.json({ enabled: false, connected: false, phone_active: false });
  }));
  const client = new QueryClient({ defaultOptions: { queries: { retry: false }, mutations: { retry: false } } });
  render(<ChakraProvider value={defaultSystem}><QueryClientProvider client={client}><DesktopMobilePairing language="zh-CN" /></QueryClientProvider></ChakraProvider>);
  expect(calls).toEqual([]);
  fireEvent.click(screen.getByRole("button", { name: "绑定手机" }));
  await screen.findByText("尚未开启手机连接");
  expect(screen.queryByRole("img", { name: "绑定 WillDeep Mobile" })).toBeNull();
  fireEvent.click(screen.getByRole("button", { name: "生成配对码" }));
  const qr = await screen.findByRole("img", { name: "绑定 WillDeep Mobile" });
  expect(qr.querySelectorAll("span")).toHaveLength(4);
  expect(calls).toContain("POST:/api/desktop/mobile/enable");
  fireEvent.keyDown(document, { key: "Escape" });
  await waitFor(() => expect(screen.queryByRole("img", { name: "绑定 WillDeep Mobile" })).toBeNull());
});

it("closes the dialog from its close icon and drops the pairing code", async () => {
  HTMLElement.prototype.scrollIntoView = vi.fn();
  vi.stubGlobal("ResizeObserver", class { observe() {} unobserve() {} disconnect() {} });
  vi.stubGlobal("fetch", vi.fn(async (path: string, init?: RequestInit) => {
    if (path.endsWith("/enable")) return Response.json({ status: { enabled: true, connected: false, phone_active: false }, width: 2, modules: [true, false, false, true] });
    if (path.endsWith("/disable")) return new Response(null, { status: 204 });
    return Response.json({ enabled: false, connected: false, phone_active: false });
  }));
  const client = new QueryClient({ defaultOptions: { queries: { retry: false }, mutations: { retry: false } } });
  render(<ChakraProvider value={defaultSystem}><QueryClientProvider client={client}><DesktopMobilePairing language="zh-CN" /></QueryClientProvider></ChakraProvider>);
  fireEvent.click(screen.getByRole("button", { name: "绑定手机" }));
  await screen.findByText("尚未开启手机连接");
  fireEvent.click(screen.getByRole("button", { name: "生成配对码" }));
  await screen.findByRole("img", { name: "绑定 WillDeep Mobile" });
  fireEvent.click(screen.getByRole("button", { name: "关闭" }));
  await waitFor(() => expect(screen.queryByText("绑定 WillDeep Mobile")).toBeNull());
});

it("disables a mobile connection and removes the pairing code", async () => {
  HTMLElement.prototype.scrollIntoView = vi.fn();
  vi.stubGlobal("ResizeObserver", class { observe() {} unobserve() {} disconnect() {} });
  let enabled = false;
  const calls: string[] = [];
  vi.stubGlobal("fetch", vi.fn(async (path: string, init?: RequestInit) => {
    calls.push(`${init?.method}:${path}`);
    if (path.endsWith("/enable")) {
      enabled = true;
      return Response.json({ status: { enabled, connected: false, phone_active: false }, width: 2, modules: [true, false, false, true] });
    }
    if (path.endsWith("/disable")) {
      enabled = false;
      return new Response(null, { status: 204 });
    }
    return Response.json({ enabled, connected: false, phone_active: false });
  }));
  const client = new QueryClient({ defaultOptions: { queries: { retry: false }, mutations: { retry: false } } });
  render(<ChakraProvider value={defaultSystem}><QueryClientProvider client={client}><DesktopMobilePairing language="zh-CN" /></QueryClientProvider></ChakraProvider>);
  fireEvent.click(screen.getByRole("button", { name: "绑定手机" }));
  await screen.findByText("尚未开启手机连接");
  fireEvent.click(screen.getByRole("button", { name: "生成配对码" }));
  await screen.findByRole("img", { name: "绑定 WillDeep Mobile" });
  fireEvent.click(await screen.findByRole("button", { name: "关闭手机连接" }));
  await waitFor(() => expect(screen.queryByRole("img", { name: "绑定 WillDeep Mobile" })).toBeNull());
  await screen.findByText("尚未开启手机连接");
  expect(calls).toContain("POST:/api/desktop/mobile/disable");
});
