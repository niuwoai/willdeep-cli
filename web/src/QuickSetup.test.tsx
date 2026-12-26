// @vitest-environment jsdom
import { afterEach, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { mapProviderSaveError, saveCloud } from "./setupApi";
import { QuickSetup } from "./QuickSetup";
import { messages } from "./i18n";
import { setupText } from "./setupMessages";

const t = messages["zh-CN"];
const copy = setupText("zh-CN");
it("does not echo raw provider errors or accept malformed success responses", async () => {
  const error = mapProviderSaveError(400, { error: "untrusted", field: "api_key" }, copy, "");
  expect(error).toMatchObject({ field: "api_key", message: copy.failed });
  vi.stubGlobal("fetch", vi.fn().mockResolvedValue(new Response("invalid", { status: 200 })));
  await expect(saveCloud("{}", copy, "")).rejects.toThrow(copy.failed);
});

const snapshot = { providers: [], default_provider: null, revision: "v1", config_path: "" };
const catalog = { name: "magpie", models: ["demo/chat"], base: "http://127.0.0.1:9000/v1" };
const field = (label: string) => screen.getByLabelText(label);
const fill = (label: string, value: string) => fireEvent.change(field(label), { target: { value } });
const submit = () => fireEvent.click(screen.getByRole("button", { name: t.setupDone }));
function mount() {
  const request = vi.fn();
  vi.stubGlobal("fetch", request);
  const done = vi.fn();
  render(<QuickSetup snapshot={snapshot} language="zh-CN" messages={t} onDone={done} onReload={vi.fn()} />);
  return { request, done };
}
afterEach(() => { cleanup(); vi.unstubAllGlobals(); });

it("同时标明错误，聚焦首个无效字段且不发请求", async () => {
  const { request } = mount();
  fill(t.configApiBase, "https://example.invalid/v3/?query=x");
  fill(t.configApiKey, "Bearer placeholder");
  submit();
  expect(screen.getAllByRole("alert")).toHaveLength(3);
  await waitFor(() => expect(document.activeElement).toBe(field(t.configModel)));
  expect(request).not.toHaveBeenCalled();
});

it("切换服务重置地址和密钥，保留自定义版本路径，写入后复核状态", async () => {
  const { request, done } = mount();
  fill(t.configApiKey, "fixture");
  fireEvent.change(screen.getByRole("combobox"), { target: { value: "anthropic" } });
  expect(field(t.configApiBase)).toHaveProperty("value", "https://api.anthropic.com");
  expect(field(t.configApiKey)).toHaveProperty("value", "");
  fireEvent.change(screen.getByRole("combobox"), { target: { value: "openai-compatible" } });
  expect(field(t.configApiBase)).toHaveProperty("value", "https://api.openai.com/v1");
  fill(t.configApiBase, "https://example.invalid/v3/");
  fill(t.configModel, " sample ");
  fill(t.configApiKey, "fixture");
  request.mockResolvedValueOnce(Response.json(snapshot)).mockResolvedValueOnce(Response.json({ ready: false }));
  submit();
  expect(await screen.findByText(copy.notReady)).toBeTruthy();
  expect(JSON.parse(request.mock.calls[0][1].body)).toMatchObject({ api_base: "https://example.invalid/v3/", model: "sample" });
  expect(field(t.configApiKey)).toHaveProperty("value", "");
  expect(done).not.toHaveBeenCalled();
});

it("网关离线可重试，选定模型后只提交本地参数", async () => {
  const { request, done } = mount();
  request.mockResolvedValueOnce(new Response(null, { status: 404 }))
    .mockResolvedValueOnce(Response.json(catalog)).mockResolvedValueOnce(new Response(null, { status: 204 }))
    .mockResolvedValueOnce(Response.json({ ready: true }));
  fill(t.configApiKey, "fixture");
  fireEvent.click(screen.getByText("Magpie"));
  expect(await screen.findByText(copy.offline)).toBeTruthy();
  fireEvent.click(screen.getByText(copy.refresh));
  await screen.findByText("demo/chat");
  submit();
  expect(request).toHaveBeenCalledTimes(2);
  fireEvent.change(screen.getByRole("combobox"), { target: { value: "demo/chat" } });
  submit();
  await waitFor(() => expect(done).toHaveBeenCalledTimes(1));
  expect(request.mock.calls[2][0]).toBe("/api/setup/local/magpie");
  expect(JSON.parse(request.mock.calls[2][1].body)).toEqual({ base: catalog.base, model: "demo/chat", revision: snapshot.revision });
});

it.each(["magpie", "ollama"])("验证 %s 网关访问密钥后才允许选择模型和保存", async name => {
  const { request, done } = mount();
  request.mockResolvedValueOnce(Response.json({ ...catalog, name, models: [], requires_key: true }))
    .mockResolvedValueOnce(new Response(null, { status: 401 }))
    .mockResolvedValueOnce(Response.json({ ...catalog, name }))
    .mockResolvedValueOnce(new Response(null, { status: 204 }))
    .mockResolvedValueOnce(Response.json({ ready: true }));
  fireEvent.click(screen.getByText(name === "magpie" ? "Magpie" : "Ollama"));
  const check = await screen.findByRole("button", { name: copy.verify });
  fireEvent.click(check);
  expect(request).toHaveBeenCalledTimes(1);
  fill(copy.gatewayKey, "Bearer fixture");
  fireEvent.click(check);
  expect(screen.getByText(copy.invalidKey)).toBeTruthy();
  expect(request).toHaveBeenCalledTimes(1);
  fill(copy.gatewayKey, "wrong");
  fireEvent.click(check);
  expect(await screen.findByText(copy.rejected)).toBeTruthy();
  expect(screen.queryByRole("combobox")).toBeNull();
  fill(copy.gatewayKey, "fixture");
  fireEvent.click(check);
  fireEvent.change(await screen.findByRole("combobox"), { target: { value: "demo/chat" } });
  expect(request.mock.calls[2][1].method).toBe("POST");
  expect(JSON.parse(request.mock.calls[2][1].body)).toEqual({ base: catalog.base, api_key: "fixture" });
  submit();
  await waitFor(() => expect(done).toHaveBeenCalledOnce());
  expect(request.mock.calls[3][1].method).toBe("PUT");
  expect(JSON.parse(request.mock.calls[3][1].body).api_key).toBe("fixture");
  expect(field(copy.gatewayKey)).toHaveProperty("value", "");
});

it("公开模型列表也可补填密钥，更换网关时不带入其他服务的凭据", async () => {
  const { request } = mount();
  request.mockResolvedValueOnce(Response.json(catalog))
    .mockResolvedValueOnce(Response.json({ ...catalog, name: "ollama" }));
  fireEvent.click(screen.getByText("Magpie"));
  fireEvent.change(await screen.findByRole("combobox"), { target: { value: "demo/chat" } });
  fill(copy.gatewayKey, "fixture");
  expect(screen.queryByRole("combobox")).toBeNull();
  fireEvent.click(screen.getByText("Ollama"));
  await screen.findByText("demo/chat");
  expect(field(copy.gatewayKey)).toHaveProperty("value", "");
  expect(request.mock.calls[1][1].body).toBeUndefined();
});

it("配置冲突时保留提示，不进入聊天", async () => {
  const { request, done } = mount();
  request.mockResolvedValueOnce(Response.json(catalog)).mockResolvedValueOnce(new Response(null, { status: 409 }));
  fireEvent.click(screen.getByText("Magpie"));
  fireEvent.change(await screen.findByRole("combobox"), { target: { value: "demo/chat" } });
  submit();
  expect(await screen.findByText(t.configStale)).toBeTruthy();
  expect(done).not.toHaveBeenCalled();
});

it("服务端返回字段级错误时高亮并聚焦对应输入框，不吞成底部笼统提示", async () => {
  const { request, done } = mount();
  fill(t.configApiBase, "https://ark.cn-beijing.volces.com/api/v3/");
  fill(t.configModel, "doubao-pro");
  fill(t.configApiKey, "fixture-secret");
  request.mockResolvedValueOnce(
    Response.json({ error: "API key invalid", field: "api_key", code: "invalid_api_key" }, { status: 400 }),
  );
  submit();
  expect(await screen.findByText(copy.invalidKey)).toBeTruthy();
  expect(field(t.configApiKey).getAttribute("aria-invalid")).toBe("true");
  await waitFor(() => expect(document.activeElement).toBe(field(t.configApiKey)));
  expect(screen.queryByText(copy.failed)).toBeNull();
  expect(done).not.toHaveBeenCalled();
});

it("服务端返回高级字段 id 错误时自动展开更多设置并聚焦到配置名", async () => {
  const { request } = mount();
  fill(t.configApiBase, "https://open.bigmodel.cn/api/paas/v4");
  fill(t.configModel, "glm-4.5");
  fill(t.configApiKey, "fixture-secret");
  request.mockResolvedValueOnce(
    Response.json({ error: "reserved id", field: "id", code: "reserved_id" }, { status: 400 }),
  );
  submit();
  expect(await screen.findByText(copy.reserved)).toBeTruthy();
  const idInput = field(t.configProviderId);
  expect(idInput.getAttribute("aria-invalid")).toBe("true");
  await waitFor(() => expect(document.activeElement).toBe(idInput));
});
