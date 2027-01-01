import { useCallback, useEffect, useRef } from "react";
import { Users, X } from "lucide-react";
import type { Language, Messages } from "./i18n";
import { RuntimeSidebar, type AgentRunsPage, type RuntimeActivity } from "./RuntimeSidebar";

type Props = {
  activity: RuntimeActivity;
  workspace: string;
  session: string;
  language: Language;
  messages: Messages;
  onClose: () => void;
};

export function SessionAgentTeamToggle({ title, open, onToggle, count }: {
  title: string; open: boolean; onToggle: () => void; count: number;
}) {
  return <button type="button" className="desktop-toolbar-button" aria-label={title} title={title}
    aria-controls="session-agent-team" aria-expanded={open} onClick={onToggle}>
    <Users size={17} aria-hidden="true" />{count > 0 && <span>{count}</span>}
  </button>;
}

export function SessionAgentTeam({ activity, workspace, session, language, messages: t, onClose }: Props) {
  const panel = useRef<HTMLElement>(null);
  const team = activity.teams?.find(item => item.parent_session_id === session);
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

  return <>
    <button type="button" className="desktop-changes-backdrop" onClick={onClose} aria-label={t.close} />
    <aside className="desktop-changes session-agent-team" id="session-agent-team" aria-label={t.agentTeam}
      tabIndex={-1} ref={panel} onKeyDown={event => {
        if (event.key === "Escape" && !event.nativeEvent.isComposing) {
          event.stopPropagation();
          onClose();
        }
      }}>
      <header className="desktop-changes-heading">
        <strong>{t.agentTeam}</strong>
        <button className="desktop-toolbar-button" type="button" onClick={onClose} title={t.close} aria-label={t.close}><X size={17} /></button>
      </header>
      <div className="desktop-changes-body">
        {!team && !activity.team_statistics_unavailable && <p className="desktop-changes-message">{t.agentTeamEmpty}</p>}
        <RuntimeSidebar teamOnly activity={{ ...activity, teams: team ? [team] : [], agents: team ? activity.agents : [] }}
          events={[]} messages={t} language={language} onOpenGate={() => {}} onIgnoreEvent={async () => {}}
          onLoadRuns={loadRuns} />
      </div>
    </aside>
  </>;
}
