import { useEffect, useRef, useState, type FormEvent } from "react";
import { Box, Button, Flex, Heading, Input, NativeSelect, Text } from "@chakra-ui/react";
import { ModelRoutingSettings } from "./ModelRoutingSettings";
import { QuickSetup } from "./QuickSetup";
import { defaults, ProviderSaveError, saveCloud, validate, type Errors, type InvalidField } from "./setupApi";
import { setupText } from "./setupMessages";
import type { Language, Messages } from "./i18n";
import { ReasoningFields } from "./ReasoningFields";
import { reasoningDraft, reasoningProfile, type ReasoningDraft, type ReasoningProfile } from "./reasoningDraft";
import { reasoningText } from "./reasoningMessages";

type Provider = { id: string; provider: string; api: string; api_base: string; model: string; api_key_configured: boolean; credential_source?: "gateway" | "environment" | "inline" | "vault" | "missing" | "unknown"; reasoning?: ReasoningProfile | null };
export type ProviderSettingsSnapshot = { persistent_credentials?: boolean; revision: string; default_provider: string | null; providers: Provider[]; config_path: string };
type Draft = { id: string; provider: string; api: string; api_base: string; model: string; set_default: boolean; reasoning: ReasoningDraft };

const emptyDraft = (): Draft => ({ id: "default", provider: "openai-compatible", api: "chat-completions", api_base: "https://api.openai.com/v1", model: "", set_default: true, reasoning: reasoningDraft() });

const control = { color: "var(--text)", bg: "var(--bg-raised)", borderColor: "var(--border-strong)" };

export function ConfigurationSettings({ messages: t, language, compact = false, reasoningOnly = false, onDone, onLater }: { messages: Messages; language: Language; compact?: boolean; reasoningOnly?: boolean; onDone?: () => void; onLater?: () => void }) {
  const [reload, setReload] = useState(0);
  const copy = setupText(language);
  const reasoning = reasoningText(language);
  const formRef = useRef<HTMLFormElement>(null);
  const secret = useRef<HTMLInputElement>(null);
  const keyHint = {
    "zh-CN": "密钥仅加密存入本地密钥库。已有密钥请在「服务密钥」中管理。",
    en: "Keys are encrypted and saved in the local credential vault. Manage existing keys in Service credentials.",
    ja: "キーはローカルの暗号化保管庫に保存します。既存のキーはサービスの認証情報から管理できます。",
  }[language];
  const unsupported = {
    "zh-CN": "本机无法保存密钥，请通过终端 willdeep provider add 配置 --api-key-env。",
    en: "Use willdeep provider add with --api-key-env on this device.",
    ja: "この端末では willdeep provider add の --api-key-env を利用してください。",
  }[language];
  const [snapshot, setProviderSettingsSnapshot] = useState<ProviderSettingsSnapshot | null>(null);
  const [draft, setDraft] = useState<Draft>(emptyDraft);
  const [loading, setLoading] = useState(false);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState("");
  const [fieldErrors, setFieldErrors] = useState<Errors>({});
  const [saved, setSaved] = useState(false);
  const [routingOpen, setRoutingOpen] = useState(false);

  useEffect(() => {
    let cancelled = false;
    async function load() {
      setLoading(true); setError(""); setFieldErrors({});
      try {
        const response = await fetch("/api/settings/providers");
        const value = await response.json() as ProviderSettingsSnapshot & { error?: string };
        if (!response.ok) throw new Error(value.error || response.statusText);
        if (cancelled) return;
        setProviderSettingsSnapshot(value);
        if (!value.providers.length) setDraft(emptyDraft());
        else {
          const provider = value.providers.find(item => item.id === value.default_provider) || value.providers[0];
          setDraft({ id: provider.id, provider: provider.provider, api: provider.api, api_base: provider.api_base, model: provider.model, set_default: provider.id === value.default_provider, reasoning: reasoningDraft(provider.reasoning) });
        }
      } catch (reason) {
        if (!cancelled) setError(`${t.configLoadFailed}: ${reason instanceof Error ? reason.message : String(reason)}`);
      } finally { if (!cancelled) setLoading(false); }
    }
    void load();
    return () => { cancelled = true; };
  }, [t.configLoadFailed, reload]);

  if (compact && !reasoningOnly) {
    const retry = () => { setProviderSettingsSnapshot(null); setReload(reload + 1); };
    if (!snapshot) return <main className="setup-page">{error
      ? <div role="alert">{t.configLoadFailed} <Button onClick={retry}>{t.retry}</Button></div>
      : <p role="status">{t.setupChecking}</p>}</main>;
    return <QuickSetup snapshot={snapshot} language={language} messages={t} onDone={onDone} onLater={onLater} onReload={retry} />;
  }

  function clearField(field: InvalidField) {
    setFieldErrors(previous => (previous[field] ? { ...previous, [field]: undefined } : previous));
    setError("");
    setSaved(false);
  }

  function focusInvalid() {
    requestAnimationFrame(() => formRef.current?.querySelector<HTMLElement>('[aria-invalid="true"]')?.focus());
  }

  function fieldProps(field: InvalidField, label: string) {
    return {
      "aria-label": label,
      "aria-invalid": Boolean(fieldErrors[field]),
      "aria-describedby": fieldErrors[field] ? `config-error-${field}` : undefined,
      borderColor: fieldErrors[field] ? "var(--danger-text)" : control.borderColor,
    };
  }

  function fieldAlert(field: InvalidField) {
    return fieldErrors[field]
      ? <Text as="small" id={`config-error-${field}`} role="alert" color="var(--danger-text)">{fieldErrors[field]}</Text>
      : null;
  }

  async function save(event: FormEvent) {
    event.preventDefault();
    if (!snapshot || saving || window.self !== window.top) return;
    const key = secret.current?.value.trim() ?? "";
    if (!reasoningOnly) {
      const existing = snapshot.providers.find(provider => provider.id === draft.id);
      const hasKey = Boolean(existing?.api_key_configured && existing.api_base === draft.api_base && existing.provider === draft.provider);
      const issues = validate(draft, key, hasKey, copy);
      setFieldErrors(issues);
      if (Object.keys(issues).length) {
        setError("");
        focusInvalid();
        return;
      }
    }
    setSaving(true); setError(""); setFieldErrors({}); setSaved(false);
    try {
      const body = JSON.stringify({
          id: draft.id, provider: draft.provider, api: draft.api, api_base: draft.api_base.trim(),
          api_key: key, model: draft.model.trim(), set_default: draft.set_default,
          revision: snapshot.revision,
          ...(reasoningOnly ? { reasoning_only: true } : {}),
          reasoning: reasoningProfile(draft.reasoning, reasoning),
      });
      if (secret.current) secret.current.value = "";
      const value = await saveCloud(body, copy, t.configStale);
      setProviderSettingsSnapshot(value);
      setDraft({ ...draft, reasoning: reasoningDraft(value.providers.find((provider) => provider.id === draft.id)?.reasoning) });
      setSaved(true);
      if (onDone && value.providers.some(provider => provider.id === value.default_provider && provider.model.trim())) onDone();
    } catch (reason) {
      if (reason instanceof ProviderSaveError && reason.field) {
        setFieldErrors({ [reason.field]: reason.message });
        focusInvalid();
      } else {
        setError(`${t.configSaveFailed}: ${reason instanceof Error ? reason.message : String(reason)}`);
      }
    } finally { if (secret.current) secret.current.value = ""; setSaving(false); }
  }

  function selectProvider(id: string) {
    const provider = snapshot?.providers.find(item => item.id === id);
    if (!provider) return;
    setDraft({ id: provider.id, provider: provider.provider, api: provider.api, api_base: provider.api_base, model: provider.model, set_default: id === snapshot?.default_provider, reasoning: reasoningDraft(provider.reasoning) });
    setFieldErrors({});
    setError("");
    setSaved(false);
  }

  return <Box className={`configuration-settings${compact ? " configuration-quick-setup" : ""}${reasoningOnly ? " configuration-reasoning-only" : ""}`}>
    {!compact && !reasoningOnly && <Flex justify="space-between" align="center" mb="5" wrap="wrap" gap="3"><Box><Heading size="md">{t.configTitle}</Heading><Text fontSize="sm" color="var(--text-dim)" mt="1">{snapshot?.config_path}</Text></Box><Button variant="outline" onClick={() => setRoutingOpen(true)}>{t.configAdvanced}</Button></Flex>}
    {compact && <Box mb="3"><Heading size="md">{t.setupTitle}</Heading><Text color="var(--text-dim)" mt="1">{t.setupConfigure}</Text><Text fontSize="sm" color="var(--text-faint)" mt="1">{t.setupSteps}</Text></Box>}
    {error && <Text role="alert" color="var(--danger-text)" mb="3">{error}</Text>}
    {loading && <Text color="var(--text-dim)" mb="3">{t.routingLoading}</Text>}
    {snapshot?.providers.length ? <Flex gap="2" wrap="wrap" mb="4" aria-label={t.configTitle}>
      {snapshot.providers.map(provider => <Button key={provider.id} size="sm" variant={provider.id === draft.id ? "solid" : "outline"} onClick={() => selectProvider(provider.id)}>{provider.id}{provider.id === snapshot.default_provider ? ` · ${t.configSetDefault}` : ""}</Button>)}
      {!reasoningOnly && <Button size="sm" variant="ghost" onClick={() => { setDraft({ ...emptyDraft(), id: `provider-${snapshot.providers.length + 1}` }); setFieldErrors({}); setError(""); setSaved(false); }}>{t.configAddProvider}</Button>}
    </Flex> : !compact && snapshot && <Text color="var(--text-dim)" mb="3">{t.configNoProviders}</Text>}
    <form ref={formRef} onSubmit={(event) => void save(event)} className="configuration-form" noValidate>
      {!reasoningOnly && <>
      <label><span>{t.configProviderId}</span><Input required maxLength={64} pattern="[A-Za-z0-9_-]+" value={draft.id} onChange={event => { setDraft({ ...draft, id: event.target.value }); clearField("id"); }} {...control} {...fieldProps("id", t.configProviderId)} />{fieldAlert("id")}</label>
      <label><span>{t.configProviderType}</span><NativeSelect.Root><NativeSelect.Field value={draft.provider} onChange={event => { setDraft({ ...draft, ...defaults(event.target.value) }); setFieldErrors(prev => ({ ...prev, provider: undefined, api: undefined, api_base: undefined })); setError(""); setSaved(false); }} {...control} {...fieldProps("provider", t.configProviderType)}>
        <option value="openai-compatible">{t.configApiCompatible}</option><option value="anthropic">{t.configAnthropic}</option><option value="some-im">{t.configSomeIm}</option>
      </NativeSelect.Field><NativeSelect.Indicator /></NativeSelect.Root>{fieldAlert("provider")}</label>
      <label><span>{t.configProtocol}</span><NativeSelect.Root><NativeSelect.Field value={draft.api} onChange={event => { setDraft({ ...draft, api: event.target.value }); clearField("api"); }} {...control} {...fieldProps("api", t.configProtocol)}>
        {draft.provider === "anthropic" ? <option value="anthropic-messages">{t.configAnthropicMessages}</option> : <>
          <option value="chat-completions">{t.configChatCompletions}</option><option value="responses">{t.configResponses}</option>
        </>}
      </NativeSelect.Field><NativeSelect.Indicator /></NativeSelect.Root>{fieldAlert("api")}</label>
      <label><span>{t.configApiBase}</span><Input required type="url" value={draft.api_base} onChange={event => { setDraft({ ...draft, api_base: event.target.value }); clearField("api_base"); }} {...control} {...fieldProps("api_base", t.configApiBase)} />{fieldAlert("api_base")}</label>
      <label><span>{t.configApiKey}{snapshot?.providers.find(provider => provider.id === draft.id)?.api_key_configured ? ` · ${t.configKeySaved}` : ""}</span>
        <Input key={JSON.stringify([draft.id, draft.provider, draft.api_base])} type="password" autoComplete="off"
          ref={secret} autoCapitalize="none" autoCorrect="off" spellCheck={false} maxLength={4096}
          disabled={saving || snapshot?.persistent_credentials === false}
          onPaste={event => event.stopPropagation()} onKeyDown={event => event.stopPropagation()}
          onChange={event => { event.stopPropagation(); clearField("api_key"); }}
          placeholder={t.configApiKeyPlaceholder} {...control} {...fieldProps("api_key", t.configApiKey)} />
        {fieldAlert("api_key") || <Text as="small" color="var(--text-dim)">{snapshot?.persistent_credentials === false ? unsupported : keyHint}</Text>}
      </label>
      <label><span>{t.configModel}</span><Input required value={draft.model} onChange={event => { setDraft({ ...draft, model: event.target.value }); clearField("model"); }} {...control} {...fieldProps("model", t.configModel)} />{fieldAlert("model")}</label>
      </>}
      <section className="configuration-reasoning">
        <Heading size="sm">{reasoning.configTitle}</Heading>
        <Text fontSize="sm" color="var(--text-dim)">{reasoning.configHint}</Text>
        <ReasoningFields draft={draft.reasoning} labels={reasoning} disabled={saving} onChange={next => {
          setDraft({ ...draft, reasoning: next });
          setSaved(false);
        }} />
      </section>
      {!reasoningOnly && <label className="configuration-default"><input type="checkbox" checked={draft.set_default} onChange={event => { setDraft({ ...draft, set_default: event.target.checked }); setSaved(false); }} />{t.configSetDefault}</label>}
      <Flex gap="3" align="center" mt="3"><Button type="submit" disabled={saving || loading || !snapshot || (reasoningOnly && !snapshot.providers.length)}>{saving ? t.configSaving : compact ? t.setupDone : t.configSave}</Button>{saved && <Text role="status" color="var(--success)">{t.configSaved}</Text>}</Flex>
    </form>
    {!reasoningOnly && <ModelRoutingSettings messages={t} open={routingOpen} onOpenChange={setRoutingOpen} />}
  </Box>;
}
