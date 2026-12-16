import { useState, type ReactNode } from "react";
import type { Language } from "./i18n";
import { formatStepElapsed } from "./runActivity";

export type MessageMetadata = {
  sent_at_ms: number;
  input_tokens?: number;
  output_tokens?: number;
  duration_ms?: number;
};

const copy = {
  "zh-CN": { now: "当前", input: "输入 Token", output: "输出 Token", duration: "耗时", tokens: "Token", unknown: "未知" },
  en: { now: "Just now", input: "Input tokens", output: "Output tokens", duration: "Duration", tokens: "tokens", unknown: "Unknown" },
  ja: { now: "たった今", input: "入力トークン", output: "出力トークン", duration: "所要時間", tokens: "トークン", unknown: "不明" },
} satisfies Record<Language, Record<string, string>>;

const MINUTE_MS = 60_000;
const HOUR_MS = 60 * MINUTE_MS;
const DAY_MS = 24 * HOUR_MS;
const formatters = Object.fromEntries(Object.keys(copy).map((locale) => [locale, {
  relative: new Intl.RelativeTimeFormat(locale),
  absolute: new Intl.DateTimeFormat(locale, { dateStyle: "medium", timeStyle: "medium" }),
  exact: new Intl.NumberFormat(locale),
  compact: new Intl.NumberFormat(locale, { notation: "compact", maximumFractionDigits: 1 }),
}]));

function relativeTime(formatter: Intl.RelativeTimeFormat, time: number, now: number, current: string) {
  const age = Math.max(0, now - time);
  if (age < MINUTE_MS) return current;
  if (age < HOUR_MS) return formatter.format(-Math.floor(age / MINUTE_MS), "minute");
  if (age < DAY_MS) return formatter.format(-Math.floor(age / HOUR_MS), "hour");
  return formatter.format(-Math.floor(age / DAY_MS), "day");
}

export function ChatMessageRow({ role, metadata, language, children }: {
  role: "user" | "assistant" | "system";
  metadata?: MessageMetadata;
  language: Language;
  children: ReactNode;
}) {
  const [now, setNow] = useState(Date.now);
  const refreshTime = () => setNow((previous) => Date.now() - previous >= 30_000 ? Date.now() : previous);
  const labels = copy[language];
  const formats = formatters[language];
  const sentAt = metadata?.sent_at_ms;
  const input = role === "assistant" ? metadata?.input_tokens : undefined;
  const output = role === "assistant" ? metadata?.output_tokens : undefined;
  const duration = role === "assistant" ? metadata?.duration_ms : undefined;
  const hasTokens = input !== undefined || output !== undefined;
  const tokenLabel = hasTokens ? [
    `${labels.input} ${input === undefined ? labels.unknown : formats.exact.format(input)}`,
    `${labels.output} ${output === undefined ? labels.unknown : formats.exact.format(output)}`,
  ].join(" · ") : undefined;
  const tokenCount = (count: number | undefined) => count === undefined ? "—" : formats.compact.format(count);

  return <div className={`chat-message-row chat-message-${role}`} tabIndex={metadata ? 0 : undefined}
    onMouseEnter={metadata ? refreshTime : undefined} onFocus={metadata ? refreshTime : undefined}>
    {children}
    <div className="message-metadata" aria-hidden={metadata ? undefined : true}>
      {sentAt !== undefined && <time dateTime={new Date(sentAt).toISOString()} title={formats.absolute.format(sentAt)}>
        {relativeTime(formats.relative, sentAt, now, labels.now)}
      </time>}
      {hasTokens && <span title={tokenLabel}>
        <span className="message-metadata-sr">{tokenLabel}</span>
        <span aria-hidden="true">{tokenCount(input)} / {tokenCount(output)} {labels.tokens}</span>
      </span>}
      {duration !== undefined && <span>{labels.duration} {duration === 0 ? "0ms" : formatStepElapsed(duration)}</span>}
    </div>
  </div>;
}
