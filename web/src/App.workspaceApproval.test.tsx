// @vitest-environment jsdom
import { ChakraProvider, defaultSystem } from "@chakra-ui/react";
import { focusManager, QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, cleanup, configure, fireEvent, getConfig, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import type { ConversationItem } from "./ConversationCard";
import type { ChildProposal } from "./childSessionsApi";
import { childProposalsKey } from "./childProposalQueries";
import { afterAll, afterEach, beforeAll, beforeEach, expect, it, vi } from "vitest";
import { App } from "./App";
import * as runCards from "./RunCard";
import * as streamingMarkdown from "./StreamingMarkdown";
import * as userMessages from "./UserMessage";
import { messages } from "./i18n";
import type { WorkspaceAccess } from "./accessModes";
import type { WorkspaceSummary } from "./workspaceApprovalApi";
import type { RuntimeActivity, RuntimeGate } from "./RuntimeSidebar";
import { queueText } from "./queueMessages";
import { newSchedule } from "./scheduleTypes";
import { appendSelectionQuote } from "./useChatSelection";
import type { Reference } from "./useComposerReferences";
import type { PluginView } from "./plugins";

// Restoring a session spans workspace authorization, history and conversation requests.
const previousTimeout = getConfig().asyncUtilTimeout;
beforeAll(() => configure({ asyncUtilTimeout: 5000 }));
afterAll(() => configure({ asyncUtilTimeout: previousTimeout }));

it("can postpone and resume first setup without loading the composer", async () => {
  const { requests } = mount({ setupResponse: Promise.resolve(Response.json({ ready: false })) });
  fireEvent.click(await screen.findByRole("button", { name: t.setupLater }));
  fireEvent.click(await screen.findByRole("button", { name: "继续设置模型" }));
  expect(await screen.findByRole("button", { name: t.setupDone })).toBeTruthy();
  expect(requests.some(url => url.startsWith("/api/composer?"))).toBe(false);
});
// 保留 App 的导航、目录引导、请求与会话状态，只省略无关的侧栏与设置面板。
const desktop = vi.hoisted(() => ({ enabled: false }));
vi.mock("./desktopHost", async (importOriginal) => ({
  ...await importOriginal<typeof import("./desktopHost")>(),
  get isDesktop() { return desktop.enabled; },
}));
vi.mock("./RuntimeSidebar", () => ({ RuntimeSidebar: () => null }));
vi.mock("./WorkflowSidebar", () => ({ WorkflowSidebar: () => null }));
vi.mock("./ChildSessions", () => ({ ChildSessions: () => null, ChildSessionOrigin: () => null }));
vi.mock("./RuntimeQueue", () => ({ RuntimeQueue: () => null, IndependentTasks: () => null }));
vi.mock("./ModelPicker", () => ({ ModelPicker: () => null }));
vi.mock("./SharePanel", () => ({ SharePanel: () => null }));
vi.mock("./QuickSettings", () => ({ QuickSettings: () => null }));
vi.mock("./SidebarSettings", () => ({ SidebarSettings: () => null }));
vi.mock("./PermissionsPanel", () => ({ PermissionsPanel: (props: { override: WorkspaceAccess | null; workspaceAccess: WorkspaceAccess; sessionId: string | null }) => <output data-testid="approval-state">{JSON.stringify(props)}</output> }));

const first: WorkspaceSummary = { id: "a", path: "/first", name: "First project", active: true, access: "smart", approval_mode_configured: true };
const other: WorkspaceSummary = { ...first, id: "b", path: "/other", name: "Other project", active: false, approval_mode_configured: false };
const restored = { id: "restored", title: "Remembered conversation", workspace: "/other", created_at: 1, updated_at: 1, pinned_at: null as number | null, archived: false, active: false, active_turn_id: null as string | null };
const t = messages["zh-CN"];
import { projectEditorMessages } from "./projectEditorMessages";
const editorT = projectEditorMessages["zh-CN"];

beforeEach(() => {
  localStorage.clear(); localStorage.setItem("willdeep.language", "zh-CN");
  window.history.replaceState(null, "", "/");
  HTMLElement.prototype.scrollIntoView = vi.fn();
  vi.stubGlobal("ResizeObserver", class { observe() {} unobserve() {} disconnect() {} });
});
afterEach(() => { cleanup(); desktop.enabled = false; vi.restoreAllMocks(); vi.unstubAllGlobals(); });

function mount(options: { setupResponse?: Promise<Response>; composerError?: string; scheduleHistory?: boolean; workspaces?: WorkspaceSummary[]; projects?: import("./projectApi").RuntimeProject[]; sessions?: (typeof restored & { parent_session_id?: string; project_workspace?: string })[]; history?: ConversationItem[]; restoredDetail?: Promise<Response>; goalStatement?: string; override?: WorkspaceAccess; saveFailure?: boolean; activity?: RuntimeActivity; queueFailures?: number; chatResponse?: Promise<Response> | ((signal: AbortSignal) => Response); sessionStream?: () => Response; forkFailures?: number; sessionActionFailure?: boolean; references?: Reference[]; referenceFailure?: string; plugins?: PluginView[]; proposals?: ChildProposal[]; canDelegate?: boolean } = {}) {
  let workspaces = options.workspaces ?? [first, other];
  let sessions = options.sessions ?? [];
  let proposals = options.proposals ?? [];
  let queueFailures = options.queueFailures ?? 0;
  let forkFailures = options.forkFailures ?? 0;
  let providerSaved = false;
  let fork: typeof restored | undefined;
  const posts: { url: string; body: Record<string, unknown> }[] = [];
  const deletes: { url: string; body: Record<string, unknown> }[] = [];
  const requests: string[] = [];
  vi.stubGlobal("fetch", vi.fn(async (url: string, init?: RequestInit) => {
    requests.push(url);
    if (init?.method === "DELETE") {
      const body = JSON.parse(String(init.body)) as Record<string, unknown>;
      deletes.push({ url, body });
      sessions = sessions.filter(({ id }) => url !== `/api/sessions/${id}`);
      return new Response(null, { status: 204 });
    }
    if (init?.method === "PUT" && /^\/api\/projects\/[^/]+$/.test(url)) {
      return Response.json({ project: null });
    }
    if (init?.method === "POST") {
      const body = JSON.parse(String(init.body ?? "{}")) as Record<string, unknown>;
      if (/^\/api\/plugins\/[^/]+\/host\/chatSend$/.test(url)) return Response.json({ text: body.text });
      const projectGroup = /^\/api\/sessions\/([^/]+)\/project-group$/.exec(url);
      if (projectGroup) {
        posts.push({ url, body });
        if (options.sessionActionFailure) return Response.json({ error: "session store unavailable" }, { status: 503 });
        sessions = sessions.map((item) => item.id === projectGroup[1] ? { ...item, project_workspace: body.workspace === item.workspace ? undefined : String(body.workspace) } : item);
        return new Response(null, { status: 204 });
      }
      const sessionAction = /^\/api\/sessions\/([^/]+)\/(rename|pin|unpin|archive|unarchive)$/.exec(url);
      if (sessionAction) {
        posts.push({ url, body });
        if (options.sessionActionFailure) return new Response("session store unavailable", { status: 503 });
        const [, id, action] = sessionAction;
        sessions = sessions.map((item) => {
          if (item.id !== id) return item;
          switch (action) {
            case "rename": return { ...item, title: String(body.title) };
            case "pin": return { ...item, pinned_at: 2 };
            case "unpin": return { ...item, pinned_at: null };
            default: return { ...item, archived: action === "archive" };
          }
        });
        return new Response(null, { status: 204 });
      }
      posts.push({ url, body });
      const dismissal = /^\/api\/sessions\/([^/]+)\/children\/proposals\/([^/]+)\/dismiss$/.exec(url);
      if (dismissal) {
        proposals = proposals.filter((proposal) => proposal.id !== dismissal[2]);
        return Response.json({ proposal_id: dismissal[2], status: "dismissed" });
      }
      if (url === "/api/projects") {
        // POST /api/projects = prepare a candidate folder (validates, no trust yet).
        const path = String(body.path);
        return Response.json({ candidate: { candidate_id: `candidate-${path}`, path, name: path.split("/").filter(Boolean).pop() ?? "folder", } });
      }
      if (url === "/api/workspaces") {
        workspaces = [...workspaces, other];
        return Response.json(other);
      }
      if (url === "/api/workspaces/approval-mode") {
        if (options.saveFailure) return Response.json({ error: "disk unavailable" }, { status: 500 });
        const updated = { ...workspaces.find((item) => item.path === body.path)!, access: body.approval_mode as WorkspaceAccess, approval_mode_configured: true };
        workspaces = workspaces.map((item) => item.path === updated.path ? updated : item);
        return Response.json(updated);
      }
      if (url === "/api/sessions/restored/fork") {
        if (forkFailures-- > 0) return Response.json({ error: "fork unavailable" }, { status: 503 });
        const targetWorkspace = typeof body.workspace === "string" && body.workspace ? body.workspace : restored.workspace;
        fork = { ...restored, id: "forked", workspace: targetWorkspace, title: typeof body.title === "string" ? body.title : `${restored.title} (fork)` };
        return Response.json({ id: fork.id }, { status: 201 });
      }
      if (url === "/api/sessions/restored/queue" && queueFailures-- > 0) return Response.json({ error: "queue unavailable" }, { status: 503 });
      if (url === "/api/chat/stream") {
        if (typeof options.chatResponse === "function" && init.signal) return options.chatResponse(init.signal);
        return options.chatResponse instanceof Promise ? options.chatResponse : Response.json({ error: "test ends at request" }, { status: 400 });
      }
      return Response.json({});
    }
    if (url === "/api/projects") return Response.json({ writable: true, projects: options.projects ?? workspaces.map((folder) => ({ id: folder.id, name: folder.name, revision: 0, folders: [folder] })) });
    if (url === "/api/identity") return Response.json({ id: "fixture", name: "测试实例", created_at: 1 });
    if (url === "/api/workspaces") return Response.json(workspaces);
    if (url === "/api/schedules") return Response.json({ tasks: options.scheduleHistory ? [{
      task: { ...newSchedule(first.path, "UTC"), id: "daily", name: "每日巡检", enabled: true, revision: 1 },
    }] : [], writable: true });
    if (url.startsWith("/api/schedules/daily/history")) {
      const run = { id: "run", scheduled_at: 1, started_at: 2, finished_at: 3, trigger: "manual", status: "completed", session_id: restored.id, snapshot: {} };
      return Response.json(url.endsWith("/run") ? run : { runs: [run], next_cursor: null });
    }
    if (url === "/api/schedules/deleted") return Response.json([]);
    if (url === "/api/schedules/timezones") return Response.json(["UTC"]);
    if (url.startsWith("/api/schedules/models?")) return Response.json({ models: [] });
    if (url === "/api/automations/overview") {
      return Response.json({
        projects: [{
          workspace: first.path,
          workspace_id: first.id,
          name: first.name,
          writable: first.access !== "read_only",
          view: { config: null, binding: null, items: [], runs: [], scan: null },
        }],
        global: { skills: ["magpie-style-dev-paradigm"] },
        available_skills: [],
        available_workspaces: [],
      });
    }
    if (url.startsWith("/api/automations?")) return Response.json({ config: null, binding: null, items: [], runs: [], scan: null });
    if (url === "/api/settings/model-routing") return Response.json({ providers: [] });
    if (url === "/api/sessions") return Response.json([...sessions, ...(fork ? [fork] : [])]);
    if (fork && url === `/api/sessions/${fork.id}`) return Response.json({ ...fork, messages: [] });
    if (/^\/api\/sessions\/[^/]+\/children\/proposals$/.test(url)) return Response.json({ proposals, can_delegate: options.canDelegate });
    if (/^\/api\/sessions\/[^/]+\/children\/tasks/.test(url)) return Response.json({ tasks: [], next_cursor: null });
    if (url === "/api/sessions/restored/export") {
      return options.sessionActionFailure
        ? Response.json({ error: "export unavailable" }, { status: 503 })
        : Response.json({ session: restored, messages: [] });
    }
    if (url === "/api/sessions/restored/rewind-points") {
      return Response.json([{ turn_id: "turn-1", step: 1, snippet: "First step", can_restore_workspace: false }]);
    }
    if (url.startsWith("/api/sessions/restored/stream?") && options.sessionStream) return options.sessionStream();
    if (url === "/api/sessions/restored") return options.restoredDetail ?? Response.json({ ...restored, ...sessions.find((item) => item.id === restored.id), messages: options.history ?? [], goal_statement: options.goalStatement, approval_mode: options.override ?? "strict", workspace_access: workspaces.find((item) => item.path === "/other")?.access ?? "smart" });
    const detail = sessions.find((item) => url === `/api/sessions/${item.id}`);
    if (detail) return Response.json({ ...detail, messages: [], workspace_access: "smart" });
    if (url === "/api/settings/providers") {
      const saved = init?.method === "PUT";
      if (saved) providerSaved = true;
      return Response.json({ revision: "test", default_provider: saved ? "default" : null,
        providers: saved ? [{ id: "default", model: "test-model" }] : [] });
    }
    if (url.startsWith("/api/composer?")) {
      if (options.composerError) return Response.json({ error: options.composerError }, { status: 500 });
      if (options.referenceFailure && new URL(url, location.origin).searchParams.get("reference_query") === options.referenceFailure) {
        return Response.json({ error: "unavailable" }, { status: 500 });
      }
      return Response.json({ commands: [], skills: [], references: options.references ?? [] });
    }
    if (url.startsWith("/api/runtime/activity?")) return Response.json(options.activity ?? { tools: [], artifacts: [], agents: [], tasks: [], gates: [], attention_count: 0 });
    if (url.startsWith("/api/runtime/events?")) return Response.json([]);
    if (url.startsWith("/api/plugins")) return Response.json({ plugins: options.plugins ?? [], failures: [] });
    if (url === "/api/setup") return providerSaved ? Response.json({ ready: true }) : options.setupResponse ?? Response.json({ ready: true });
    if (url === "/health") return Response.json({ version: "test" });
    return Response.json({}, { status: 404 });
  }));
  const client = new QueryClient({ defaultOptions: { queries: { retry: false, staleTime: Infinity }, mutations: { retry: false } } });
  const view = render(<QueryClientProvider client={client}><ChakraProvider value={defaultSystem}><App /></ChakraProvider></QueryClientProvider>);
  return { ...view, client, posts, deletes, requests, replaceSessions: (next: typeof sessions) => { sessions = next; } };
}

function state() { return JSON.parse(screen.getByTestId("approval-state").textContent ?? "{}") as { override: WorkspaceAccess | null; workspaceAccess: WorkspaceAccess; sessionId: string | null }; }
async function ready(path = "/first") { await waitFor(() => expect(document.querySelector(".project-head.current .project-toggle")?.getAttribute("title")).toBe(path)); }

function openSettings() {
  fireEvent.click(screen.getByRole("button", { name: t.configEntry }));
  return within(screen.getByRole("group", { name: t.configEntry }));
}

it("从设置直达自动化，菜单和页签切换共用一次草稿确认", async () => {
  const confirm = vi.spyOn(window, "confirm").mockReturnValue(false);
  const { requests, posts } = mount();
  await ready();
  fireEvent.click(openSettings().getByRole("button", { name: "GitHub 自动化" }));
  const remote = await screen.findByLabelText("Git 远端");
  expect(location.hash).toBe("#automations");
  expect(requests).not.toContain("/api/schedules");
  fireEvent.change(remote, { target: { value: "upstream" } });
  const menu = openSettings();
  expect(menu.getByRole("button", { name: "GitHub 自动化" }).getAttribute("aria-current")).toBe("page");
  fireEvent.click(menu.getByRole("button", { name: "GitHub 自动化" }));
  expect(confirm).not.toHaveBeenCalled();
  fireEvent.click(openSettings().getByRole("button", { name: "定时任务" }));
  expect(confirm).toHaveBeenCalledTimes(1);
  expect(screen.getByDisplayValue("upstream")).toBe(remote);
  expect(location.hash).toBe("#automations");
  confirm.mockReturnValue(true);
  fireEvent.click(screen.getByRole("button", { name: "定时任务" }));
  expect(confirm).toHaveBeenCalledTimes(2);
  expect(location.hash).toBe("#schedules");
  expect(screen.getByRole("heading", { name: "定时任务" })).toBeTruthy();
  fireEvent.click(screen.getByRole("button", { name: "GitHub 自动化" }));
  expect((await screen.findByLabelText("Git 远端") as HTMLInputElement).value).toBe("");
  expect(location.hash).toBe("#automations");
  expect(posts).toEqual([]);
});

it("定时任务草稿也受自动化入口保护，取消后不读取自动化配置", async () => {
  window.history.replaceState(null, "", "/#schedules");
  const { requests } = mount();
  const create = screen.getByRole("button", { name: "新建任务" });
  await waitFor(() => expect(create.matches(":disabled")).toBe(false));
  fireEvent.click(create);
  fireEvent.change(screen.getByLabelText("任务名称"), { target: { value: "未保存的计划" } });
  const confirm = vi.spyOn(window, "confirm").mockReturnValue(false);
  fireEvent.click(openSettings().getByRole("button", { name: "GitHub 自动化" }));
  expect(confirm).toHaveBeenCalledTimes(1);
  expect(screen.getByDisplayValue("未保存的计划")).toBeTruthy();
  expect(location.hash).toBe("#schedules");
  expect(requests.some(url => url.startsWith("/api/automations"))).toBe(false);
  confirm.mockReturnValue(true);
  fireEvent.click(screen.getByRole("button", { name: "GitHub 自动化" }));
  await screen.findByLabelText("Git 远端");
  expect(location.hash).toBe("#automations");
  expect(confirm).toHaveBeenCalledTimes(2);
});

it("从运行历史打开会话也要先确认放弃定时任务草稿", async () => {
  window.history.replaceState(null, "", "/#schedules");
  const { requests } = mount({ scheduleHistory: true, sessions: [restored] });
  fireEvent.click(await screen.findByRole("button", { name: /每日巡检/ }));
  fireEvent.change(screen.getByLabelText("任务名称"), { target: { value: "未保存的计划" } });
  fireEvent.click(screen.getByRole("button", { name: "运行历史" }));
  fireEvent.click(await screen.findByRole("button", { name: /手动触发/ }));
  const open = await screen.findByRole("button", { name: "打开运行会话" });
  const confirm = vi.spyOn(window, "confirm").mockReturnValue(false);
  fireEvent.click(open);
  expect(confirm).toHaveBeenCalledTimes(1);
  expect(location.hash).toBe("#schedules");
  expect(screen.getByDisplayValue("未保存的计划")).toBeTruthy();
  expect(requests).not.toContain("/api/sessions/restored");
  confirm.mockReturnValue(true);
  fireEvent.click(open);
  await waitFor(() => expect(requests).toContain("/api/sessions/restored"));
  expect(confirm).toHaveBeenCalledTimes(2);
  expect(location.hash).toBe("");
});

it("自动化深链接和浏览器前进后退保持页签、草稿与查询参数一致", async () => {
  window.history.replaceState(null, "", "/?view=local#automations");
  mount();
  await screen.findByLabelText("Git 远端");
  fireEvent.click(openSettings().getByRole("button", { name: "定时任务" }));
  fireEvent.click(screen.getByRole("button", { name: "GitHub 自动化" }));
  fireEvent.change(await screen.findByLabelText("Git 远端"), { target: { value: "draft" } });
  const confirm = vi.spyOn(window, "confirm").mockReturnValue(false);
  window.history.back();
  await waitFor(() => { expect(confirm).toHaveBeenCalledTimes(1); expect(location.hash).toBe("#automations"); });
  expect(screen.getByDisplayValue("draft")).toBeTruthy();
  confirm.mockReturnValue(true);
  window.history.back();
  await screen.findByRole("heading", { name: "定时任务" });
  expect(location.hash).toBe("#schedules");
  window.history.forward();
  await screen.findByLabelText("Git 远端");
  expect(location.hash).toBe("#automations");
  expect(location.search).toBe("?view=local");
  expect(confirm).toHaveBeenCalledTimes(2);
});

it("跨过两个相同的自动化地址后，取消前进仍回到原记录", async () => {
  window.history.replaceState(null, "", "/#automations");
  mount();
  await screen.findByLabelText("Git 远端");
  const firstEntry = history.state;
  fireEvent.click(screen.getByRole("button", { name: "定时任务" }));
  fireEvent.click(screen.getByRole("button", { name: "GitHub 自动化" }));
  await screen.findByLabelText("Git 远端");
  window.history.go(-2);
  await waitFor(() => expect(history.state).toEqual(firstEntry));
  fireEvent.change(screen.getByLabelText("Git 远端"), { target: { value: "draft" } });
  const confirm = vi.spyOn(window, "confirm").mockReturnValue(false);
  window.history.forward();
  await waitFor(() => { expect(confirm).toHaveBeenCalledTimes(1); expect(history.state).toEqual(firstEntry); });
  expect(screen.getByDisplayValue("draft")).toBeTruthy();
});

it("手动切换地址取消后，下一次后退不会停在重复的自动化记录", async () => {
  window.history.replaceState(null, "", "/#schedules");
  mount();
  fireEvent.click(screen.getByRole("button", { name: "GitHub 自动化" }));
  fireEvent.change(await screen.findByLabelText("Git 远端"), { target: { value: "draft" } });
  const confirm = vi.spyOn(window, "confirm").mockReturnValue(false);
  window.location.hash = "#configuration";
  await waitFor(() => { expect(confirm).toHaveBeenCalledTimes(1); expect(location.hash).toBe("#automations"); });
  expect(screen.getByDisplayValue("draft")).toBeTruthy();
  confirm.mockReturnValue(true);
  window.history.back();
  await screen.findByRole("heading", { name: "定时任务" });
  expect(confirm).toHaveBeenCalledTimes(2);
});

const inlineProposal: ChildProposal = {
  id: "inline-fixture-proposal", created_at: 10, dismissed: false,
  params: { parent_session_id: restored.id, title: "核对审批说明", prompt: "只读检查相关记录。", context: "fresh",
    workspace_mode: "shared_read_only", worktree_base: "head", notify: "on_task_terminal" },
};
const anchoredTool = { name: "start_session", completed: true, child_proposal_id: inlineProposal.id };
const focusedWorkspace = { ...other, active: true, approval_mode_configured: true };

it.each([false, true])("anchors a restored proposal in chat and continues only into the draft (Desktop: %s)", async (desktopEnabled) => {
  desktop.enabled = desktopEnabled;
  localStorage.setItem("willdeep.web.last-session./other", restored.id);
  const { container, posts } = mount({ workspaces: [focusedWorkspace], sessions: [restored], proposals: [inlineProposal], history: [
    { role: "assistant", content: "等待你的选择。", attachment_count: 0, tools: [anchoredTool, { name: "read_file", completed: true }] },
    { role: "assistant", content: "后续补充说明。", attachment_count: 0, tools: [anchoredTool] },
  ] });
  const title = await screen.findByRole("heading", { name: inlineProposal.params.title }, { timeout: 5000 });
  expect(title.closest(".child-proposal-inline")).not.toBeNull();
  expect(title.compareDocumentPosition(screen.getByText("等待你的选择。")) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  expect(screen.getAllByRole("heading", { name: inlineProposal.params.title })).toHaveLength(1);
  const toolGroup = title.closest(".run-card")!;
  const expand = within(toolGroup as HTMLElement).getByRole("button", { name: t.expand });
  fireEvent.click(expand);
  expect(screen.getByRole("heading", { name: inlineProposal.params.title })).toBe(title);
  const composer = container.querySelector<HTMLTextAreaElement>(".composer-shell textarea")!;
  fireEvent.change(composer, { target: { value: "原有草稿" } });
  fireEvent.click(within(title.closest<HTMLElement>(".child-proposal")!).getByRole("button", { name: "在这里继续" }));
  await waitFor(() => expect(screen.queryByRole("heading", { name: inlineProposal.params.title })).toBeNull());
  expect(composer.value).toContain("原有草稿\n\n");
  expect(composer.value).toContain(inlineProposal.params.prompt);
  expect(posts.map((post) => post.url)).toEqual([`/api/sessions/${restored.id}/children/proposals/${inlineProposal.id}/dismiss`]);
});

it.each([true, false, undefined])("uses runtime delegation permission for a nested proposal with its root absent (%s)", async (canDelegate) => {
  localStorage.setItem("willdeep.web.last-session./other", restored.id);
  const { client, requests } = mount({
    workspaces: [focusedWorkspace],
    sessions: [{ ...restored, parent_session_id: "root-outside-session-list" }],
    proposals: [inlineProposal],
    canDelegate,
    history: [{ role: "assistant", content: "会话记录", attachment_count: 0, tools: [anchoredTool] }],
  });
  await screen.findByText("会话记录");
  await waitFor(() => expect(client.getQueryState(childProposalsKey(restored.id))?.status).toBe("success"));
  expect(requests).toContain(`/api/sessions/${restored.id}/children/proposals`);
  if (canDelegate) {
    const title = await screen.findByRole("heading", { name: inlineProposal.params.title });
    expect(title.closest(".child-proposal-inline")).not.toBeNull();
  } else {
    expect(screen.queryByRole("heading", { name: inlineProposal.params.title })).toBeNull();
  }
  expect(requests).not.toContain("/api/sessions/root-outside-session-list");
});

it("anchors a live proposal when only the tool completion event arrives", async () => {
  localStorage.setItem("willdeep.web.last-session./other", restored.id);
  let stream!: ReadableStreamDefaultController<Uint8Array>;
  const history: ConversationItem[] = [];
  const { container } = mount({ workspaces: [focusedWorkspace], sessions: [restored], proposals: [inlineProposal], history,
    chatResponse: () => new Response(new ReadableStream<Uint8Array>({ start(controller) { stream = controller; } })),
  });
  await waitFor(() => expect(state().sessionId).toBe(restored.id));
  fireEvent.change(container.querySelector(".composer-shell textarea")!, { target: { value: "提议子会话" } });
  fireEvent.click(screen.getByRole("button", { name: t.send }));
  await waitFor(() => expect(stream).toBeDefined());
  const event = (value: object) => stream.enqueue(new TextEncoder().encode(`data: ${JSON.stringify(value)}\n\n`));
  event({ type: "submitted", session_id: restored.id, turn_id: "turn" });
  event({ type: "tool_completed", name: "start_session", id: "tool-1", child_proposal_id: inlineProposal.id, session_id: restored.id });
  event({ type: "assistant_text_delta", text: "请先选择如何处理。" });
  const title = await screen.findByRole("heading", { name: inlineProposal.params.title }, { timeout: 5000 });
  expect(title.closest(".run-card")).not.toBeNull();
  expect(title.compareDocumentPosition(await screen.findByText("请先选择如何处理。")) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  history.push({ role: "assistant", content: "历史已重放。", attachment_count: 0, tools: [anchoredTool] });
  await act(async () => {
    event({ type: "completed", text: "请先选择如何处理。", session_id: restored.id, turn_id: "turn" });
    stream.close();
  });
  const replay = await screen.findByText("历史已重放。");
  const replayedTitle = screen.getByRole("heading", { name: inlineProposal.params.title });
  expect(replayedTitle.closest(".child-proposal-inline")).not.toBeNull();
  expect(replayedTitle.compareDocumentPosition(replay) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
});

it.each([false, true])("skips transcript renders on draft edits during a live turn (Desktop: %s)", async (desktopEnabled) => {
  desktop.enabled = desktopEnabled;
  localStorage.setItem("willdeep.web.last-session./other", restored.id);
  const runCard = vi.spyOn(runCards, "RunCard");
  const userMessage = vi.spyOn(userMessages, "UserMessage");
  const streamingMessage = vi.spyOn(streamingMarkdown, "StreamingMarkdown");
  let stream!: ReadableStreamDefaultController<Uint8Array>;
  const history: ConversationItem[] = [
    { role: "user", content: "历史用户消息", attachment_count: 0 },
    { role: "assistant", content: "历史回复", attachment_count: 0, tools: [{ name: "read_file", completed: true }] },
  ];
  const { container } = mount({ workspaces: [focusedWorkspace], sessions: [restored], history,
    chatResponse: () => new Response(new ReadableStream<Uint8Array>({ start(controller) { stream = controller; } })),
  });
  await screen.findByText("历史回复");
  const composer = container.querySelector<HTMLTextAreaElement>(".composer-shell textarea")!;
  fireEvent.change(composer, { target: { value: "开始运行" } });
  fireEvent.click(screen.getByRole("button", { name: t.send }));
  await waitFor(() => expect(stream).toBeDefined());
  const event = (value: object) => stream.enqueue(new TextEncoder().encode(`data: ${JSON.stringify(value)}\n\n`));
  event({ type: "submitted", session_id: restored.id, turn_id: "turn" });
  event({ type: "tool_requested", name: "read_file", id: "live-tool", label: "读取测试文件" });
  event({ type: "assistant_text_delta", text: "流式回复" });
  await screen.findByText("流式回复");
  const liveTool = screen.getByText("读取测试文件").closest(".run-step");
  expect(liveTool?.classList.contains("active")).toBe(true);
  expect(streamingMessage.mock.lastCall?.[0].live).toBe(true);
  expect(runCard.mock.calls.some(([{ steps }]) => steps.some(({ label }) => label === `${t.toolDone} read_file`))).toBe(true);
  expect(userMessage.mock.calls.some(([{ content }]) => content === "历史用户消息")).toBe(true);
  runCard.mockClear();
  userMessage.mockClear();

  fireEvent.change(composer, { target: { value: "下一条" } });
  fireEvent.change(composer, { target: { value: "下一条草稿" } });
  expect(composer.value).toBe("下一条草稿");
  expect({ toolCards: runCard.mock.calls.length, userRows: userMessage.mock.calls.length }).toEqual({ toolCards: 0, userRows: 0 });

  event({ type: "tool_completed", name: "read_file", id: "live-tool", label: "测试文件已读取" });
  event({ type: "assistant_text_delta", text: "继续更新" });
  expect((await screen.findByText("测试文件已读取")).closest(".run-step")?.classList.contains("done")).toBe(true);
  await screen.findByText("流式回复继续更新");
  expect(composer.value).toBe("下一条草稿");

  history.push({ role: "assistant", content: "最终回复", attachment_count: 0 });
  await act(async () => {
    event({ type: "completed", text: "最终回复", session_id: restored.id, turn_id: "turn" });
    stream.close();
  });
  await screen.findByText("最终回复");
  await waitFor(() => expect(screen.queryByRole("button", { name: t.stop })).toBeNull());
  expect(composer.value).toBe("下一条草稿");
});

it("updates date groups when a session moves to today while project view is active", async () => {
  const now = new Date();
  const yesterday = new Date(now.getFullYear(), now.getMonth(), now.getDate() - 1, 12);
  const original = { ...restored, workspace: first.path, updated_at: yesterday.getTime() / 1000 };
  const { replaceSessions } = mount({ workspaces: [first], sessions: [original] });
  const toggle = (name: string) => fireEvent.click(screen.getByRole("button", { name, hidden: true }));
  await screen.findByText(original.title, {}, { timeout: 8000 });
  toggle(t.groupByDate);
  expect(rowActions(original.title)).toBeTruthy();
  expect(screen.getByRole("button", { name: t.yesterday, hidden: true })).toBeTruthy();
  toggle(t.groupByProject);

  const updated = { ...original, title: "Updated conversation", updated_at: Math.floor(now.getTime() / 1000) };
  replaceSessions([updated]);
  await screen.findByText(updated.title, {}, { timeout: 8000 });
  toggle(t.groupByDate);
  expect(rowActions(updated.title)).toBeTruthy();
  expect(screen.getByRole("button", { name: t.today, hidden: true })).toBeTruthy();
  expect(screen.queryByRole("button", { name: t.yesterday, hidden: true })).toBeNull();
}, 25_000);

it("shows an empty state instead of a blank date sidebar", async () => {
  const { container } = mount();
  await ready();
  fireEvent.click(screen.getByRole("button", { name: t.groupByDate, hidden: true }));
  expect(within(container.querySelector<HTMLElement>(".session-list")!).getByText("还没有会话")).toBeTruthy();
});

it.each(["/", "/?setup=1"])("waits for provider setup before loading the composer at %s", async (path) => {
  window.history.replaceState(null, "", path);
  let resolveSetup!: (response: Response) => void;
  const setupResponse = new Promise<Response>((resolve) => { resolveSetup = resolve; });
  const { requests, client } = mount({ setupResponse });
  const composerRequests = () => requests.filter((url) => url.startsWith("/api/composer?"));
  if (path === "/") await ready();
  expect(composerRequests()).toEqual([]);
  resolveSetup(Response.json({ ready: false }));
  const submit = await screen.findByRole<HTMLButtonElement>("button", { name: t.setupDone });
  await waitFor(() => expect(submit.disabled).toBe(false));
  expect(composerRequests()).toEqual([]);
  client.setQueryData(["models", "default"], { model: null });
  fireEvent.change(screen.getByRole("textbox", { name: t.configModel }), { target: { value: "test-model" } });
  fireEvent.change(screen.getByPlaceholderText(t.configApiKey), { target: { value: "test-only" } });
  fireEvent.click(submit);
  await waitFor(() => expect(composerRequests()).toEqual(["/api/composer?workspace=%2Ffirst"]));
  expect(screen.queryByRole("button", { name: t.setupDone })).toBeNull();
  expect(location.search).toBe("");
  expect(client.getQueryState(["models", "default"])?.isInvalidated).toBe(true);
});

it("still reports composer failures for a configured workspace", async () => {
  mount({ composerError: "workspace unavailable" });
  expect(await screen.findByText(`${t.loadFailed}: workspace unavailable`)).toBeTruthy();
});

function newIn(name: string) {
  const sidebar = document.getElementById("chat-session-sidebar")!;
  const group = within(sidebar).getByText(name).closest(".project-group")!;
  fireEvent.click(within(group as HTMLElement).getByRole("button", { name: t.newSessionIn, hidden: true }));
}

it.each(["smart", "strict", "full_access"] as const)("gates the initial directory and saves %s as its workspace default", async (mode) => {
  const { posts, requests, container } = mount({ workspaces: [{ ...first, approval_mode_configured: false }] });
  await screen.findByRole("dialog");
  expect(requests.some((url) => url.startsWith("/api/composer?"))).toBe(false);
  if (mode === "strict") fireEvent.click(screen.getByRole("radio", { name: /^严格模式/ }));
  if (mode === "full_access") {
    fireEvent.click(screen.getByRole("radio", { name: /^完全访问/ }));
    fireEvent.click(screen.getByRole("checkbox", { name: /我知道/ }));
  }
  fireEvent.click(screen.getByRole("button", { name: "保存并打开" }));
  await ready();
  await waitFor(() => expect(state().workspaceAccess).toBe(mode));
  expect(state().override).toBeNull();
  fireEvent.change(container.querySelector("textarea")!, { target: { value: "Start work" } });
  fireEvent.click(screen.getByRole("button", { name: t.send }));
  await waitFor(() => expect(posts.some((item) => item.url === "/api/chat/stream")).toBe(true));
  expect(posts.find((item) => item.url === "/api/chat/stream")?.body).toMatchObject({ workspace: "/first", approval_mode: null, approval_confirm: false });
  expect(posts.find((item) => item.url === "/api/workspaces/approval-mode")?.body.confirm).toBe(mode === "full_access");
});

it.each(["smart", "read_only"] as const)("follows an existing %s workspace without submitting a settings write", async (access) => {
  const { posts, container } = mount({ workspaces: [{ ...first, access, approval_mode_configured: access !== "read_only" }] });
  await ready();
  expect(screen.queryByRole("dialog")).toBeNull();
  expect(state().workspaceAccess).toBe(access);
  expect(state().override).toBeNull();
  fireEvent.change(container.querySelector("textarea")!, { target: { value: "Read this project" } });
  fireEvent.click(screen.getByRole("button", { name: t.send }));
  await waitFor(() => expect(posts.some((item) => item.url === "/api/chat/stream")).toBe(true));
  expect(posts.find((item) => item.url === "/api/chat/stream")?.body.approval_mode).toBeNull();
});

it("canceling a new directory preserves the current directory and composer text", async () => {
  const { posts, container } = mount(); await ready();
  const composer = container.querySelector("textarea")!;
  fireEvent.change(composer, { target: { value: "Keep my draft" } });
  newIn("Other project");
  await screen.findByRole("dialog");
  fireEvent.click(screen.getByRole("radio", { name: /^严格模式/ }));
  fireEvent.click(screen.getByRole("button", { name: t.cancel }));
  await ready();
  expect(composer.value).toBe("Keep my draft");
  expect(state().override).toBeNull();
  expect(state().workspaceAccess).toBe("smart");
  expect(posts).toEqual([]);
});

it("opens search from its own sidebar action and keeps the search field in the dialog", async () => {
  const { container } = mount({ workspaces: [first] }); await ready();
  const sidebar = container.querySelector(".chat-sidebar")!;
  expect(sidebar.querySelector(".session-search")).toBeNull();
  expect([...sidebar.querySelectorAll(".session-primary-actions button")].map((button) => button.textContent)).toEqual([t.sidebarNewChat, t.sidebarSearch]);
  fireEvent.click(screen.getByRole("button", { name: t.sidebarSearch, hidden: true }));
  expect(await screen.findByRole("dialog", { name: t.searchDialogTitle })).toBeTruthy();
  expect(screen.getByRole("textbox", { name: t.searchSessions })).toBeTruthy();
});

it("keeps pinned sessions above both views and shows new project only in project view", async () => {
  const pinned = { ...restored, workspace: first.path, pinned_at: 10 };
  const older = { ...restored, workspace: first.path, id: "older", title: "Older across days" };
  const newestOlder = { ...older, id: "newest-older", title: "Newest older", updated_at: 3 * 86400 };
  const archived = { ...pinned, id: "archived", title: "Archived pin", archived: true };
  const { container } = mount({ workspaces: [first], sessions: [pinned, older, newestOlder, archived] });
  await ready();
  const sidebar = within(container.querySelector<HTMLElement>(".chat-sidebar")!);
  await sidebar.findByText(pinned.title);
  const pinnedGroup = container.querySelector<HTMLElement>(".pinned-sessions")!;
  const add = sidebar.getByRole("button", { name: t.newProject, hidden: true });
  expect(add.closest(".session-project-header")).toBeTruthy();
  expect(within(pinnedGroup).getByText(pinned.title)).toBeTruthy();
  expect(sidebar.getAllByText(pinned.title)).toHaveLength(1);
  expect(sidebar.queryByText(archived.title)).toBeNull();

  const byDate = sidebar.getByRole("button", { name: t.groupByDate, hidden: true });
  const byProject = sidebar.getByRole("button", { name: t.groupByProject, hidden: true });
  fireEvent.click(byDate);
  expect(byDate.getAttribute("aria-pressed")).toBe("true");
  expect(byProject.getAttribute("aria-pressed")).toBe("false");
  expect(localStorage.getItem("willdeep-session-grouping")).toBe("date");
  expect(sidebar.queryByRole("button", { name: t.newProject, hidden: true })).toBeNull();
  expect(sidebar.getAllByText(pinned.title)).toHaveLength(1);
  const groups = [...container.querySelectorAll<HTMLElement>(".session-date-group")];
  expect(groups.map((group) => group.querySelector(".session-row-label")?.textContent)).toEqual([newestOlder.title, older.title]);
  const [newerDay, olderDay] = groups.map((group) => within(group).getAllByRole("button", { hidden: true })[0]);
  expect(newerDay.textContent).not.toBe(olderDay.textContent);
  fireEvent.click(newerDay);
  expect(newerDay.getAttribute("aria-expanded")).toBe("false");
  expect(sidebar.queryByText(newestOlder.title)).toBeNull();
  expect(olderDay.getAttribute("aria-expanded")).toBe("true");
  expect(sidebar.getByText(older.title)).toBeTruthy();
  fireEvent.click(newerDay);
  expect(sidebar.getByText(newestOlder.title)).toBeTruthy();

  fireEvent.click(within(pinnedGroup).getByRole("button", { name: t.pinnedSessions, hidden: true }));
  expect(sidebar.queryByText(pinned.title)).toBeNull();
  fireEvent.click(byProject);
  expect(byProject.getAttribute("aria-pressed")).toBe("true");
  expect(sidebar.getByRole("button", { name: t.newProject, hidden: true })).toBeTruthy();
  expect(within(pinnedGroup).queryByText(pinned.title)).toBeNull();
});

it("lists only the three most recent projects in the new-chat welcome and uses normal workspace entry", async () => {
  const third = { ...other, id: "c", path: "/third", name: "Third project" };
  const old = { ...other, id: "d", path: "/old", name: "Old project" };
  const now = Date.now();
  localStorage.setItem("willdeep-recent-projects", JSON.stringify({
    [first.path]: now, [other.path]: now - 1000, [third.path]: now - 2000, [old.path]: now - 3000,
  }));
  const { container } = mount({ workspaces: [first, old, third, other] });
  await ready();
  const picker = within(container.querySelector<HTMLElement>(".welcome-projects")!);
  await picker.findByRole("button", { name: first.name });
  expect(picker.getAllByRole("button").map((button) => button.textContent)).toEqual([
    first.name, other.name, third.name, t.createProject,
  ]);
  expect(picker.getByRole("button", { name: first.name }).getAttribute("aria-current")).toBe("true");
  fireEvent.click(picker.getByRole("button", { name: other.name }));
  expect(within(await screen.findByRole("dialog")).getByRole("button", { name: "保存并打开" })).toBeTruthy();
});

it("offers Create a project in the new-chat welcome even without any registered workspace", async () => {
  const { container } = mount({ workspaces: [] });
  const picker = within(container.querySelector<HTMLElement>(".welcome-projects")!);
  const create = await picker.findByRole("button", { name: t.createProject });
  expect(picker.getAllByRole("button")).toHaveLength(1);
  fireEvent.click(create);
  const dialog = await screen.findByRole("dialog", { name: editorT.createTitle });
  expect(within(dialog).getByRole("textbox", { name: editorT.folderPath })).toBeTruthy();
  expect(within(dialog).getByRole("button", { name: editorT.addFolder })).toBeTruthy();
});

it("leaves the inline project entry visible when New chat has no workspace", async () => {
  localStorage.setItem("willdeep-session-grouping", "date");
  const { container } = mount({ workspaces: [] });
  const sidebar = within(container.querySelector<HTMLElement>(".chat-sidebar")!);
  await sidebar.findByText(t.noDatedSessions);
  fireEvent.click(sidebar.getByRole("button", { name: t.sidebarNewChat, hidden: true }));
  expect(screen.queryByRole("dialog")).toBeNull();
  expect(within(container.querySelector<HTMLElement>(".welcome-projects")!).getByRole("button", { name: t.createProject })).toBeTruthy();
});

it("groups both directories under one project and binds the first message to the selected member", async () => {
  const folder = { ...other, approval_mode_configured: true };
  const project = { id: "bundle", name: "Two folders", revision: 1, folders: [first, folder] };
  const { container, posts } = mount({ workspaces: [first, folder], projects: [project], sessions: [restored] });
  const sidebar = within(container.querySelector<HTMLElement>(".chat-sidebar")!);
  await sidebar.findByText(project.name);
  expect(container.querySelectorAll(".project-head")).toHaveLength(1);
  expect(await sidebar.findByText(restored.title)).toBeTruthy();
  fireEvent.click(sidebar.getByRole("button", { name: t.newSessionIn, hidden: true }));
  const chooser = await screen.findByRole("region", { name: editorT.chooseSessionFolder });
  fireEvent.click(within(chooser).getByRole("button", { name: /Other project/ }));
  fireEvent.change(container.querySelector("textarea")!, { target: { value: "Run in the second folder" } });
  fireEvent.click(screen.getByRole("button", { name: t.send }));
  await waitFor(() => expect(posts.find((item) => item.url === "/api/chat/stream")?.body).toMatchObject({
    workspace: folder.path, project: { project_id: project.id, workspace_id: folder.id }, session_id: null,
  }));
});

it("counts a pinned-only project without repeating the session or showing a false empty state", async () => {
  const pinned = { ...restored, workspace: first.path, pinned_at: 10 };
  const { container } = mount({ workspaces: [first], sessions: [pinned] });
  await ready();
  const sidebar = within(container.querySelector<HTMLElement>(".chat-sidebar")!);
  await sidebar.findByText(t.allSessionsPinned);
  expect(sidebar.getAllByText(pinned.title)).toHaveLength(1);
  expect(sidebar.queryByText(t.noSessions)).toBeNull();
  expect(container.querySelector(".project-group .project-count")?.textContent).toBe("1");
});

it("adding a folder asks for trust and canceling it preserves both the editor and the Web draft", async () => {
  const { posts, container } = mount({ workspaces: [first] }); await ready();
  fireEvent.change(container.querySelector("textarea")!, { target: { value: "Keep conversation draft" } });
  fireEvent.click(screen.getByRole("button", { name: t.newProject, hidden: true }));
  const editor = await screen.findByRole("dialog", { name: editorT.createTitle });
  const path = within(editor).getByRole("textbox", { name: editorT.folderPath }) as HTMLInputElement;
  fireEvent.change(path, { target: { value: "/other" } });
  fireEvent.click(within(editor).getByRole("button", { name: editorT.addFolder }));
  const trust = await screen.findByRole("alertdialog", { name: editorT.trustTitle });
  expect(within(trust).getByText("/other")).toBeTruthy();
  fireEvent.click(within(trust).getByRole("button", { name: editorT.cancel }));
  // 取消信任：不登记，编辑器保持打开，Web 草稿保留。
  expect(await screen.findByRole("dialog", { name: editorT.createTitle })).toBeTruthy();
  expect(container.querySelector("textarea")?.value).toBe("Keep conversation draft");
  expect(posts.map((item) => item.url).every((item) => item.startsWith("/api/projects"))).toBe(true);
  expect(posts.every((item) => !item.url.startsWith("/api/workspaces"))).toBe(true);
});

it("keeps a failed selection open without replacing the original directory", async () => {
  const { container } = mount({ saveFailure: true }); await ready();
  fireEvent.change(container.querySelector("textarea")!, { target: { value: "Unsent text" } });
  newIn("Other project"); await screen.findByRole("dialog");
  fireEvent.click(screen.getByRole("button", { name: "保存并打开" }));
  expect((await screen.findByRole("alert")).textContent).toContain("disk unavailable");
  expect(container.querySelector(".project-head.current .project-toggle")?.getAttribute("title")).toBe("/first");
  expect(container.querySelector("textarea")?.value).toBe("Unsent text");
});

it.each(["deep-link", "remembered"])("restores the existing session override after the %s guide", async (entry) => {
  if (entry === "deep-link") window.history.replaceState(null, "", "/?session=restored");
  else localStorage.setItem("willdeep.web.last-session./other", "restored");
  const { posts } = mount({ workspaces: entry === "deep-link" ? [first, other] : [other], sessions: [restored], override: "strict" });
  const dialog = await screen.findByRole("dialog");
  expect(within(dialog).getByText("/other")).toBeTruthy();
  fireEvent.click(screen.getByRole("radio", { name: /^完全访问/ }));
  fireEvent.click(screen.getByRole("checkbox", { name: /我知道/ }));
  fireEvent.click(screen.getByRole("button", { name: "保存并打开" }));
  await ready("/other");
  await waitFor(() => expect(state().sessionId).toBe("restored"));
  expect(state().override).toBe("strict");
  expect(state().workspaceAccess).toBe("full_access");
  expect(posts.map((item) => item.url)).toEqual(["/api/workspaces/approval-mode"]);
});

it("smart approval tip waits for an idle strict session and opens review without writing", async () => {
  const { container, posts } = mount({
    workspaces: [{ ...other, active: true, approval_mode_configured: true }],
    sessions: [restored], override: "strict",
    history: [{ role: "assistant", content: "已经完成", attachment_count: 0 }],
  });
  await ready("/other");
  const tip = () => screen.queryByText(/试试智能审批/);
  expect(tip()).toBeNull();
  fireEvent.click(await screen.findByRole("button", { name: restored.title, hidden: true }));
  await waitFor(() => expect(tip()).toBeTruthy());
  const field = container.querySelector("textarea")!;
  fireEvent.change(field, { target: { value: "正在输入" } });
  expect(tip()).toBeNull();
  fireEvent.change(field, { target: { value: "" } });
  fireEvent.click(tip()!);
  expect(state()).toMatchObject({ open: true, reviewSmart: true, override: "strict" });
  expect(tip()).toBeNull();
  expect(posts.some(item => item.url.endsWith("/approval-mode"))).toBe(false);
});

it.each([["read_only", "strict"], ["smart", "smart"], ["smart", "full_access"]] as const)(
  "smart approval tip stays hidden for workspace %s and mode %s", async (access, override) => {
    mount({
      workspaces: [{ ...other, active: true, access, approval_mode_configured: true }],
      sessions: [restored], override,
      history: [{ role: "assistant", content: "已经完成", attachment_count: 0 }],
    });
    await ready("/other");
    fireEvent.click(await screen.findByRole("button", { name: restored.title, hidden: true }));
    await screen.findByText("已经完成");
    expect(screen.queryByText(/试试智能审批/)).toBeNull();
  },
);

it.each([true, false])("restores a model-revised goal without changing the human's enabled choice (%s)", async (enabled) => {
  localStorage.setItem(`willdeep.web.goal.${restored.id}`, JSON.stringify({ text: "旧目标", enabled }));
  mount({ workspaces: [{ ...other, active: true, approval_mode_configured: true }], sessions: [restored], goalStatement: "模型更新的目标" });
  await ready("/other");
  fireEvent.click(await screen.findByRole("button", { name: restored.title, hidden: true }));
  await waitFor(() => expect(JSON.parse(localStorage.getItem(`willdeep.web.goal.${restored.id}`) ?? "null")).toEqual({ text: "模型更新的目标", enabled }));
  if (enabled) expect(screen.getByText("模型更新的目标")).toBeTruthy();
  else expect(screen.queryByText("模型更新的目标")).toBeNull();
  expect(screen.queryByRole("checkbox", { name: t.goalMode })).toBeNull();
});

it.each([false, true])("主会话只展示实例名，移除协作、定时任务和手动入队入口及无用轮询（桌面端 %s）", async (isDesktop) => {
  desktop.enabled = isDesktop;
  const { container, requests } = mount({ workspaces: [focusedWorkspace], sessions: [restored] });
  await ready(restored.workspace);
  fireEvent.click(await screen.findByRole("button", { name: restored.title, hidden: true }));
  expect(await screen.findByRole("button", { name: t.agentTeam })).toBeTruthy();
  expect(screen.queryByLabelText(/会话协作|会话定时任务/)).toBeNull();
  fireEvent.change(container.querySelector("textarea")!, { target: { value: "检查项目进度" } });
  expect(screen.queryByRole("button", { name: "加入待发队列", hidden: true })).toBeNull();
  expect((await screen.findByText("测试实例")).closest("button")).toBeNull();
  expect(requests.some(url => url.startsWith("/api/schedules"))).toBe(false);
  expect(requests.some(url => /\/(peers|peer-messages)(?:[/?]|$)/.test(url))).toBe(false);
});

it("shows saved conversation messages when a session is selected", async () => {
  const view = mount({ workspaces: [{ ...other, active: true, approval_mode_configured: true }], sessions: [restored], history: [{ role: "user", content: "已保存的对话正文", attachment_count: 0 }] });
  await ready("/other");
  fireEvent.click(await screen.findByRole("button", { name: restored.title, hidden: true }));
  await waitFor(() => expect(state().sessionId).toBe(restored.id));
  expect(within(view.container.querySelector(".chat-viewport") as HTMLElement).getByText("已保存的对话正文")).toBeTruthy();
});

it.each(["sidebar", "shortcut", "desktop menu"] as const)("opens a new chat in the current workspace without a project dialog (%s)", async (entry) => {
  desktop.enabled = entry === "desktop menu";
  const { container, posts } = mount({
    workspaces: [{ ...other, active: true, approval_mode_configured: true }, { ...first, active: false }],
    sessions: [restored], history: [{ role: "user", content: "Existing message", attachment_count: 0 }],
  });
  await ready("/other");
  fireEvent.click(await screen.findByRole("button", { name: restored.title, hidden: true }));
  await screen.findByText("Existing message");
  if (entry === "sidebar") fireEvent.click(screen.getByRole("button", { name: t.sidebarNewChat, hidden: true }));
  else if (entry === "shortcut") fireEvent.keyDown(window, { key: "n", metaKey: true });
  else fireEvent(window, new CustomEvent("willdeep-desktop-new-session"));
  await waitFor(() => expect(state().sessionId).toBeNull());
  expect(screen.queryByRole("dialog")).toBeNull();
  expect(within(container.querySelector<HTMLElement>(".welcome-projects")!).getByRole("button", { name: other.name }).getAttribute("aria-current")).toBe("true");
  expect(posts).toEqual([]);
});

it("opens the same-project welcome while a conversation detail is still loading", async () => {
  let finishDetail!: (response: Response) => void;
  const restoredDetail = new Promise<Response>((resolve) => { finishDetail = resolve; });
  const session = { ...restored, workspace: first.path };
  const { container, posts } = mount({ sessions: [session], restoredDetail });
  await ready();
  fireEvent.click(await screen.findByRole("button", { name: session.title, hidden: true }));
  await screen.findByText(t.sessionLoading);

  newIn(first.name);
  const welcome = within(container.querySelector<HTMLElement>(".welcome-projects")!);
  expect(welcome.getByRole("button", { name: first.name }).getAttribute("aria-current")).toBe("true");
  expect(screen.queryByText(t.sessionLoading)).toBeNull();
  expect(screen.queryByRole("dialog")).toBeNull();

  await act(async () => finishDetail(Response.json({
    ...session, messages: [{ role: "user", content: "Late conversation", attachment_count: 0 }],
  })));
  await ready();
  expect(state().sessionId).toBeNull();
  expect(screen.queryByText("Late conversation")).toBeNull();
  expect(screen.queryByText(t.sessionLoading)).toBeNull();
  expect(posts).toEqual([]);
});

it("keeps the Web draft when opening a new chat and adding a project from the welcome page", async () => {
  const { container } = mount({ workspaces: [first] });
  await ready();
  fireEvent.change(container.querySelector("textarea")!, { target: { value: "Keep this draft" } });
  fireEvent.click(screen.getByRole("button", { name: t.sidebarNewChat, hidden: true }));
  expect(screen.queryByRole("dialog")).toBeNull();
  const welcome = within(container.querySelector<HTMLElement>(".welcome-projects")!);
  expect(welcome.getByRole("button", { name: first.name }).getAttribute("aria-current")).toBe("true");
  fireEvent.click(welcome.getByRole("button", { name: t.createProject }));
  expect(await screen.findByRole("dialog", { name: editorT.createTitle })).toBeTruthy();
  expect(container.querySelector("textarea")?.value).toBe("Keep this draft");
});

it("puts a newly selected empty project first in the inline recent-project list", async () => {
  const { container } = mount({ workspaces: [{ ...other, active: true, approval_mode_configured: true }, { ...first, active: false }], sessions: [restored] });
  await ready("/other");
  const welcome = within(container.querySelector<HTMLElement>(".welcome-projects")!);
  fireEvent.click(welcome.getByRole("button", { name: first.name }));
  await ready("/first");
  expect(welcome.getAllByRole("button")[0].textContent).toContain(first.name);
});

it("cross-directory session navigation guides first and preserves the session override", async () => {
  const { posts, container } = mount({ sessions: [restored], override: "workspace_write" }); await ready();
  fireEvent.click(container.querySelector('.project-toggle[title="/other"]')!);
  fireEvent.click(await screen.findByRole("button", { name: "Remembered conversation", hidden: true }));
  await screen.findByRole("dialog");
  fireEvent.click(screen.getByRole("button", { name: "保存并打开" }));
  await ready("/other");
  await waitFor(() => expect(state().sessionId).toBe("restored"));
  expect(state().override).toBe("workspace_write");
  expect(posts.map((item) => item.url)).toEqual(["/api/workspaces/approval-mode"]);
});

async function mountForkSource(forkFailures = 0, draft = "") {
  const view = mount({ workspaces: [{ ...other, active: true, approval_mode_configured: true }], sessions: [restored], forkFailures });
  await ready("/other");
  fireEvent.click(await screen.findByRole("button", { name: restored.title, hidden: true }, { timeout: 5000 }));
  await waitFor(() => expect(state().sessionId).toBe(restored.id), { timeout: 5000 });
  if (draft) fireEvent.change(view.container.querySelector("textarea")!, { target: { value: draft } });
  const open = async () => {
    const actions = await openRowActions(restored.title);
    fireEvent.click(actions(t.forkSession));
  };
  await open();
  const dialog = await screen.findByRole("dialog", { name: t.forkDialogTitle });
  return { ...view, dialog, open };
}

it("cancels a session fork via cancel or close icon without creating one and resets the title on reopen", async () => {
  const { dialog, open, posts } = await mountForkSource();
  expect(within(dialog).getByText(restored.title)).toBeTruthy();
  fireEvent.change(within(dialog).getByRole("textbox", { name: t.forkTitleLabel }), { target: { value: "Discard this title" } });
  fireEvent.click(within(dialog).getByRole("button", { name: t.close }));
  await waitFor(() => expect(screen.queryByRole("dialog", { name: t.forkDialogTitle })).toBeNull());
  expect(posts).toEqual([]);
  expect(state().sessionId).toBe(restored.id);
  await open();
  const input = await screen.findByRole<HTMLInputElement>("textbox", { name: t.forkTitleLabel });
  expect(input.value).toBe("");
});

it.each([
  { input: "  Follow-up  ", body: { title: "Follow-up" }, name: "Follow-up" },
  { input: "   ", body: {}, name: `${restored.title} (fork)` },
])("creates and opens the session fork in the same window with title $name", async ({ input, body, name }) => {
  const openWindow = vi.spyOn(window, "open").mockReturnValue(null);
  const { dialog, posts } = await mountForkSource(0, "Parent draft");
  fireEvent.change(within(dialog).getByRole("textbox", { name: t.forkTitleLabel }), { target: { value: input } });
  fireEvent.click(within(dialog).getByRole("button", { name: t.forkConfirm }));
  await waitFor(() => expect(state().sessionId).toBe("forked"));
  expect(posts).toEqual([{ url: "/api/sessions/restored/fork", body }]);
  expect(screen.getByRole("button", { name, hidden: true })).toBeTruthy();
  expect(openWindow).not.toHaveBeenCalled();
});

it("keeps the title in the dialog when creating a session fork fails", async () => {
  const { dialog, posts } = await mountForkSource(1);
  const input = within(dialog).getByRole<HTMLInputElement>("textbox", { name: t.forkTitleLabel });
  fireEvent.change(input, { target: { value: "Retry title" } });
  fireEvent.click(within(dialog).getByRole("button", { name: t.forkConfirm }));
  expect((await within(dialog).findByRole("alert")).textContent).toContain("fork unavailable");
  expect(input.value).toBe("Retry title");
  expect(state().sessionId).toBe(restored.id);
  fireEvent.click(within(dialog).getByRole("button", { name: t.forkConfirm }));
  await waitFor(() => expect(state().sessionId).toBe("forked"));
  expect(posts).toHaveLength(2);
});

it("lets the user pick a different target workspace/project when forking a session", async () => {
  const { posts } = mount({
    workspaces: [{ ...other, active: true, approval_mode_configured: true }, { ...first, approval_mode_configured: true }],
    sessions: [restored],
  });
  await ready("/other");
  fireEvent.click((await openRowActions(restored.title))(t.forkSession));
  const dialog = within(await screen.findByRole("dialog", { name: t.forkDialogTitle }));
  const select = dialog.getByRole<HTMLSelectElement>("combobox", { name: t.forkWorkspaceLabel });
  expect(select.value).toBe(other.path);
  fireEvent.change(dialog.getByRole("textbox", { name: t.forkTitleLabel }), { target: { value: "Cross-project fork" } });
  fireEvent.change(select, { target: { value: first.path } });
  fireEvent.click(dialog.getByRole("button", { name: t.forkConfirm }));
  await waitFor(() => expect(state().sessionId).toBe("forked"));
  expect(posts).toEqual([{ url: "/api/sessions/restored/fork", body: { title: "Cross-project fork", workspace: first.path } }]);
  await waitFor(() => expect(rowActions("Cross-project fork").closest(".project-group")?.querySelector(".project-name")?.textContent).toBe(first.name));
});

function rowActions(title: string) {
  return screen.getByRole("button", { name: t.sessionActionsFor.replace("{title}", title), hidden: true });
}

async function openRowActions(title: string) {
  const trigger = await waitFor(() => rowActions(title), { timeout: 5000 });
  fireEvent.click(trigger);
  // jsdom gives the clipping ancestor a zero-sized rectangle. Resolve this trigger's own portal.
  const menu = within(await waitFor(() => {
    const content = document.getElementById(trigger.getAttribute("aria-controls") ?? "");
    if (!content || content.hidden) throw new Error(`Menu did not open for ${title}`);
    return content;
  }));
  return (name: string) => menu.getByText(name).closest('[role="menuitem"]')!;
}

it("keeps keyboard focus on the same session after pinning and unpinning", async () => {
  const session = { ...restored, workspace: first.path };
  mount({ workspaces: [first], sessions: [session] });
  await ready();
  for (const label of [t.pinSession, t.unpinSession]) {
    const action = (await openRowActions(session.title))(label);
    const menu = action.closest<HTMLElement>('[role="menu"]')!;
    menu.focus();
    fireEvent.keyDown(menu, { key: "p" });
    await waitFor(() => {
      const trigger = rowActions(session.title);
      expect(Boolean(trigger.closest(".pinned-sessions"))).toBe(label === t.pinSession);
      expect(document.activeElement).toBe(trigger);
    });
  }
});

it("moves a session between sidebar project groups without changing its execution directory", async () => {
  const { posts, container } = mount({ workspaces: [{ ...other, active: true, approval_mode_configured: true }, first], sessions: [restored] });
  await ready("/other");
  fireEvent.click((await openRowActions(restored.title))(t.moveSession));
  const dialog = within(await screen.findByRole("dialog", { name: t.moveSessionTitle }));
  expect(dialog.getByText(t.moveSessionHint)).toBeTruthy();
  fireEvent.click(dialog.getByRole("option", { name: first.name }));
  await waitFor(() => expect(rowActions(restored.title).closest(".project-group")?.querySelector(".project-name")?.textContent).toBe(first.name));
  expect(container.querySelector(".project-head.current .project-toggle")?.getAttribute("title")).toBe(other.path);
  expect(posts).toEqual([{ url: `/api/sessions/${restored.id}/project-group`, body: { workspace: first.path } }]);
  expect(localStorage.getItem("willdeep-session-project-groups")).toBeNull();
});

it("shows a project-move failure inside the chooser and keeps the session in place", async () => {
  mount({ workspaces: [{ ...other, active: true, approval_mode_configured: true }, first], sessions: [restored], sessionActionFailure: true });
  await ready("/other");
  fireEvent.click((await openRowActions(restored.title))(t.moveSession));
  const dialog = within(await screen.findByRole("dialog", { name: t.moveSessionTitle }));
  fireEvent.click(dialog.getByRole("option", { name: first.name }));
  expect((await dialog.findByRole("alert")).textContent).toContain(t.sessionActionFailed);
  expect(rowActions(restored.title).closest(".project-group")?.querySelector(".project-name")?.textContent).toBe(other.name);
});

it("keeps relocated sessions visible past the target project's row limit", async () => {
  const native = Array.from({ length: 25 }, (_, index) => ({ ...restored, id: `native-${index}`, title: `Native ${index}`, workspace: first.path, updated_at: 100 + index }));
  const moved = { ...restored, project_workspace: first.path };
  mount({ workspaces: [{ ...first, active: true }, other], sessions: [...native, moved] });
  await ready(first.path);
  expect(rowActions(restored.title).closest(".project-group")?.querySelector(".project-name")?.textContent).toBe(first.name);
});

it("routes actions to a nested row and requires confirmation to delete it", async () => {
  const child = { ...restored, id: "child", title: "Nested conversation", workspace: "/first", parent_session_id: "root" };
  const root = { ...child, id: "root", title: "Root conversation", parent_session_id: undefined };
  const prompt = vi.spyOn(window, "prompt").mockReturnValue("  Renamed child  ");
  const { posts, deletes, requests } = mount({ workspaces: [first], sessions: [root, child] });
  await ready();
  await screen.findByRole("button", { name: t.sessionActionsFor.replace("{title}", child.title), hidden: true });
  expect(rowActions(child.title).closest(".session-row")?.classList.contains("nested")).toBe(true);

  const actions = await openRowActions(child.title);
  const fork = actions(t.forkSession);
  expect(fork.getAttribute("aria-disabled")).toBe("true");
  fireEvent.click(fork);
  expect(posts).toEqual([]);
  fireEvent.click(actions(t.renameSession));
  expect(prompt).toHaveBeenCalledWith(t.renamePrompt, child.title);
  const renamed = "Renamed child";
  await screen.findByRole("button", { name: t.sessionActionsFor.replace("{title}", renamed), hidden: true });

  fireEvent.click((await openRowActions(renamed))(t.pinSession));
  await waitFor(() => expect(rowActions(renamed).closest(".pinned-sessions")).toBeTruthy());
  fireEvent.click((await openRowActions(renamed))(t.unpinSession));
  await waitFor(() => expect(rowActions(renamed).closest(".session-row")?.classList.contains("nested")).toBe(true));

  fireEvent.click((await openRowActions(renamed))(t.archiveSession));
  fireEvent.click((await screen.findByText(`${t.showArchived} (1)`)).closest("button")!);
  expect(rowActions(renamed).closest(".archived-sessions")).toBeTruthy();
  fireEvent.click((await openRowActions(renamed))(t.unarchiveSession));
  await waitFor(() => expect(rowActions(renamed).closest(".archived-sessions")).toBeNull());

  fireEvent.click((await openRowActions(renamed))(t.deleteSession));
  const dialog = within(await screen.findByRole("alertdialog", { name: t.deleteDialogTitle }));
  expect(dialog.getByText(renamed)).toBeTruthy();
  expect(deletes).toEqual([]);
  fireEvent.click(dialog.getByRole("button", { name: t.cancel }));
  await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull());
  fireEvent.click((await openRowActions(renamed))(t.deleteSession));
  fireEvent.click(within(await screen.findByRole("alertdialog")).getByRole("button", { name: t.confirmDelete }));
  await waitFor(() => expect(screen.queryByRole("button", { name: t.sessionActionsFor.replace("{title}", renamed), hidden: true })).toBeNull());
  expect(deletes).toEqual([{ url: "/api/sessions/child", body: { confirmation: "child" } }]);
  expect(posts).toEqual([
    { url: "/api/sessions/child/rename", body: { title: renamed } },
    ...["pin", "unpin", "archive", "unarchive"].map((action) => ({ url: `/api/sessions/child/${action}`, body: {} })),
  ]);
  expect(requests.filter((url) => url === "/api/sessions/child")).toHaveLength(1);
}, 15_000);

it("forks the clicked row while a different conversation is selected", async () => {
  const selected = { ...restored, id: "selected", title: "Selected conversation" };
  const { posts } = mount({ workspaces: [{ ...other, approval_mode_configured: true }], sessions: [selected, restored] });
  await ready("/other");
  fireEvent.click(await screen.findByRole("button", { name: selected.title, hidden: true }));
  await waitFor(() => expect(state().sessionId).toBe(selected.id));
  fireEvent.click((await openRowActions(restored.title))(t.forkSession));
  const dialog = within(await screen.findByRole("dialog", { name: t.forkDialogTitle }));
  expect(dialog.getByText(restored.title)).toBeTruthy();
  expect(state().sessionId).toBe(selected.id);
  fireEvent.click(dialog.getByRole("button", { name: t.forkConfirm }));
  await waitFor(() => expect(state().sessionId).toBe("forked"));
  expect(posts).toEqual([{ url: "/api/sessions/restored/fork", body: {} }]);
});

it("keeps running-session restrictions separate from failures returned by the API", async () => {
  const active = { ...restored, workspace: "/first", active: true };
  const { posts } = mount({ workspaces: [first], sessions: [active], sessionActionFailure: true });
  await ready();
  const menu = await openRowActions(active.title);
  for (const name of [t.renameSession, t.forkSession, t.rewindSession, t.archiveSession, t.deleteSession]) {
    const item = menu(name);
    expect(item.getAttribute("aria-disabled")).toBe("true");
    fireEvent.click(item);
  }
  expect(posts).toEqual([]);
  expect(screen.queryByRole("alert")).toBeNull();
  fireEvent.click(menu(t.pinSession));
  expect((await screen.findByRole("alert", { hidden: true })).textContent).toBe(`${t.sessionActionFailed}: session store unavailable`);
  expect(posts).toEqual([{ url: "/api/sessions/restored/pin", body: {} }]);
});

it("uses icon-only grouping controls, hides leading date/row icons, and moves rewind/export with toast into the row menu", async () => {
  localStorage.setItem("willdeep-session-grouping", "date");
  const recent = { ...restored, updated_at: Math.floor(Date.now() / 1000) };
  const createObjectURL = vi.spyOn(URL, "createObjectURL").mockReturnValue("blob:fixture");
  const revokeObjectURL = vi.spyOn(URL, "revokeObjectURL").mockImplementation(() => {});
  const anchorClick = vi.spyOn(HTMLAnchorElement.prototype, "click").mockImplementation(() => {});
  const { container } = mount({ workspaces: [{ ...other, active: true, approval_mode_configured: true }], sessions: [recent] });
  await screen.findByRole("button", { name: recent.title, hidden: true });

  // 1. Icon-only grouping buttons with accessible names and no visible label text.
  const dateBtn = screen.getByRole("button", { name: t.groupByDate, hidden: true });
  const projectBtn = screen.getByRole("button", { name: t.groupByProject, hidden: true });
  expect(dateBtn.textContent?.trim()).toBe("");
  expect(projectBtn.textContent?.trim()).toBe("");
  expect(dateBtn.querySelector("svg")).toBeTruthy();
  expect(projectBtn.querySelector("svg")).toBeTruthy();

  // 2. Date group header has no calendar svg and session row has no leading chat svg.
  const dateGroupToggle = container.querySelector(".session-date-group .project-toggle")!;
  expect(dateGroupToggle.querySelector("svg")).toBeNull();
  const rowButton = screen.getByRole("button", { name: recent.title, hidden: true });
  expect(rowButton.querySelector(".session-row-icon")).toBeNull();

  // 3. Bottom action bar buttons are removed; rewind & export live in the row action menu.
  expect(screen.queryByRole("button", { name: t.forkSession, hidden: true })).toBeNull();
  expect(screen.queryByRole("button", { name: t.rewindSession, hidden: true })).toBeNull();
  expect(screen.queryByRole("button", { name: t.exportSession, hidden: true })).toBeNull();

  const actions = await openRowActions(recent.title);
  fireEvent.click(actions(t.exportSession));
  const successToast = (await screen.findByText(t.exportSessionSuccess.replace("{title}", recent.title))).closest('[role="status"]');
  expect(successToast).toBeTruthy();
  expect(createObjectURL).toHaveBeenCalled();
  expect(anchorClick).toHaveBeenCalled();
  expect(revokeObjectURL).toHaveBeenCalledWith("blob:fixture");

  fireEvent.click((await openRowActions(recent.title))(t.rewindSession));
  const rewindDialog = await screen.findByRole("alertdialog", { name: t.rewindDialogTitle });
  expect(within(rewindDialog).getByText("First step")).toBeTruthy();
  fireEvent.click(within(rewindDialog).getByRole("button", { name: t.cancel }));

  cleanup();
  mount({ workspaces: [{ ...other, active: true, approval_mode_configured: true }], sessions: [recent], sessionActionFailure: true });
  await waitFor(() => expect(screen.getByRole("button", { name: recent.title, hidden: true })).toBeTruthy());
  fireEvent.click((await openRowActions(recent.title))(t.exportSession));
  const errorToast = (await screen.findByText(/export unavailable/)).closest('[role="alert"]');
  expect(errorToast).toBeTruthy();
});

const runningActivity: RuntimeActivity = {
  tools: [{ id: "read", session_id: "restored", turn_id: "turn", task_id: "task", agent_id: "agent", name: "read_file", status: "completed", started_at_ms: 1, completed_at_ms: 2 },
    { id: "list", session_id: "restored", turn_id: "turn", task_id: "task", agent_id: "agent", name: "list_directory", status: "running", started_at_ms: 3, completed_at_ms: null }],
  artifacts: [], agents: [], tasks: [{ id: "task", session_id: "restored", turn_id: "turn", agent_id: "agent", status: "running", profile: null, elapsed_seconds: 3, exit_code: null, failure_domain: null }],
  gates: [], attention_count: 0,
};

it("opens the affected session from the attention count and describes its pending approval", async () => {
  localStorage.setItem("willdeep.web.last-session./other", "restored");
  const pending = { ...restored, id: "needs-review", title: "Needs review" };
  const activity: RuntimeActivity = {
    ...runningActivity,
    attention_count: 1,
    attention_sessions: [{ session_id: pending.id, title: pending.title, active_turn_id: pending.active_turn_id, reasons: [{ status: "waiting_approval", failure_domain: null, exit_code: null }] }],
  };
  mount({ workspaces: [{ ...other, active: true, approval_mode_configured: true }], sessions: [restored, pending], activity });
  await ready("/other");
  const button = await screen.findByRole("button", { name: `${t.needsAttention} 1` });
  fireEvent.click(button);
  const dialog = await screen.findByRole("dialog", { name: "待处理会话" });
  expect(within(dialog).getByText("等待你审批")).toBeTruthy();
  fireEvent.click(within(dialog).getByRole("button", { name: /Needs review/ }));
  await waitFor(() => expect(state().sessionId).toBe(pending.id));
});

it.each([false, true])("refreshes obsolete partial attention on stream completion without waiting for polling (Desktop: %s)", async (desktopEnabled) => {
  desktop.enabled = desktopEnabled;
  localStorage.setItem("willdeep.web.last-session./other", restored.id);
  const activity: RuntimeActivity = {
    ...runningActivity, tools: [], tasks: [], attention_count: 1,
    attention_sessions: [{
      session_id: restored.id, title: "优化终端软件 README", active_turn_id: null,
      reasons: [{ status: "partial", failure_domain: null, exit_code: null }],
    }],
  };
  let stream!: ReadableStreamDefaultController<Uint8Array>;
  const { container, requests } = mount({
    workspaces: [focusedWorkspace], sessions: [restored], activity,
    history: [{ role: "assistant", content: "工作已完成", attachment_count: 0 }],
    chatResponse: () => new Response(new ReadableStream<Uint8Array>({ start(controller) { stream = controller; } })),
  });
  await screen.findByText("工作已完成");
  const badge = { name: `${t.needsAttention} 1` };
  // Ordinary assistant text (even a completion claim) cannot settle the blocker.
  expect(await screen.findByRole("button", badge)).toBeTruthy();
  const composer = container.querySelector<HTMLTextAreaElement>(".composer-shell textarea")!;
  fireEvent.change(composer, { target: { value: "继续验证" } });
  fireEvent.click(screen.getByRole("button", { name: t.send }));
  await waitFor(() => expect(stream).toBeDefined());
  const event = (type: string) => stream.enqueue(new TextEncoder().encode(`data: ${JSON.stringify({ type, session_id: restored.id, turn_id: "turn" })}\n\n`));
  const activityRequests = () => requests.filter(url => url.startsWith("/api/runtime/activity?")).length;
  const before = activityRequests();
  activity.attention_sessions = [];
  activity.attention_count = 0;
  await act(async () => {
    event("submitted");
    event("completed");
    stream.close();
  });
  await waitFor(() => {
    expect(activityRequests()).toBeGreaterThan(before);
    expect(screen.queryByRole("button", badge)).toBeNull();
  });
});

async function mountRunning(activity = runningActivity, queueFailures = 0) {
  localStorage.setItem("willdeep.web.last-session./other", "restored");
  const view = mount({ workspaces: [{ ...other, active: true, approval_mode_configured: true }], sessions: [{ ...restored, active: true }], activity, queueFailures });
  await ready("/other");
  await waitFor(() => expect(state().sessionId).toBe("restored"));
  await waitFor(() => expect(view.requests.some((url) => url.includes("/api/runtime/activity?"))).toBe(true));
  return { ...view, composer: view.container.querySelector("textarea")! };
}

it.each(["existing session", "new chat"] as const)("navigates Desktop after submission without opening a window or losing the draft (%s)", async (entry) => {
  desktop.enabled = true;
  localStorage.setItem("willdeep.web.last-session./other", restored.id);
  const second = { ...restored, id: "second", title: "Other conversation" };
  const encoder = new TextEncoder();
  let activeSignal: AbortSignal | undefined;
  let stream: ReadableStreamDefaultController<Uint8Array> | undefined;
  const open = vi.spyOn(window, "open").mockReturnValue(null);
  const { container, posts } = mount({
    workspaces: [{ ...other, active: true, approval_mode_configured: true }],
    sessions: [restored, second],
    chatResponse: (signal) => {
      activeSignal = signal;
      return new Response(new ReadableStream<Uint8Array>({ start(controller) {
        stream = controller;
        signal.addEventListener("abort", () => controller.error(signal.reason), { once: true });
      } }));
    },
  });
  await waitFor(() => expect(state().sessionId).toBe(restored.id));
  const composer = container.querySelector("textarea")!;
  fireEvent.change(composer, { target: { value: "Submit a turn" } });
  fireEvent.keyDown(composer, { key: "Enter" });
  await waitFor(() => expect(activeSignal).toBeDefined());

  fireEvent.change(composer, { target: { value: "Keep this new draft" } });
  if (entry === "new chat") fireEvent(window, new CustomEvent("willdeep-desktop-new-session"));
  else fireEvent.click(screen.getByRole("button", { name: second.title, hidden: true }));
  expect(activeSignal?.aborted).toBe(false);
  expect(state().sessionId).toBe(restored.id);
  // Resolve the server acknowledgement in the same React test turn as
  // the resulting stream teardown and deferred Desktop navigation.
  await act(async () => {
    stream?.enqueue(encoder.encode(`data: ${JSON.stringify({ type: "submitted", session_id: restored.id, turn_id: "turn" })}\n\n`));
  });
  await waitFor(() => expect(state().sessionId).toBe(entry === "new chat" ? null : second.id));
  expect(screen.queryByRole("dialog")).toBeNull();
  expect(activeSignal?.aborted).toBe(true);
  expect(composer.value).toBe("");

  fireEvent.click(screen.getByRole("button", { name: restored.title, hidden: true }));
  await waitFor(() => expect(state().sessionId).toBe(restored.id));
  expect(composer.value).toBe("Keep this new draft");
  expect(posts.map((post) => post.url)).toEqual(["/api/chat/stream"]);
  expect(open).not.toHaveBeenCalled();
});

const referenceFile: Reference = { kind: "file", name: "src/中文 file.rs", value: '@file:"src/中文 file.rs"' };
const referenceAgent: Reference = { kind: "agent", name: "Reviewer", value: "@agent:reviewer" };

async function selectReferenceAt(composer: HTMLTextAreaElement, text: string, cursor: number, entry: Reference, byKeyboard = false) {
  fireEvent.change(composer, { target: { value: text, selectionStart: cursor, selectionEnd: cursor } });
  const option = await screen.findByRole("option", { name: entry.name });
  if (byKeyboard) fireEvent.keyDown(composer, { key: "Enter" });
  else fireEvent.click(option);
  await screen.findByRole("button", { name: t.removeReference.replace("{name}", entry.name) });
}

it.each([
  ["agy", "ag", "Enter"], ["codex", "cod", "click"], ["claude", "claude", "Tab"],
])("inserts and sends the selected external executor %s", async (executor, query, key) => {
  const external: Reference = { kind: "external", name: executor === "claude" ? "Claude Code" : executor, value: `@external:${executor}` };
  const { posts, container, requests } = mount({ workspaces: [first], references: [external, referenceAgent] });
  await ready();
  const composer = container.querySelector("textarea")!;
  const cursor = query.length + 1;
  fireEvent.change(composer, { target: { value: `@${query} 检查日志`, selectionStart: cursor, selectionEnd: cursor } });
  const option = await screen.findByRole("option", { name: external.name });
  expect(requests.some(url => url.includes(`reference_query=${query}`))).toBe(true);
  expect(screen.getByRole("option", { name: referenceAgent.name })).toBeTruthy();
  expect(option.getAttribute("aria-selected")).toBe("true");
  if (key === "click") fireEvent.click(option);
  else fireEvent.keyDown(composer, { key });
  await screen.findByRole("button", { name: t.removeReference.replace("{name}", external.name) });
  expect(posts).toHaveLength(0);
  fireEvent.click(screen.getByRole("button", { name: t.send }));
  await waitFor(() => expect(posts).toHaveLength(1));
  expect(posts[0].body.prompt).toBe(`@external:${executor} 检查日志`);
});

it("distinguishes a failed reference search from an empty one without sending the draft", async () => {
  const { posts, container } = mount({ workspaces: [first], referenceFailure: "claude" });
  await ready();
  const composer = container.querySelector("textarea")!;
  const menu = () => container.querySelector(".reference-suggestions")?.textContent;
  fireEvent.change(composer, { target: { value: "@claude" } });
  await waitFor(() => expect(menu()).toBe(t.loadFailed));
  fireEvent.keyDown(composer, { key: "Enter" });
  expect(composer.value).toBe("@claude");
  fireEvent.change(composer, { target: { value: "@missing" } });
  await waitFor(() => expect(menu()).toBe(t.noReferences));
  expect(posts).toHaveLength(0);
});

it("sends an executor and a quoted file reference together only after submit", async () => {
  const external: Reference = { kind: "external", name: "codex", value: "@external:codex" };
  const { posts, container } = mount({ workspaces: [first], references: [external, referenceFile] });
  await ready();
  const composer = container.querySelector("textarea")!;
  await selectReferenceAt(composer, "@cod", 4, external, true);
  const text = "检查 @src";
  await selectReferenceAt(composer, text, text.length, referenceFile);
  expect(posts).toHaveLength(0);
  fireEvent.click(screen.getByRole("button", { name: t.send }));
  await waitFor(() => expect(posts).toHaveLength(1));
  expect(posts[0].body.prompt).toBe(`${external.value} 检查 ${referenceFile.value}`);
});

it("removes a selected file as one unit with Backspace, then sends the full reference in place", async () => {
  const { posts, container } = mount({ workspaces: [first], references: [referenceFile] });
  await ready();
  const composer = container.querySelector("textarea")!;
  const text = "比较 @src 后文";
  const cursor = text.indexOf(" 后文");
  await selectReferenceAt(composer, text, cursor, referenceFile, true);
  expect(composer.value).toBe("比较  后文");
  composer.setSelectionRange(3, 3);
  expect(fireEvent.keyDown(composer, { key: "Backspace" })).toBe(false);
  expect(screen.queryByRole("button", { name: t.removeReference.replace("{name}", referenceFile.name) })).toBeNull();
  expect(composer.value).toBe("比较  后文");
  await selectReferenceAt(composer, text, cursor, referenceFile);
  fireEvent.click(screen.getByRole("button", { name: t.send }));
  await waitFor(() => expect(posts).toHaveLength(1));
  expect(posts[0].body.prompt).toBe(`比较 ${referenceFile.value} 后文`);
});

it("keeps a reference-only draft through queue failure and clears it when accepted", async () => {
  localStorage.setItem("willdeep.web.last-session./other", restored.id);
  const { container, posts } = mount({ workspaces: [{ ...other, active: true, approval_mode_configured: true }], sessions: [restored], queueFailures: 1, references: [referenceAgent] });
  await waitFor(() => expect(state().sessionId).toBe(restored.id));
  const composer = container.querySelector("textarea")!;
  await selectReferenceAt(composer, "@rev", 4, referenceAgent);
  expect(composer.value).toBe("");
  fireEvent.keyDown(composer, { key: "Enter", ctrlKey: true });
  await screen.findByText(/queue unavailable/);
  expect(screen.getByRole("button", { name: t.removeReference.replace("{name}", referenceAgent.name) })).toBeTruthy();
  fireEvent.keyDown(composer, { key: "Enter", ctrlKey: true });
  await screen.findByText(/已保存到待发队列/);
  expect(posts).toHaveLength(2);
  expect(posts[0].body.prompt).toBe(referenceAgent.value);
  expect(posts[1].body).toEqual(posts[0].body);
  expect(screen.queryByRole("button", { name: t.removeReference.replace("{name}", referenceAgent.name) })).toBeNull();
});

const videoPlugin: PluginView = {
  id: "fixture-video", name: "Video plugin", version: "1.0.0", description: null, source: "fixture", enabled: true,
  approval_gap: null, permissions: [], inferred_permissions: [], mcp_servers: [], destinations: [], settings: [], unsupported: [], file_pickers: [],
  commands: [{ id: "open", title: "Open fixture video studio", icon: null, handler: "host" }], menus: { "composer.more": ["open"] },
};

it("refreshes the desktop plugin menu when returning from another window", async () => {
  desktop.enabled = true;
  const plugins: PluginView[] = [];
  const { requests } = mount({ workspaces: [first], plugins });
  await ready();
  await waitFor(() => expect(requests).toContain("/api/plugins?locale=zh-CN"));
  expect(screen.queryByRole("button", { name: t.pluginComposerMore })).toBeNull();
  try {
    act(() => focusManager.setFocused(false));
    plugins.push(videoPlugin);
    act(() => focusManager.setFocused(true));
    await screen.findByRole("button", { name: t.pluginComposerMore });
  } finally {
    act(() => focusManager.setFocused(undefined));
  }
});

it.each([false, true])("the composer plus opens the filtered file picker with a plugin installed (Desktop: %s)", async (desktopEnabled) => {
  desktop.enabled = desktopEnabled;
  const { posts, container } = mount({ workspaces: [first], plugins: [videoPlugin] });
  await ready();
  const picker = container.querySelector<HTMLInputElement>('input[type="file"]')!;
  const open = vi.spyOn(picker, "click").mockImplementation(() => undefined);
  await screen.findByRole("button", { name: t.pluginComposerMore });
  fireEvent.click(screen.getByRole("button", { name: t.composerAddFiles }));
  expect(open).toHaveBeenCalledOnce();
  expect(picker.accept.split(",")).toEqual(expect.arrayContaining([".png", ".jpg", ".pdf"]));
  expect(picker.multiple).toBe(true);
  expect(screen.queryByText("Open fixture video studio")).toBeNull();
  const oversized = new File([new Uint8Array(700 * 1024 + 1)], "large.pdf", { type: "application/pdf" });
  fireEvent.change(picker, { target: { files: [oversized] } });
  const error = await screen.findByText(/large\.pdf.*700 KiB/);
  expect(error.closest(".composer-shell")).not.toBeNull();

  const content = "Selected from disk";
  const file = new File([content], "notes.txt", { type: "text/plain" });
  Object.defineProperty(file, "arrayBuffer", { value: () => Promise.resolve(new TextEncoder().encode(content).buffer) });
  fireEvent.change(picker, { target: { files: [file] } });
  await screen.findByText("notes.txt");
  fireEvent.click(screen.getByRole("button", { name: t.send }));
  await waitFor(() => expect(posts).toHaveLength(1));
  expect(posts[0].body.attachments).toEqual([{ kind: "text", name: "notes.txt", content }]);
});

it("releases the new session's file picker while the old read is pending", async () => {
  const second = { ...restored, id: "second-draft", title: "Second draft" };
  localStorage.setItem("willdeep.web.last-session./other", restored.id);
  const { container } = mount({ workspaces: [{ ...other, active: true, approval_mode_configured: true }], sessions: [restored, second] });
  await waitFor(() => expect(state().sessionId).toBe(restored.id));
  const picker = container.querySelector<HTMLInputElement>('input[type="file"]')!;
  const content = new TextEncoder().encode("Notes for a conversation").buffer;
  let finishOld!: (bytes: ArrayBuffer) => void;
  let finishNew!: (bytes: ArrayBuffer) => void;
  const oldFile = new File([content], "old.txt", { type: "text/plain" });
  const newFile = new File([content], "new.txt", { type: "text/plain" });
  Object.defineProperty(oldFile, "arrayBuffer", { value: () => new Promise<ArrayBuffer>((resolve) => { finishOld = resolve; }) });
  Object.defineProperty(newFile, "arrayBuffer", { value: () => new Promise<ArrayBuffer>((resolve) => { finishNew = resolve; }) });
  fireEvent.change(picker, { target: { files: [oldFile] } });
  await screen.findByText(t.composerReadingFiles);
  fireEvent.click(screen.getByRole("button", { name: second.title, hidden: true }));
  await waitFor(() => expect(state().sessionId).toBe(second.id));
  expect((screen.getByRole("button", { name: t.composerAddFiles }) as HTMLButtonElement).disabled).toBe(false);
  fireEvent.change(picker, { target: { files: [newFile] } });
  await act(async () => finishOld(content));
  expect(screen.getByText(t.composerReadingFiles)).toBeTruthy();
  await act(async () => finishNew(content));
  await screen.findByText("new.txt");
  expect(screen.queryByText("old.txt")).toBeNull();
});

it.each([false, true])("keeps a user's draft when a plugin sends a message (running: %s)", async (active) => {
  const destination = {
    id: "studio", qualified_id: `${videoPlugin.id}:studio`, title: "Fixture studio", icon: null,
    main_page: "index.html", page_runtime: "localWeb" as const, page_url: "about:blank", page_server: null,
    sidebar: null, toolbar_commands: [], default_pinned: true, pinned_order: null, show_in_rail: null,
  };
  const plugin = { ...videoPlugin, destinations: [destination] };
  const event = { session_id: restored.id, turn_id: "plugin-turn" };
  localStorage.setItem("willdeep.web.last-session./other", restored.id);
  const { container, posts } = mount({
    workspaces: [{ ...other, active: true, approval_mode_configured: true }],
    sessions: [{ ...restored, active }], plugins: [plugin], chatResponse: () => new Response(
      `data: ${JSON.stringify({ ...event, type: "submitted" })}\n\ndata: ${JSON.stringify({ ...event, type: "completed", text: "Fixture complete" })}\n\n`,
    ),
  });
  await ready("/other");
  await waitFor(() => expect(state().sessionId).toBe(restored.id));
  const draft = "My own draft";
  const composer = container.querySelector("textarea")!;
  fireEvent.change(composer, { target: { value: draft } });
  fireEvent.paste(composer, { clipboardData: { files: [], items: [], getData: () => pastedAttachmentText } });
  const attachmentName = `${t.pastedText}-1.txt`;
  await screen.findByText(attachmentName);
  fireEvent.click(await screen.findByRole("button", { name: destination.title }));
  const frame = container.querySelector<HTMLIFrameElement>("iframe.plugin-frame");
  if (!frame) throw new Error("Expected the plugin frame to be mounted");
  expect(frame.title).toBe(destination.title);
  const text = "Summarize the studio notes";
  act(() => {
    window.dispatchEvent(new MessageEvent("message", {
      source: frame.contentWindow, origin: "null", data: { __willdeep: 1, type: "chatSend", requestID: "fixture", text },
    }));
  });
  await waitFor(() => expect(posts).toHaveLength(1));
  expect(posts[0]).toMatchObject({ url: active ? `/api/sessions/${restored.id}/queue` : "/api/chat/stream", body: { prompt: text, attachments: [] } });
  await screen.findByText(attachmentName);
  expect(container.querySelector("textarea")?.value).toBe(draft);
});

it.each([false, true])("checks the full UTF-8 request before submission (queue: %s)", async (queue) => {
  localStorage.setItem("willdeep.web.last-session./other", restored.id);
  const { container, posts } = mount({ workspaces: [{ ...other, active: true, approval_mode_configured: true }], sessions: [restored] });
  await waitFor(() => expect(state().sessionId).toBe(restored.id));
  const composer = container.querySelector("textarea")!;
  fireEvent.change(composer, { target: { value: "字".repeat(350_000) } });
  fireEvent.keyDown(composer, { key: "Enter", ctrlKey: queue });
  await screen.findByText(/请求大小上限/);
  expect(posts).toHaveLength(0);
  expect(composer.value).toHaveLength(350_000);
});

const inlinePastedText = "😀\n字\n".repeat(256);
const pastedAttachmentText = `${inlinePastedText}字`;

it("lets the browser paste 1024 Unicode characters directly into the composer", async () => {
  const { container } = mount({ workspaces: [first] });
  await ready();
  const composer = container.querySelector("textarea")!;
  expect(fireEvent.paste(composer, { clipboardData: { files: [], items: [], getData: () => inlinePastedText } })).toBe(true);
  expect(screen.queryByText(`${t.pastedText}-1.txt`)).toBeNull();
});

function withoutRandomUUID() {
  const platformCrypto = globalThis.crypto;
  vi.stubGlobal("crypto", { getRandomValues: platformCrypto.getRandomValues.bind(platformCrypto) });
  expect("randomUUID" in globalThis.crypto).toBe(false);
}

it.each(["Enter", "button"])("%s submits chat with attachments when randomUUID is unavailable", async (trigger) => {
  withoutRandomUUID();
  const { posts, container } = mount({ workspaces: [first] });
  await ready();
  const composer = container.querySelector("textarea")!;
  fireEvent.change(composer, { target: { value: "HTTP send regression" } });
  fireEvent.paste(composer, { clipboardData: { files: [], items: [], getData: () => pastedAttachmentText } });
  if (trigger === "Enter") fireEvent.keyDown(composer, { key: "Enter" });
  else fireEvent.click(screen.getByRole("button", { name: t.send }));
  await waitFor(() => expect(posts).toHaveLength(1));
  expect(posts[0]).toMatchObject({ url: "/api/chat/stream", body: { prompt: "HTTP send regression", workspace: "/first", attachments: [{ kind: "text", content: pastedAttachmentText }] } });
  expect(posts[0].body.request_id).toMatch(/^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/);
});

it("keeps a goal set while a chat request is awaiting its submitted event", async () => {
  localStorage.setItem("willdeep.web.last-session./other", restored.id);
  let finishChat!: (response: Response) => void;
  const chatResponse = new Promise<Response>((resolve) => { finishChat = resolve; });
  const { posts, container } = mount({ workspaces: [{ ...other, active: true, approval_mode_configured: true }], sessions: [restored], goalStatement: "旧目标", chatResponse });
  await waitFor(() => expect(state().sessionId).toBe(restored.id));
  const composer = container.querySelector("textarea")!;
  fireEvent.change(composer, { target: { value: "开始聊天" } });
  fireEvent.keyDown(composer, { key: "Enter" });
  await waitFor(() => expect(posts).toHaveLength(1));
  expect(screen.getByRole("button", { name: t.stop })).toBeTruthy();

  fireEvent.change(composer, { target: { value: "/goal 完成当前任务" } });
  fireEvent.keyDown(composer, { key: "Enter" });
  await waitFor(() => expect(JSON.parse(localStorage.getItem(`willdeep.web.goal.${restored.id}`) ?? "null")).toMatchObject({ enabled: true, text: "完成当前任务" }));
  expect(screen.queryByRole("checkbox", { name: t.goalMode })).toBeNull();

  const event = { session_id: restored.id, turn_id: "goal-turn" };
  finishChat(new Response(`data: ${JSON.stringify({ ...event, type: "submitted" })}\n\ndata: ${JSON.stringify({ ...event, type: "completed", text: "本轮完成" })}\n\n`));
  await screen.findByRole("button", { name: t.send });
  expect(JSON.parse(localStorage.getItem(`willdeep.web.goal.${restored.id}`) ?? "null")).toMatchObject({ enabled: true, text: "完成当前任务" });
  fireEvent.change(composer, { target: { value: "/goal off" } });
  fireEvent.keyDown(composer, { key: "Enter" });
  expect(JSON.parse(localStorage.getItem(`willdeep.web.goal.${restored.id}`) ?? "null")).toMatchObject({ enabled: false, text: "完成当前任务" });
  fireEvent.change(composer, { target: { value: "/goal" } });
  fireEvent.keyDown(composer, { key: "Enter" });
  expect(JSON.parse(localStorage.getItem(`willdeep.web.goal.${restored.id}`) ?? "null")).toMatchObject({ enabled: true, text: "完成当前任务" });
});

it.each([false, true])("ordinary Enter durably queues a running session (randomUUID missing: %s)", async (missingUUID) => {
  if (missingUUID) withoutRandomUUID();
  const { posts, composer } = await mountRunning();
  fireEvent.change(composer, { target: { value: "现在进度如何" } });
  fireEvent.keyDown(composer, { key: "Enter" });
  await waitFor(() => expect(posts).toHaveLength(1));
  expect(posts[0]).toMatchObject({ url: "/api/sessions/restored/queue", body: { prompt: "现在进度如何", session_id: "restored" } });
  const notice = await screen.findByText(/已保存到待发队列，尚未交给当前模型/);
  expect(notice.textContent).toContain("正在执行: list_directory");
  expect(notice.textContent).toContain("最近完成: read_file");
  expect(composer.value).toBe("");
});

it.each(["approval", "question"] as const)("ordinary Enter retains input and opens the existing %s without queueing or resolving it", async (kind) => {
  const gate: RuntimeGate = kind === "approval"
    ? { kind, id: "pending", task_id: "task", description: "读取项目目录", always_allow_available: false, parked: true }
    : { kind, id: "pending", task_id: "task", question: "选择哪个目录？", options: [], multi_select: false, parked: true };
  const { posts, composer } = await mountRunning({ ...runningActivity, gates: [gate] });
  await screen.findByText(gate.kind === "approval" ? gate.description : gate.question);
  fireEvent.change(composer, { target: { value: "先告诉我进度" } });
  fireEvent.keyDown(composer, { key: "Enter" });
  const notice = await screen.findByText(/输入与附件已保留；请处理待确认项/);
  expect(notice.textContent).toContain(kind === "approval" ? "等待审批: 读取项目目录" : "等待回答: 选择哪个目录？");
  expect(composer.value).toBe("先告诉我进度");
  expect(document.activeElement?.id).toBe("runtime-gate-pending");
  expect(posts).toEqual([]);
});

it.each(["metaKey", "ctrlKey"])("%s+Enter explicitly queues while approval is pending", async (modifier) => {
  const gate: RuntimeGate = { kind: "approval", id: "pending", task_id: "task", description: "读取目录", always_allow_available: false, parked: true };
  const { posts, composer } = await mountRunning({ ...runningActivity, gates: [gate] });
  await screen.findByText(gate.description);
  fireEvent.change(composer, { target: { value: "稍后处理" } });
  fireEvent.keyDown(composer, { key: "Enter", [modifier]: true });
  await screen.findByText(/已保存到待发队列，尚未交给当前模型/);
  expect(posts.map((post) => post.url)).toEqual(["/api/sessions/restored/queue"]);
  expect(posts[0].body.prompt).toBe("稍后处理");
  expect(composer.value).toBe("");
  expect(screen.getByRole("button", { name: t.allowOnce })).toBeTruthy();
});

it.each([false, true])("failed queue submission preserves draft, attachments and request identity (randomUUID missing: %s)", async (missingUUID) => {
  if (missingUUID) withoutRandomUUID();
  const { posts, composer } = await mountRunning(runningActivity, 1);
  fireEvent.change(composer, { target: { value: "带附件检查进度" } });
  fireEvent.paste(composer, { clipboardData: { files: [], items: [], getData: () => pastedAttachmentText } });
  fireEvent.keyDown(composer, { key: "Enter" });
  await screen.findByText(/queue unavailable/);
  expect(composer.value).toBe("带附件检查进度");
  expect(screen.getByText(new RegExp(queueText("failed", "zh-CN")))).toBeTruthy();
  fireEvent.keyDown(composer, { key: "Enter" });
  await screen.findByText(/已保存到待发队列，尚未交给当前模型/);
  expect(posts).toHaveLength(2);
  expect(posts[1].body).toEqual(posts[0].body);
  expect(posts[0].body.attachments).toEqual([{ kind: "text", name: `${t.pastedText}-1.txt`, content: pastedAttachmentText }]);
  expect(composer.value).toBe("");
});

const selectionReply = "Before read exactly after";
const selectedPassage = " read exactly ";

async function mountTranscript(chatResponse?: (signal: AbortSignal) => Response) {
  const second = { ...restored, id: "other-chat", title: "Other conversation" };
  localStorage.setItem("willdeep.web.last-session./other", restored.id);
  const view = mount({
    workspaces: [{ ...other, active: true, approval_mode_configured: true }],
    sessions: [restored, second], history: [{ role: "assistant", content: `${selectionReply}\n\n[Other link](#fixture)`, attachment_count: 0 }], chatResponse,
  });
  const message = await screen.findByText(selectionReply);
  const viewport = screen.getByRole("region", { name: t.chatTranscript });
  const composer = view.container.querySelector("textarea")!;
  return { ...view, message, viewport, composer, second };
}

function selectPassage(message: HTMLElement) {
  const range = document.createRange();
  const start = selectionReply.indexOf(selectedPassage);
  range.setStart(message.firstChild!, start);
  range.setEnd(message.firstChild!, start + selectedPassage.length);
  Object.defineProperty(range, "getBoundingClientRect", { value: () => new DOMRect() });
  const selection = window.getSelection()!;
  fireEvent(message, new MouseEvent("pointerdown", { bubbles: true, button: 0 }));
  selection.removeAllRanges();
  selection.addRange(range);
  fireEvent(message, new MouseEvent("pointerup", { bubbles: true, button: 0 }));
  return selection;
}

it("copies the exact selection without a plugin or removing the user's highlight", async () => {
  const user = userEvent.setup();
  const { message, posts } = await mountTranscript();
  const selection = selectPassage(message);
  await user.click(within(screen.getByRole("group", { name: t.chatSelectionActions })).getByRole("button", { name: t.copyCode }));
  await screen.findByText(t.copiedCode);
  expect(await navigator.clipboard.readText()).toBe(selectedPassage);
  expect(selection.toString()).toBe(selectedPassage);
  expect(posts).toEqual([]);
});

it("preserves indentation, blank lines, and long selections in Markdown quotes", () => {
  const longLine = "x".repeat(4001);
  expect(appendSelectionQuote("Original\n\n", `  first  \n\n${longLine}`)).toBe(`Original\n\n>   first  \n> \n> ${longLine}\n\n`);
});

it("allows keyboard activation and quotes the selection into the current draft without sending", async () => {
  const user = userEvent.setup();
  const { message, viewport, composer, posts } = await mountTranscript();
  fireEvent.change(composer, { target: { value: "Keep this draft\n" } });
  viewport.focus();
  selectPassage(message);
  await user.keyboard("{Shift>}{F10}{/Shift}");
  const actions = within(screen.getByRole("group", { name: t.chatSelectionActions }));
  expect(document.activeElement).toBe(actions.getByRole("button", { name: t.copyCode }));
  await user.tab();
  expect(document.activeElement).toBe(actions.getByRole("button", { name: t.chatAddToTask }));
  await user.keyboard("{Enter}");
  expect(composer.value).toBe(`Keep this draft\n\n> ${selectedPassage}\n\n`);
  await waitFor(() => expect(document.activeElement).toBe(composer));
  expect(composer.selectionStart).toBe(composer.value.length);
  expect(state().sessionId).toBe(restored.id);
  expect(posts).toEqual([]);
});

it.each(["/model local", "/name example", "/permissions smart", "/goal finish"])("submits a quoted %s draft as chat text", async (draft) => {
  const { message, composer, posts } = await mountTranscript();
  const quoted = appendSelectionQuote(draft, selectedPassage);
  fireEvent.change(composer, { target: { value: draft } });
  selectPassage(message);
  fireEvent.click(screen.getByRole("button", { name: t.chatAddToTask }));
  expect(composer.value).toBe(quoted);
  expect(posts).toEqual([]);
  fireEvent.keyDown(composer, { key: "Enter" });
  await waitFor(() => expect(posts).toMatchObject([{ url: "/api/chat/stream", body: { prompt: quoted.trim(), session_id: restored.id } }]));
});

it("dismisses selection actions when the live range shrinks to whitespace", async () => {
  const { message } = await mountTranscript();
  const selection = selectPassage(message);
  expect(screen.getByRole("group", { name: t.chatSelectionActions })).toBeTruthy();
  const range = selection.getRangeAt(0);
  range.setEnd(range.startContainer, range.startOffset + 1);
  fireEvent(document, new Event("selectionchange"));
  expect(selection.toString()).toBe(" ");
  expect(screen.queryByRole("group", { name: t.chatSelectionActions })).toBeNull();
});

it("dismisses selection actions on nested scroll and keeps the highlight", async () => {
  const { message } = await mountTranscript();
  const selection = selectPassage(message);
  expect(screen.getByRole("group", { name: t.chatSelectionActions })).toBeTruthy();
  fireEvent.scroll(message);
  expect(screen.queryByRole("group", { name: t.chatSelectionActions })).toBeNull();
  expect(selection.toString()).toBe(selectedPassage);
});

it("preserves the native context menu of an unrelated link", async () => {
  const { message } = await mountTranscript();
  const link = screen.getByRole("link", { name: "Other link" });
  link.focus();
  const selection = selectPassage(message);
  expect(selection.toString()).toBe(selectedPassage);
  expect(fireEvent.keyDown(link, { shiftKey: true, key: "F10" })).toBe(true);
  expect(fireEvent.contextMenu(link)).toBe(true);
  expect(document.activeElement).toBe(link);
  expect(fireEvent.contextMenu(message)).toBe(false);
});

it("dismisses selection controls on scroll, Escape, and session change", async () => {
  const { message, viewport, second } = await mountTranscript();
  const selection = selectPassage(message);
  expect(screen.getByRole("group", { name: t.chatSelectionActions })).toBeTruthy();
  fireEvent.scroll(viewport);
  expect(screen.queryByRole("group", { name: t.chatSelectionActions })).toBeNull();
  expect(selection.toString()).toBe(selectedPassage);

  viewport.focus();
  fireEvent.keyDown(viewport, { key: "F10", shiftKey: true });
  fireEvent.keyDown(document.activeElement!, { key: "Escape" });
  expect(document.activeElement).toBe(viewport);
  expect(screen.queryByRole("group", { name: t.chatSelectionActions })).toBeNull();

  selectPassage(message);
  fireEvent.click(screen.getByRole("button", { name: second.title, hidden: true }));
  await waitFor(() => expect(state().sessionId).toBe(second.id));
  expect(screen.queryByRole("group", { name: t.chatSelectionActions })).toBeNull();
});

it("shows the rocket only away from the bottom and resumes following assistant output after a jump", async () => {
  let stream!: ReadableStreamDefaultController<Uint8Array>;
  const resizeCallbacks = new Map<Element, () => void>();
  vi.stubGlobal("ResizeObserver", class {
    constructor(private callback: () => void) {}
    observe(target: Element) { resizeCallbacks.set(target, this.callback); }
    unobserve() {}
    disconnect() {}
  });
  const { viewport, composer } = await mountTranscript(() => new Response(new ReadableStream<Uint8Array>({ start(controller) { stream = controller; } })));
  const content = viewport.querySelector(".chat-timeline")!.parentElement!;
  let height = 1000;
  let top = 600;
  Object.defineProperties(viewport, {
    scrollHeight: { get: () => height },
    clientHeight: { value: 300 },
    scrollTop: { get: () => top, set: (value: number) => { top = Math.min(value, height - viewport.clientHeight); } },
  });
  const latest = () => screen.queryByRole("button", { name: t.chatJumpToLatest });
  fireEvent.scroll(viewport);
  expect(latest()).toBeNull();

  fireEvent.change(composer, { target: { value: "Continue the fixture reply" } });
  fireEvent.click(screen.getByRole("button", { name: t.send }));
  await waitFor(() => expect(stream).toBeDefined());
  top = 400;
  fireEvent.scroll(viewport);
  expect(latest()).toBeTruthy();

  const event = (payload: object) => stream.enqueue(new TextEncoder().encode(`data: ${JSON.stringify(payload)}\n\n`));
  height = 1300;
  event({ type: "assistant_text_delta", text: "While browsing history" });
  await screen.findByText("While browsing history");
  expect(top).toBe(400);

  fireEvent.click(latest()!);
  expect(top).toBe(1000);
  expect(latest()).toBeNull();
  expect(document.activeElement).toBe(viewport);

  event({ type: "assistant_text_delta", text: " and after the jump" });
  await screen.findByText("While browsing history and after the jump");
  height = 1600;
  act(() => resizeCallbacks.get(content)!());
  expect(top).toBe(1300);
  expect(latest()).toBeNull();

  top = 950;
  fireEvent.scroll(viewport);
  height = 1900;
  act(() => resizeCallbacks.get(content)!());
  expect(top).toBe(950);
  expect(latest()).toBeTruthy();

  // Even a small upward scroll (< 80px) from the bottom must immediately stop snapping back.
  fireEvent.click(latest()!);
  expect(top).toBe(1600);
  top = 1570;
  fireEvent.scroll(viewport);
  height = 2000;
  act(() => resizeCallbacks.get(content)!());
  expect(top).toBe(1570);
  stream.close();
});

it("clears the loading banner once a running session mounts and localizes model_request_started", async () => {
  let stream!: ReadableStreamDefaultController<Uint8Array>;
  const activeSession = { ...restored, workspace: first.path, active: true, active_turn_id: "turn-live" };
  const { container } = mount({
    sessions: [activeSession],
    history: [{ role: "user", content: "Live question", attachment_count: 0 }],
    sessionStream: () => new Response(new ReadableStream<Uint8Array>({ start(controller) { stream = controller; } })),
  });
  await screen.findByText("Live question");
  await waitFor(() => expect(stream).toBeDefined());
  expect(screen.queryByText(t.sessionLoading)).toBeNull();
  const enqueue = (payload: object) => stream.enqueue(new TextEncoder().encode(`data: ${JSON.stringify(payload)}\n\n`));
  enqueue({ type: "model_request_started" });
  expect(await screen.findByText(t.waitingModel)).toBeTruthy();
  expect(container.textContent).not.toContain("model_request_started");
  stream.close();
});
