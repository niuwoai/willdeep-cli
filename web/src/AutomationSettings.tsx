import { AppSelect } from "./AppSelect";
import { useId, useState } from "react";
import { useQuery } from "@tanstack/react-query";
import { GitBranch, Route as Routing, ShieldCheck } from "lucide-react";
import { AutomationConfirmDialog } from "./AutomationConfirmDialog";
import { scheduleJson, type ScheduleModels } from "./scheduleTypes";
import { stages, parseArgv, verificationMode, verificationModes, type AutomationConfig, type Route, type Stage } from "./automationTypes";
import type { Translation } from "./automationMessages";
import { developPipelines, pipelinePreset } from "./automationTypes";

function StageRoute({ stage, workspace, route, allowExternal, profiles, change, t }: {
  stage: Stage | "fallbackRole" | "recoveryRole"; workspace: string; route: Route; allowExternal: boolean;
  profiles: string[]; change: (value: Route) => void; t: Translation;
}) {
  const id = useId();
  const builtin = route.executor === "builtin";
  const models = useQuery({
    queryKey: ["schedule-provider-models", route.profile, workspace],
    queryFn: ({ signal }) => scheduleJson<{ models: string[]; warning: string | null }>(
      "/api/schedules/models?" + new URLSearchParams({ workspace, profile: route.profile }), { signal }),
    enabled: builtin, staleTime: 60_000, retry: false,
  });
  return <div className="auto-route">
    <strong>{t(stage)}</strong>
    <label>{t("executor")}
      <AppSelect value={route.executor} aria-label={t(stage) + " " + t("executor")}
        onChange={(event) => change({ executor: event.target.value as Route["executor"], profile: "", model: "" })}>
        <option value="builtin">{t("builtin")}</option>
        {allowExternal && (["codex", "agy", "claude"] as const).map(name =>
          <option key={name} value={name}>{t(name)}</option>)}
        {!builtin && !allowExternal && <option value={route.executor} disabled>{t("invalidRoute")}</option>}
      </AppSelect>
    </label>
    <label>{t("profile")}
      <AppSelect value={route.profile} disabled={!builtin} aria-label={t(stage) + " " + t("profile")}
        onChange={(event) => change({ ...route, profile: event.target.value, model: "" })}>
        <option value="">{builtin ? t("inherited") : "—"}</option>
        {Array.from(new Set([route.profile, ...profiles])).filter(Boolean).map((profile) => <option key={profile}>{profile}</option>)}
      </AppSelect>
    </label>
    <label>{t("model")}
      <input list={builtin ? id : undefined} value={route.model} placeholder={t("runtimeDefault")}
        aria-label={t(stage) + " " + t("model")} onChange={(event) => change({ ...route, model: event.target.value })} />
      {builtin && <datalist id={id}>{models.data?.models.map((model) => <option key={model} value={model} />)}</datalist>}
    </label>
    {builtin && (models.error || models.data?.warning) && <small className="schedule-wide">{t("modelWarning")}</small>}
  </div>;
}

export function AutomationSettings({ config, workspace, remotes, programs, pending, readOnly, runningScanId, saveBlock, notice, replacingTest, onChange, onSave, t }: {
  replacingTest?: boolean;
  remotes?: string[];
  runningScanId?: string;
  saveBlock?: string;
  notice?: string;
  config: AutomationConfig; workspace: string; programs?: string[]; pending: boolean; readOnly: boolean;
  onChange: (value: AutomationConfig) => void; onSave: (scanId?: string) => void; t: Translation;
}) {
  const [confirmation, setConfirmation] = useState<{ scanId?: string; revision: number } | null>(null);
  const hintId = useId();
  const models = useQuery({
    queryKey: ["schedule-model-options"],
    queryFn: ({ signal }) => scheduleJson<ScheduleModels>("/api/settings/model-routing", { signal }),
    staleTime: 60_000, retry: false,
  });
  const change = (patch: Partial<AutomationConfig>) => onChange({ ...config, ...patch });
  const external = stages.some((stage) => config.roles[stage].executor !== "builtin");
  const externalDelivery = (["implementation", "review", "diagnosis"] as const).some((stage) => config.roles[stage].executor !== "builtin");
  const externalBudget = config.token_budget > 0 && external;
  const incompatibleBackup = !!config.recovery_route && (readOnly || config.token_budget > 0);
  const command = config.test_command ?? [];
  const mode = verificationMode(config);
  const pipeline = config.develop_pipeline ?? "off";
  const managed = pipeline !== "off";
  const native = pipeline === "xcode";
  const commandError = command[0] && programs && !programs.includes(command[0]) ? "unavailableTest"
    : command[0] === "ruby" && command[1]?.startsWith("-") ? "customRuby" : "invalidCommand";
  const needsPr = mode === "ci_only" && config.delivery_target !== "pr";
  const effectiveMode = mode === "custom" && !command.length ? "smart" : mode;
  const invalidCommand = effectiveMode === "custom" && !parseArgv(JSON.stringify(command), programs);
  const multipleRemotes = remotes && remotes.length > 1;
  const missingRemote = multipleRemotes && !remotes.includes(config.remote);
  const invalidRoute = (readOnly && Boolean(config.auto_comment || config.auto_deliver)) || (external && !config.allow_external) || (readOnly && externalDelivery);
  const invalidFields = [
    externalBudget && t("tokens"), incompatibleBackup && t("useBackup"), invalidRoute && t("routes"),
    needsPr && t("deliveryTarget"), invalidCommand && t("testCommand"), missingRemote && t("remote"),
  ].filter(Boolean);
  const cannotSave = invalidFields.length > 0 || !!saveBlock;
  const hint = saveBlock || (invalidFields.length ? [t("fixSettings"), ...invalidFields].join(" · ") : runningScanId && t("scanBeforeSave"));
  const confirmOpen = confirmation && confirmation.scanId === runningScanId && confirmation.revision === config.revision && !cannotSave && !pending;
  const numberField = (key: "page_size" | "max_repairs" | "interval_minutes" | "timeout_secs" | "token_budget", label: string, min: number, max?: number) =>
    <label>{label}<input required type="number" value={Number.isNaN(config[key]) ? "" : config[key]} min={min} max={max}
      onChange={(e) => change({ [key]: e.target.valueAsNumber })} /></label>;
  return <>
    <form className="auto-settings" onSubmit={(event) => {
      event.preventDefault();
      if (cannotSave || pending) return;
      if (runningScanId || external || config.recovery_route || config.auto_comment || config.auto_deliver) {
        setConfirmation({ scanId: runningScanId, revision: config.revision });
        return;
      }
      onSave();
    }}>
    <fieldset disabled={pending}>
      <section>
        <h3><GitBranch size={16} />{t("scheduled")}</h3>
        <div className="schedule-fields">
          <label>{t("remote")}
            {multipleRemotes
              ? <AppSelect required value={missingRemote ? "" : config.remote} onChange={e => change({ remote: e.target.value })}>
                  <option value="" disabled>{t("selectRemote")}</option>
                  {remotes.map(name => <option key={name} value={name}>{name}</option>)}
                </AppSelect>
              : <input value={config.remote} onChange={(e) => change({ remote: e.target.value })} placeholder={t("detect")} />}
          </label>
          <label>{t("target")}<input disabled={managed} value={config.branch} onChange={(e) => change({ branch: e.target.value })} placeholder={t("detect")} /></label>
          {missingRemote && <small className="schedule-wide">{t("invalidMultipleRemotes")}</small>}
          {numberField("page_size", t("pageSize"), 1, 30)}
          {numberField("interval_minutes", t("minutes"), 15, 10080)}
          <label className="auto-check schedule-wide"><input disabled={managed} type="checkbox" checked={config.enabled} onChange={(e) => change({ enabled: e.target.checked, ...(!e.target.checked && { continuous: false, auto_merge: false }) })} />{t("scheduled")}</label>
        </div>
      </section>
      <section>
        <h3><ShieldCheck size={16} />{t("autoActions")}</h3>
        <div className="schedule-fields">
          <label className="auto-check schedule-wide">
            <input type="checkbox" checked={Boolean(config.auto_comment)} disabled={readOnly && !config.auto_comment} onChange={(e) => change({ auto_comment: e.target.checked })} />
            {t("autoComment")}
          </label>
          <small className="schedule-wide">{t("autoCommentNote")}</small>
          <label className="schedule-wide">{t("pipeline")}
            <AppSelect disabled={readOnly} value={pipeline} onChange={event => {
              const next = developPipelines.find(value => value === event.target.value);
              if (next) change(pipelinePreset(config, next));
            }}>
              {developPipelines.map(value => <option key={value} value={value}>{t(`pipeline_${value}`)}</option>)}
            </AppSelect>
          </label>
          {managed && <small className="schedule-wide">{t("pipelineNote")} {t(native ? "nativeNote" : "standardNote")}</small>}
          {!managed && <>
          <label className="auto-check schedule-wide">
            <input type="checkbox" checked={Boolean(config.auto_deliver)} disabled={managed || readOnly && !config.auto_deliver} onChange={(e) => change({ auto_deliver: e.target.checked, ...(!e.target.checked && { continuous: false, auto_merge: false }) })} />
            {t("autoDeliver")}
          </label>
          <small className="schedule-wide">{t("autoDeliverNote")}</small>
          </>}
          {config.auto_deliver && <>
            <label>{t("batchSize")}
              <AppSelect value={config.batch_size ?? 1} onChange={e => change({ batch_size: Number(e.target.value) })}>
                <option value={1}>{t("batchSingle")}</option>
                {[2,3].map(n => <option key={n} value={n}>{t("batchSmart").replace("{count}", String(n))}</option>)}
              </AppSelect>
            </label>
            <label>{t("issueScope")}
              <AppSelect disabled={managed} value={config.issue_scope ?? "all"} onChange={e => change({ issue_scope: e.target.value as AutomationConfig["issue_scope"] })}>
                <option value="members">{t("members")}</option>
                <option value="label">{t("tagged")}</option>
                <option value="all">{t("allIssues")}</option>
              </AppSelect>
            </label>
            <small className="schedule-wide">{t((config.batch_size ?? 1) === 1 ? "batchSingleHint" : "batchSmartHint")}</small>
            {!managed && <>
            <label className="auto-check schedule-wide"><input type="checkbox" checked={!!config.continuous}
              onChange={e => change({ continuous: e.target.checked, ...(e.target.checked ? { enabled: true } : { auto_merge: false }) })} />{t(mode === "skip" ? "continuousSkip" : "continuous")}</label>
            <small className="schedule-wide">{t(mode === "skip" ? "continuousSkipNote" : "continuousNote")}</small>
            </>}
          </>}
          {!managed && config.allow_external && <label className="auto-check schedule-wide">
            <input type="checkbox" disabled={readOnly} checked={!!config.builtin_fallback} onChange={e => change({ builtin_fallback: e.target.checked })} />
            {t("fallback")}
          </label>}
          {!managed && config.builtin_fallback && <>
            <small className="schedule-wide">{t("fallbackNote")}</small>
            <label>{t("executorTimeout")}<input required type="number" min={10} max={86400} value={config.executor_timeout_secs ?? 600}
              onChange={e => change({ executor_timeout_secs: e.target.valueAsNumber })} /></label>
          </>}
          {replacingTest && <small className="schedule-wide" role="status">{t("replaceUnavailable")}</small>}
          {!native && <details className="schedule-wide auto-tests">
            <summary>{t("advancedTests")} · {t(`verify_${effectiveMode}`)}</summary>
            <div className="schedule-fields">
          <label className="schedule-wide">{t("verificationMode")}
            <AppSelect value={mode} disabled={readOnly || native} onChange={event => {
              const next = verificationModes.find(value => value === event.target.value);
              if (next) change({ verification_mode: next, test_command: [], auto_merge: next === "skip" ? false : config.auto_merge });
            }}>
              {verificationModes.filter(value => !managed || value === "smart" || value === "custom").map(value => <option key={value} value={value}>{t(`verify_${value}`)}</option>)}
            </AppSelect>
          </label>
          {!native && <small className="schedule-wide">{t(`verifyNote_${mode}`)}</small>}
          {mode === "custom" && <>
            <label className="schedule-wide">{t("testCommand")}
              <input key={config.revision} disabled={readOnly} placeholder={t("automaticPlaceholder")} defaultValue={command.join(" ")} onChange={e => change({ test_command: e.target.value.trim().split(/\s+/).filter(Boolean) })} />
            </label>
            <small className="schedule-wide">{t("runners")} {programs?.join(", ") || t("noRunner")}</small>
            {command[0] === "docker-cargo" && <small className="schedule-wide">{t("dockerNote")}</small>}
            {invalidCommand && <p role="alert" className="schedule-wide">{t(commandError)}</p>}
            <button type="button" disabled={readOnly} onClick={() => change({ verification_mode: "smart", test_command: [] })}>{t("switchSmart")}</button>
          </>}
          {needsPr && <p role="alert" className="schedule-wide">{t("ciNeedsPr")}</p>}
            </div>
          </details>}
          {!managed && <>
          <label className="schedule-wide">{t("deliveryTarget")}
            <AppSelect
              value={config.delivery_target ?? "local"}
              disabled={managed || readOnly}
              onChange={(e) => change({ delivery_target: e.target.value as "local" | "push" | "pr", auto_merge: false })}
            >
              <option value="local">{t("targetLocal")}</option>
              <option value="push">{t("targetPush")}</option>
              <option value="pr">{t("targetPr")}</option>
            </AppSelect>
          </label>
          {mode !== "skip" && config.continuous && config.delivery_target === "pr" && <label className="auto-check schedule-wide">
            <input type="checkbox" disabled={managed || readOnly} checked={!!config.auto_merge} onChange={e => change({ auto_merge: e.target.checked })} />
            {t("autoMerge")}
          </label>}
          </>}
        </div>
      </section>
      <section>
        <h3><ShieldCheck size={16} />{t("policy")}</h3>
        <div className="schedule-fields">
          <label>{t("baseline")}<AppSelect value={config.approval} onChange={(e) => change({ approval: e.target.value as AutomationConfig["approval"] })}>
            {(["strict", "smart", "autonomous"] as const).map((mode) => <option value={mode} key={mode}>{t(mode)}</option>)}
          </AppSelect></label>
          {numberField("max_repairs", t("repairs"), 0, 6)}
          <small className="schedule-wide">{t(`${config.approval}Note`)}</small>
          {numberField("timeout_secs", t("timeout"), 30, 86400)}
          {numberField("token_budget", t("tokens"), 0, Number.MAX_SAFE_INTEGER)}
          <small className="schedule-wide">{t("budgetNote")}</small>
        </div>
      </section>
      <section>
        <h3><Routing size={16} />{t("routes")}</h3>
        <label className="auto-check"><input type="checkbox" checked={config.allow_external} onChange={(e) => {
          const roles = { ...config.roles };
          if (!e.target.checked) for (const stage of stages) {
            if (roles[stage].executor !== "builtin") roles[stage] = { executor: "builtin", model: "", profile: "" };
          }
          change({ allow_external: e.target.checked, roles, builtin_fallback: e.target.checked && !readOnly && config.token_budget === 0 });
        }} />{t("allowExternal")}</label>
        {config.allow_external && <p className="auto-note">{t("externalNote")}</p>}
        {models.error && <p role="alert">{t("modelWarning")}</p>}
        {invalidRoute && <p role="alert">{t("invalidRoute")}</p>}
        {config.builtin_fallback && <StageRoute stage="fallbackRole" workspace={workspace}
          route={config.fallback_route ?? { executor: "builtin", profile: "", model: "" }}
          t={t} profiles={models.data?.providers.map(provider => provider.id) ?? []}
          allowExternal={false} change={fallback_route => change({ fallback_route })} />}
        <label className="auto-check">
          <input type="checkbox" checked={!!config.recovery_route} disabled={!config.recovery_route && (readOnly || config.token_budget > 0)}
            onChange={e => change({ recovery_route: e.target.checked ? { executor: "builtin", model: "", profile: "" } : undefined })} />
          {t("useBackup")}
        </label>
        <p className="auto-note">{t("backupNote")}</p>
        {incompatibleBackup && <p role="alert">{t("backupLimit")}</p>}
        {config.recovery_route && <StageRoute stage="recoveryRole" workspace={workspace} route={config.recovery_route}
          t={t} profiles={models.data?.providers.map(provider => provider.id) ?? []}
          allowExternal={false} change={recovery_route => change({ recovery_route })} />}
        {stages.map((stage) => <StageRoute key={stage} stage={stage} route={config.roles[stage]} workspace={workspace}
          profiles={models.data?.providers.map((provider) => provider.id) ?? []} t={t} allowExternal={(!managed || stage !== "implementation") && config.allow_external && (stage === "triage" || !readOnly)}
          change={(route) => change({ roles: { ...config.roles, [stage]: route } })} />)}
        {externalBudget && <p role="alert" className="schedule-error">{t("externalBudget")}</p>}
      </section>
      <div id={hintId} role="status">
        {notice && <p className="auto-caution">{notice}</p>}
        {hint && !pending && <p className="auto-caution">{hint}</p>}
      </div>
      <button className="auto-primary" type="submit" aria-describedby={hintId} disabled={cannotSave}>{t("save")}</button>
    </fieldset>
  </form>
    <AutomationConfirmDialog
      request={confirmOpen ? {
        title: t(runningScanId ? "stopAndSave" : config.auto_comment || config.auto_deliver ? "autoActions" : "confirmExternalTitle"),
        message: [managed && t("pipelineNote"), native && t("nativeNote"), runningScanId && t("stopSaveNote"), external && t("confirmExternal"), config.recovery_route && t("backupNote"), config.builtin_fallback && t("fallback"), config.continuous && t(mode === "skip" ? "continuousSkip" : "continuous"), config.auto_merge && t("autoMerge"), config.auto_comment && t("autoComment"),
          config.auto_deliver && t("autoDeliver"), replacingTest && t("replaceUnavailable"), !native && t(`verify_${effectiveMode}`), config.auto_deliver && t(config.delivery_target === "pr" ? "targetPr" : config.delivery_target === "push" ? "targetPush" : "targetLocal")].filter(Boolean).join(" · "),
        confirmLabel: t(runningScanId ? "stopAndSave" : "confirmSaveAction"),
        cancelLabel: t("cancelAction"),
        tone: runningScanId ? "danger" : "primary",
        onConfirm: () => onSave(confirmation.scanId),
      } : null}
      onCancel={() => setConfirmation(null)}
    />
  </>;
}
