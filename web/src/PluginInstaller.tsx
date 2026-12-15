import { useId, useRef, useState } from "react";
import { CircleCheck, FileArchive, Link2, LoaderCircle } from "lucide-react";
import type { pluginInstallMessages } from "./pluginInstallMessages";
import { filePickerRejection, PluginRequestError, type PluginInstallResult, type PluginView } from "./plugins";

type Copy = typeof pluginInstallMessages.en;
type Props = {
  copy: Copy;
  disabled: boolean;
  pending: boolean;
  result: PluginInstallResult | null;
  installed?: PluginView;
  onInstall: (source: File | string) => Promise<void>;
};

const zip = { accept: ".zip", max_bytes: 64 * 1024 * 1024 };

function validGitHubSource(value: string) {
  if (value.length > 2048) return false;
  if (/^[\w.-]+\/[\w.-]+\/?$/.test(value)) return true;
  try {
    const url = new URL(value.startsWith("github.com/") ? "https://" + value : value);
    return url.protocol === "https:" && ["github.com", "www.github.com", "codeload.github.com"].includes(url.hostname)
      && !url.port && !url.username && !url.password && !url.search && !url.hash
      && url.pathname.split("/").filter(Boolean).length >= 2;
  } catch {
    return false;
  }
}

function installError(error: unknown, copy: Copy) {
  if (error instanceof PluginRequestError) {
    if (error.code && Object.hasOwn(copy.errors, error.code)) return copy.errors[error.code as keyof Copy["errors"]];
    if (error.status === 413) return copy.errors.too_large;
    if (error.status === 403) return copy.errors.forbidden;
  }
  return copy.errors.internal;
}

export function PluginInstaller({ copy, disabled, pending, result, installed, onInstall }: Props) {
  const picker = useRef<HTMLInputElement>(null);
  const [address, setAddress] = useState("");
  const [failure, setFailure] = useState<string | null>(null);
  const hint = useId();

  async function submit(source: File | string) {
    if (disabled) return;
    if (typeof source === "string") {
      if (!validGitHubSource(source.trim())) return setFailure(copy.errors.invalid_url);
    } else {
      const rejected = filePickerRejection(source, zip);
      if (rejected) return setFailure(source.size > zip.max_bytes ? copy.errors.too_large : copy.errors.invalid_package);
    }
    setFailure(null);
    try {
      await onInstall(source);
      if (typeof source === "string") setAddress("");
    } catch (error) {
      setFailure(installError(error, copy));
    }
  }

  return (
    <section className="plugin-card plugin-installer" aria-label={copy.title}>
      <h2 className="plugin-card-name">{copy.title}</h2>
      <form noValidate onSubmit={(event) => { event.preventDefault(); void submit(address); }}>
        <input
          type="file" ref={picker} accept={zip.accept} hidden disabled={disabled}
          onChange={(event) => {
            const file = event.currentTarget.files?.[0];
            event.currentTarget.value = "";
            if (file) void submit(file);
          }}
        />
        <button type="button" disabled={disabled} onClick={() => picker.current?.click()} aria-describedby={hint}>
          <FileArchive size={16} aria-hidden="true" />{copy.zip}
        </button>
        <span className="plugin-installer-or">{copy.or}</span>
        <div className="plugin-installer-github">
          <label>
            <Link2 size={16} aria-hidden="true" />
            <input
              type="text" inputMode="url" autoComplete="off" autoCapitalize="off" spellCheck={false}
              aria-label={copy.github} aria-describedby={hint} aria-invalid={failure === copy.errors.invalid_url}
              placeholder="https://github.com/owner/repo" disabled={disabled} value={address}
              onChange={(event) => { setAddress(event.target.value); setFailure(null); }}
            />
          </label>
          <button type="submit" className="plugin-primary-button" disabled={disabled || !address.trim()}>{copy.submit}</button>
        </div>
      </form>
      <p className="plugin-card-meta" id={hint}>{copy.hint}</p>
      {failure && <p className="plugin-error" role="alert">{failure}</p>}
      {pending && <p className="plugin-install-progress" role="status"><LoaderCircle size={15} aria-hidden="true" />{copy.pending}</p>}
      {!failure && !pending && result && (
        <div className="plugin-install-result" role="status">
          <CircleCheck size={16} aria-hidden="true" />
          <span>
            <strong>{copy.actions[result.action]} · {installed?.name ?? result.id}</strong>{" "}
            {result.previous_version && result.previous_version !== result.version && <>{result.previous_version} → </>}{result.version}
          </span>
          {installed?.approval_gap && <span>{copy.review}</span>}
          {installed && (
            <button
              type="button"
              onClick={() => document.getElementById("plugin-card-" + installed.id)?.focus()}
            >{copy.show}</button>
          )}
        </div>
      )}
    </section>
  );
}
