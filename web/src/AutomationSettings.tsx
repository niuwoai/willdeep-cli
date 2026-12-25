import { useId, useState } from "react";
import { useQuery } from "@tanstack/react-query";
import { GitBranch, Route as Routing, ShieldCheck } from "lucide-react";
import { AutomationConfirmDialog } from "./AutomationConfirmDialog";
import { scheduleJson, type ScheduleModels } from "./scheduleTypes";
import { stages, type AutomationConfig, type Route, type Stage } from "./automationTypes";
import type { Translation } from "./automationMessages";

function StageRoute({ stage, workspace, route, allowExternal, profiles, change, t }: {
  stage: Stage; workspace: string; route: Route; allowExternal: boolean;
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
      <select value={route.executor} aria-label={t(stage) + " " + t("executor")}
        onChange={(event) => change({ executor: event.target.value as Route["executor"], profile: "", model: "" })}>
        <option value="builtin">{t("builtin")}</option>
        {allowExternal && <><option value="codex">Codex</option><option value="agy">agy</option><option value="claude">Claude Code</option></>}
        {!builtin && !allowExternal && <option value={route.executor} disabled>{t("invalidRoute")}</option>}
      </select>
    </label>
    <label>{t("profile")}
      <select value={route.profile} disabled={!builtin} aria-label={t(stage) + " " + t("profile")}
        onChange={(event) => change({ ...route, profile: event.target.value, model: "" })}>
        <option value="">{builtin ? t("inherited") : "—"}</option>
        {Array.from(new Set([route.profile, ...profiles])).filter(Boolean).map((profile) => <option key={profile}>{profile}</option>)}
      </select>
    </label>
    <label>{t("model")}
      <input list={builtin ? id : undefined} value={route.model} placeholder={t("runtimeDefault")}
        aria-label={t(stage) + " " + t("model")} onChange={(event) => change({ ...route, model: event.target.value })} />
      {builtin && <datalist id={id}>{models.data?.models.map((model) => <option key={model} value={model} />)}</datalist>}
    </label>
    {builtin && (models.error || models.data?.warning) && <small className="schedule-wide">{t("modelWarning")}</small>}
  </div>;
}

export function AutomationSettings({ config, workspace, pending, readOnly, onChange, onSave, t }: {
  config: AutomationConfig; workspace: string; pending: boolean; readOnly: boolean;
  onChange: (value: AutomationConfig) => void; onSave: () => void; t: Translation;
}) {
  const [confirmExternalOpen, setConfirmExternalOpen] = useState(false);
  const models = useQuery({
    queryKey: ["schedule-model-options"],
    queryFn: ({ signal }) => scheduleJson<ScheduleModels>("/api/settings/model-routing", { signal }),
    staleTime: 60_000, retry: false,
  });
  const change = (patch: Partial<AutomationConfig>) => onChange({ ...config, ...patch });
  const external = stages.some((stage) => config.roles[stage].executor !== "builtin");
  const externalDelivery = (["implementation", "review", "diagnosis"] as const).some((stage) => config.roles[stage].executor !== "builtin");
  const externalBudget = config.token_budget > 0 && external;
  const invalidRoute = (external && !config.allow_external) || (readOnly && externalDelivery);
  const numberField = (key: "page_size" | "max_repairs" | "interval_minutes" | "timeout_secs" | "token_budget", label: string, min: number, max?: number) =>
    <label>{label}<input required type="number" value={Number.isNaN(config[key]) ? "" : config[key]} min={min} max={max}
      onChange={(e) => change({ [key]: e.target.valueAsNumber })} /></label>;
  return <>
    <form className="auto-settings" onSubmit={(event) => {
      event.preventDefault();
      if (externalBudget || invalidRoute || pending) return;
      if (external) {
        setConfirmExternalOpen(true);
        return;
      }
      onSave();
    }}>
    <fieldset disabled={pending}>
      <section>
        <h3><GitBranch size={16} />{t("scheduled")}</h3>
        <div className="schedule-fields">
          <label>{t("remote")}<input value={config.remote} onChange={(e) => change({ remote: e.target.value })} placeholder={t("detect")} /></label>
          <label>{t("target")}<input value={config.branch} onChange={(e) => change({ branch: e.target.value })} placeholder={t("detect")} /></label>
          {numberField("page_size", t("pageSize"), 1, 30)}
          {numberField("interval_minutes", t("minutes"), 15, 10080)}
          <label className="auto-check schedule-wide"><input type="checkbox" checked={config.enabled} onChange={(e) => change({ enabled: e.target.checked })} />{t("scheduled")}</label>
        </div>
      </section>
      <section>
        <h3><ShieldCheck size={16} />{t("policy")}</h3>
        <div className="schedule-fields">
          <label>{t("baseline")}<select value={config.approval} onChange={(e) => change({ approval: e.target.value as AutomationConfig["approval"] })}>
            {(["strict", "smart", "autonomous"] as const).map((mode) => <option value={mode} key={mode}>{t(mode)}</option>)}
          </select></label>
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
          change({ allow_external: e.target.checked, roles });
        }} />{t("allowExternal")}</label>
        {config.allow_external && <p className="auto-note">{t("externalNote")}</p>}
        {models.error && <p role="alert">{t("modelWarning")}</p>}
        {invalidRoute && <p role="alert">{t("invalidRoute")}</p>}
        {stages.map((stage) => <StageRoute key={stage} stage={stage} route={config.roles[stage]} workspace={workspace}
          profiles={models.data?.providers.map((provider) => provider.id) ?? []} t={t} allowExternal={config.allow_external && (stage === "triage" || !readOnly)}
          change={(route) => change({ roles: { ...config.roles, [stage]: route } })} />)}
        {externalBudget && <p role="alert" className="schedule-error">{t("externalBudget")}</p>}
      </section>
      <button className="auto-primary" type="submit" disabled={externalBudget || invalidRoute}>{t("save")}</button>
    </fieldset>
  </form>
    <AutomationConfirmDialog
      request={confirmExternalOpen ? {
        title: t("confirmExternalTitle"),
        message: t("confirmExternal"),
        confirmLabel: t("confirmSaveAction"),
        cancelLabel: t("cancelAction"),
        tone: "primary",
        onConfirm: onSave,
      } : null}
      onCancel={() => setConfirmExternalOpen(false)}
    />
  </>;
}
