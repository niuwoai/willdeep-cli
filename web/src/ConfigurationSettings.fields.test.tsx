// @vitest-environment jsdom
import { afterEach, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { ChakraProvider, defaultSystem } from "@chakra-ui/react";
import { ConfigurationSettings } from "./ConfigurationSettings";
import { messages } from "./i18n";
import { setupText } from "./setupMessages";

const t = messages["zh-CN"];
const copy = setupText("zh-CN");

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

function mountFull(putResponse?: () => Response) {
  const snapshot = {
    revision: "rev-1",
    default_provider: null,
    config_path: "/fixture/config.toml",
    persistent_credentials: true,
    providers: [],
  };
  const calls: Array<{ url: string; init?: RequestInit }> = [];
  vi.stubGlobal(
    "fetch",
    vi.fn(async (url: string, init?: RequestInit) => {
      calls.push({ url, init });
      if (init?.method === "PUT") {
        return putResponse
          ? putResponse()
          : Response.json({
              ...snapshot,
              revision: "rev-2",
              default_provider: "default",
              providers: [
                {
                  id: "default",
                  provider: "openai-compatible",
                  api: "chat-completions",
                  api_base: "https://ark.cn-beijing.volces.com/api/v3/",
                  model: "doubao-pro",
                  api_key_configured: true,
                },
              ],
            });
      }
      return Response.json(snapshot);
    }),
  );
  render(
    <ChakraProvider value={defaultSystem}>
      <ConfigurationSettings messages={t} language="zh-CN" compact={false} reasoningOnly={false} />
    </ChakraProvider>,
  );
  return calls;
}

it("非 compact 模式本地校验逐字段报错并聚焦首个出错输入框", async () => {
  const calls = mountFull();
  await screen.findByText(t.configNoProviders);
  fireEvent.change(screen.getByLabelText(t.configApiBase), { target: { value: "http://example.invalid/v3" } });
  fireEvent.change(screen.getByLabelText(t.configApiKey), { target: { value: "Bearer canary-secret" } });
  fireEvent.click(screen.getByRole("button", { name: t.configSave }));
  expect(await screen.findByText(copy.base)).toBeTruthy();
  expect(screen.getByText(copy.invalidKey)).toBeTruthy();
  expect(screen.getByText(copy.model)).toBeTruthy();
  expect(screen.getByLabelText(t.configApiBase).getAttribute("aria-invalid")).toBe("true");
  expect(screen.getByLabelText(t.configApiKey).getAttribute("aria-invalid")).toBe("true");
  expect(screen.getByLabelText(t.configModel).getAttribute("aria-invalid")).toBe("true");
  await waitFor(() => expect(document.activeElement).toBe(screen.getByLabelText(t.configApiBase)));
  expect(calls.filter(c => c.init?.method === "PUT")).toHaveLength(0);
});

it("非 compact 模式展示服务端字段级错误并聚焦对应输入框", async () => {
  mountFull(() =>
    Response.json(
      { error: "Saving an API key requires HTTPS", field: "api_base", code: "https_required" },
      { status: 400 },
    ),
  );
  await screen.findByText(t.configNoProviders);
  fireEvent.change(screen.getByLabelText(t.configApiBase), { target: { value: "https://ark.cn-beijing.volces.com/api/v3/" } });
  fireEvent.change(screen.getByLabelText(t.configApiKey), { target: { value: "fixture-secret-key" } });
  fireEvent.change(screen.getByLabelText(t.configModel), { target: { value: "doubao-pro" } });
  fireEvent.click(screen.getByRole("button", { name: t.configSave }));
  expect(await screen.findByText(copy.base)).toBeTruthy();
  const apiBase = screen.getByLabelText(t.configApiBase);
  expect(apiBase.getAttribute("aria-invalid")).toBe("true");
  await waitFor(() => expect(document.activeElement).toBe(apiBase));
});
