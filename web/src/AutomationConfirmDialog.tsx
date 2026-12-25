import { useEffect, useId, useRef } from "react";
import { AlertTriangle, ShieldAlert } from "lucide-react";

export type ConfirmDialogRequest = {
  title: string;
  message: string;
  confirmLabel: string;
  cancelLabel: string;
  tone?: "primary" | "danger";
  onConfirm: () => void;
};

export function AutomationConfirmDialog({
  request,
  onCancel,
}: {
  request: ConfirmDialogRequest | null;
  onCancel: () => void;
}) {
  const titleId = useId();
  const bodyId = useId();
  const confirmRef = useRef<HTMLButtonElement>(null);

  useEffect(() => {
    if (!request) return;
    confirmRef.current?.focus();
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        event.preventDefault();
        onCancel();
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [request, onCancel]);

  if (!request) return null;
  const danger = request.tone === "danger";

  return (
    <div
      className="auto-confirm-backdrop"
      onClick={(event) => {
        if (event.target === event.currentTarget) onCancel();
      }}
    >
      <div
        className="auto-confirm-dialog"
        role="alertdialog"
        aria-modal="true"
        aria-labelledby={titleId}
        aria-describedby={bodyId}
      >
        <div className="auto-confirm-head">
          <span className={`auto-confirm-icon${danger ? " is-danger" : ""}`} aria-hidden="true">
            {danger ? <AlertTriangle size={18} /> : <ShieldAlert size={18} />}
          </span>
          <div className="auto-confirm-copy">
            <h3 id={titleId}>{request.title}</h3>
            <p id={bodyId}>{request.message}</p>
          </div>
        </div>
        <div className="auto-confirm-actions">
          <button type="button" className="auto-confirm-cancel" onClick={onCancel}>
            {request.cancelLabel}
          </button>
          <button
            ref={confirmRef}
            type="button"
            className={danger ? "auto-confirm-danger" : "auto-primary"}
            onClick={() => {
              const action = request.onConfirm;
              onCancel();
              action();
            }}
          >
            {request.confirmLabel}
          </button>
        </div>
      </div>
    </div>
  );
}
