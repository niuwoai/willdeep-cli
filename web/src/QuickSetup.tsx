import { AppSelect } from "./AppSelect";
import { useEffect, useRef, useState, type FormEvent } from "react";
import { Cloud, Server, RefreshCw, ChevronDown } from "lucide-react";
import type { Language, Messages } from "./i18n";
import type { ProviderSettingsSnapshot } from "./ConfigurationSettings";
import { defaults, ProviderSaveError, saveCloud, saveLocal, scan, validate, validKey, type Catalog, type CloudDraft, type Errors, type Gateway, type InvalidField } from "./setupApi";
import { gatewayNames, setupText } from "./setupMessages";
import brand from "./assets/willdeep-app-icon.png";
import "./QuickSetup.css";

type Props = { language: Language; messages: Messages; snapshot: ProviderSettingsSnapshot; onDone?: () => void; onLater?: () => void; onReload: () => void };
const modes = ["cloud", "magpie", "ollama"] as const;
const blank = (id: string) => ({ ...defaults(), id, model: "" });
const profile = (item: ProviderSettingsSnapshot["providers"][number]): CloudDraft => ({
  id: item.id, provider: item.provider, api: item.api, api_base: item.api_base, model: item.model,
});

export function QuickSetup({ language, messages: t, snapshot, onDone, onLater, onReload }: Props) {
  const copy = setupText(language);
  const { providers, default_provider } = snapshot;
  const initial = providers.find(p => p.id === default_provider) ?? providers[0];
  const [draft, setDraft] = useState(() => initial ? profile(initial) : blank("default"));
  const [editing, setEditing] = useState<string | undefined>(initial?.id);
  const [mode, setMode] = useState<"cloud" | Gateway>("cloud");
  const [errors, setErrors] = useState<Errors>({});
  const [failure, setFailure] = useState("");
  const [saved, setSaved] = useState(false);
  const [saving, setSaving] = useState(false);
  const [catalog, setCatalog] = useState<Catalog>();
  const [model, setModel] = useState("");
  const [keyEdited, setKeyEdited] = useState(false);
  const [verified, setVerified] = useState(false);
  const [refresh, setRefresh] = useState(0);
  const [advanced, setAdvanced] = useState(Boolean(initial));
  const formRef = useRef<HTMLFormElement>(null);
  const secret = useRef<HTMLInputElement>(null);
  const alert = useRef<HTMLDivElement>(null);
  const existing = providers.find(p => p.id === draft.id);
  const hasKey = Boolean(existing?.api_key_configured && existing.api_base === draft.api_base && existing.provider === draft.provider);
  const cloud = mode === "cloud";

  useEffect(() => {
    if (mode === "cloud") return;
    const controller = new AbortController();
    scan(mode, controller.signal, copy).then(result => {
      if (!controller.signal.aborted) setCatalog(result);
    }).catch(reason => {
      if (!controller.signal.aborted) setFailure(reason instanceof Error && reason.message === copy.blocked ? copy.blocked : copy.offline);
    });
    return () => controller.abort();
  }, [mode, refresh, copy]);

  function reset() {
    if (secret.current) secret.current.value = "";
    setVerified(false); setKeyEdited(false);
    setFailure(""); setErrors({}); setSaved(false);
    setModel(""); setCatalog(undefined);
  }

  async function verifyGateway() {
    if (mode === "cloud" || !catalog || saving || window.self !== window.top) return;
    const key = secret.current?.value.trim() ?? "";
    if (!validKey(key)) {
      setErrors({ api_key: key ? copy.invalidKey : copy.required });
      secret.current?.focus();
      return;
    }
    setSaving(true); setFailure(""); setErrors({}); setModel("");
    try {
      const result = await scan(mode, undefined, copy, { base: catalog.base, api_key: key });
      setCatalog(result); setKeyEdited(false); setVerified(true);
    } catch (reason) {
      const message = reason instanceof Error ? reason.message : "";
      setErrors({ api_key: [copy.blocked, copy.rejected].includes(message) ? message : copy.offline });
      requestAnimationFrame(() => secret.current?.focus());
    } finally { setSaving(false); }
  }

  function change(next: Partial<CloudDraft>) {
    setDraft({ ...draft, ...next }); setSaved(false); setFailure("");
    setErrors(previous => ({ ...previous, ...Object.fromEntries(Object.keys(next).map(key => [key, undefined])) }));
  }

  function validateCloud(key: string, form: HTMLFormElement) {
    const issues = validate(draft, key, hasKey, copy);
    if (existing && editing !== draft.id) issues.id = copy.reserved;
    setErrors(issues);
    if (!Object.keys(issues).length) return true;
    if (issues.id || issues.api) setAdvanced(true);
    requestAnimationFrame(() => form.querySelector<HTMLElement>('[aria-invalid="true"]')?.focus());
    return false;
  }

  async function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (saving || window.self !== window.top) return;
    const key = secret.current?.value.trim() ?? "";
    if (cloud && !validateCloud(key, event.currentTarget)) return;
    if (!cloud && (keyEdited || catalog?.requires_key)) return verifyGateway();
    if (!cloud && (!catalog?.models.includes(model) || verified !== Boolean(key))) return;
    setFailure(""); setSaving(true); setSaved(false);
    try {
      if (cloud) {
        const body = JSON.stringify({ ...draft, api_base: draft.api_base.trim(), model: draft.model.trim(),
          api_key: key, set_default: true, revision: snapshot.revision });
        if (secret.current) secret.current.value = "";
        await saveCloud(body, copy, t.configStale);
      } else if (catalog) {
        await saveLocal(catalog, model, snapshot.revision, copy, t.configStale, key);
        if (secret.current) secret.current.value = "";
      }
      if (onDone) {
        const status = await fetch("/api/setup", { cache: "no-store" });
        if (!status.ok || !(await status.json()).ready) throw new Error(copy.notReady);
        onDone();
      } else setSaved(true);
    } catch (reason) {
      if (!cloud && reason instanceof Error && reason.message === copy.rejected) {
        setModel(""); setVerified(false); setKeyEdited(true);
        setErrors({ api_key: copy.rejected });
        requestAnimationFrame(() => secret.current?.focus());
        return;
      }
      if (cloud && reason instanceof ProviderSaveError && reason.field) {
        const field = reason.field;
        setErrors({ [field]: reason.message });
        if (field === "id" || field === "api") setAdvanced(true);
        requestAnimationFrame(() => formRef.current?.querySelector<HTMLElement>('[aria-invalid="true"]')?.focus());
        return;
      }
      const known = [copy.localFailed, copy.managed, copy.notReady, copy.offline, copy.blocked, copy.changed, copy.unsupported, t.configStale];
      setFailure(reason instanceof Error && known.includes(reason.message) ? reason.message : cloud ? copy.failed : copy.localFailed);
      requestAnimationFrame(() => alert.current?.focus());
    } finally { setSaving(false); }
  }

  function attributes(name: InvalidField, label: string) {
    return { name, "aria-label": label, "aria-invalid": Boolean(errors[name]), "aria-describedby": "setup-" + name };
  }
  function hint(name: InvalidField, text?: string) {
    return <small id={"setup-" + name} role={errors[name] ? "alert" : undefined}>{errors[name] || text}</small>;
  }

  return <main className="setup-page">
    <form className="setup-card" ref={formRef} onSubmit={submit} noValidate>
      <header><img src={brand} alt="" /><strong>{t.appName}</strong>
        {onLater && <button type="button" disabled={saving} onClick={onLater}>{t.setupLater}</button>}</header>
      <h1>{copy.title}</h1><p>{copy.intro}</p>
      <fieldset disabled={saving}>
        <div className="setup-options" role="group" aria-label={copy.mode}>
          {modes.map(option => <button key={option} type="button" aria-pressed={mode === option}
            onClick={() => { if (mode !== option) { reset(); setMode(option); } }}>
            {option === "cloud" ? <Cloud /> : <Server />}<span>{option === "cloud" ? copy.cloud : gatewayNames[option]}</span>
            {option !== "cloud" && <small>{copy.local}</small>}
          </button>)}
        </div>
        {cloud ? <>
          {providers.length > 0 && <div className="setup-profiles">{providers.map(p =>
            <button key={p.id} type="button" aria-pressed={editing === p.id} onClick={() => { reset(); setEditing(p.id); setDraft(profile(p)); }}>
              {p.id}{p.id === default_provider ? ` · ${t.configSetDefault}` : ""}
            </button>)}
            <button type="button" onClick={() => { reset(); setEditing(undefined); setAdvanced(true); setDraft(blank(`provider-${providers.length + 1}`)); }}>{t.configAddProvider}</button>
          </div>}
          <div className="setup-fields">
            <label>{t.configProviderType}<AppSelect value={draft.provider} onChange={e => change({ ...defaults(e.target.value), model: "" })}>
              <option value="openai-compatible">{t.configApiCompatible}</option><option value="anthropic">{t.configAnthropic}</option><option value="some-im">{t.configSomeIm}</option>
            </AppSelect></label>
            <label>{t.configModel}<input {...attributes("model", t.configModel)} required value={draft.model} onChange={e => change({ model: e.target.value })} />{hint("model", copy.modelHint)}</label>
            <label>{t.configApiBase}<input {...attributes("api_base", t.configApiBase)} type="url" required spellCheck={false} value={draft.api_base} onChange={e => change({ api_base: e.target.value })} />{hint("api_base", copy.baseHint)}</label>
            <label>{t.configApiKey}<input {...attributes("api_key", t.configApiKey)} type="password" autoComplete="off" required={!hasKey}
              key={JSON.stringify([draft.id,draft.provider,draft.api_base])} ref={secret} disabled={snapshot.persistent_credentials === false}
              autoCapitalize="none" autoCorrect="off" spellCheck={false} placeholder={hasKey ? t.configApiKeyPlaceholder : t.configApiKey}
              onPaste={e => e.stopPropagation()} onKeyDown={e => e.stopPropagation()} onChange={() => { setErrors({ ...errors, api_key: undefined }); setFailure(""); setSaved(false); }} />
              {hint("api_key", snapshot.persistent_credentials === false ? copy.unsupported : hasKey ? t.configKeySaved : copy.keyHint)}</label>
          </div>
          <button type="button" className="setup-more" aria-expanded={advanced} onClick={() => setAdvanced(!advanced)}><ChevronDown />{copy.advanced}</button>
          {advanced && <div className="setup-fields">
            <label>{t.configProviderId}<input {...attributes("id", t.configProviderId)} required value={draft.id} onChange={e => change({ id: e.target.value })} />{hint("id")}</label>
            <label>{t.configProtocol}<AppSelect {...attributes("api", t.configProtocol)} value={draft.api} onChange={e => change({ api: e.target.value })}>
              {draft.provider === "anthropic" ? <option value="anthropic-messages">{t.configAnthropicMessages}</option> : <>
                <option value="chat-completions">{t.configChatCompletions}</option><option value="responses">{t.configResponses}</option>
              </>}
            </AppSelect>{hint("api")}</label>
          </div>}
        </> : <div className="setup-local" key={mode}>
          <p>{copy.localHint}</p>
          <div><span role="status">{catalog ? `${catalog.requires_key || keyEdited ? copy.address : copy.detected} · ${catalog.base}` : !failure && copy.pending}</span>
            <button type="button" onClick={() => { reset(); setRefresh(refresh + 1); }}><RefreshCw />{copy.refresh}</button></div>
          {catalog && <label>{copy.gatewayKey}
            <input {...attributes("api_key", copy.gatewayKey)} ref={secret} type="password" autoComplete="off"
              placeholder={catalog.requires_key ? copy.required : copy.optional} required={catalog.requires_key}
              spellCheck={false} autoCapitalize="none" autoCorrect="off"
              onPaste={e => e.stopPropagation()} onKeyDown={e => e.stopPropagation()}
              onChange={e => {
                setKeyEdited(verified || !!e.target.value); setModel(""); setErrors({}); setFailure(""); setSaved(false);
              }} />
            {hint("api_key", catalog.requires_key ? copy.required : copy.gatewayHint)}
          </label>}
          {catalog && !catalog.requires_key && !keyEdited && (catalog.models.length ? <label>{t.configModel}<AppSelect value={model} onChange={e => setModel(e.target.value)}>
            <option value="">{copy.choose}</option>{catalog.models.map(id => <option key={id} value={id}>{id}</option>)}
          </AppSelect></label> : <p role="alert">{copy.empty}</p>)}
        </div>}
        {failure && <div role="alert" tabIndex={-1} ref={alert}>{failure}
          {(cloud || failure === t.configStale || failure === copy.notReady) && <button type="button" onClick={onReload}>{copy.again}</button>}</div>}
        <footer>{!cloud && (catalog?.requires_key || keyEdited)
          ? <button type="submit" disabled={saving}>{saving ? copy.pending : copy.verify}</button>
          : <button type="submit" disabled={cloud ? !hasKey && snapshot.persistent_credentials === false : !model}>{saving ? t.configSaving : t.setupDone}</button>}
          {saved && <span role="status">{t.configSaved}</span>}</footer>
      </fieldset>
    </form>
  </main>;
}
