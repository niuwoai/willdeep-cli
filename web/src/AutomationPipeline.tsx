import { Activity, Check, CircleCheck, CircleX, ExternalLink, Info, TriangleAlert } from "lucide-react";
import { Intervention } from "./AutomationIntervention";
import { automationDetail, automationStatus, type Translation } from "./automationMessages";
import { deliveryOutcome, runRefs, scanOutcome, type Outcome, type Scan } from "./automationResults";
import { isActive, repositoryLink, type Operate, type Run, type ScanStep, type View } from "./automationTypes";
import type { Language } from "./i18n";

type Props = {
  view: View; language: Language; t: Translation;
  actions: { operate: Operate; disabled: boolean; readOnly: boolean };
};
type Labels = Pick<Props, "language" | "t">;

const icons = { running: Activity, success: CircleCheck, warning: TriangleAlert, failure: CircleX, neutral: Info };

function Result({ outcome, prefix, time, language, issues }: {
  outcome: Outcome; prefix?: string; time: number; language: Language; issues?: string[];
}) {
  const Icon = icons[outcome.tone];
  return <div className="auto-result" role="status">
    <Icon aria-hidden="true" size={26} strokeWidth={2.4} />
    <div className="auto-result-body">
      <div className="auto-result-heading">
        <strong>{prefix && prefix + " · "}{outcome.title}</strong>
        <time>{new Date(time * 1000).toLocaleString(language)}</time>
      </div>
      {outcome.detail && <p>{outcome.detail}</p>}
      {issues?.map(issue => <p className="auto-result-issue" key={issue}>{issue}</p>)}
    </div>
  </div>;
}

function Timeline({ events, running, language, t, scan }: Labels & {
  events: ScanStep[]; running: boolean; scan?: boolean;
}) {
  if (!events.length) return null;
  return <details className="auto-pipeline-log" open={running}>
    <summary>{t("recentSteps")} ({events.length})</summary>
    <ol className="auto-events">
      {events.slice().reverse().map((event, i) => (
        <li key={`${event.at}-${event.stage}-${i}`}>
          <time>{new Date(event.at * 1000).toLocaleTimeString(language)}</time>
          <div><strong>{scan && event.stage === "completed" ? t("scanEnded") : automationStatus(language, event.stage)}</strong> {automationDetail(t, event.message)}</div>
        </li>
      ))}
    </ol>
  </details>;
}

function Steps({ labels, current }: { labels: string[]; current: number }) {
  return <ol className="auto-pipeline-steps">
    {labels.map((label, idx) => <li key={label} className={`auto-pipeline-step${idx < current ? " is-done" : idx === current ? " is-current" : ""}`}>
      <span className="auto-pipeline-num">{idx < current ? <Check size={11} /> : idx + 1}</span>
      <span>{label}</span>
    </li>)}
  </ol>;
}

function ScanResult({ scan, t, language, hasRun }: Labels & { scan: Scan; hasRun: boolean }) {
  const outcome = scanOutcome(scan, t, language);
  const events = scan.steps ?? [];
  const batches = events.filter(step => step.stage === "batchPlanning" && step.message.startsWith("Batch "));
  const running = isActive(scan.status);
  const stages = (["fetch", "triage", "comment", "batchPlanning"] as const).filter(stage =>
    stage === "fetch" || stage === "triage" || stage === scan.stage || events.some(e => e.stage === stage));
  const labels = { fetch: t("stageFetch"), triage: t("stageTriage"), comment: t("stageComment"), batchPlanning: t("batchPlanning") };
  return <section className="auto-pipeline" data-tone={outcome.tone} aria-label={outcome.title}>
    <Result outcome={outcome} language={language} time={scan.updated_at} issues={outcome.issues} />
    {running && <Steps labels={stages.map(stage => labels[stage])} current={stages.findIndex(stage => stage === (scan.stage ?? "fetch"))} />}
    {!hasRun && outcome.complete && <p className="auto-note">{t("noDeliveryYet")}</p>}
    {batches.length > 0 && <details className="auto-pipeline-log" open={batches.length <= 3}>
      <summary>{t("batchPlan")} ({batches.length})</summary>
      <ol>{batches.map(step => <li key={step.message}>{automationDetail(t, step.message)}</li>)}</ol>
    </details>}
    <Timeline events={events.filter(step => !batches.includes(step))} running={running} language={language} t={t} scan />
  </section>;
}

function DeliveryResult({ view, language, t, actions, run }: Props & { run: Run }) {
  const outcome = deliveryOutcome(run, view, t, language);
  const link = repositoryLink(view.binding, run.pr_url, "pull", run.pr ?? undefined);
  const end = run.approval.allow_pr ? t("stageShip") : run.approval.allow_push ? t("targetPush") : t("targetLocal");
  const merge = run.automatic && view.config?.auto_merge && run.revision === view.config.revision;
  const managed = merge && view.config?.develop_pipeline && view.config.develop_pipeline !== "off";
  const steps = [
    { label: t("stageImplement"), stages: ["planning", "implement", "implementation"] },
    ...(managed ? [
      { label: t("versionStep"), stages: ["candidate"] },
      { label: t("test"), stages: ["verification", "regression"] },
    ] : []),
    { label: t("stageReview"), stages: ["review", "verified"] },
    { label: end, stages: ["push", "pushed", "create_pr", "pr", "published"] },
    ...(run.approval.allow_pr && run.verification_mode !== "skip"
      ? [{ label: t("awaiting_ci"), stages: ["ci", "check_ci", "awaiting_ci"] }] : []),
    ...(merge ? [{ label: t("merge"), stages: ["merge"] }] : []),
  ];
  const current = Math.max(0, steps.findIndex(step => step.stages.includes(run.stage)));
  const running = isActive(run.status);
  return <section className="auto-pipeline" data-tone={outcome.tone} aria-label={t("lastDelivery")}>
    <Result outcome={outcome} prefix={runRefs(run)} time={run.updated_at} language={language} />
    {link && <a className="auto-result-link" href={link} target="_blank" rel="noopener noreferrer">{t("viewPR")} #{link.split("/").pop()} <ExternalLink size={14} /></a>}
    {(running || run.status === "awaiting_ci") && <Steps labels={steps.map(step => step.label)} current={current} />}
    <Intervention key={`${run.id}-${run.generation}-${run.status}-${view.config?.revision}`}
      view={view} run={run} t={t} {...actions} quick />
    <Timeline events={run.events} running={running} language={language} t={t} />
  </section>;
}

export function LivePipeline(props: Props) {
  const { scan, runs } = props.view;
  const latest = [...runs].reverse().sort((a, b) => b.updated_at - a.updated_at);
  const active = latest.find(run => isActive(run.status) || run.status === "awaiting_ci");
  const run = active ?? latest[0];
  const delivery = run && <DeliveryResult {...props} run={run} />;
  return <>
    {active && delivery}
    {scan && <ScanResult scan={scan} t={props.t} language={props.language} hasRun={!!run} />}
    {!active && delivery}
  </>;
}
