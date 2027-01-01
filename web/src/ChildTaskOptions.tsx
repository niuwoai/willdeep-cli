import { AppSelect } from "./AppSelect";
import { useRef, useState } from "react";
import { useMutation, useQueryClient } from "@tanstack/react-query";
import type { Language } from "./i18n";
import { createRequestId } from "./requestId";
import { childSessionsText } from "./childSessionsMessages";
import { childTaskControlled, childTaskSubscription, ChildSessionFailure, setChildSubscription, type ChildSubscription, type ChildTask } from "./childSessionsApi";
import { childTasksKey, updateChildTask } from "./childSessionsQueries";
import { childFailureText } from "./childSessionsPresentation";

export function ChildTaskSubscription({ task, language, disabled }: { task: ChildTask; language: Language; disabled: boolean }) {
  const t = childSessionsText(language);
  const cache = useQueryClient();
  const [selection, setSelection] = useState<ChildSubscription | null>(null);
  const identities = useRef(new Map<string, string>());
  const subscription = selection ?? childTaskSubscription(task);
  const consumed = task.result?.consumed_at != null;
  const mutation = useMutation({
    mutationFn: ({ value, snapshot }: { value: ChildSubscription; snapshot: ChildTask }) => {
      const key = `${snapshot.subscription_revision ?? 1}:${value}`;
      let id = identities.current.get(key);
      if (!id) { id = createRequestId(); identities.current.set(key, id); }
      return setChildSubscription(task.parent_session_id, snapshot, value, id);
    },
    onSuccess: async (updated, action) => {
      identities.current.delete(`${action.snapshot.subscription_revision ?? 1}:${action.value}`);
      updateChildTask(cache, task.parent_session_id, updated); setSelection(null);
      await cache.invalidateQueries({ queryKey: childTasksKey(task.parent_session_id) });
    },
    onError: async (error) => {
      if (error instanceof ChildSessionFailure && error.status === 409) await cache.invalidateQueries({ queryKey: childTasksKey(task.parent_session_id) });
    },
  });
  const locked = disabled || mutation.isPending || consumed || !childTaskControlled(task);
  return <div className="child-subscription-editor">
    <label>{t.subscriptionLabel}<AppSelect value={subscription} disabled={locked} onChange={(event) => { setSelection(event.target.value as ChildSubscription); mutation.reset(); }}>
      {Object.entries(t.subscriptions).map(([key, label]) => <option key={key} value={key}>{label}</option>)}
    </AppSelect></label>
    <button type="button" disabled={locked || subscription === childTaskSubscription(task)} onClick={() => mutation.mutate({ value: subscription, snapshot: task })}>{mutation.isPending ? t.working : t.saveSubscription}</button>
    <p className="child-session-hint">{consumed ? t.subscriptionConsumed : t.subscriptionHint}</p>
    {mutation.error && <p role="alert" className="child-session-error">{childFailureText(mutation.error, language)}</p>}
    {mutation.isSuccess && <p role="status">{t.subscriptionSaved}</p>}
  </div>;
}

