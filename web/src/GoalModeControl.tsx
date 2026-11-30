import { useState } from "react";
import { ChevronDown, ChevronUp } from "lucide-react";
import type { Messages } from "./i18n";

type GoalMessages = Pick<Messages, "goalModeHint" | "goalBarLabel" | "goalBarExpand" | "goalBarCollapse">;

/// 目标模式由 /goal 启停；这里仅展示已有目标。
export function GoalModeControl({ goal, enabled, messages: t }: {
  goal: string;
  enabled: boolean;
  messages: GoalMessages;
}) {
  const [expanded, setExpanded] = useState(false);
  const statement = goal.trim();
  if (!enabled || !statement) return null;

  return (
    <div className="goal-mode-control">
      <div className={`goal-bar${expanded ? " expanded" : ""}`}>
        <span className="goal-bar-label">{t.goalBarLabel}</span>
        <span className="goal-bar-text">{statement}</span>
        <button
          type="button"
          className="goal-bar-toggle"
          aria-expanded={expanded}
          aria-label={expanded ? t.goalBarCollapse : t.goalBarExpand}
          title={t.goalModeHint}
          onClick={() => setExpanded((current) => !current)}
        >
          {expanded ? <ChevronUp size={14} aria-hidden="true" /> : <ChevronDown size={14} aria-hidden="true" />}
        </button>
      </div>
    </div>
  );
}
