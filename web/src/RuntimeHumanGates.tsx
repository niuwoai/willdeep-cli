import { useRef, useState } from "react";
import { ChevronRight } from "lucide-react";
import type { Messages, Language } from "./i18n";
import type { RuntimeGate } from "./RuntimeSidebar";
import { queueText } from "./queueMessages";
import "./humanGates.css";

type Props = {
  gates: RuntimeGate[]; messages: Messages; language: Language;
  onApproval: (id: string, decision: "allow_once" | "allow_task" | "deny" | "always_allow") => Promise<void>;
  onAnswer: (id: string, answer: string | null) => Promise<void>;
};

export function RuntimeHumanGates(props: Props) {
  return <section>{props.gates.map((gate) => <HumanGate key={gate.id} {...props} gate={gate} />)}</section>;
}

function approvalScope(description: string, t: Messages) {
  if (description.startsWith("call MCP tool: ") || description.startsWith("call plugin tool: ")) return t.rememberToolScope;
  if (description.startsWith("POST to ")) return t.rememberPostScope;
  if (description.startsWith("run command: ") || description.startsWith("allow network access for command: ")) return t.rememberCommandScope;
  return "";
}

function HumanGate({ gate, messages: t, language, onApproval, onAnswer }: Props & { gate: RuntimeGate }) {
  const [answer, setAnswer] = useState("");
  const [selected, setSelected] = useState<string[]>([]);
  const [busy, setBusy] = useState(false);
  const [reviewing, setReviewing] = useState<string | null>(null);
  const confirming = gate.kind === "approval" && gate.always_allow_available && reviewing === gate.description;
  const allowTask = gate.kind === "approval" && gate.task_allow_available === true && gate.always_allow_available;
  const interrupted = gate.kind === "approval" && gate.description.startsWith("Retry ") && gate.description.includes("effects are unknown");
  const [failed, setFailed] = useState(false);
  const [submitted, setSubmitted] = useState(false);
  const submitting = useRef(false);
  const disabled = busy || submitted;
  async function act(action: () => Promise<void>) {
    if (submitting.current) return;
    submitting.current = true;
    setBusy(true); setFailed(false);
    try { await action(); setSubmitted(true); }
    catch { setFailed(true); submitting.current = false; }
    finally { setBusy(false); }
  }
  return <article id={`runtime-gate-${gate.id}`} tabIndex={-1} className="queued-messages human-gate" aria-label={gate.kind === "approval" ? gate.description : gate.question} aria-busy={busy}>
    <strong>{gate.kind === "approval" ? t.waitingApproval : t.waitingAnswer}</strong>
    {interrupted && <p className="human-gate-warning">{t.unknownEffectWarning}</p>}
    {gate.kind === "approval" ? <pre className="human-gate-detail" dir="auto">{gate.description}</pre> : <p>{gate.question}</p>}
    {gate.parked && <p className="human-gate-note">{queueText("originalRetained", language)}</p>}
      {gate.kind === "approval" ? <>
      {allowTask && <p className="human-gate-note" id={"task-scope-" + gate.id}>{t.taskApprovalScope}</p>}
      <div className="gate-actions">
        <button type="button" className="gate-action primary" disabled={disabled} onClick={() => void act(() => onApproval(gate.id, "allow_once"))}>{t.allowOnce}</button>
        {allowTask && <button type="button" className="gate-action secondary" aria-describedby={"task-scope-" + gate.id} disabled={disabled} onClick={() => void act(() => onApproval(gate.id, "allow_task"))}>{t.allowTask}</button>}
        <button type="button" className="gate-action secondary" disabled={disabled} onClick={() => void act(() => onApproval(gate.id, "deny"))}>{t.deny}</button>
        {gate.always_allow_available && <button type="button" className="gate-action tertiary" disabled={disabled} aria-expanded={confirming} onClick={() => setReviewing(confirming ? null : gate.description)}>{t.alwaysAllow}</button>}
      </div>
      {confirming && !submitted && <div className="human-gate-confirm">
        <p id={`remember-${gate.id}`}>{t.rememberApproval} {approvalScope(gate.description, t)}</p>
        <div className="gate-actions">
          <button type="button" className="gate-action secondary" disabled={disabled} onClick={() => setReviewing(null)}>{t.cancel}</button>
          <button type="button" className="gate-action secondary" disabled={disabled} aria-describedby={`remember-${gate.id}`} onClick={() => void act(() => onApproval(gate.id, "always_allow"))}>{t.confirmAlwaysAllow}</button>
        </div>
      </div>}
      </> : <fieldset className="human-gate-fields" disabled={disabled}>
        <div className="human-gate-options" role="group" aria-label={gate.question}>
        {gate.options.map((option) => gate.multi_select
          ? <label className="human-gate-option multiple" key={option}><input type="checkbox" checked={selected.includes(option)} onChange={(event) => setSelected((values) => event.target.checked ? [...values, option] : values.filter((value) => value !== option))} /><span>{option}</span></label>
          : <button type="button" className="human-gate-option" key={option} onClick={() => void act(() => onAnswer(gate.id, option))}><span>{option}</span><ChevronRight size={16} aria-hidden="true" /></button>)}
        </div>
        {gate.multi_select && <button type="button" className="gate-action primary" disabled={!selected.length} onClick={() => void act(() => onAnswer(gate.id, selected.join(", ")))}>{t.submitAnswer}</button>}
        <form className="human-gate-answer" onSubmit={(event) => { event.preventDefault(); if (answer.trim()) void act(() => onAnswer(gate.id, answer.trim())); }}>
          <label htmlFor={`gate-answer-${gate.id}`}>{t.otherAnswer}</label>
          <div><input id={`gate-answer-${gate.id}`} placeholder={t.otherAnswer} value={answer} onChange={(event) => setAnswer(event.target.value)} />
          <button type="submit" className="gate-action secondary" disabled={!answer.trim()}>{t.submitAnswer}</button></div>
        </form>
      </fieldset>}
    {submitted && <p role="status">{t.gateSubmitted}</p>}
    {failed && <p role="alert">{t.runtimeActionFailed}</p>}
  </article>;
}
