// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { afterEach, expect, it, vi } from "vitest";
import { useState } from "react";
import { DesktopChangesPanel, DesktopChangesToggle } from "./DesktopChanges";
import { useDesktopChanges, type ChangedFile } from "./useDesktopChanges";

const workspace = "/fixture/workspace";
const session = "fixture-session";
const tracked: ChangedFile = {
  path: "run.txt", old_path: null, kind: "modified", staged: true, unstaged: true, additions: 4, deletions: 2, binary: false,
  staged_additions: 3, staged_deletions: 0, unstaged_additions: 1, unstaged_deletions: 2,
};
// Old hosts may send a misleading status and line counts for untracked files.
const other: ChangedFile = { path: "prior.txt", old_path: null, kind: "untracked", staged: false, unstaged: true, additions: 900, deletions: 12, binary: true };

function Workbench() {
  const [open, setOpen] = useState(false);
  const query = useDesktopChanges(workspace, session, 0, open);
  return <>
    <DesktopChangesToggle language="zh-CN" open={open} summary={query.data?.snapshot?.summary} onToggle={() => setOpen(!open)} />
    {open && <DesktopChangesPanel language="zh-CN" workspace={workspace} session={session} query={query} folders={[workspace, "/fixture/repo"]} onClose={() => setOpen(false)} />}
  </>;
}

function workbench() {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  render(<QueryClientProvider client={client}><Workbench /></QueryClientProvider>);
  const trigger = screen.getByRole("button", { name: /^工作区改动/ });
  expect(trigger.getAttribute("aria-expanded")).toBe("false");
  return trigger;
}

function changes(id: string, files: ChangedFile[] = [tracked, other], extra: Record<string, unknown> = {}, sessionPaths: string[] | null = [tracked.path]) {
  return Response.json({ git: true, branch: "main", session_paths: sessionPaths, snapshot: { id, files, ...extra } });
}

function params(request: string) { return new URL(request, "http://localhost").searchParams; }

afterEach(() => { cleanup(); vi.unstubAllGlobals(); });

it("counts a tracked path once but shows both Git areas and only requests tracked patches", async () => {
  const responses = vi.fn(async (request: string) => {
    if (request.startsWith("/api/workspaces/changes/file?")) {
      const query = params(request);
      expect([query.get("workspace"), query.get("session"), query.get("snapshot_id"), query.get("path")]).toEqual([workspace, session, "snapshot-1", tracked.path]);
      return Response.json({ content: "@@ -1 +1 @@\n-old\n+" + query.get("area") + "\n" });
    }
    expect(request.startsWith("/api/workspaces/changes?")).toBe(true);
    return changes("snapshot-1");
  });
  vi.stubGlobal("fetch", responses);
  const trigger = workbench();
  expect(await screen.findByRole("button", { name: "工作区改动 2 个文件 已跟踪文件行数 +4 −2" })).toBe(trigger);
  fireEvent.click(trigger);

  const staged = await screen.findByRole("region", { name: "已暂存" });
  const unstaged = screen.getByRole("region", { name: "已跟踪 · 未暂存" });
  const untracked = screen.getByRole("region", { name: "未跟踪" });
  expect(within(staged).getByText("+3")).toBeTruthy();
  expect(within(unstaged).getByText("+1")).toBeTruthy();
  expect(within(unstaged).queryByText(other.path)).toBeNull();
  expect(within(untracked).queryByRole("button")).toBeNull();
  fireEvent.click(within(untracked).getByText(other.path));
  expect(screen.queryByRole("region", { name: "文件差异" })).toBeNull();
  fireEvent.click(within(staged).getByRole("button", { name: /^run.txt/ }));
  expect(await screen.findByText("+staged")).toBeTruthy();
  expect(screen.getByText("记录只标记涉及的文件。下方差异可能包含其他来源的改动。")).toBeTruthy();
  fireEvent.click(screen.getByRole("button", { name: "未暂存" }));
  expect(await screen.findByText("+unstaged")).toBeTruthy();
  expect(responses.mock.calls.filter(([path]) => path.includes("/file?"))).toHaveLength(2);
  fireEvent.keyDown(screen.getByRole("complementary"), { key: "Escape" });
  expect(screen.queryByRole("complementary")).toBeNull();
});

it("requires a fresh snapshot after a conflict and does not invent a session attribution", async () => {
  let id = "stale";
  vi.stubGlobal("fetch", vi.fn(async (request: string) => {
    if (request.includes("/file?")) {
      return params(request).get("snapshot_id") === "stale"
        ? new Response(null, { status: 409 }) : Response.json({ content: "+fresh\n" });
    }
    return changes(id, [tracked, other], {}, null);
  }));
  fireEvent.click(workbench());
  const group = await screen.findByRole("region", { name: "已跟踪 · 未暂存" });
  expect(screen.queryByTitle("本会话涉及")).toBeNull();
  fireEvent.click(within(group).getByRole("button", { name: /^run.txt/ }));
  expect((await screen.findByRole("alert")).textContent).toBe("工作区已变化，请刷新改动。");
  id = "fresh";
  fireEvent.click(screen.getByRole("button", { name: "刷新改动" }));
  expect(await screen.findByText("+fresh")).toBeTruthy();
});

it("hides oversized legacy untracked lists until filtered by path", async () => {
  const files = Array.from({ length: 87923 }, (_, index) => ({ kind: "untracked", path: "tmp/file-" + index }));
  const response = new Response();
  vi.spyOn(response, "json").mockResolvedValue({ git: true, snapshot: { id: "large", files } });
  vi.stubGlobal("fetch", vi.fn(async () => response));
  const trigger = workbench();
  expect(await screen.findByRole("button", { name: "工作区改动 未跟踪" })).toBe(trigger);
  expect(trigger.textContent).not.toContain("87923");
  fireEvent.click(trigger);
  expect(screen.queryAllByRole("listitem")).toHaveLength(0);
  expect(screen.queryByRole("button", { name: "下一页" })).toBeNull();
  expect(screen.getByText(/未跟踪文件过多（87923 个，超过 500 个上限）/)).toBeTruthy();
  fireEvent.change(screen.getByRole("searchbox"), { target: { value: "FILE-87922" } });
  expect(await screen.findByText("tmp/file-87922")).toBeTruthy();
  expect(screen.getAllByRole("listitem")).toHaveLength(1);
  fireEvent.change(screen.getByRole("searchbox"), { target: { value: "missing" } });
  expect(await screen.findByText("没有匹配的路径")).toBeTruthy();
});

it("hides oversized host-paged untracked lists by default and still supports filtered search", async () => {
  const responses = vi.fn(async (request: string) => {
    expect(request.includes("/file?")).toBe(false);
    const query = params(request);
    const offset = Number(query.get("untracked_offset"));
    const filter = query.get("untracked_filter");
    const path = filter === "needle" ? "deep/Needle" : "tmp/" + offset;
    return changes("large", [tracked, { ...other, path }], {
      untracked_total: 87922, untracked_matched: filter ? 1 : 87922, untracked_offset: offset,
      untracked_has_more: !filter, total_files: 87923, truncated: true,
    });
  });
  vi.stubGlobal("fetch", responses);
  fireEvent.click(workbench());
  expect(await screen.findByText("部分统计")).toBeTruthy();
  expect(screen.getByRole("button", { name: /已跟踪 ≥1 个文件 已跟踪文件行数 \+4 −2/ })).toBeTruthy();
  expect(screen.getByText(/≥87923 个文件/)).toBeTruthy();
  expect(screen.queryByText("tmp/0")).toBeNull();
  expect(screen.queryByRole("button", { name: "下一页" })).toBeNull();
  expect(screen.getByText(/未跟踪文件过多（≥87922 个，超过 500 个上限）/)).toBeTruthy();
  // Small tracked group remains visible alongside an oversized untracked tree.
  expect(within(screen.getByRole("region", { name: "已暂存" })).getByText("run.txt")).toBeTruthy();
  fireEvent.change(screen.getByRole("searchbox"), { target: { value: "NEEDLE" } });
  expect(await screen.findByText("deep/Needle")).toBeTruthy();
  expect(screen.queryByRole("button", { name: "下一页" })).toBeNull();
  const search = params(responses.mock.calls.at(-1)![0]);
  expect(search.get("untracked_offset")).toBe("0");
  expect(search.get("snapshot_id")).toBe("large");
});

it("keeps a staged deletion distinct from its untracked replacement and skips binary patches", async () => {
  const responses = vi.fn(async () => changes("mixed", [
    { ...other, path: tracked.path }, { ...tracked, staged_binary: true, kind: "deleted", unstaged: false },
  ]));
  vi.stubGlobal("fetch", responses);
  fireEvent.click(workbench());
  const staged = await screen.findByRole("region", { name: "已暂存" });
  expect(screen.getByRole("button", { name: /1 个文件/ })).toBeTruthy();
  fireEvent.click(within(staged).getByRole("button"));
  expect(within(screen.getByRole("region", { name: "文件差异" })).getByText("二进制文件")).toBeTruthy();
  expect(responses).toHaveBeenCalledTimes(1);
});

it("previews another workspace without attributing its files to the chat", async () => {
  const requests = vi.fn(async (request: string) => params(request).get("workspace") === workspace
    ? Response.json({ git: false, snapshot: null }) : changes("other", []));
  vi.stubGlobal("fetch", requests);
  fireEvent.click(workbench());
  const pick = await screen.findByRole("combobox", { name: "选择工作区查看 Git 改动" });
  fireEvent.click(pick);
  const menu = screen.getByRole("listbox", { name: "选择工作区查看 Git 改动" });
  fireEvent.click(within(menu).getByRole("option", { name: "/fixture/repo" }));
  expect(screen.queryByRole("listbox")).toBeNull();
  expect(await screen.findByText("当前工作区没有改动")).toBeTruthy();
  const query = params(requests.mock.calls.at(-1)![0]);
  expect(query.get("workspace")).toBe("/fixture/repo");
  expect(query.has("session")).toBe(false);
  fireEvent.change(screen.getByRole("combobox"), { target: { value: workspace } });
  expect(await screen.findByText("请打开 Git 工作树的根目录查看改动")).toBeTruthy();
});

it("distinguishes a clean tree, a non-Git workspace and a failed refresh", async () => {
  vi.stubGlobal("fetch", vi.fn()
    .mockResolvedValueOnce(changes("empty", []))
    .mockResolvedValueOnce(Response.json({ git: false, snapshot: null }))
    .mockResolvedValueOnce(new Response(null, { status: 500 })));
  fireEvent.click(workbench());
  expect(await screen.findByText("当前工作区没有改动")).toBeTruthy();
  fireEvent.click(screen.getByRole("button", { name: "刷新改动" }));
  expect(await screen.findByText("请打开 Git 工作树的根目录查看改动")).toBeTruthy();
  fireEvent.click(screen.getByRole("button", { name: "刷新改动" }));
  expect((await screen.findByRole("alert")).textContent).toBe("无法读取改动");
});

it("does not mix a later untracked page with an older workspace summary", async () => {
  const page = { untracked_total: 2, untracked_matched: 2, total_files: 2 };
  vi.stubGlobal("fetch", vi.fn(async (request: string) => params(request).has("untracked_offset")
    ? changes("changed", [{ ...other, path: "new-file" }], page)
    : changes("initial", [other], page)));
  fireEvent.click(workbench());
  fireEvent.click(await screen.findByRole("button", { name: "下一页" }));
  expect((await screen.findByRole("alert")).textContent).toBe("工作区已变化，请刷新改动。");
  expect(screen.queryByText("new-file")).toBeNull();
});

function slowWorkspace() {
  let finish!: (response: Response) => void;
  const pending = new Promise<Response>((resolve) => { finish = resolve; });
  const responses = vi.fn(async (request: string) => {
    const query = params(request);
    if (request.includes("/file?")) {
      return Response.json({ content: "+" + query.get("snapshot_id") + "-" + query.get("area") + "\n" });
    }
    if (query.get("tracked_only") === "true") {
      expect([query.get("workspace"), query.get("session")]).toEqual([workspace, session]);
      return changes("preview", [tracked]);
    }
    return pending;
  });
  vi.stubGlobal("fetch", responses);
  return { finish, responses };
}

it("opens tracked patches during a slow scan and keeps the selected Git area after the complete result", async () => {
  const { finish, responses } = slowWorkspace();
  const trigger = workbench();
  fireEvent.click(trigger);
  expect(responses).toHaveBeenCalledTimes(1);
  expect(await screen.findByText("正在读取未跟踪文件…", {}, { timeout: 3000 })).toBeTruthy();
  expect(screen.getByRole("button", { name: /已跟踪 1 个文件 已跟踪文件行数 \+4 −2/ })).toBe(trigger);
  const staged = screen.getByRole("region", { name: "已暂存" });
  fireEvent.click(within(staged).getByRole("button", { name: /^run.txt/ }));
  expect(await screen.findByText("+preview-staged")).toBeTruthy();
  finish(changes("full"));
  expect(await screen.findByText("+full-staged")).toBeTruthy();
  expect(screen.getByText(other.path)).toBeTruthy();
  expect(screen.queryByText("正在读取未跟踪文件…")).toBeNull();
  expect(responses.mock.calls.filter(([url]) => params(url).has("tracked_only"))).toHaveLength(1);
});

it("keeps tracked changes if the full scan fails and refreshes to the complete view", async () => {
  const { finish, responses } = slowWorkspace();
  fireEvent.click(workbench());
  expect(await screen.findByText("正在读取未跟踪文件…", {}, { timeout: 3000 })).toBeTruthy();
  finish(new Response(null, { status: 500 }));
  expect((await screen.findByRole("alert")).textContent).toContain("无法读取未跟踪文件，请刷新改动。");
  const unstaged = screen.getByRole("region", { name: "已跟踪 · 未暂存" });
  fireEvent.click(within(unstaged).getByRole("button", { name: /^run.txt/ }));
  expect(await screen.findByText("+preview-unstaged")).toBeTruthy();
  responses.mockResolvedValueOnce(changes("recovered"));
  fireEvent.click(screen.getByRole("button", { name: "刷新改动" }));
  expect(await screen.findByText("+recovered-unstaged")).toBeTruthy();
  expect(screen.queryByRole("alert")).toBeNull();
  expect(screen.getByText(other.path)).toBeTruthy();
});

it("keeps a very large tracked tree accessible via search without rendering the giant list", async () => {
  const files = Array.from({ length: 1000 }, (_, index) => ({ ...tracked, path: "src/" + index }));
  vi.stubGlobal("fetch", vi.fn(async () => changes("many-tracked", files)));
  const trigger = workbench();
  expect(await screen.findByRole("button", { name: "工作区改动 已跟踪文件行数 +4000 −2000" })).toBe(trigger);
  expect(trigger.textContent).not.toContain("1000");
  fireEvent.click(trigger);
  expect(await screen.findByText("1000 个文件")).toBeTruthy();
  expect(screen.queryAllByRole("listitem")).toHaveLength(0);
  expect(screen.getAllByText(/变动文件过多（1000 个，超过 500 个上限）/).length).toBeGreaterThan(0);
  expect(screen.getByRole("searchbox")).toBeTruthy();
  fireEvent.change(screen.getByRole("searchbox"), { target: { value: "src/999" } });
  expect(await screen.findAllByText("src/999")).toHaveLength(2);
});

it("counts a mixed staged and unstaged path only once when generated files swamp the tree", async () => {
  const files = Array.from({ length: 18 }, (_, index) => ({ ...tracked, path: "src/" + index }));
  vi.stubGlobal("fetch", vi.fn(async () => changes("mixed", [...files, other], { total_files: 87923, untracked_total: 87905 })));
  const trigger = workbench();
  expect(await screen.findByRole("button", { name: "工作区改动 已跟踪 18 个文件 已跟踪文件行数 +72 −36" })).toBe(trigger);
  expect(trigger.textContent).not.toContain("87923");
});
