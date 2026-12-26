import { useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import type { Language, Messages } from "./i18n";
import type { ColorScheme } from "./theme";
import type { IdentityView } from "./identityApi";
import { InstanceIdentitySettings } from "./InstanceIdentitySettings";
import { ProviderReasoningSettings } from "./ProviderReasoningSettings";
import { loadProviderSettings } from "./providerSettingsApi";
import { providerSourceMessages } from "./providerSourceMessages";
import { providerSettingsKey } from "./reasoningDraft";
import "./BuiltinConfigurationWorkspace.css";

type Slot = { element: HTMLDivElement; providerId: string | null };

type SettingsProps = {
  messages: Messages;
  locale: Language;
  onIdentityChange: (identity: IdentityView) => void;
  currentProvider?: string | null;
  currentModel?: string | null;
  onBack: () => void;
};

function SettingsFrame({ src, messages, locale, onIdentityChange, currentProvider, currentModel, onBack }: SettingsProps & { src: string }) {
  const client = useQueryClient();
  const t = providerSourceMessages[locale];
  const settings = useQuery({ queryKey: providerSettingsKey, queryFn: loadProviderSettings, retry: false, refetchOnWindowFocus: false });
  const providers = settings.data?.providers;
  const defaultId = settings.data?.default_provider;
  const [document, setDocument] = useState<Document | null>(null);
  const [slots, setSlots] = useState<Slot[]>([]);
  const [configPending, setConfigPending] = useState(false);

  const positioned = useRef<Document | null>(null);
  const showProvider = useCallback((id?: string | null) => {
    const main = document?.getElementById("main");
    if (!main) return false;
    const card = id && [...main.querySelectorAll<HTMLElement>("[data-card]")].find(item => item.dataset.card === "providers." + id);
    const target = card || main.querySelector<HTMLElement>('.group-head[data-group="providers"]');
    if (!target) return false;
    target.scrollIntoView({ block: "start" });
    target.querySelector<HTMLElement>(".card-title, h2")?.focus({ preventScroll: true });
    return true;
  }, [document]);

  useEffect(() => {
    const main = document?.getElementById("main");
    if (!main || !settings.isFetched) return;
    const syncSources = () => {
      if (positioned.current !== document && showProvider(currentProvider || defaultId)) positioned.current = document;
      for (const row of main.querySelectorAll<HTMLElement>('.row[data-key="api_key"]')) {
        const provider = providers?.find(item => row.dataset.section === "providers." + item.id);
        const label = row.querySelector<HTMLElement>(".secret-view .sub");
        if (!label || !provider?.credential_source) continue;
        const hint = t[provider.credential_source];
        if (label.textContent !== hint) label.textContent = hint;
      }
    };
    const observer = new MutationObserver(syncSources);
    observer.observe(main, { childList: true, subtree: true });
    syncSources();
    return () => observer.disconnect();
  }, [document, currentProvider, defaultId, providers, settings.isFetched, showProvider, t]);

  useEffect(() => {
    const main = document?.getElementById("main");
    if (!document || !main) return;
    const mounted = new Map<string, Slot>();
    function syncSlots() {
      if (!main || !document) return;
      const seen = new Set<string>();
      let changed = false;
      for (const placeholder of main.querySelectorAll<HTMLElement>("[data-builtin-setting]")) {
        const providerId = placeholder.dataset.provider ?? null;
        const key = providerId === null ? "identity" : `provider:${providerId}`;
        if (seen.has(key)) continue;
        seen.add(key);
        let slot = mounted.get(key);
        if (!slot) {
          slot = { element: document.createElement("div"), providerId };
          mounted.set(key, slot);
          changed = true;
        }
        if (slot.element.parentElement !== placeholder) {
          placeholder.append(slot.element);
          changed = true;
        }
      }
      for (const key of mounted.keys()) {
        if (!seen.has(key)) { mounted.delete(key); changed = true; }
      }
      if (changed) setSlots([...mounted.values()]);
      setConfigPending(document.documentElement.hasAttribute("data-config-pending"));
    }
    const observer = new MutationObserver(syncSlots);
    observer.observe(main, { childList: true, subtree: true });
    observer.observe(document.documentElement, { attributes: true, attributeFilter: ["data-config-pending"] });
    const refreshProviders = () => {
      void client.invalidateQueries({ queryKey: providerSettingsKey });
      void client.invalidateQueries({ queryKey: ["models"] });
    };
    document.addEventListener("willdeep:config-loaded", refreshProviders);
    syncSlots();
    return () => {
      observer.disconnect();
      document.removeEventListener("willdeep:config-loaded", refreshProviders);
    };
  }, [client, document]);

  useLayoutEffect(() => {
    if (slots.length) document?.dispatchEvent(new Event("willdeep:setting-mounted"));
  }, [document, slots]);

  return <>
    <nav className="provider-shortcuts" aria-label={messages.configTitle}>
      <button type="button" onClick={onBack}>{messages.configBack}</button>
      {currentProvider && <button type="button" onClick={() => showProvider(currentProvider)}>
        {t.current} · {currentProvider} {currentModel}
      </button>}
      {defaultId && <button type="button" onClick={() => showProvider(defaultId)}>
        {t.default} · {defaultId} {providers?.find(p => p.id === defaultId)?.model}
      </button>}
      <button type="button" onClick={() => showProvider()}>{t.providers}</button>
    </nav>
    <iframe src={src} title={messages.configTitle} onLoad={event => {
      setSlots([]);
      setDocument(event.currentTarget.contentDocument);
    }} />
    {document && slots.map(({ element, providerId }) => createPortal(
      providerId === null ? <InstanceIdentitySettings language={locale} onIdentityChange={onIdentityChange} />
        : <ProviderReasoningSettings providerId={providerId} language={locale} messages={messages} document={document} configPending={configPending} />,
      element,
      providerId === null ? "identity" : `provider:${providerId}`,
    ))}
  </>;
}

export function BuiltinConfigurationWorkspace({ colorScheme, ...props }: SettingsProps & { colorScheme: ColorScheme }) {
  const src = `/api/settings/config-page?locale=${encodeURIComponent(props.locale)}&scheme=${colorScheme}`;
  return <div className="builtin-configuration-workspace"><SettingsFrame key={src} src={src} {...props} /></div>;
}
