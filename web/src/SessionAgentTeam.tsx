import { useCallback, useEffect, useRef, useState } from "react";
import { Users, X } from "lucide-react";
import type { Language, Messages } from "./i18n";
import { RuntimeSidebar, type AgentRunsPage, type RuntimeActivity } from "./RuntimeSidebar";

type Props = {
  activity: RuntimeActivity;
  workspace: string;
  session: string;
  language: Language;
  messages: Messages;
  onRefresh: () => Promise<unknown>;
  onClose: () => void;
};

type Action = "prompt" | "retry_model" | "retry" | "continue" | "stop";

const hints = {
  "zh-CN": { retry: "请先核对上次执行的结果。重试会重新运行这个子任务。", accepted: "请求已提交，等待运行时处理。", unavailable: "当前任务没有可用的只读角色。" },
  en: { retry: "Check the previous outcome first. Retrying runs this task again.", accepted: "Request submitted to the runtime.", unavailable: "No read-only roles are available in this task." },
  ja: { retry: "前回の結果を確認してください。再試行するとタスクが再実行されます。", accepted: "リクエストを送信しました。", unavailable: "このタスクで利用できる読み取り専用ロールはありません。" },
};

export function SessionAgentTeamToggle({ title, open, onToggle, count }: {
  title: string; open: boolean; onToggle: () => void; count: number;
}) {
  return <button type="button" className="desktop-toolbar-button" aria-label={title} title={title}
    aria-controls="session-agent-team" aria-expanded={open} onClick={onToggle}>
    <Users size={17} aria-hidden="true" />{count > 0 && <span>{count}</span>}
  </button>;
}

export function SessionAgentTeam({ activity, workspace, session, language, messages: t, onRefresh, onClose }: Props) {
  const panel = useRef<HTMLElement>(null);
  const [notice, setNotice] = useState<{ failed: boolean; text: string } | null>(null);
  const [action, setAction] = useState<{ id: string; kind: Action; value: string } | null>(null);
  const [sending, setSending] = useState(false);
  const submission = useRef(false);
  const labels = hints[language];
  const team = activity.teams?.find(item => item.parent_session_id === session);
  const choices = team?.read_only_profiles;
  const actionTitle = action && {
    prompt: t.instruct, continue: t.continueAgent, retry: t.retry, retry_model: t.changeModel, stop: t.stop,
  }[action.kind];
  useEffect(() => {
    const previous = document.activeElement;
    panel.current?.focus();
    return () => { if (previous instanceof HTMLElement && previous.isConnected) previous.focus(); };
  }, []);
  const loadRuns = useCallback(async (id: string, after?: number) => {
    const params = new URLSearchParams({ workspace });
    if (after !== undefined) params.set("after", String(after));
    const response = await fetch("/api/runtime/agents/" + encodeURIComponent(id) + "/runs?" + params, { cache: "no-store" });
    if (!response.ok) throw new Error(t.runHistoryFailure);
    return await response.json() as AgentRunsPage;
  }, [workspace, t.runHistoryFailure]);

  async function submit(path: string, fields: Record<string, string>) {
    if (submission.current) return false;
    submission.current = true;
    setSending(true);
    setNotice(null);
    try {
      const response = await fetch("/api/runtime/agents/" + path, {
        method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify({ workspace, ...fields }),
      });
      if (!response.ok) {
        const detail = await response.json().catch(() => null);
        throw new Error(typeof detail?.error === "string" ? detail.error : response.statusText || t.toolFailed);
      }
      setNotice({ failed: false, text: labels.accepted });
      // Refresh failures cannot undo a dispatch that was already accepted.
      void onRefresh().catch(() => undefined);
      return true;
    } catch (error) {
      setNotice({ failed: true, text: error instanceof Error ? error.message : t.toolFailed });
      return false;
    } finally {
      submission.current = false;
      setSending(false);
    }
  }

  async function issueAction() {
    if (!action) return;
    const { id, kind, value } = action;
    const payload: Record<string, string> = {};
    if (kind === "retry_model") payload.model = value.trim();
    if (kind === "continue" || kind === "prompt") payload.message = value.trim();
    if (await submit(encodeURIComponent(id) + "/" + (kind === "retry_model" ? "retry" : kind), payload)) setAction(null);
  }

  const needsText = action && !["retry", "stop"].includes(action.kind);
  return <>
    <button type="button" className="desktop-changes-backdrop" onClick={onClose} aria-label={t.close} />
    <aside className="desktop-changes session-agent-team" id="session-agent-team" aria-label={t.agentTeam}
      tabIndex={-1} ref={panel} onKeyDown={event => {
        if (event.key === "Escape" && !event.nativeEvent.isComposing) {
          event.stopPropagation();
          if (action) setAction(null); else onClose();
        }
      }}>
      <header className="desktop-changes-heading">
        <strong>{t.agentTeam}</strong>
        <button className="desktop-toolbar-button" type="button" onClick={onClose} title={t.close} aria-label={t.close}><X size={17} /></button>
      </header>
      <div className="desktop-changes-body">
        {notice && <p role={notice.failed ? "alert" : "status"} className="desktop-changes-message">{notice.text}</p>}
        {action && <form className="team-action" onSubmit={event => { event.preventDefault(); void issueAction(); }}>
          <strong>{actionTitle} · {activity.agents.find(agent => agent.id === action.id)?.label ?? action.id.slice(0, 8)}</strong>
          {action.kind.startsWith("retry") && <p>{labels.retry}</p>}
          {needsText && <input type="text" aria-label={actionTitle ?? undefined} required autoFocus value={action.value}
            placeholder={action.kind === "continue" ? t.agentContinuePrompt : actionTitle ?? undefined}
            onChange={event => setAction({ ...action, value: event.target.value })} />}
          <div><button type="button" disabled={sending} onClick={() => setAction(null)}>{t.close}</button>
          <button type="submit" disabled={sending || !!(needsText && !action.value.trim())}>{actionTitle}</button></div>
        </form>}
        {choices?.length === 0 && <p className="desktop-changes-message">{labels.unavailable}</p>}
        <RuntimeSidebar teamOnly activity={{ ...activity, teams: team ? [team] : [], agents: team ? activity.agents : [] }}
          events={[]} messages={t} language={language} onOpenGate={() => {}} onIgnoreEvent={async () => {}}
          canSpawnAgent={!!choices?.length && !sending && !action}
          onSpawnAgent={(profile, prompt) => submit("spawn", { session_id: session, profile, prompt })}
          onAgentAction={async (id, kind, model) => {
            if (!sending) {
              setNotice(null);
              setAction({ id, kind, value: model ?? "" });
              panel.current?.querySelector(".desktop-changes-body")?.scrollTo?.(0, 0);
            }
          }}
          onLoadRuns={loadRuns} />
      </div>
    </aside>
  </>;
}
