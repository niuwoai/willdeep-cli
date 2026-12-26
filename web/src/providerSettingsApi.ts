import type { ProviderSettingsSnapshot } from "./ConfigurationSettings";

export const endpoint = "/api/settings/providers";

export function loadProviderSettings({ signal }: { signal: AbortSignal }) {
  return fetch(endpoint, { signal }).then(response => providerResponse(response));
}

export async function providerResponse(response: Response, staleMessage?: string): Promise<ProviderSettingsSnapshot> {
  if (response.status === 409 && staleMessage) throw new Error(staleMessage);
  const value = await response.json() as ProviderSettingsSnapshot & { error?: string };
  if (!response.ok) throw new Error(value.error || `HTTP ${response.status}`);
  return value;
}
