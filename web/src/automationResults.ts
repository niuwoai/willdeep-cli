import { automationDetail, automationStatus, scanTotals, type Translation } from "./automationMessages";
import { isActive, repositoryLink, type Run, type ScanSummary, type View } from "./automationTypes";
import type { Language } from "./i18n";

export type Scan = NonNullable<View["scan"]>;
export type Tone = "success" | "warning" | "failure" | "running" | "neutral";
export type Outcome = { title: string; tone: Tone; detail: string };

const refs = (numbers: number[]) => numbers.map(n => "#" + n).join(", ");
export const runRefs = (run: Run) => refs(run.numbers ?? [run.number]);

// Earlier runtimes kept only a bounded event log. Do not assume that a
// completed page had no errors when its first events have been discarded.
function previousSummary(scan: Scan) {
  const messages = (scan.steps ?? []).map(step => step.message);
  const totals = [scan.message, ...messages].map(scanTotals).find(Boolean);
  const summary: ScanSummary = {
    page: Number(/^Starting scan on page (\d+)$/.exec(messages[0])?.[1] ?? 1),
    reviewed: totals?.reviewed ?? 0, comments: totals?.comments ?? 0,
    cached: [], classification_failed: [], comment_failed: [],
  };
  let current: number | undefined;
  let unknownFailure = false;
  for (const message of messages) {
    const start = /^Inspecting repository & classifying issue #(\d+) /.exec(message);
    const cached = /^Reusing cached analysis for issue #(\d+)$/.exec(message);
    const comment = /^Could not post comment on issue #(\d+);/.exec(message);
    if (start) current = Number(start[1]);
    if (cached) { summary.cached.push(Number(cached[1])); current = undefined; }
    if (comment) summary.comment_failed.push(Number(comment[1]));
    if (message.startsWith("Classification failed;")) {
      if (current) summary.classification_failed.push(current);
      else unknownFailure = true;
      current = undefined;
    }
  }
  return { summary, unknownFailure, known: !!totals && messages.length > 0 && messages.length < 64 };
}

export function scanOutcome(scan: Scan, t: Translation, language: Language) {
  const { summary, unknownFailure, known } = scan.summary
    ? { summary: scan.summary, unknownFailure: false, known: true }
    : previousSummary(scan);
  const { reviewed, comments, cached, classification_failed: classification, comment_failed: comment } = summary;
  const issues = [
    classification.length && t("classifyMiss").replace("{issues}", refs(classification)),
    unknownFailure && t("classifyRetry"),
    comment.length && t("commentMiss").replace("{issues}", refs(comment)),
  ].filter((value): value is string => !!value);
  const complete = scan.status === "completed" || scan.status === "partial";
  const failed = scan.status === "failed" || (complete && known && reviewed === 0 && !!issues.length);
  const active = isActive(scan.status);
  const tone: Tone = failed ? "failure" : active ? "running" : !complete ? "neutral"
    : issues.length || scan.status === "partial" ? "warning" : known ? "success" : "neutral";
  const title = failed ? t("scanFailed") : active ? t("livePipeline")
    : !complete ? t("scanStopped").replace("{status}", automationStatus(language, scan.status))
    : issues.length ? t("scanMixed") : scan.status === "partial" ? t("morePages")
    : known ? t((summary.page ?? 1) > 1 ? "currentPage" : "scanSuccess") : t("scanEnded");
  const counts = t("scanCounts").replace("{reviewed}", String(reviewed)).replace("{comments}", String(comments));
  const detail = complete ? [
    known && counts,
    cached.length && t("usedCache").replace("{issues}", refs(cached)),
    issues.length && scan.status === "partial" && t("morePages"),
  ].filter(Boolean).join(" · ") : automationDetail(t, scan.message);
  return { title, tone, detail, issues, complete };
}

// Never claim publication, tests or merge based on a free-form worker message.
export function deliveryOutcome(run: Run, view: View, t: Translation, language: Language): Outcome {
  const detail = automationDetail(t, run.message);
  if (run.status !== "completed") {
    const active = isActive(run.status);
    const tone = active ? "running" : run.status === "failed" ? "failure"
      : ["blocked", "interrupted", "awaiting_ci"].includes(run.status) ? "warning" : "neutral";
    const status = automationStatus(language, active ? run.stage || run.status : run.status);
    const title = run.status === "failed" ? t("deliveryFailed") : t("deliveryStatus").replace("{status}", status);
    return { title, tone, detail: run.status === "interrupted" && detail ? t("lastError").replace("{message}", detail) : detail };
  }
  const unconfirmed: Outcome = { title: t("unconfirmedResult"), tone: "warning", detail };
  if (!run.head_sha || run.head_sha !== run.verified || run.intent) return unconfirmed;
  const skipped = run.verification_mode === "skip";
  if (!run.approval.allow_push && !run.pushed && !run.pr && !run.pr_url && !run.merged)
    return { title: t("localSuccess"), tone: "success", detail: t(skipped ? "reviewOnly" : "keptLocal") };
  if (!run.approval.allow_push || run.pushed !== run.head_sha) return unconfirmed;
  if (!run.approval.allow_pr && !run.pr && !run.pr_url && !run.merged)
    return { title: t("pushSuccess"), tone: "success", detail: t(skipped ? "reviewOnly" : "pushOnly") };
  if (!run.approval.allow_pr || !repositoryLink(view.binding, run.pr_url, "pull", run.pr ?? undefined)) return unconfirmed;
  if (run.merged && !skipped) return { title: t("mergeSuccess"), tone: "success", detail: t("merged") };
  return { title: t("prSuccess"), tone: "success", detail: t(skipped ? "reviewOnly" : "ciPassed") };
}
