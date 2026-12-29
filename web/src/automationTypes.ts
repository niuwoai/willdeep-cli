export const stages = ["triage", "implementation", "review", "diagnosis"] as const;
export type Stage = typeof stages[number];
export type Route = { executor: "builtin" | "codex" | "agy" | "claude"; profile: string; model: string };
export type DeliveryTarget = "local" | "push" | "pr";
export const verificationModes = ["smart", "custom", "ci_only", "skip"] as const;
export type VerificationMode = typeof verificationModes[number];
export function verificationMode(config: AutomationConfig): VerificationMode {
  return config.verification_mode ?? (config.test_command?.length ? "custom" : "smart");
}
export type AutomationConfig = {
  revision: number;
  enabled: boolean;
  interval_minutes: number;
  remote: string;
  branch: string;
  approval: "strict" | "smart" | "autonomous";
  max_repairs: number;
  timeout_secs: number;
  token_budget: number;
  allow_external: boolean;
  roles: Record<Stage, Route>;
  page_size: number;
  auto_comment?: boolean;
  auto_deliver?: boolean;
  delivery_target?: DeliveryTarget;
  continuous?: boolean;
  batch_size?: number;
  builtin_fallback?: boolean;
  fallback_route?: Route;
  recovery_route?: Route;
  test_command?: string[];
  verification_mode?: VerificationMode;
  executor_timeout_secs?: number;
  issue_scope?: "all" | "members" | "label";
  auto_merge?: boolean;
};
export function newAutomation(): AutomationConfig {
  const builtin = (): Route => ({ executor: "builtin", profile: "", model: "" });
  return {
    revision: 0, enabled: false, interval_minutes: 120, remote: "", branch: "",
    approval: "smart", max_repairs: 3, timeout_secs: 1800, token_budget: 0,
    page_size: 10, allow_external: false,
    batch_size: 3, issue_scope: "members", continuous: false, builtin_fallback: false,
    verification_mode: "smart", test_command: [], executor_timeout_secs: 600, auto_merge: false,
    auto_comment: false, auto_deliver: false, delivery_target: "local",
    roles: { triage: builtin(), implementation: builtin(), review: builtin(), diagnosis: builtin() },
  };
}

export const briefFields = ["trigger", "current", "expected", "impact", "references", "scope", "verification", "done", "escalate"] as const;
export type ItemCommentReceipt = { url: string; at: number; current: boolean };
export type Item = {
  issue: { number: number; title: string; url: string; blocked: boolean };
  fingerprint: string;
  classification: "ready" | "needs-human" | "duplicate";
  brief: Record<typeof briefFields[number], string>;
  base_sha: string;
  files: string[];
  comment_draft?: string;
  comment?: ItemCommentReceipt | null;
};
export type Approval = {
  autonomous?: boolean;
  files: string[];
  test_files: string[];
  command: string[];
  expected_failure: string;
  allow_push: boolean;
  allow_pr: boolean;
  exclusive_writer: boolean;
};
export type Run = {
  verification_mode?: VerificationMode | null;
  numbers?: number[];
  automatic?: boolean;
  builtin?: boolean;
  merged?: boolean;
  id: string;
  number: number;
  revision: number;
  approval: Approval;
  status: "queued" | "running" | "cancelling" | "awaiting_ci" | "interrupted" | "blocked" | "failed" | "completed" | "cancelled";
  generation: number;
  intent: string | null;
  verified?: string;
  pushed?: string;
  expires?: number;
  stage: string;
  message: string;
  repairs: number;
  events: { stage: string; message: string; at: number }[];
  branch: string;
  local_branch?: string;
  head_sha: string;
  base_sha: string;
  pr?: number | null;
  pr_url: string;
  updated_at: number;
  tokens: number | null;
};
export type Binding = { host: string; repo: string; repo_id?: number; remote?: string; login: string; branch: string; base_sha: string };
export type AvailableSkill = { identifier: string; name: string; description: string; builtin: boolean };
export type AvailableWorkspace = { id: string; path: string; name: string };
export type TrackedProject = { workspace: string; workspace_id: string; name: string; writable: boolean; view: View };
export type GlobalSettings = { skills: string[] };
export type AutomationOverview = {
  projects: TrackedProject[];
  global: GlobalSettings;
  available_skills: AvailableSkill[];
  available_workspaces: AvailableWorkspace[];
  added_workspace?: string;
};
export type ScanStep = { stage: string; message: string; at: number };
export type View = {
  writable?: boolean;
  verification_programs?: string[];
  git_remotes?: string[];
  config: AutomationConfig | null;
  binding: Binding | null;
  items: Item[];
  runs: Run[];
  scan: {
    id: string;
    status: string;
    message: string;
    next_page: number | null;
    updated_at: number;
    stage?: string;
    current_issue?: number | null;
    steps?: ScanStep[];
  } | null;
};
export type Decision = { revision: number; number: number; fingerprint: string; base_sha: string };
export type Operation =
  | { action: "save"; config: AutomationConfig }
  | { action: "scan"; revision: number; restart: boolean; issue_numbers?: number[] }
  | { action: "cancel_scan"; scan_id: string }
  | (Decision & ({ action: "reject" } | { action: "comment"; body: string } | { action: "approve"; approval: Approval }))
  | { action: "resume"; restart_builtin?: true; revision: number; run_id: string; generation: number }
  | { action: "cancel" | "check_ci"; revision: number; run_id: string; generation: number };
export type Operate = (payload: Operation) => void;

export function testEntry([program, subcommand, ...rest]: string[]) {
  switch (program) {
    case "docker-cargo": case "cargo": case "go": return subcommand === "test";
    case "npm": case "yarn": case "pnpm": return subcommand === "test" && rest.length === 0;
    case "node": return subcommand === "--test";
    case "python3": return subcommand === "-m" && ["pytest", "unittest"].includes(rest[0]);
    case "pytest": return true;
    case "ruby": return !!subcommand && !subcommand.startsWith("-") && subcommand.endsWith(".rb");
    default: return false;
  }
}
const bytes = (value: string) => new TextEncoder().encode(value).length;
const hasControl = (value: string) => /[\p{Cc}\p{Cf}]/u.test(value);

// Keep untrusted text out of URLs, command defaults and diagnostics. The daemon
// also sanitizes its ledger. Never display server error bodies or raw logs.
export function safeText(value: string) {
  return value.replace(/[\p{Cf}]/gu, "")
    .replace(/(?:\b(?:bearer|basic)\s+|(?:api[_-]?key|authorization|password|secret|token)["']?\s*[:=]\s*["']?)[^\r\n]*/gi, "•••")
    .replace(/--(?:[\w-]+-)?(?:password|secret|token|api-key|authorization)\b[^\r\n]*/gi, "•••")
    .replace(/\b(?:gh[pousr]_|github_pat_|sk-|AKIA)[\w-]{8,}/g, "•••")
    .replace(/https?:\/\/[^/\s]+@\S+|(?:\/(?:Users|home)\/|[A-Z]:\\Users\\)[^\s]+/gi, "•••");
}

export function safePath(path: string) {
  return bytes(path) <= 512 && !hasControl(path) && !/[\\:*?]/.test(path) && !/\.(key|pem|p12|pfx)$/i.test(path)
    && path.split("/").every((part) => part && !part.startsWith(".") && !/[ .]$/.test(part)
      && !/^(id_rsa|id_ed25519|credentials(?:\.json)?|secrets\.(?:json|toml))$/i.test(part));
}

export function validFailure(value: string) {
  const length = bytes(value.trim());
  return length >= 3 && length <= 256 && !hasControl(value) && safeText(value) === value;
}

export function repositoryLink(binding: Binding | null, url: string, kind: "issues" | "pull", number?: number) {
  if (!binding || !/^[a-z0-9.-]+$/i.test(binding.host) || !/^[\w.-]+\/[\w.-]+$/.test(binding.repo)) return undefined;
  const prefix = `https://${binding.host}/${binding.repo}/${kind}/`;
  const id = url.slice(prefix.length);
  return url.startsWith(prefix) && /^[1-9]\d*$/.test(id) && (number === undefined || id === String(number)) ? url : undefined;
}

export function parseArgv(input: string, programs?: string[]): string[] | null {
  try {
    const args: unknown = JSON.parse(input);
    if (Array.isArray(args) && args.length > 0 && args.length <= 64
      && args.every((arg) => typeof arg === "string" && arg.length > 0 && bytes(arg) <= 1024 && !hasControl(arg)
        && !/^[/@]|[\s\\=;|&$`<>]/u.test(arg) && !arg.split("/").includes("..") && safeText(arg) === arg)
      && (!programs || programs.includes(args[0])) && testEntry(args)) return args;
  } catch { /* A partially typed JSON array is invalid until complete. */ }
  return null;
}

export function paths(input: string) {
  return Array.from(new Set(input.split(/\r?\n/).map((line) => line.trim()).filter(Boolean)));
}

export function isActive(status: string) {
  return status === "queued" || status === "running" || status === "cancelling";
}

export function canRestartBuiltin(view: View, run: Run) {
  const config = view.config;
  if (!config || isActive(view.scan?.status ?? "") || config.revision !== run.revision || view.binding?.base_sha !== run.base_sha
    || !run.approval.autonomous || !["blocked", "interrupted"].includes(run.status)
    || run.intent || run.pushed || run.pr || run.pr_url || run.merged
    || (config.roles.implementation.executor !== "builtin" && !config.builtin_fallback)
    || (config.token_budget > 0 && (run.tokens == null || run.tokens >= config.token_budget))) return false;
  const numbers = run.numbers ?? [run.number];
  const index = view.runs.findIndex(r => r.id === run.id);
  return index >= 0 && !numbers.some(n => claimed(view.runs, n)
    || view.runs.slice(index + 1).some(other => (other.numbers ?? [other.number]).includes(n)));
}

export function canResume(run: Run, now = Date.now() / 1000) {
  if (run.status === "awaiting_ci") return run.expires !== undefined && run.expires <= now;
  return run.status === "interrupted" && (run.intent === null
    || (run.intent === "push" && run.approval.allow_push)
    || ((run.intent === "pr" || run.intent === "create_pr") && run.approval.allow_pr && run.approval.allow_push));
}

export function claimed(runs: Run[], number: number) {
  return runs.some((run) => (run.numbers ?? [run.number]).includes(number) && (isActive(run.status) || run.status === "awaiting_ci" || run.intent != null));
}

export function decisionFor(item: Item, revision: number): Decision {
  return { revision, number: item.issue.number, fingerprint: item.fingerprint, base_sha: item.base_sha };
}

export function currentDecision(view: View, decision: Decision) {
  const item = view.items.find((value) => value.issue.number === decision.number);
  return view.config?.revision === decision.revision && item?.fingerprint === decision.fingerprint && item.base_sha === decision.base_sha;
}
