import { Button } from "./ui/button";
import { createContext, useContext, useEffect, useReducer, useState, type ReactNode } from "react";
import { call, errorText } from "../api";
import { STATE_LABELS, timeLeft } from "../machine";
import type { MachineState, MachineView } from "../types";
import { Icon } from "./Icons";

export type ShowToast = (text: string, tone?: "error" | "info") => void;

export const ToastContext = createContext<ShowToast>(() => {});

export function Spinner() {
  return (
    <svg className="spinner" viewBox="0 0 24 24" aria-hidden>
      <circle cx="12" cy="12" r="9" />
      <path d="M12 3a9 9 0 0 1 9 9" />
    </svg>
  );
}

/** A machine's state as a dot; `label` adds the word beside it (a pill). */
export function StatusDot({ state, label }: { state: MachineState; label?: boolean }) {
  return label ? (
    <span className={`pill status-${state}`}>
      <i className="dot" aria-hidden />
      {STATE_LABELS[state]}
    </span>
  ) : (
    <span className={`status status-${state}`} title={STATE_LABELS[state]}>
      <i className="dot" role="img" aria-label={STATE_LABELS[state]} />
    </span>
  );
}

/**
 * Whole seconds left until `endsAt` (unix ms). Re-renders only when `timeLeft` would change:
 * every second in the last minute, otherwise on the minute.
 */
export function useSecsLeft(endsAt: number | null): number {
  const [tick, bump] = useReducer((n: number) => n + 1, 0);
  const ms = endsAt === null ? 0 : endsAt - Date.now();
  useEffect(() => {
    if (ms <= 0) return;
    const unit = ms <= 60_000 ? 1000 : 60_000;
    const t = setTimeout(bump, ms % unit || unit);
    return () => clearTimeout(t);
  }, [endsAt, tick]); // `ms` is read fresh each render
  return Math.max(0, Math.ceil(ms / 1000));
}

/** The machine's detail line, ticking while it counts down. */
export function useDetail(m: MachineView): string {
  const secs = useSecsLeft(m.countdown?.endsAt ?? null);
  return m.countdown ? m.countdown.template.replace("{left}", timeLeft(secs)) : m.detail;
}

/** Escape closes an open disclosure first: capture phase, so the view's own Escape ("back") sees it handled. */
export function useEscape(active: boolean, onEscape: () => void) {
  useEffect(() => {
    if (!active) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== "Escape") return;
      e.preventDefault();
      onEscape();
    };
    window.addEventListener("keydown", onKey, true);
    return () => window.removeEventListener("keydown", onKey, true);
  }, [active, onEscape]);
}

/** Two-step confirm: first click arms for 3s, second click runs. */
export function useArmed(): [boolean, (run: () => void) => void] {
  const [armed, setArmed] = useState(false);
  useEffect(() => {
    if (!armed) return;
    const t = setTimeout(() => setArmed(false), 3000);
    return () => clearTimeout(t);
  }, [armed]);
  return [
    armed,
    (run) => {
      if (!armed) return setArmed(true);
      setArmed(false);
      run();
    },
  ];
}

/** An inline "are you sure", saying what happens. The webview has no `confirm()` dialog. */
export function Confirm({
  children,
  action,
  cancel = "Cancel",
  danger,
  onAction,
  onCancel,
}: {
  children: ReactNode;
  action: string;
  cancel?: string;
  danger?: boolean;
  onAction: () => void;
  onCancel: () => void;
}) {
  useEscape(true, onCancel);
  return (
    <div className="confirm" role="alertdialog" aria-label={action}>
      <p>{children}</p>
      <div className="confirm-actions">
        <Button type="button" variant="outline" size="compact" onClick={onCancel} autoFocus>
          {cancel}
        </Button>
        <Button type="button" size="compact" variant={danger ? "destructive" : "default"} onClick={onAction}>
          {action}
        </Button>
      </div>
    </div>
  );
}

/** Why the last delete was refused, with "Delete anyway" / "Keep". */
export function DeleteErrorNote({
  error,
  busy,
  onDeleteAnyway,
  onKeep,
}: {
  error: string;
  busy: boolean;
  onDeleteAnyway: () => void;
  onKeep: () => void;
}) {
  return (
    <div className="note is-danger is-block" role="alert">
      <span className="note-text">{error}</span>
      <div className="note-actions">
        <Button variant="destructive-outline" size="xs" disabled={busy} onClick={onDeleteAnyway}>
          Delete anyway
        </Button>
        <Button variant="ghost-muted" size="xs" onClick={onKeep}>
          Keep
        </Button>
      </div>
    </div>
  );
}

/** A link out: the backend opens it in the default browser. */
export function ExternalLink({ href, children }: { href: string; children: ReactNode }) {
  const toast = useContext(ToastContext);
  return (
    <a
      className="link"
      href={href}
      title={href}
      onClick={(e) => {
        e.preventDefault();
        call("open_url", { url: href }).catch((err) => toast(errorText(err)));
      }}
    >
      {children}
      <Icon name="open" size={12} />
    </a>
  );
}

/** A sign-in's device code, to type into its page. */
export function DeviceCode({ code }: { code: string }) {
  const toast = useContext(ToastContext);
  const [copied, setCopied] = useState(false);
  useEffect(() => {
    if (!copied) return;
    const t = setTimeout(() => setCopied(false), 2000);
    return () => clearTimeout(t);
  }, [copied]);
  const copy = () =>
    navigator.clipboard.writeText(code).then(
      () => setCopied(true),
      () => toast("Couldn't copy. Select the code and copy it."),
    );
  return (
    <div className="code">
      <code className="code-value selectable">{code}</code>
      <Button type="button" variant="outline" size="compact" onClick={copy}>
        <Icon name={copied ? "check" : "copy"} size={13} />
        {copied ? "Copied" : "Copy"}
      </Button>
    </div>
  );
}
