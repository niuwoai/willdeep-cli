import { useEffect, useRef } from "react";
import { isDesktop } from "./desktopHost";
import type { RailSelection } from "./PluginRail";

export function railFromHash(): RailSelection {
  const hash = window.location.hash.slice(1);
  switch (hash) {
    case "cli": case "mcp-servers": return { kind: isDesktop ? hash : "configuration" };
    case "agents": case "agent-experiments": case "schedules": case "automations":
    case "federation": case "intake": case "mcp": case "configuration":
      return { kind: hash };
    case "plugins": return { kind: "center" };
  }
  const plugin = hash.startsWith("plugin/") ? hash.slice("plugin/".length) : "";
  return plugin ? { kind: "plugin", qualifiedId: decodeURIComponent(plugin) } : { kind: "conversation" };
}

function hashForRail(selection: RailSelection): string {
  if (selection.kind === "conversation") return "";
  if (selection.kind === "center") return "#plugins";
  if (selection.kind === "plugin") return `#plugin/${encodeURIComponent(selection.qualifiedId)}`;
  return `#${selection.kind}`;
}

function url(hash: string) {
  return `${window.location.pathname}${window.location.search}${hash}`;
}

function historyIndex(): number | undefined {
  const index = window.history.state?.railIndex;
  return Number.isSafeInteger(index) ? index : undefined;
}

export function useRailHistory(current: RailSelection, select: (next: RailSelection) => boolean) {
  const index = useRef(historyIndex() ?? 0);
  const hash = hashForRail(current);
  useEffect(() => {
    // 内部重定向只更新当前记录。菜单与页签的主动导航才添加记录。
    if (window.location.hash !== hash || historyIndex() === undefined) {
      window.history.replaceState({ ...window.history.state, railIndex: index.current }, "", url(hash));
    }
    const onPopState = () => {
      // 跨多条记录回到相同地址时不会收到 hashchange。不同地址只由后者确认一次。
      if (window.location.hash === hash) index.current = historyIndex() ?? index.current;
    };
    const onHashChange = () => {
      const next = railFromHash();
      let target = historyIndex();
      if (target === undefined) {
        // 手动输入的新锚点已经占用一条历史记录。先标记它，取消时才可以退回原位置。
        target = index.current + 1;
        window.history.replaceState({ ...window.history.state, railIndex: target }, "");
      }
      if (hashForRail(next) === hash || select(next)) {
        index.current = target;
        return;
      }
      if (target !== index.current) window.history.go(index.current - target);
      else window.history.replaceState({ ...window.history.state, railIndex: index.current }, "", url(hash));
    };
    window.addEventListener("popstate", onPopState);
    window.addEventListener("hashchange", onHashChange);
    return () => {
      window.removeEventListener("popstate", onPopState);
      window.removeEventListener("hashchange", onHashChange);
    };
  }, [hash, select]);

  return (next: RailSelection) => {
    const target = hashForRail(next);
    if (target === hash || !select(next)) return false;
    // 仅为进出任务管理页和切换页签增加记录，其他入口维持原有的替换行为。
    const taskPage = (page: RailSelection) => page.kind === "schedules" || page.kind === "automations";
    if (taskPage(current) || taskPage(next)) {
      index.current += 1;
      window.history.pushState({ railIndex: index.current }, "", url(target));
    }
    return true;
  };
}
