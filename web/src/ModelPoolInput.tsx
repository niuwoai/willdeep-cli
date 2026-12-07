import { useState } from "react";
import type { Messages } from "./i18n";

export function ModelPoolInput({ models, onChange, messages: t }: {
  models: string[];
  onChange: (models: string[]) => void;
  messages: Messages;
}) {
  const [draft, setDraft] = useState("");
  const [error, setError] = useState(false);
  function add() {
    const model = draft.trim();
    if (!model) return;
    if (new TextEncoder().encode(model).length > 256 || /[\p{Cc}]/u.test(model)) {
      setError(true); return;
    }
    if (!models.includes(model)) onChange([...models, model]);
    setDraft(""); setError(false);
  }
  return <div>
    <div style={{ display: "flex", flexWrap: "wrap", gap: 4 }}>
      {models.map(model => <button type="button" key={model} aria-label={`${t.routingRemoveModel}: ${model}`}
        style={{ maxWidth: "100%", whiteSpace: "normal", overflowWrap: "anywhere" }}
        onClick={() => onChange(models.filter(item => item !== model))}>{model} ×</button>)}
    </div>
    <input aria-label={t.routingAddModel} value={draft} placeholder={t.routingProviderDefault}
      onChange={event => { setDraft(event.target.value); setError(false); }}
      onKeyDown={event => { if (event.key === "Enter") { event.preventDefault(); add(); } }} />
    <button type="button" onClick={add}>{t.routingAddModel}</button>
    {error && <div role="alert">{t.routingModelInvalid}</div>}
  </div>;
}
