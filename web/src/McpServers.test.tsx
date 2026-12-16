// @vitest-environment jsdom
import { afterEach, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { McpServers } from "./McpServers";
import { draftToRequest, emptyDraft } from "./mcpServerDraft";
import { messages } from "./i18n";

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

const text = messages["zh-CN"];

function renderPage() {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false }, mutations: { retry: false } } });
  return render(<QueryClientProvider client={client}><McpServers messages={text} /></QueryClientProvider>);
}

it("列出服务时不出现 token 明文，并说明环境变量的时机", async () => {
  vi.stubGlobal("fetch", vi.fn(async () => new Response(JSON.stringify({
    servers: [{
      name: "docs", transport: "http", command: null, args: [], env: [], url: "https://docs.example.com/mcp",
      headers: [], auth: "token", token_set: true, bearer_token_env: null, oauth_client_id: null,
      startup_timeout_seconds: 30, enabled: true,
    }],
    skipped: [],
  }), { status: 200 })));
  renderPage();
  expect(await screen.findByText("docs")).toBeTruthy();
  expect(screen.getByText(text.mcpServersEnvNote)).toBeTruthy();
  expect(document.body.textContent).not.toContain("super-secret");
});

it("添加时只按所选传输和认证提交字段，并立即触发刷新", async () => {
  let servers: Record<string, unknown>[] = [];
  const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = String(input);
    if (url === "/api/desktop/mcp" && init?.method === "POST") {
      servers = [{
        name: "docs", transport: "http", command: null, args: [], env: [], url: "https://docs.example.com/mcp",
        headers: [], auth: "token", token_set: true, bearer_token_env: null, oauth_client_id: null,
        startup_timeout_seconds: 30, enabled: true,
      }];
      return new Response(JSON.stringify(servers[0]), { status: 200 });
    }
    if (url === "/api/desktop/mcp/docs/refresh" && init?.method === "POST") {
      return new Response(JSON.stringify({ name: "docs", ok: true, tool_count: 3, tools: ["mcp__docs__search"], message: null }), { status: 200 });
    }
    return new Response(JSON.stringify({ servers, skipped: [] }), { status: 200 });
  });
  vi.stubGlobal("fetch", fetchMock);
  renderPage();
  fireEvent.click(await screen.findByRole("button", { name: text.mcpServersAdd }));
  fireEvent.change(screen.getByLabelText(text.mcpServersName), { target: { value: "docs" } });
  fireEvent.click(screen.getByLabelText(text.mcpServersHttp));
  fireEvent.change(screen.getByLabelText(text.mcpServersUrl), { target: { value: "https://docs.example.com/mcp" } });
  fireEvent.click(screen.getByLabelText(text.mcpServersAuthToken));
  fireEvent.change(screen.getByLabelText(text.mcpServersToken), { target: { value: "super-secret-value" } });
  fireEvent.click(screen.getByRole("button", { name: text.mcpServersSave }));
  await screen.findByRole("button", { name: text.mcpServersAdd });
  const posted = fetchMock.mock.calls.find((call) => String(call[0]) === "/api/desktop/mcp" && call[1]?.method === "POST");
  expect(posted).toBeTruthy();
  const body = JSON.parse(String(posted?.[1]?.body)) as Record<string, unknown>;
  expect(body).toEqual({ name: "docs", url: "https://docs.example.com/mcp", headers: {}, token: "super-secret-value" });
  expect(body).not.toHaveProperty("command");
  expect(body).not.toHaveProperty("bearer_token_env");
  expect(await screen.findByText(text.mcpServersRefreshedTools.replace("{count}", "3"))).toBeTruthy();
});

it("编辑已有服务时可保留已存 token 并立即刷新", async () => {
  const initial = {
    name: "docs", transport: "http" as const, command: null, args: [], env: [], url: "https://docs.example.com/mcp",
    headers: ["X-Region"], auth: "token" as const, token_set: true, bearer_token_env: null, oauth_client_id: null,
    startup_timeout_seconds: 30, enabled: true,
  };
  let current = initial;
  const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = String(input);
    if (url === "/api/desktop/mcp/docs" && init?.method === "PUT") {
      current = { ...current, url: "https://docs.example.com/v2/mcp" };
      return new Response(JSON.stringify(current), { status: 200 });
    }
    if (url === "/api/desktop/mcp/docs/refresh" && init?.method === "POST") {
      return new Response(JSON.stringify({ name: "docs", ok: true, tool_count: 5, tools: [], message: null }), { status: 200 });
    }
    return new Response(JSON.stringify({ servers: [current], skipped: [] }), { status: 200 });
  });
  vi.stubGlobal("fetch", fetchMock);
  renderPage();
  fireEvent.click(await screen.findByRole("button", { name: text.mcpServersEdit }));
  fireEvent.change(screen.getByLabelText(text.mcpServersUrl), { target: { value: "https://docs.example.com/v2/mcp" } });
  fireEvent.click(screen.getByRole("button", { name: text.mcpServersSave }));
  expect(await screen.findByText(text.mcpServersRefreshedTools.replace("{count}", "5"))).toBeTruthy();
  const putCall = fetchMock.mock.calls.find((call) => String(call[0]) === "/api/desktop/mcp/docs" && call[1]?.method === "PUT");
  expect(putCall).toBeTruthy();
  const body = JSON.parse(String(putCall?.[1]?.body)) as Record<string, unknown>;
  expect(body).toEqual({
    url: "https://docs.example.com/v2/mcp",
    headers: {},
    enabled: true,
    preserve_headers: true,
    preserve_token: true,
  });
});

it("本地命令的参数和变量按行拆开", () => {
  const body = draftToRequest({
    ...emptyDraft(),
    name: "local", transport: "stdio", command: "serve", args: "--port 9", env: "TOKEN=secret\nPLAIN=1",
  });
  expect(body).toMatchObject({ command: "serve", args: ["--port", "9"], env: { TOKEN: "secret", PLAIN: "1" } });
  expect(body).not.toHaveProperty("url");
  expect(body).not.toHaveProperty("token");
});

it("OAuth 认证即使留空动态注册参数也会携带 oauth 开关", () => {
  const body = draftToRequest({
    ...emptyDraft(),
    name: "bytebase", transport: "http", url: "http://127.0.0.1:18082/mcp", auth: "oauth",
  });
  expect(body).toEqual({
    name: "bytebase",
    url: "http://127.0.0.1:18082/mcp",
    headers: {},
    oauth: true,
    oauth_client_id: null,
    oauth_client_secret_env: null,
    oauth_scopes: [],
  });
});
