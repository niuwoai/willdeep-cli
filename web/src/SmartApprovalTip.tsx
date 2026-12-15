import { useState } from "react";
import { ChevronRight, ShieldCheck, X } from "lucide-react";
import type { Language } from "./i18n";
import { permissionsText } from "./permissionsMessages";
import "./permissionsPanel.css";

const dismissedKey = "willdeep.web.smart-approval-tip.dismissed";

function dismissed() {
  try { return localStorage.getItem(dismissedKey) === "1"; }
  catch { return false; }
}

export function SmartApprovalTip({ language, visible, onReview }: {
  language: Language;
  visible: boolean;
  onReview: () => void;
}) {
  const [hidden, setHidden] = useState(dismissed);
  if (!visible || hidden) return null;
  const t = permissionsText(language);
  return <div className="smart-approval-tip">
    <button type="button" className="smart-approval-review" onClick={() => {
      setHidden(true);
      onReview();
    }}>
      <ShieldCheck size={15} aria-hidden="true" />
      <span>{t.smartTip}</span>
      <ChevronRight size={14} aria-hidden="true" />
    </button>
    <button type="button" title={t.hideSmartTip} aria-label={t.hideSmartTip} onClick={() => {
      setHidden(true);
      try { localStorage.setItem(dismissedKey, "1"); } catch { /* Keep it hidden in this tab. */ }
    }}><X size={14} aria-hidden="true" /></button>
  </div>;
}
