import { useEffect, useState } from "react";
import { Download, RefreshCw, X } from "lucide-react";
import type { Messages } from "./i18n";
import { installDesktopUpdate } from "./desktopHost";
import "./desktopUpdate.css";

export type DesktopUpdateStatus =
  | "checking"
  | "available"
  | "up_to_date"
  | "downloading"
  | "installing"
  | "error"
  | "unconfigured";

export type DesktopUpdateEventDetail = {
  status: DesktopUpdateStatus;
  version?: string;
  notes?: string;
  progress?: number;
  message?: string;
  interactive?: boolean;
};

type Props = {
  messages: Messages;
  enabled: boolean;
  onInstall?: () => void;
};

export function DesktopUpdateBanner({ messages: t, enabled, onInstall = installDesktopUpdate }: Props) {
  const [update, setUpdate] = useState<DesktopUpdateEventDetail | null>(null);
  const [dismissedVersion, setDismissedVersion] = useState<string | null>(null);

  useEffect(() => {
    if (!enabled) return;
    const onEvent = (event: Event) => {
      const detail = (event as CustomEvent<DesktopUpdateEventDetail>).detail;
      if (!detail || typeof detail.status !== "string") return;
      if (detail.interactive) setDismissedVersion(null);
      setUpdate(detail);
    };
    window.addEventListener("willdeep-desktop-update", onEvent);
    return () => window.removeEventListener("willdeep-desktop-update", onEvent);
  }, [enabled]);

  if (!enabled || !update) return null;
  if (update.status === "available" && !update.interactive && dismissedVersion && update.version === dismissedVersion) {
    return null;
  }

  let text = "";
  let canInstall = false;
  let canDismiss = true;
  if (update.status === "checking") {
    text = t.desktopUpdateChecking;
    canDismiss = false;
  } else if (update.status === "available") {
    const version = update.version ? `v${update.version}` : "";
    text = t.desktopUpdateAvailable.replace("{version}", version);
    if (update.notes) {
      const firstLine = update.notes.split(/\r?\n/).find((line) => line.trim())?.trim();
      if (firstLine) text = `${text} · ${firstLine}`;
    }
    canInstall = true;
  } else if (update.status === "downloading") {
    const version = update.version ? `v${update.version}` : "";
    const pct = typeof update.progress === "number" ? ` (${update.progress}%)` : "";
    text = `${t.desktopUpdateDownloading.replace("{version}", version)}${pct}`;
    canDismiss = false;
  } else if (update.status === "installing") {
    text = t.desktopUpdateInstalling;
    canDismiss = false;
  } else if (update.status === "up_to_date") {
    const version = update.message ? `v${update.message}` : "";
    text = t.desktopUpdateUpToDate.replace("{version}", version);
  } else if (update.status === "unconfigured") {
    text = t.desktopUpdateUnconfigured;
  } else {
    text = update.message ? `${t.desktopUpdateFailed}: ${update.message}` : t.desktopUpdateFailed;
  }

  return (
    <div
      className={`desktop-update-banner${update.status === "error" ? " error" : ""}`}
      role={update.status === "error" ? "alert" : "status"}
    >
      {update.status === "checking" || update.status === "downloading" || update.status === "installing" ? (
        <RefreshCw size={14} className="desktop-update-icon" aria-hidden="true" />
      ) : (
        <Download size={14} className="desktop-update-icon" aria-hidden="true" />
      )}
      <span className="desktop-update-text" title={text}>{text}</span>
      {canInstall && (
        <button type="button" className="desktop-update-action" onClick={onInstall}>
          {t.desktopUpdateInstall}
        </button>
      )}
      {canDismiss && (
        <button
          type="button"
          className="desktop-update-dismiss"
          aria-label={t.close}
          title={t.close}
          onClick={() => {
            if (update.status === "available" && update.version) {
              setDismissedVersion(update.version);
            }
            setUpdate(null);
          }}
        >
          <X size={13} aria-hidden="true" />
        </button>
      )}
    </div>
  );
}
