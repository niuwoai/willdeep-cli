// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { AutomationManager } from "./AutomationManager";
import { ScheduleManager } from "./ScheduleManager";
import { messages, type Language } from "./i18n";
import {
  canResume, newAutomation, parseArgv, repositoryLink, safePath, safeText,
  type Approval, type Item, type Operation, type Run, type View,
} from "./automationTypes";

const workspaces = [{ id: "one", path: "/work/a #1&b", name: "alpha" }, { id: "two", path: "/work/b", name: "beta" }];
const workspace = workspaces[0].path;
const binding = { host: "github.com", repo: "example/repo", branch: "trunk", login: "maintainer", base_sha: "a".repeat(40) };
const item: Item = {
  issue: { number: 17, title: "Sample issue", url: "https://github.com/example/repo/issues/17", blocked: false },
  classification: "ready", base_sha: binding.base_sha, fingerprint: "first", files: ["model-suggested.ts"],
  brief: { trigger: "", current: "", expected: "", impact: "", references: "", scope: "", verification: '["node","untrusted.js"]', done: "", escalate: "" },
};
const config = { ...newAutomation(), revision: 5 };
const approval: Approval = {
  files: ["src/one.ts", "src/one.test.ts"], test_files: ["src/one.test.ts"], command: ["yarn", "test"],
  expected_failure: "bad value", allow_push: false, allow_pr: false, exclusive_writer: false,
};
const run: Run = {
  id: "00000000-0000-4000-8000-000000000001", number: 17, revision: 5, generation: 6, intent: null, approval,
  status: "running", stage: "test", message: "testing", repairs: 1, events: [{ at: 100, stage: "checkout", message: "prepared" }],
  branch: "repair-17", head_sha: "c".repeat(40), base_sha: binding.base_sha, pr_url: "", updated_at: 200, tokens: 1000,
};
type Body = Operation & { workspace: string; request_id: string };
let view: View;
let workspaceViews: Record<string, View | Response>;
let posts: Body[];
let client: QueryClient;
let postResponse: () => Response;
const confirm = vi.fn(() => true);
const dirty = vi.fn();
const json = (value: unknown, status = 200) => new Response(JSON.stringify(value), { status, headers: { "Content-Type": "application/json" } });
const button = (name: string | RegExp) => screen.getByRole("button", { name });
const click = (name: string | RegExp) => fireEvent.click(button(name));
const change = (label: string, value: string) => fireEvent.change(screen.getByLabelText(label), { target: { value } });
function setup(language: Language = "zh-CN", throughSchedules = false) {
  const props = { language, workspace, workspaces, onDirty: dirty };
  render(<QueryClientProvider client={client}>{throughSchedules
    ? <ScheduleManager {...props} messages={messages[language]} onOpenSession={vi.fn()} />
    : <AutomationManager {...props} />}</QueryClientProvider>);
}
async function begin() {
  setup();
  fireEvent.click(await screen.findByText("Sample issue"));
  click("设置修复范围");
}
function fill() {
  change("允许修改的文件", approval.files.join("\n"));
  change("用于复现的测试文件", approval.test_files[0]);
  change("可信测试命令（JSON 参数数组）", JSON.stringify(approval.command));
  change("旧版本预期失败的关键字", approval.expected_failure);
}
async function refresh(path = workspace) {
  await client.invalidateQueries({ queryKey: ["automations", path] });
}
function setWorkspaceView(next: View) {
  view = next;
  workspaceViews[workspace] = next;
}
beforeEach(() => {
  view = { binding, config, items: [item], runs: [], scan: null };
  workspaceViews = { [workspace]: view, [workspaces[1].path]: { ...view, binding: { ...binding, repo: "example/beta" } } };
  posts = []; postResponse = () => json(view);
  client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  vi.stubGlobal("confirm", confirm);
  vi.stubGlobal("fetch", vi.fn(async (url: string, init?: RequestInit) => {
    if (url === "/api/settings/model-routing") return json({ providers: [] });
    if (url.startsWith("/api/schedules/models?")) return json({ models: ["model"] });
    if (url === "/api/schedules") return json({ tasks: [], writable: true });
    if (url === "/api/schedules/deleted") return json([]);
    if (url.startsWith("/api/automations?")) {
      const path = new URL(url, "http://localhost").searchParams.get("workspace") ?? "";
      const result = workspaceViews[path] ?? view;
      return result instanceof Response ? result : json(result);
    }
    if (url === "/api/automations" && init?.method === "POST") {
      posts.push(JSON.parse(String(init.body)));
      return postResponse();
    }
    return json({}, 404);
  }));
});
afterEach(() => { cleanup(); client.clear(); vi.unstubAllGlobals(); vi.clearAllMocks(); });

describe("工作区与设置", () => {
  it("复用定时任务页面，离开草稿需确认，按已登记目录请求", async () => {
    workspaceViews[workspaces[1].path] = { ...view, binding: { ...binding, repo: "example/beta" }, items: [] };
    setup("en", true); click("Automations");
    await screen.findByText("Sample issue");
    expect(fetch).toHaveBeenCalledWith("/api/automations?workspace=%2Fwork%2Fa+%231%26b", expect.objectContaining({ mode: "same-origin", redirect: "error" }));
    click("Configuration"); change("Git remote", "upstream");
    confirm.mockReturnValueOnce(false); click("Scheduled tasks");
    expect(screen.getByDisplayValue("upstream")).toBeTruthy();
    confirm.mockReturnValueOnce(false); change("Local repository", workspaces[1].path);
    expect(screen.getByDisplayValue("upstream")).toBeTruthy();
    change("Local repository", workspaces[1].path);
    await waitFor(() => expect((screen.getByLabelText("Local repository") as HTMLSelectElement).value).toBe(workspaces[1].path));
    expect(screen.getAllByText("beta").length).toBeGreaterThan(0);
    expect(dirty).toHaveBeenLastCalledWith(false);
  });
  it("未登记和非回环地址均不查询", () => {
    render(<AutomationManager workspace="" workspaces={[]} onDirty={dirty} language="ja" />);
    expect(screen.getByText("ローカル Git ワークスペースを登録してください。")).toBeTruthy();
    vi.stubGlobal("location", { hostname: "example.org", protocol: "http:" });
    setup(); expect(screen.getByRole("alert").textContent).toContain("本机回环");
    expect(fetch).not.toHaveBeenCalled();
  });
  it("初次保存沿用智能审批，巡检禁用外部模型，外部交付与硬预算互斥", async () => {
    setWorkspaceView({ ...view, config: null, binding: null, items: [] }); setup();
    await screen.findByDisplayValue("智能审批");
    fireEvent.click(screen.getByLabelText("允许使用外部 Agent"));
    expect(screen.getByLabelText("巡检分类 执行器").querySelectorAll("option")).toHaveLength(1);
    change("代码实现 执行器", "codex"); change("Token 上限", "200");
    expect(button("保存配置").matches(":disabled")).toBe(true);
    change("Token 上限", "0");
    confirm.mockReturnValueOnce(false); click("保存配置"); expect(posts).toHaveLength(0);
    click("保存配置"); await waitFor(() => expect(posts).toHaveLength(1));
    expect(posts[0]).toMatchObject({ action: "save", config: { revision: 0, approval: "smart", roles: { triage: { executor: "builtin" }, implementation: { executor: "codex" } } } });
  });
  it("外部刷新保留编辑，修订变化阻止旧配置保存", async () => {
    setup(); await screen.findByText("Sample issue"); click("配置"); change("Git 远端", "my-remote");
    setWorkspaceView({ ...view, config: { ...config, revision: 6, remote: "fresh" } }); await refresh();
    await screen.findByText("重新核对"); expect(screen.getByDisplayValue("my-remote")).toBeTruthy();
    expect(button("保存配置").matches(":disabled")).toBe(true);
    click("重新核对"); await screen.findByDisplayValue("fresh"); expect(posts).toHaveLength(0);
  });
  it("只读工作区可以巡检和停止，但无法放行修复或使用外部执行器", async () => {
    setWorkspaceView({ ...view, runs: [{ ...run, number: 19, status: "awaiting_ci" }] });
    render(<QueryClientProvider client={client}><AutomationManager workspace={workspace} language="zh-CN" onDirty={dirty}
      workspaces={[{ ...workspaces[0], access: "read_only" }]} /></QueryClientProvider>);
    fireEvent.click(await screen.findByText("Sample issue"));
    expect(button("立即巡检").matches(":disabled")).toBe(false);
    expect(button("设置修复范围").matches(":disabled")).toBe(true);
    click(/运行历史/); fireEvent.click(screen.getByText("#19"));
    expect(button("检查 CI").matches(":disabled")).toBe(true);
    expect(button("取消交付").matches(":disabled")).toBe(false);
    click("配置"); expect(screen.getByLabelText("允许使用外部 Agent").matches(":disabled")).toBe(true);
  });
  it("访问权被撤销时不再显示缓存里的简报或服务器错误正文", async () => {
    setup(); await screen.findByText("Sample issue");
    workspaceViews[workspace] = json({ error: "private body" }, 403);
    await refresh(workspace);
    await screen.findByRole("alert");
    expect(screen.queryByText("Sample issue")).toBeNull();
    expect(document.body.textContent).not.toContain("private body");
    expect(document.body.textContent).not.toContain(binding.repo);
  });
  it("守护进程返回的只读权限优先于旧工作区列表，仍可巡检", async () => {
    setWorkspaceView({ ...view, writable: false }); setup(); fireEvent.click(await screen.findByText("Sample issue"));
    expect(button("设置修复范围").matches(":disabled")).toBe(true);
    click("立即巡检"); await waitFor(() => expect(posts[0]?.action).toBe("scan"));
    click("配置"); expect(screen.getByLabelText("允许使用外部 Agent").matches(":disabled")).toBe(true);
  });
});

describe("巡检与授权", () => {
  it("续扫、取消和重扫使用各自的身份参数", async () => {
    const scan = { id: run.id, status: "partial", updated_at: 100, next_page: 2, message: "" };
    setWorkspaceView({ ...view, scan }); setup(); await screen.findByText("续扫第 2 页");
    setWorkspaceView({ ...view, scan: { ...scan, status: "running" } }); click("续扫第 2 页");
    await screen.findByText("取消巡检"); setWorkspaceView({ ...view, scan }); click("取消巡检");
    await screen.findByText("从头巡检"); click("从头巡检");
    await waitFor(() => expect(posts).toHaveLength(3));
    expect(posts).toMatchObject([{ action: "scan", revision: 5, restart: false }, { action: "cancel_scan", scan_id: scan.id }, { action: "scan", revision: 5, restart: true }]);
    expect(new Set(posts.map((p) => p.request_id)).size).toBe(3);
  });
  it("模型的文件和命令只供阅读，二次确认默认只批准本地交付", async () => {
    await begin();
    expect(screen.getByLabelText("可信测试命令（JSON 参数数组）")).toHaveProperty("value", "");
    expect(screen.getByLabelText("允许修改的文件")).toHaveProperty("value", "");
    fill(); change("用于复现的测试文件", "other.ts");
    expect(button("核对授权范围").matches(":disabled")).toBe(true);
    change("用于复现的测试文件", approval.test_files[0]); click("核对授权范围");
    expect(posts).toHaveLength(0); expect(screen.getByText("仅本地候选提交")).toBeTruthy();
    click("确认并开始修复"); await screen.findByText("还没有获批的交付任务。");
    expect(posts[0]).toEqual({ action: "approve", number: 17, base_sha: item.base_sha, fingerprint: item.fingerprint, revision: 5, approval, workspace, request_id: expect.stringMatching(/^[\da-f-]{36}$/) });
  });
  it("只允许本机沙箱可用的测试入口", async () => {
    setWorkspaceView({ ...view, verification_programs: ["python3"] });
    await begin(); fill();
    expect(button("核对授权范围").matches(":disabled")).toBe(true);
    change("可信测试命令（JSON 参数数组）", '["python3","-m","unittest"]');
    expect(button("核对授权范围").matches(":disabled")).toBe(false);
    for (const input of ['["make","test"]', '["cargo","run"]', '["node","script.js"]', '["ruby","../test.rb"]']) {
      expect(parseArgv(input)).toBeNull();
    }
  });
  it("推送需要独占确认，撤销推送同时清除 PR 权限", async () => {
    await begin(); fill(); const push = screen.getByLabelText("允许推送独立分支"); const pr = screen.getByLabelText("允许创建 PR");
    expect(pr.matches(":disabled")).toBe(true); fireEvent.click(push); fireEvent.click(pr);
    expect(button("核对授权范围").matches(":disabled")).toBe(true);
    fireEvent.click(screen.getByLabelText(/已确认其他交付入口/)); click("核对授权范围"); click("返回修改");
    fireEvent.click(screen.getByLabelText("允许推送独立分支"));
    expect(screen.getByLabelText("允许创建 PR")).toHaveProperty("checked", false);
    click("核对授权范围"); click("确认并开始修复");
    await waitFor(() => expect(posts[0]).toMatchObject({ approval }));
  });
  it("简报指纹变化会撤销二次确认", async () => {
    await begin(); fill(); click("核对授权范围");
    setWorkspaceView({ ...view, items: [{ ...item, fingerprint: "second" }] }); await refresh();
    await screen.findByText("重新核对"); expect(screen.queryByText("确认并开始修复")).toBeNull(); expect(posts).toHaveLength(0);
  });
  it("本地拒绝需要确认，冲突时隐藏服务错误并阻止重复提交", async () => {
    setWorkspaceView({ ...view, items: [{ ...item, classification: "needs-human", issue: { ...item.issue, url: "javascript:invalid" } }] });
    postResponse = () => json({ error: "private error body" }, 409);
    setup(); fireEvent.click(await screen.findByText("Sample issue"));
    expect(screen.queryByText("设置修复范围")).toBeNull(); expect(screen.queryByRole("link")).toBeNull();
    confirm.mockReturnValueOnce(false); click("拒绝此项"); expect(posts).toHaveLength(0);
    click("拒绝此项"); await screen.findByText("重新核对");
    expect(posts[0]).toMatchObject({ action: "reject", fingerprint: "first", revision: 5, number: 17, base_sha: item.base_sha });
    expect(document.body.textContent).not.toContain("private error body"); expect(button("拒绝此项").matches(":disabled")).toBe(true);
  });
  it("网络中断后只重试原请求，保持编号及参数不变", async () => {
    postResponse = () => { throw new TypeError("connection lost"); };
    await begin(); fill(); click("核对授权范围"); click("确认并开始修复"); await screen.findByText("重试上一次请求");
    expect(button("确认并开始修复").matches(":disabled")).toBe(true);
    postResponse = () => json(view); click("重试上一次请求");
    await waitFor(() => expect(posts).toHaveLength(2)); expect(posts[1]).toEqual(posts[0]);
  });
});

describe("交付历史与校验", () => {
  it("区分仅本地交付、仅推送和通过 CI，不把不同提交显示成已通过", async () => {
    const done = { ...run, status: "completed" as const, stage: "completed", verified: run.head_sha, message: "runtime note" };
    const pushed = { ...done, pushed: run.head_sha, approval: { ...approval, allow_push: true, exclusive_writer: true } };
    const checked = { ...pushed, pr_url: "https://github.com/example/repo/pull/12", approval: { ...pushed.approval, allow_pr: true } };
    setWorkspaceView({ ...view, runs: [done] }); setup(); await screen.findByText("Sample issue"); click(/运行历史/);
    fireEvent.click(screen.getByText("#17")); expect(screen.getByText(/保留本地提交，未推送/)).toBeTruthy();
    setWorkspaceView({ ...view, runs: [pushed] }); await refresh(); await screen.findByText(/未创建 PR/);
    setWorkspaceView({ ...view, runs: [checked] }); await refresh(); await screen.findByText(/CI 检查全部通过/);
    setWorkspaceView({ ...view, runs: [{ ...checked, pushed: run.base_sha }] }); await refresh();
    await screen.findByText(/runtime note/); expect(screen.queryByText(/CI 检查全部通过/)).toBeNull();
  });
  it.each([
    ["running", "取消交付", null, "cancel"],
    ["awaiting_ci", "检查 CI", "确认检查 CI", "check_ci"],
    ["interrupted", "恢复交付", "确认恢复", "resume"],
  ] as const)("%s 只能提交明确确认的运行代次", async (status, action, final, expected) => {
    setWorkspaceView({ ...view, runs: [{ ...run, status }] }); setup(); await screen.findByText("Sample issue"); click(/运行历史/);
    fireEvent.click(screen.getByText("#17")); expect(screen.getByText(/prepared/)).toBeTruthy(); click(action);
    if (final) { expect(posts).toHaveLength(0); click(final); }
    await waitFor(() => expect(posts[0]).toMatchObject({ action: expected, run_id: run.id, generation: 6, revision: 5 }));
  });
  it("未知意图不能重放，已确认的代次变更也不能继续", async () => {
    const interrupted = { ...run, status: "interrupted" as const };
    setWorkspaceView({ ...view, runs: [interrupted] }); setup(); await screen.findByText("Sample issue"); click(/运行历史/);
    fireEvent.click(screen.getByText("#17")); click("恢复交付");
    setWorkspaceView({ ...view, runs: [{ ...interrupted, generation: 7, intent: "unknown" }] }); await refresh();
    await waitFor(() => expect(screen.queryByText("确认恢复")).toBeNull());
    expect(screen.queryByText("恢复交付")).toBeNull(); expect(posts).toHaveLength(0);
    expect(canResume({ ...interrupted, intent: "push" })).toBe(false);
    expect(canResume({ ...interrupted, intent: "push", approval: { ...approval, allow_push: true } })).toBe(true);
    expect(canResume({ ...interrupted, status: "failed" })).toBe(false);
    const pending = { ...interrupted, status: "awaiting_ci" as const, expires: 10 };
    expect(canResume(pending, 9)).toBe(false);
    expect(canResume(pending, 10)).toBe(true);
  });
  it("限制测试命令和文件范围，屏蔽敏感文本与不匹配的仓库链接", () => {
    for (const text of ["[]", "[123]", '["sh"]', '["/usr/bin/node"]', '["node","a\\nb"]', "null", "[", JSON.stringify(["node", "a".repeat(1025)])]) expect(parseArgv(text)).toBeNull();
    for (const file of ["../a", "dir/.hidden", "src/credentials.json", "a.key", "/absolute", "dir/*"]) expect(safePath(file)).toBe(false);
    expect(safeText("/home/example/private.txt")).toBe("•••");
    expect(repositoryLink(binding, item.issue.url, "issues", 17)).toBe(item.issue.url);
    expect(repositoryLink(binding, `${item.issue.url}?q=bad`, "issues", 17)).toBeUndefined();
    expect(repositoryLink(binding, "https://other.test/example/repo/pull/1", "pull")).toBeUndefined();
  });
});
