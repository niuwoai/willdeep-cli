import { useState } from "react";
import { ChevronDown, ChevronUp } from "lucide-react";
import type { Messages } from "./i18n";

type GoalMessages = Pick<Messages, "goalMode" | "goalModeHint" | "goalBarLabel" | "goalBarExpand" | "goalBarCollapse">;

/// 目标由模型根据聊天内容定，界面只展示，不提供改写入口。
/// 关掉目标模式仍是用户的决定，走同一个开关。
export function GoalModeControl({ goal, enabled, messages: t, onChange }: {
  goal: string;
  enabled: boolean;
  messages: GoalMessages;
  onChange: (goal: string, enabled: boolean) => void;
}) {
  const [expanded, setExpanded] = useState(false);
  const statement = goal.trim();
  const visible = enabled && statement.length > 0;

  return (
    <div className="goal-mode-control">
      <label className="goal-mode-toggle">
        <input type="checkbox" checked={enabled} onChange={(event) => onChange(goal, event.target.checked)} />
        <span>{t.goalMode}</span>
      </label>
      {visible && (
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
      )}
    </div>
  );
}
