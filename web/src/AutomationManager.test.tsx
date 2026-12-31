// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { AutomationManager } from "./AutomationManager";
import type { Language } from "./i18n";
import {
  canResume, newAutomation, parseArgv, repositoryLink, safePath, safeText,
  type Approval, type AutomationOverview, type Item, type Operation, type Run, type View,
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
type GlobalBody =
  | { action: "add_project"; path: string; request_id: string }
  | { action: "remove_project"; workspace_id: string; request_id: string }
  | { action: "save_global"; skills: string[]; request_id: string };
let view: View;
let workspaceViews: Record<string, View | Response>;
let overviewState: AutomationOverview;
let posts: Body[];
let globalPosts: GlobalBody[];
let client: QueryClient;
let postResponse: () => Response;
let globalResponse: (body: GlobalBody) => Response;
const confirm = vi.fn(() => true);
const dirty = vi.fn();
const json = (value: unknown, status = 200) => new Response(JSON.stringify(value), { status, headers: { "Content-Type": "application/json" } });
const button = (name: string | RegExp) => screen.getByRole("button", { name });
const click = (name: string | RegExp) => fireEvent.click(button(name));
const clickDialog = (name: string | RegExp) => fireEvent.click(within(screen.getByRole("alertdialog")).getByRole("button", { name }));
const change = (label: string, value: string) => fireEvent.change(screen.getByLabelText(label), { target: { value } });
function setup(language: Language = "zh-CN", extra?: { onPickFolder?: () => Promise<string | null> }) {
  const props = { language, workspace, workspaces, onDirty: dirty, ...extra };
  render(<QueryClientProvider client={client}><AutomationManager {...props} /></QueryClientProvider>);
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
  overviewState = {
    ...overviewState,
    projects: overviewState.projects.map((project) => project.workspace === workspace ? { ...project, view: next } : project),
  };
}
beforeEach(() => {
  view = { binding, config, items: [item], runs: [], scan: null, writable: true };
  const betaView: View = { ...view, binding: { ...binding, repo: "example/beta" } };
  workspaceViews = { [workspace]: view, [workspaces[1].path]: betaView };
  overviewState = {
    projects: [
      { workspace, workspace_id: "00000000-0000-4000-8000-0000000000a1", name: "alpha", writable: true, view },
      { workspace: workspaces[1].path, workspace_id: "00000000-0000-4000-8000-0000000000b2", name: "beta", writable: true, view: betaView },
    ],
    global: { skills: ["magpie-style-dev-paradigm"] },
    available_skills: [
      { identifier: "magpie-style-dev-paradigm", name: "magpie-style-dev-paradigm", description: "Magpie 风格开发范式", builtin: true },
      { identifier: "custom-review", name: "Custom Review", description: "自定义审查规范", builtin: false },
    ],
    available_workspaces: [
      { id: "three", path: "/work/gamma", name: "gamma" },
    ],
  };
  posts = [];
  globalPosts = [];
  postResponse = () => json(view);
  globalResponse = (body) => {
    if (body.action === "save_global") {
      overviewState = { ...overviewState, global: { skills: body.skills } };
      return json(overviewState);
    }
    if (body.action === "add_project") {
      const addedView: View = { config: null, binding: null, items: [], runs: [], scan: null, writable: true };
      workspaceViews[body.path] = addedView;
      const name = body.path.split(/[\\/]/).pop() || body.path;
      const project = { workspace: body.path, workspace_id: "00000000-0000-4000-8000-0000000000c3", name, writable: true, view: addedView };
      overviewState = {
        ...overviewState,
        projects: [...overviewState.projects.filter((entry) => entry.workspace !== body.path), project],
        available_workspaces: overviewState.available_workspaces.filter((entry) => entry.path !== body.path),
        added_workspace: body.path,
      };
      return json(overviewState);
    }
    if (body.action === "remove_project") {
      const removed = overviewState.projects.find((entry) => entry.workspace_id === body.workspace_id);
      overviewState = {
        ...overviewState,
        projects: overviewState.projects.filter((entry) => entry.workspace_id !== body.workspace_id),
        available_workspaces: removed
          ? [...overviewState.available_workspaces, { id: removed.workspace_id, path: removed.workspace, name: removed.name }]
          : overviewState.available_workspaces,
      };
      return json(overviewState);
    }
    return json(overviewState);
  };
  client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  vi.stubGlobal("confirm", confirm);
  vi.stubGlobal("fetch", vi.fn(async (url: string, init?: RequestInit) => {
    if (url === "/api/settings/model-routing") return json({ providers: [] });
    if (url.startsWith("/api/schedules/models?")) return json({ models: ["model"] });
    if (url === "/api/schedules") return json({ tasks: [], writable: true });
    if (url === "/api/schedules/deleted") return json([]);
    if (url === "/api/automations/overview") return json(overviewState);
    if (url === "/api/automations/global" && init?.method === "POST") {
      const parsed = JSON.parse(String(init.body)) as GlobalBody;
      globalPosts.push(parsed);
      return globalResponse(parsed);
    }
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

describe("自动化配置与巡检冲突", () => {
  const scan = { id: run.id, updated_at: 100, status: "running", next_page: 1, message: "", current_issue: 137 };
  const agy = { executor: "agy" as const, profile: "", model: "external-model" };
  const external = { ...config, allow_external: true, auto_deliver: true, delivery_target: "pr" as const,
    enabled: true, continuous: true, auto_merge: true,
    roles: { triage: agy, implementation: agy, review: agy, diagnosis: agy } };

  async function editBuiltin(overrides: Partial<View> = {}) {
    setWorkspaceView({ ...view, config: external, ...overrides });
    setup();
    await screen.findByText("Sample issue");
    click("配置");
    for (const role of ["巡检分类", "代码实现", "独立审查", "失败诊断"]) change(role + " 执行器", "builtin");
  }

  it("四个角色从外部改为内置，允许保留外部选项并沿用默认模型", async () => {
    await editBuiltin();
    click("保存配置");
    clickDialog("确认保存");
    await screen.findByText("配置已保存");
    expect(posts).toHaveLength(1);
    expect(posts[0]).toMatchObject({ action: "save", config: { ...external, roles: config.roles } });
  });

  it("巡检中点击保存需确认，等待指定巡检停止后才提交四个内置角色", async () => {
    await editBuiltin({ scan });
    expect(screen.getByText(/巡检正在运行/)).toBeTruthy();
    click("保存配置");
    clickDialog("取消");
    expect(posts).toHaveLength(0);
    postResponse = () => {
      if (posts.length > 1) return json({ ...view, config: { ...external, roles: config.roles, revision: 6 } });
      setWorkspaceView({ ...view, scan: { ...scan, status: "cancelled" } });
      return json({ ...view, scan: { ...scan, status: "cancelling" } });
    };
    click("保存配置");
    expect(screen.getByRole("alertdialog").textContent).toContain("自动合并");
    clickDialog("停止本轮巡检并保存");
    await screen.findByText("配置已保存", {}, { timeout: 4000 });
    expect(posts.map(p => p.action)).toEqual(["cancel_scan", "save"]);
    expect(posts[0]).toMatchObject({ scan_id: scan.id });
    expect(posts[1]).toMatchObject({ config: { ...external, roles: config.roles } });
    expect(posts[1]).not.toHaveProperty("stopScanId");
    expect(posts[0].request_id).not.toBe(posts[1].request_id);
  });

  it("保存冲突保留草稿，刷新后无需重填或丢弃修改", async () => {
    await editBuiltin();
    postResponse = () => {
      setWorkspaceView({ ...view, scan });
      return json({ error: "private error body" }, 409);
    };
    click("保存配置");
    clickDialog("确认保存");
    await screen.findByText(/尚未保存，已保留修改/);
    await screen.findByText(/巡检正在运行/);
    expect(document.body.textContent).not.toContain("private error body");
    expect(screen.getByLabelText("巡检分类 执行器").matches(":disabled")).toBe(false);
    setWorkspaceView({ ...view, scan: { ...scan, status: "completed" } });
    await refresh();
    await waitFor(() => expect(screen.queryByText(/巡检正在运行/)).toBeNull());
    expect(screen.getByLabelText("代码实现 执行器")).toHaveProperty("value", "builtin");
    postResponse = () => json(view);
    click("保存配置"); clickDialog("确认保存");
    await screen.findByText("配置已保存");
    expect(posts.map(p => p.action)).toEqual(["save", "save"]);
    expect(posts[1]).toMatchObject({ config: { roles: config.roles } });
  });

  it("确认前巡检换代，不沿用上轮的停止授权", async () => {
    await editBuiltin({ scan });
    click("保存配置");
    expect(screen.getByRole("alertdialog")).toBeTruthy();
    setWorkspaceView({ ...view, scan: { ...scan, id: "different" } });
    await refresh();
    await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull());
    expect(posts).toHaveLength(0);
  });

  it.each(["换了巡检", "修订变化", "开始交付"])("停止后发现%s，不能继续提交", async reason => {
    await editBuiltin({ scan });
    postResponse = () => json({ ...view, scan: { ...scan, status: "cancelled", id: reason === "换了巡检" ? "new" : scan.id },
      config: reason === "修订变化" ? { ...external, revision: 6 } : external,
      runs: reason === "开始交付" ? [run] : [] });
    click("保存配置"); clickDialog("停止本轮巡检并保存");
    await screen.findByText(/尚未保存，已保留修改/);
    expect(posts.map(p => p.action)).toEqual(["cancel_scan"]);
    expect(screen.getByLabelText("失败诊断 执行器")).toHaveProperty("value", "builtin");
  });

  it("等待 CI 时标明具体交付，保留编辑能力且不取消交付", async () => {
    await editBuiltin({ runs: [{ ...run, status: "awaiting_ci" }] });
    expect(screen.getByText(/#17 交付尚未结束/)).toBeTruthy();
    expect(button("保存配置").matches(":disabled")).toBe(true);
    expect(screen.getByLabelText("独立审查 执行器").matches(":disabled")).toBe(false);
    expect(posts).toHaveLength(0);
  });
});

describe("巡检与交付结果", () => {
  const message = "Scan finished: 1 issue(s) reviewed, 0 clarification comment(s) posted";
  const scan = { id: run.id, updated_at: 300, status: "completed", stage: "completed", next_page: null, message };
  const summary = { reviewed: 1, comments: 0, cached: [], classification_failed: [], comment_failed: [] };

  it("旧版巡检结束后保留分类失败、缓存命中和之前中断的交付", async () => {
    const steps = [
      { stage: "fetch", at: 230, message: "Starting scan on page 1" },
      { stage: "fetch", at: 231, message: "Fetching open issues (page 1)…" },
      { stage: "triage", at: 233, message: "Inspecting repository & classifying issue #139 with agy…" },
      { stage: "triage", at: 298, message: "Classification failed; continuing with other issues. Will retry on next scan." },
      { stage: "triage", at: 299, message: "Reusing cached analysis for issue #137" },
      { stage: "completed", at: 300, message },
    ];
    setWorkspaceView({ ...view, scan: { ...scan, steps },
      items: [{ ...item, issue: { ...item.issue, number: 137 } }],
      runs: [{ ...run, number: 137, head_sha: "", status: "interrupted", stage: "interrupted", message: "Cannot launch gh" }],
    });
    setup();
    const result = await screen.findByRole("region", { name: "巡检部分完成" });
    expect(result.dataset.tone).toBe("warning");
    const banner = within(result).getByRole("status");
    expect(banner.textContent).toContain("#139 分类失败");
    expect(banner.textContent).toContain("#137 复用了上次分析");
    expect(screen.getByText("#137 · 交付 · 已中断")).toBeTruthy();
    expect(button("继续执行")).toBeTruthy();
    expect(screen.queryByText("执行完成")).toBeNull();
    expect(screen.queryByText("巡检成功")).toBeNull();
    expect(posts).toHaveLength(0);
  });

  it("只有正常结束且无失败的巡检才显示绿色成功，不暗示已交付", async () => {
    setWorkspaceView({ ...view, scan: { ...scan, summary } });
    setup();
    const result = await screen.findByRole("region", { name: "巡检成功" });
    expect(result.dataset.tone).toBe("success");
    expect(result.textContent).toContain("尚无代码交付记录");
    expect(result.textContent).toContain("已分析 1 条 Issue");
    expect(screen.queryByText(/PR 创建成功/)).toBeNull();
  });

  it.each([
    [{ ...summary, classification_failed: [139], reviewed: 0 }, "巡检失败", "failure", "#139 分类失败"],
    [{ ...summary, comment_failed: [137] }, "巡检部分完成", "warning", "#137 评论发送失败"],
    [{ ...summary, page: 2 }, "本页巡检成功", "success", "已分析 1 条 Issue"],
  ] as const)("即使没有事件也按结构化结果标记 %j", async (stats, title, tone, detail) => {
    setWorkspaceView({ ...view, scan: { ...scan, summary: { ...stats, classification_failed: [...stats.classification_failed], comment_failed: [...stats.comment_failed] } } });
    setup();
    const result = await screen.findByRole("region", { name: title });
    expect(result.dataset.tone).toBe(tone);
    expect(result.textContent).toContain(detail);
  });

  it("PR 合并后显示可点击的成功结果，提交不一致时撤掉成功标记", async () => {
    const merged: Run = { ...run, status: "completed", stage: "completed", merged: true,
      verified: run.head_sha, pushed: run.head_sha, approval: { ...approval, allow_push: true, allow_pr: true },
      pr: 12, pr_url: "https://github.com/example/repo/pull/12" };
    setWorkspaceView({ ...view, runs: [merged] });
    setup();
    const result = await screen.findByRole("region", { name: "最近一次交付" });
    expect(result.dataset.tone).toBe("success");
    expect(result.textContent).toContain("#17 · PR 合并成功");
    expect(within(result).getByRole("link").getAttribute("href")).toBe(merged.pr_url);
    setWorkspaceView({ ...view, runs: [{ ...merged, pushed: run.base_sha }] });
    await refresh();
    await screen.findByText(/交付结果待核实/);
    expect(result.dataset.tone).toBe("warning");
    expect(screen.queryByText(/PR 合并成功/)).toBeNull();
  });
});

describe("执行中断与人工接管", () => {
  const interrupted: Run = { ...run, status: "interrupted", stage: "interrupted", message: "Cannot launch gh", head_sha: "" };

  it("后台启动 gh 失败时显示诊断和确认恢复入口，不提示配置变更", async () => {
    setWorkspaceView({ ...view, runs: [interrupted] });
    setup();
    await screen.findByText(/后台无法启动 gh/);
    expect(screen.queryByText("重新核对")).toBeNull();
    click("继续执行");
    expect(posts).toHaveLength(0);
    click("确认恢复");
    await waitFor(() => expect(posts[0]).toMatchObject({ action: "resume", generation: 6, revision: 5, run_id: run.id }));
  });

  it("诊断只读取当前项目后台状态，结果不覆盖项目视图", async () => {
    postResponse = () => json({ git: true, gh: true, login: "mismatch", executors: { codex: false, builtin: true } });
    setup();
    await screen.findByText("Sample issue");
    click("环境诊断");
    await screen.findByText(/gh auth switch/);
    expect(screen.getByText(/后台找不到该执行器/)).toBeTruthy();
    expect(screen.getByText("Sample issue")).toBeTruthy();
    expect(posts).toHaveLength(1);
    expect(posts[0]).toMatchObject({ action: "diagnose", workspace });
  });

  it("指导不会自动提交，确认后只附加文字并沿用原授权", async () => {
    setWorkspaceView({ ...view, runs: [interrupted] });
    setup();
    await screen.findByText("追加指导");
    click("追加指导");
    expect(button("确认追加并执行").matches(":disabled")).toBe(true);
    change("补充修复要求", "  图标垂直居中  ");
    expect(posts).toHaveLength(0);
    click("确认追加并执行");
    await waitFor(() => expect(posts[0]).toMatchObject({ action: "resume", generation: 6, revision: 5, run_id: run.id, guidance: "图标垂直居中" }));
    expect(posts[0]).not.toHaveProperty("approval");
  });

  it("已发布或远端结果未知时禁止追加指导", async () => {
    setWorkspaceView({ ...view, runs: [{ ...interrupted, intent: "push" }] });
    setup();
    await screen.findByText("Sample issue");
    expect(screen.queryByText("人工接管")).toBeNull();
    expect(screen.queryByText("追加指导")).toBeNull();
    setWorkspaceView({ ...view, runs: [{ ...interrupted, pushed: run.head_sha }] });
    await refresh();
    expect(screen.queryByText("追加指导")).toBeNull();
  });

  it("接管和解除都需确认并绑定任务代次，保留工作树可定位", async () => {
    setWorkspaceView({ ...view, runs: [run] });
    setup();
    await screen.findByText("人工接管");
    click("人工接管");
    expect(posts).toHaveLength(0);
    setWorkspaceView({ ...view, items: [], runs: [{ ...run, status: "manual_hold", stage: "manual_hold", generation: 7, worktree: "/work/retained" }] });
    clickDialog("人工接管");
    await screen.findByText("/work/retained");
    expect(posts[0]).toMatchObject({ action: "takeover", generation: 6, run_id: run.id });
    expect(screen.queryByText("继续执行")).toBeNull();
    click("解除接管");
    clickDialog("解除接管");
    await waitFor(() => expect(posts[1]).toMatchObject({ action: "release", generation: 7, run_id: run.id }));
  });
});

describe("工作区与设置", () => {
  it("多项目切换时离开草稿需确认，按已登记目录请求", async () => {
    workspaceViews[workspaces[1].path] = { ...view, binding: { ...binding, repo: "example/beta" }, items: [] };
    setup("en");
    await screen.findByText("Sample issue");
    expect(fetch).toHaveBeenCalledWith("/api/automations?workspace=%2Fwork%2Fa+%231%26b", expect.objectContaining({ credentials: "same-origin", redirect: "error" }));
    click("Configuration"); change("Git remote", "upstream");
    change("Local repository", workspaces[1].path);
    expect(screen.getByRole("alertdialog")).toBeTruthy();
    clickDialog("Cancel");
    expect(screen.getByDisplayValue("upstream")).toBeTruthy();
    change("Local repository", workspaces[1].path);
    clickDialog("Discard changes");
    await waitFor(() => expect((screen.getByLabelText("Local repository") as HTMLSelectElement).value).toBe(workspaces[1].path));
    expect(screen.getAllByText("beta").length).toBeGreaterThan(0);
    expect(dirty).toHaveBeenLastCalledWith(false);
    expect(confirm).not.toHaveBeenCalled();
  });
  it("非回环地址不查询，未添加项目时展示引导空状态", async () => {
    overviewState = { ...overviewState, projects: [] };
    render(<QueryClientProvider client={client}><AutomationManager workspace="" workspaces={[]} onDirty={dirty} language="ja" /></QueryClientProvider>);
    await screen.findByText("GitHub 自動化プロジェクトはまだありません");
    cleanup();
    vi.clearAllMocks();
    vi.stubGlobal("location", { hostname: "example.org", protocol: "http:" });
    setup(); expect(screen.getByRole("alert").textContent).toContain("本机回环");
    expect(fetch).not.toHaveBeenCalled();
  });
  it("支持点击加号添加本地 Git 项目、移除后允许重新加回，并支持全局 Skill 配置", async () => {
    const picker = vi.fn(async () => "/work/picked-repo");
    setup("zh-CN", { onPickFolder: picker });
    await screen.findByText("Sample issue");

    // 切到全局 Skill，默认已选中内置 Magpie Skill，并可勾选额外 Skill 保存
    click(/全局 Skill/);
    const magpieCheckbox = screen.getByLabelText(/magpie-style-dev-paradigm/) as HTMLInputElement;
    const customCheckbox = screen.getByLabelText(/Custom Review/) as HTMLInputElement;
    expect(magpieCheckbox.checked).toBe(true);
    expect(customCheckbox.checked).toBe(false);
    fireEvent.click(customCheckbox);
    click("保存全局 Skill");
    await waitFor(() => expect(globalPosts[0]).toMatchObject({ action: "save_global", skills: ["magpie-style-dev-paradigm", "custom-review"] }));

    // 点击 + 通过原生目录选择器添加本地 Git 项目
    click("添加项目");
    click("选择本地目录…");
    await waitFor(() => expect(globalPosts[1]).toMatchObject({ action: "add_project", path: "/work/picked-repo" }));
    await screen.findByText("/work/picked-repo");

    // 移除项目后可以再加回来
    click("移除项目");
    clickDialog("移除项目");
    await waitFor(() => expect(globalPosts[2]).toMatchObject({ action: "remove_project", workspace_id: "00000000-0000-4000-8000-0000000000c3" }));
    click("添加项目");
    click(/picked-repo/);
    await waitFor(() => expect(globalPosts[3]).toMatchObject({ action: "add_project", path: "/work/picked-repo" }));
  });
  it("添加项目面板支持按名称和路径搜索已登记工作区、空态提示、关闭重置及手动添加兼容", async () => {
    overviewState = {
      ...overviewState,
      available_workspaces: [
        { id: "three", path: "/work/team-core/gamma", name: "Gamma" },
        { id: "four", path: "/work/team-infra/delta-service", name: "Delta Service" },
        { id: "five", path: "/work/labs/epsilon", name: "epsilon-ui" },
      ],
    };
    const picker = vi.fn(async () => "/work/picked-via-dialog");
    setup("zh-CN", { onPickFolder: picker });
    await screen.findByText("Sample issue");

    click("添加项目");
    const search = screen.getByLabelText("搜索工作区名称或路径…") as HTMLInputElement;
    expect(search.placeholder).toBe("搜索工作区名称或路径…");
    expect(screen.getByRole("button", { name: /Gamma/ })).toBeTruthy();
    expect(screen.getByRole("button", { name: /Delta Service/ })).toBeTruthy();
    expect(screen.getByRole("button", { name: /epsilon-ui/ })).toBeTruthy();

    // 按工作区名称忽略大小写和首尾空白过滤
    fireEvent.change(search, { target: { value: "  dElTa  " } });
    expect(screen.getByRole("button", { name: /Delta Service/ })).toBeTruthy();
    expect(screen.queryByRole("button", { name: /Gamma/ })).toBeNull();
    expect(screen.queryByRole("button", { name: /epsilon-ui/ })).toBeNull();

    // 按目录路径片段忽略大小写和首尾空白过滤
    fireEvent.change(search, { target: { value: "  /Work/Team-Core  " } });
    expect(screen.getByRole("button", { name: /Gamma/ })).toBeTruthy();
    expect(screen.queryByRole("button", { name: /Delta Service/ })).toBeNull();
    expect(screen.queryByRole("button", { name: /epsilon-ui/ })).toBeNull();

    // 无匹配时展示空态提示且不渲染候选按钮
    fireEvent.change(search, { target: { value: "no-such-workspace" } });
    expect(screen.getByText("没有匹配的已登记工作区。")).toBeTruthy();
    expect(document.querySelectorAll(".auto-candidate-item")).toHaveLength(0);

    // 清空搜索词恢复全部候选项
    fireEvent.change(search, { target: { value: "" } });
    expect(screen.queryByText("没有匹配的已登记工作区。")).toBeNull();
    expect(document.querySelectorAll(".auto-candidate-item")).toHaveLength(3);

    // 关闭并重新打开添加面板后搜索词重置
    fireEvent.change(search, { target: { value: "epsilon" } });
    expect(document.querySelectorAll(".auto-candidate-item")).toHaveLength(1);
    click("取消");
    click("添加项目");
    const reopenedSearch = screen.getByLabelText("搜索工作区名称或路径…") as HTMLInputElement;
    expect(reopenedSearch.value).toBe("");
    expect(document.querySelectorAll(".auto-candidate-item")).toHaveLength(3);

    // 过滤状态下点击目标候选项正常提交 add_project
    fireEvent.change(reopenedSearch, { target: { value: "team-infra" } });
    click(/Delta Service/);
    await waitFor(() => expect(globalPosts[0]).toMatchObject({ action: "add_project", path: "/work/team-infra/delta-service" }));
    await waitFor(() => expect(screen.queryByLabelText("搜索工作区名称或路径…")).toBeNull());
    await screen.findByText("/work/team-infra/delta-service");

    // 手动输入路径与目录选择入口不受候选搜索影响
    click("添加项目");
    fireEvent.change(screen.getByLabelText("搜索工作区名称或路径…"), { target: { value: "unmatched" } });
    expect(screen.getByText("没有匹配的已登记工作区。")).toBeTruthy();
    change("本地 Git 目录路径", "  /work/manual-repo  ");
    click("添加");
    await waitFor(() => expect(globalPosts[1]).toMatchObject({ action: "add_project", path: "/work/manual-repo" }));
    await waitFor(() => expect(screen.queryByLabelText("搜索工作区名称或路径…")).toBeNull());
    await screen.findByText("/work/manual-repo");

    click("添加项目");
    fireEvent.change(screen.getByLabelText("搜索工作区名称或路径…"), { target: { value: "unmatched" } });
    click("选择本地目录…");
    await waitFor(() => expect(globalPosts[2]).toMatchObject({ action: "add_project", path: "/work/picked-via-dialog" }));
    await waitFor(() => expect(screen.queryByLabelText("搜索工作区名称或路径…")).toBeNull());
    await screen.findByText("/work/picked-via-dialog");
  });
  it.each([
    ["zh-CN", "添加项目", "搜索工作区名称或路径…", "没有匹配的已登记工作区。"],
    ["en", "Add project", "Search workspaces by name or path…", "No matching registered workspaces."],
    ["ja", "プロジェクトを追加", "ワークスペース名やパスで検索…", "一致する登録済みワークスペースがありません。"],
  ] as const)("候选工作区搜索在 %s 下展示对应文案且无候选时不渲染搜索框", async (lang, addLabel, searchLabel, emptyText) => {
    setup(lang);
    await screen.findByText("Sample issue");
    click(addLabel);
    const search = screen.getByLabelText(searchLabel) as HTMLInputElement;
    expect(search.placeholder).toBe(searchLabel);
    fireEvent.change(search, { target: { value: "missing-repo" } });
    expect(screen.getByText(emptyText)).toBeTruthy();

    cleanup();
    client.clear();
    overviewState = { ...overviewState, available_workspaces: [] };
    client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    setup(lang);
    await screen.findByText("Sample issue");
    click(addLabel);
    expect(screen.queryByLabelText(searchLabel)).toBeNull();
  });
  it("窄屏响应样式在候选头部切换为纵向布局时重置搜索框 flex 基准，避免纵向撑高", async () => {
    function loadNodeModule<T>(specifier: string): Promise<T> {
      return import(/* @vite-ignore */ specifier) as Promise<T>;
    }
    const { readFile } = await loadNodeModule<{
      readFile: (path: string, encoding: "utf8") => Promise<string>;
    }>("node:fs/promises");
    const { dirname, resolve } = await loadNodeModule<{
      dirname: (path: string) => string;
      resolve: (...segments: string[]) => string;
    }>("node:path");
    const { fileURLToPath } = await loadNodeModule<{
      fileURLToPath: (url: string) => string;
    }>("node:url");
    let cssPath: string;
    if (import.meta.url.startsWith("file:")) {
      cssPath = resolve(dirname(fileURLToPath(import.meta.url)), "automations.css");
    } else {
      const { cwd } = await loadNodeModule<{ cwd: () => string }>("node:process");
      cssPath = resolve(cwd(), "src", "automations.css");
    }
    const automationsCss = await readFile(cssPath, "utf8");
    const blocks: { header: string; body: string }[] = [];
    for (let i = 0; i < automationsCss.length; i += 1) {
      if (automationsCss[i] !== "@") continue;
      const open = automationsCss.indexOf("{", i);
      if (open === -1) break;
      const header = automationsCss.slice(i, open).trim();
      let depth = 1;
      let cursor = open + 1;
      while (cursor < automationsCss.length && depth > 0) {
        if (automationsCss[cursor] === "{") depth += 1;
        else if (automationsCss[cursor] === "}") depth -= 1;
        cursor += 1;
      }
      blocks.push({ header, body: automationsCss.slice(open + 1, cursor - 1) });
      i = cursor - 1;
    }

    const columnOverrides = blocks.filter(({ body }) =>
      /\.auto-candidates-header\s*\{[^}]*flex-direction\s*:\s*column\b/s.test(body),
    );
    expect(columnOverrides.map((block) => block.header)).toEqual([
      "@media (max-width: 800px)",
      "@container (max-width: 680px)",
    ]);
    for (const { body } of columnOverrides) {
      const searchRule = body.match(/\.auto-candidates-search\s*\{([^}]*)\}/s)?.[1] ?? "";
      expect(searchRule).toMatch(/\bflex\s*:\s*(?:none|0\s+0\s+auto)\b/);
      expect(searchRule).toMatch(/\bmax-width\s*:\s*none\b/);
    }
  });
  it("旧项目继续显示已保存的固定命令", async () => {
    setWorkspaceView({ ...view, config: { ...config, verification_mode: undefined, test_command: ["ruby", "test.rb"] } });
    setup();
    await screen.findByText("Sample issue");
    click("配置");
    expect(screen.getByLabelText(/代码验证方式/)).toHaveProperty("value", "custom");
    expect(screen.getByLabelText("指定测试命令（可选）")).toHaveProperty("value", "ruby test.rb");
  });
  it("旧项目的 Docker 不可用时保存自动测试，无需修命令", async () => {
    setWorkspaceView({ ...view, verification_programs: ["python3", "ruby"], config: {
      ...config, auto_deliver: true, verification_mode: "custom", test_command: ["docker-cargo", "test"],
    } });
    setup(); await screen.findByText("Sample issue"); click("配置");
    expect(screen.getByText(/高级测试设置/).closest("details")?.open).toBe(false);
    expect(screen.getByText(/原测试工具当前不可用/)).toBeTruthy();
    expect(screen.queryByLabelText("指定测试命令（可选）")).toBeNull();
    click("保存配置"); clickDialog("确认保存");
    await waitFor(() => expect(posts[0]).toMatchObject({ config: { verification_mode: "smart", test_command: [] } }));
  });
  it("高级设置中的空命令自动保存为智能选择", async () => {
    setWorkspaceView({ ...view, config: null, binding: null, items: [] }); setup();
    fireEvent.click(await screen.findByLabelText(/可修复时自动/));
    fireEvent.click(screen.getByText(/高级测试设置/));
    fireEvent.change(screen.getByLabelText(/代码验证方式/), { target: { value: "custom" } });
    click("保存配置"); clickDialog("确认保存");
    await waitFor(() => expect(posts[0]).toMatchObject({ config: { verification_mode: "smart", test_command: [] } }));
  });
  it("自定义 Ruby 命令无效时可以直接切回智能选择", async () => {
    setWorkspaceView({ ...view, verification_programs: ["ruby"], config: { ...config, verification_mode: "custom", test_command: ["ruby", "test.rb"] } });
    setup(); await screen.findByText("Sample issue"); click("配置");
    fireEvent.change(screen.getByLabelText("指定测试命令（可选）"), { target: { value: "ruby -e hello" } });
    expect(screen.getByText(/不支持 -e/)).toBeTruthy();
    expect(button("保存配置").matches(":disabled")).toBe(true);
    click("改用智能选择，无需填写命令");
    expect(screen.getByLabelText(/代码验证方式/)).toHaveProperty("value", "smart");
    expect(screen.queryByLabelText("指定测试命令（可选）")).toBeNull();
    expect(button("保存配置").matches(":disabled")).toBe(false);
  });
  it("可信 Xcode 项目启用标签限定的 develop 全流程，无需手填命令", async () => {
    setWorkspaceView({ ...view, config: null, binding: null, items: [] }); setup();
    fireEvent.change(await screen.findByLabelText(/develop 全自动交付/), { target: { value: "xcode" } });
    expect(screen.queryByLabelText("指定测试命令（可选）")).toBeNull();
    expect(screen.getByText(/不受单进程沙箱限制/)).toBeTruthy();
    click("保存配置");
    clickDialog("确认保存");
    await waitFor(() => expect(posts[0]).toMatchObject({ config: { branch: "develop", issue_scope: "label", develop_pipeline: "xcode",
      continuous: true, auto_merge: true, auto_deliver: true, verification_mode: "smart", test_command: [], delivery_target: "pr" } }));
  });
  it("多个远端时必须明确选择，内置模型智能验证无需命令", async () => {
    setWorkspaceView({ ...view, config: null, binding: null, items: [], git_remotes: ["origin", "upstream"] });
    setup();
    const remote = await screen.findByRole("combobox", { name: "Git 远端" });
    expect(remote).toHaveProperty("value", "");
    expect(button("保存配置").matches(":disabled")).toBe(true);
    fireEvent.change(remote, { target: { value: "upstream" } });
    fireEvent.click(screen.getByLabelText(/可修复时自动/));
    click("保存配置");
    clickDialog("确认保存");
    await waitFor(() => expect(posts[0]).toMatchObject({ config: {
      remote: "upstream", verification_mode: "smart", test_command: [], roles: { implementation: { executor: "builtin" } },
    } }));
  });
  it("已选远端在刷新后被删除时不能自动替换为另一个远端", async () => {
    setWorkspaceView({ ...view, config: { ...config, remote: "upstream" }, git_remotes: ["origin", "upstream"] });
    setup(); await screen.findByText("Sample issue"); click("配置");
    expect(screen.getByLabelText("Git 远端")).toHaveProperty("value", "upstream");
    setWorkspaceView({ ...view, git_remotes: ["origin", "mirror"] }); await refresh();
    await waitFor(() => expect(screen.getByLabelText("Git 远端")).toHaveProperty("value", ""));
    expect(button("保存配置").matches(":disabled")).toBe(true);
  });
  it("内置修复默认使用智能验证，无需输入测试命令即可保存", async () => {
    setWorkspaceView({ ...view, config: null, binding: null, items: [] }); setup();
    fireEvent.click(await screen.findByLabelText(/可修复时自动/));
    expect(screen.getByLabelText(/代码验证方式/)).toHaveProperty("value", "smart");
    expect(screen.queryByLabelText("指定测试命令（可选）")).toBeNull();
    click("保存配置");
    clickDialog("确认保存");
    await waitFor(() => expect(posts[0]).toMatchObject({ config: { auto_deliver: true, verification_mode: "smart", test_command: [] } }));
  });
  it("仅 CI 需要显式选择 PR，跳过测试会撤销自动合并", async () => {
    setWorkspaceView({ ...view, config: null, binding: null, items: [] }); setup();
    fireEvent.click(await screen.findByLabelText(/可修复时自动/));
    fireEvent.click(screen.getByLabelText(/持续处理队列/));
    const mode = screen.getByLabelText(/代码验证方式/);
    fireEvent.change(mode, { target: { value: "ci_only" } });
    expect(button("保存配置").matches(":disabled")).toBe(true);
    fireEvent.change(screen.getByLabelText(/自动修复交付终点/), { target: { value: "pr" } });
    expect(button("保存配置").matches(":disabled")).toBe(false);
    fireEvent.click(screen.getByLabelText(/自动合并到目标分支/));
    fireEvent.change(mode, { target: { value: "skip" } });
    expect(screen.queryByLabelText(/自动合并到目标分支/)).toBeNull();
    click("保存配置");
    clickDialog("确认保存");
    await waitFor(() => expect(posts[0]).toMatchObject({ config: { auto_merge: false, verification_mode: "skip", test_command: [] } }));
  });
  it("新项目默认智能分批，允许切回逐条处理", async () => {
    setWorkspaceView({ ...view, config: null, binding: null, items: [] });
    setup();
    fireEvent.click(await screen.findByLabelText(/可修复时自动/));
    const select = screen.getByRole("combobox", { name: /每批最多/ });
    expect(select).toBe(screen.getByDisplayValue("AI 智能分批，最多 3 条"));
    expect(screen.getByText(/巡检模型按关联性/)).toBeTruthy();
    fireEvent.change(select, { target: { value: "1" } });
    expect(screen.getByText(/每条 Issue 单独处理/)).toBeTruthy();
    expect(newAutomation().auto_merge).toBe(false);
  });
  it("交付期间保留本轮计划及分组原因", async () => {
    setWorkspaceView({ ...view, runs: [{ ...run, numbers: [17, 19] }], scan: {
      id: run.id, status: "completed", stage: "completed", message: "", updated_at: 190, next_page: null,
      steps: [
        { stage: "batchPlanning", message: "Batch ai scope #17, #19", at: 188 },
        { stage: "batchPlanning", message: "Batch ai solo #18", at: 189 },
      ],
    } });
    setup();
    expect(await screen.findByText("本轮分批计划 (2)")).toBeTruthy();
    expect(screen.getByText("#17, #19 · 功能或根因相关 · AI 规划")).toBeTruthy();
    expect(screen.getByText("#18 · 单独处理 · AI 规划")).toBeTruthy();
  });
  it("持续模式显式选择批次、测试和合并，切回本地会撤销合并授权", async () => {
    setWorkspaceView({ ...view, config: null, binding: null, items: [], verification_programs: ["python3"] }); setup();
    fireEvent.click(await screen.findByLabelText(/可修复时自动/));
    fireEvent.click(screen.getByLabelText(/持续处理队列/));
    fireEvent.click(screen.getByLabelText("允许使用外部 Agent"));
    expect((screen.getByLabelText(/外部执行器异常时切换/) as HTMLInputElement).checked).toBe(true);
    fireEvent.click(screen.getByLabelText(/内置模型请求失败时/));
    fireEvent.change(screen.getByLabelText(/备用路由 .*模型/), { target: { value: "spare" } });
    fireEvent.change(screen.getByLabelText(/内置接手 .*模型/), { target: { value: "group/never-stuck" } });
    fireEvent.change(screen.getByLabelText(/每批最多/), { target: { value: "3" } });
    expect(button("保存配置").matches(":disabled")).toBe(false);
    fireEvent.change(screen.getByLabelText(/代码验证方式/), { target: { value: "custom" } });
    expect(button("保存配置").matches(":disabled")).toBe(false);
    fireEvent.change(screen.getByLabelText("指定测试命令（可选）"), { target: { value: "sh evil.sh" } });
    expect(button("保存配置").matches(":disabled")).toBe(true);
    fireEvent.change(screen.getByLabelText("指定测试命令（可选）"), { target: { value: "python3 -m unittest discover" } });
    const target=screen.getByLabelText(/自动修复交付终点/);
    fireEvent.change(target,{target:{value:"pr"}});
    fireEvent.click(screen.getByLabelText(/自动合并到目标分支/));
    fireEvent.change(target,{target:{value:"local"}});
    expect(screen.queryByLabelText(/自动合并到目标分支/)).toBeNull();
    click("保存配置");
    clickDialog("确认保存");
    await waitFor(()=>expect(posts[0]).toMatchObject({config:{enabled:true,continuous:true,batch_size:3,auto_merge:false,recovery_route:{executor:"builtin",model:"spare"},fallback_route:{executor:'builtin',model:'group/never-stuck'},test_command:["python3","-m","unittest","discover"]}}));
  });
  it("初次保存沿用智能审批，巡检分类开放外部执行器，外部执行器与硬预算互斥", async () => {
    setWorkspaceView({ ...view, config: null, binding: null, items: [] }); setup();
    await screen.findByDisplayValue("智能审批");
    fireEvent.click(screen.getByLabelText("允许使用外部 Agent"));
    expect(screen.getByLabelText("巡检分类 执行器").querySelectorAll("option")).toHaveLength(4);
    change("巡检分类 执行器", "agy");
    change("代码实现 执行器", "codex"); change("Token 上限", "200");
    expect(button("保存配置").matches(":disabled")).toBe(true);
    change("Token 上限", "0");
    click("保存配置");
    expect(screen.getByRole("alertdialog").textContent).toContain("保存外部执行器设置");
    clickDialog("取消");
    expect(posts).toHaveLength(0);
    click("保存配置");
    clickDialog("确认保存");
    await waitFor(() => expect(posts).toHaveLength(1));
    expect(confirm).not.toHaveBeenCalled();
    expect(posts[0]).toMatchObject({ action: "save", config: { revision: 0, approval: "smart", roles: { triage: { executor: "agy" }, implementation: { executor: "codex" } } } });
  });
  it("已知 GitHub 绑定错误展示可操作提示，未知 400 错误不泄露原文", async () => {
    setWorkspaceView({ ...view, config: null, binding: null, items: [] });
    postResponse = () => json({ error: "Repository moved; review remote binding" }, 400);
    setup();
    await screen.findByDisplayValue("智能审批");
    click("保存配置");
    expect((await screen.findByRole("alert")).textContent).toContain("仓库可能已迁移或改名");
    postResponse = () => json({ error: "secret internal detail" }, 400);
    click("保存配置");
    await waitFor(() => expect(screen.getByRole("alert").textContent).toContain("操作未获受理"));
    expect(document.body.textContent).not.toContain("secret internal detail");
  });
  it.each([
    ["GitHub request failed; check credentials, rate limits and remote state", "GitHub CLI"],
    ["GitHub read interrupted by a transport error", "GitHub CLI"],
    ["No Git remote configured", "没有 Git 远端"],
    ["git failed; check credentials, rate limits and remote state", "核对仓库根目录"],
  ])("单远端项目可自动检测，保存错误能区分 %s", async (message, hint) => {
    setWorkspaceView({ ...view, config: null, binding: null, git_remotes: ["origin"] });
    postResponse = () => json({ error: message }, 400);
    setup();
    expect(await screen.findByRole("textbox", { name: "Git 远端" })).toHaveProperty("value", "");
    click("保存配置");
    expect((await screen.findByRole("alert")).textContent).toContain(hint);
  });
  it("外部刷新保留编辑，修订变化阻止旧配置保存", async () => {
    setup(); await screen.findByText("Sample issue"); click("配置"); change("Git 远端", "my-remote");
    setWorkspaceView({ ...view, config: { ...config, revision: 6, remote: "fresh" } }); await refresh();
    await screen.findByText("重新核对"); expect(screen.getByDisplayValue("my-remote")).toBeTruthy();
    expect(button("保存配置").matches(":disabled")).toBe(true);
    click("重新核对"); await screen.findByDisplayValue("fresh"); expect(posts).toHaveLength(0);
  });
  it("只读工作区可以巡检和外部巡检分类，但无法放行修复或使用外部代码实现", async () => {
    setWorkspaceView({ ...view, runs: [{ ...run, number: 19, status: "awaiting_ci" }] });
    render(<QueryClientProvider client={client}><AutomationManager workspace={workspace} language="zh-CN" onDirty={dirty}
      workspaces={[{ ...workspaces[0], access: "read_only" }]} /></QueryClientProvider>);
    fireEvent.click(await screen.findByText("Sample issue"));
    expect(button("立即巡检").matches(":disabled")).toBe(false);
    expect(button("设置修复范围").matches(":disabled")).toBe(true);
    click(/运行历史/); fireEvent.click(screen.getByText("#19"));
    expect(button("检查 CI").matches(":disabled")).toBe(true);
    expect(button("取消交付").matches(":disabled")).toBe(false);
    click("配置");
    fireEvent.click(screen.getByLabelText("允许使用外部 Agent"));
    expect(screen.getByLabelText("巡检分类 执行器").querySelectorAll("option")).toHaveLength(4);
    expect(screen.getByLabelText("代码实现 执行器").querySelectorAll("option")).toHaveLength(1);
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
    click("配置");
    fireEvent.click(screen.getByLabelText("允许使用外部 Agent"));
    expect(screen.getByLabelText("代码实现 执行器").querySelectorAll("option")).toHaveLength(1);
  });
});

describe("巡检与授权", () => {
  it("续扫、取消和重扫使用各自的身份参数", async () => {
    const scan = { id: run.id, status: "partial", updated_at: 100, next_page: 2, message: "" };
    setWorkspaceView({ ...view, scan }); setup(); await screen.findByText("续扫第 2 页");
    setWorkspaceView({ ...view, scan: { ...scan, status: "running" } }); click("续扫第 2 页");
    await screen.findByText("取消巡检"); setWorkspaceView({ ...view, scan }); click("取消巡检"); clickDialog("取消巡检");
    await screen.findByText("从头巡检"); click("从头巡检"); clickDialog("从头巡检");
    await waitFor(() => expect(posts).toHaveLength(3));
    expect(confirm).not.toHaveBeenCalled();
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
    click("拒绝此项"); clickDialog("取消"); expect(posts).toHaveLength(0);
    click("拒绝此项"); clickDialog("拒绝此项"); await screen.findByText("重新核对");
    expect(confirm).not.toHaveBeenCalled();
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
  it("展示实时执行步骤、支持待澄清发表评论与外部执行器一键开始修复", async () => {
    const extConfig = {
      ...config,
      allow_external: true,
      auto_comment: true,
      auto_deliver: true,
      delivery_target: "pr" as const,
      roles: {
        ...config.roles,
        triage: { executor: "agy" as const, profile: "", model: "" },
        implementation: { executor: "agy" as const, profile: "", model: "" },
      },
    };
    const clarifyItem: Item = {
      ...item,
      issue: { ...item.issue, number: 18, title: "Clarify me", url: "https://github.com/example/repo/issues/18" },
      classification: "needs-human",
      comment_draft: "请补充复现步骤与报错截图。",
      comment: { url: "https://github.com/example/repo/issues/18#issuecomment-1", at: 100, current: true },
    };
    setWorkspaceView({
      ...view,
      config: extConfig,
      items: [clarifyItem, item],
      scan: {
        id: run.id,
        status: "running",
        stage: "triage",
        current_issue: 18,
        message: "Inspecting repository & classifying issue #18 with agy…",
        updated_at: 200,
        next_page: 1,
        steps: [
          { stage: "fetch", message: "Fetching open issues (page 1)…", at: 190 },
          { stage: "triage", message: "Inspecting repository & classifying issue #18 with agy…", at: 200 },
        ],
      },
    });
    setup();
    expect(await screen.findByText(/当前执行进度/)).toBeTruthy();
    expect(screen.getAllByText(/正在用 agy 读码并分析 #18/).length).toBeGreaterThan(0);

    // 巡检结束后验证待澄清发表评论与一键开始修复
    setWorkspaceView({
      ...view,
      config: extConfig,
      items: [clarifyItem, item],
      scan: {
        id: run.id,
        status: "completed",
        stage: "completed",
        current_issue: null,
        message: "Scan finished",
        updated_at: 210,
        next_page: null,
        steps: [{ stage: "completed", message: "Scan finished", at: 210 }],
      },
    });
    await refresh();
    fireEvent.click(await screen.findByText("Clarify me"));
    expect(screen.getAllByText("已评论等待回复").length).toBeGreaterThan(0);
    click("重新发表评论");
    await waitFor(() => expect(posts[0]).toMatchObject({
      action: "comment",
      number: 18,
      body: "请补充复现步骤与报错截图。",
    }));

    fireEvent.click(screen.getByText("Sample issue"));
    click("一键开始修复");
    clickDialog("一键开始修复");
    await waitFor(() => expect(posts[1]).toMatchObject({
      action: "approve",
      number: 17,
      approval: { autonomous: true, allow_push: true, allow_pr: true, exclusive_writer: true },
    }));
  });
});

describe("交付历史与校验", () => {
  const blocked: Run = { ...run, approval: { ...approval, autonomous: true }, status: "blocked", stage: "blocked", message: "An approved file contains binary or sensitive data" };
  it("阻塞后可确认使用内置模型从基线重开", async () => {
    setWorkspaceView({ ...view, runs: [blocked] }); setup(); await screen.findByText("Sample issue"); click(/运行历史/);
    fireEvent.click(screen.getByText("#17"));
    expect(screen.getByText(/可安全处理的文件不足/)).toBeTruthy();
    click("用内置模型重新开始");
    expect(posts).toHaveLength(0);
    clickDialog("用内置模型重新开始");
    await waitFor(() => expect(posts[0]).toMatchObject({action:"resume", run_id:run.id, generation:6, revision:5, restart_builtin:true}));
  });
  it("过期批次可按当前配置定向巡检", async () => {
    setWorkspaceView({ ...view, runs: [{...blocked, numbers:[17,18],revision:4}] }); setup(); await screen.findByText("Sample issue"); click(/运行历史/);
    fireEvent.click(screen.getByText("#17, #18"));
    expect(screen.queryByText("用内置模型重新开始")).toBeNull();
    click("重新巡检这批 Issue"); clickDialog("重新巡检这批 Issue");
    await waitFor(() => expect(posts[0]).toMatchObject({action:"scan",revision:5,restart:false,issue_numbers:[17,18]}));
  });
  it("缩小自动合并批次后，可单独重查原批次中的 Issue", async () => {
    setWorkspaceView({ ...view, config:{...config,auto_merge:true,batch_size:1}, runs: [{...blocked, numbers:[17,18],revision:4}] });
    setup(); await screen.findByText("Sample issue"); click(/运行历史/);
    fireEvent.click(screen.getByText("#17, #18"));
    click("重新巡检 #18"); clickDialog("重新巡检这批 Issue");
    await waitFor(() => expect(posts[0]).toMatchObject({action:"scan",revision:5,restart:false,issue_numbers:[18]}));
  });
  it("只读工作区禁止重开", async () => {
    setWorkspaceView({ ...view, writable:false, runs:[blocked] });
    setup(); await screen.findByText("Sample issue"); click(/运行历史/);
    fireEvent.click(screen.getByText("#17"));
    expect(button("用内置模型重新开始").matches(":disabled")).toBe(true);
    expect(button("重新巡检这批 Issue").matches(":disabled")).toBe(true);
    expect(posts).toHaveLength(0);
  });
  it("已推送的记录不允许重新实现", async () => {
    setWorkspaceView({ ...view, runs: [{...blocked,pushed:run.head_sha}] }); setup(); await screen.findByText("Sample issue"); click(/运行历史/);
    fireEvent.click(screen.getByText("#17"));
    expect(screen.queryByText("用内置模型重新开始")).toBeNull();
    expect(screen.queryByText("重新巡检这批 Issue")).toBeNull();
    click("调整自动化配置"); expect(button("保存配置")).toBeTruthy();
  });
  it("区分仅本地交付、仅推送和通过 CI，不把不同提交显示成已通过", async () => {
    const done = { ...run, status: "completed" as const, stage: "completed", verified: run.head_sha, message: "runtime note" };
    const pushed = { ...done, pushed: run.head_sha, approval: { ...approval, allow_push: true, exclusive_writer: true } };
    const checked = { ...pushed, pr_url: "https://github.com/example/repo/pull/12", approval: { ...pushed.approval, allow_pr: true } };
    setWorkspaceView({ ...view, runs: [done] }); setup(); await screen.findByText("Sample issue"); click(/运行历史/);
    fireEvent.click(screen.getByText("#17")); expect(screen.getByText(/保留本地提交，未推送/)).toBeTruthy();
    setWorkspaceView({ ...view, runs: [pushed] }); await refresh(); await screen.findByText(/未创建 PR/);
    setWorkspaceView({ ...view, runs: [checked] }); await refresh(); await screen.findByText(/CI 检查全部通过/);
    setWorkspaceView({ ...view, runs: [{ ...checked, verification_mode: "skip" }] }); await refresh();
    await screen.findByText(/已跳过自动测试/); expect(screen.queryByText(/CI 检查全部通过/)).toBeNull();
    setWorkspaceView({ ...view, runs: [{ ...checked, pushed: run.base_sha }] }); await refresh();
    await screen.findByText(/runtime note/); expect(screen.queryByText(/CI 检查全部通过/)).toBeNull();
  });
  it.each([
    ["running", "取消交付", "取消交付", "cancel", true],
    ["awaiting_ci", "检查 CI", "确认检查 CI", "check_ci", false],
    ["interrupted", "恢复交付", "确认恢复", "resume", false],
  ] as const)("%s 只能提交明确确认的运行代次", async (status, action, final, expected, inDialog) => {
    setWorkspaceView({ ...view, runs: [{ ...run, status }] }); setup(); await screen.findByText("Sample issue"); click(/运行历史/);
    fireEvent.click(screen.getByText("#17")); expect(screen.getAllByText(/prepared/).length).toBeGreaterThan(0); click(action);
    expect(posts).toHaveLength(0);
    if (inDialog) clickDialog(final);
    else click(final);
    await waitFor(() => expect(posts[0]).toMatchObject({ action: expected, run_id: run.id, generation: 6, revision: 5 }));
    expect(confirm).not.toHaveBeenCalled();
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
