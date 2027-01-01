import type { ReactNode } from "react";
import type { Language, Messages } from "./i18n";
import { UsageTipStrip } from "./UsageTipStrip";
import type { ComposerNotice } from "./useComposerNotices";

type Props = {
  language: Language;
  messages: Messages;
  notice: ComposerNotice | null;
  activity: string;
  tipsEnabled: boolean;
  suppressTips: boolean;
  children?: ReactNode;
};

export function ComposerStatus({ language, messages, notice, activity, tipsEnabled, suppressTips, children }: Props) {
  const text = notice?.text || activity;
  const pending = !notice || notice.kind === "sending";
  return (
    <div className="composer-status">
      <div role="status" aria-atomic="true" className="composer-status-live">
        {text && (
          <div className={notice ? `selection-notice ${notice.kind}` : "thinking-strip"}>
            <span className={pending ? "thinking-pulse" : "notice-dot"} aria-hidden="true" />
            <span className="composer-status-text" title={text}>{text}</span>
          </div>
        )}
      </div>
      {children}
      <UsageTipStrip language={language} messages={messages} enabled={tipsEnabled} suppressed={suppressTips || !!text} />
    </div>
  );
}
