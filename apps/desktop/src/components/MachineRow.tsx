import { Button, InlineButton } from "./ui/button";
import { Badge } from "./ui/badge";
import type { Provider } from "../cloud";
import { money } from "../machine";
import { useEffect, useLayoutEffect, useRef, useState } from "react";
import type { MachineView, Size } from "../types";
import {
  ACTIONS,
  canCancelLogin,
  loginStep,
  menuActions,
  needsProject,
  primaryAction,
  signInTo,
  type Action,
  type LoginAction,
  type MenuItem,
} from "../machine";
import { AgentName } from "./AgentLogos";
import { DeleteErrorNote, DeviceCode, Spinner, StatusDot, useArmed, useDetail } from "./common";
import { Icon } from "./Icons";

interface Props {
  provider: Provider;
  machine: MachineView;
  sizes: Size[];
  /** label of the command currently running for this machine */
  pending: string | null;
  /** why the last delete was refused (work still running) */
  deleteError: string | null;
  onAction: (a: Action) => void;
  onLogin: (l: LoginAction) => void;
  onCancelLogin: () => void;
  onDismissDeleteError: () => void;
  /** open this machine's details (`pickProject`: with the project picker open); omitted while it can't have any */
  onOpen?: (pickProject?: boolean) => void;
}

export function MachineRow({
  machine: m,
  provider,
  sizes,
  pending,
  deleteError,
  onAction,
  onLogin,
  onCancelLogin,
  onDismissDeleteError,
  onOpen,
}: Props) {
  const primary = primaryAction(m);
  const detail = useDetail(m);
  const extra = menuActions(m, sizes);
  // no agent is signed in there: those A3Dock can sign in
  const toSignIn = m.needsSignIn ? m.agents.filter((a) => a.canSignIn) : [];
  const [armed, arm] = useArmed(); // two-step confirm for the primary "Remove"
  // "Add a project…" picks from T3 Code's projects in the details view
  const menuAction = (a: MenuItem) => ("kind" in a ? onOpen?.(true) : onAction(a));

  const runPrimary = () => {
    if (!primary) return;
    if (primary.cmd === "delete_machine") arm(() => onAction(primary));
    else onAction(primary);
  };

  return (
    <li
      className={`card row state-${m.state}${onOpen ? " is-openable" : ""}`}
      onClick={(e) => {
        // anywhere on the row except its own controls (buttons, menu)
        if (onOpen && !(e.target as Element).closest("button:not(.row-name), a, [role=menu], .code")) onOpen();
      }}
    >
      <div className="row-main">
        <StatusDot state={m.state} />
        <div className="row-text">
          <div className="row-title">
            {onOpen ? (
              <button className="row-name" aria-label={`Details for ${m.name}`}>
                {m.name}
              </button>
            ) : (
              <span className="row-name">{m.name}</span>
            )}
            <Badge size="sm" variant="outline" className="provider-badge">{provider.name}</Badge>
            {m.monthCost != null && <span className="row-cost" title="This month">
              {provider.capabilities.estimatedCost || !provider.capabilities.billingAndCost ? "≈" : ""}{money(m.monthCost)}
            </span>}
          </div>
          <div className="row-detail" title={detail}>
            {detail}
          </div>
        </div>
        <div className="row-actions">
          {pending ? (
            <span className="busy">
              <Spinner /> {pending}
            </span>
          ) : primary ? (
            <Button
              size="compact" variant={armed ? "destructive" : primary.solid ? "default" : "outline"}
              onClick={runPrimary}
            >
              {armed ? "Confirm" : primary.label}
            </Button>
          ) : null}
          {m.id && !pending ? <RowMenu machine={m} actions={extra} onAction={menuAction} /> : null}
        </div>
      </div>
      {(m.sleepWarning || m.budgetWarning) && <p className="note is-block is-danger" role="alert">{m.sleepWarning || m.budgetWarning}</p>}
      {deleteError ? (
        <DeleteErrorNote
          error={deleteError}
          busy={!!pending}
          onDeleteAnyway={() => onAction(ACTIONS.deleteAnyway)}
          onKeep={onDismissDeleteError}
        />
      ) : null}
      {m.wakeError ? (
        <div className="note is-danger is-block" role="alert">
          <span className="note-text">Couldn't wake: {m.wakeError}</span>
          <div className="note-actions">
            <Button variant="outline" size="xs" disabled={!!pending} onClick={() => onAction(ACTIONS.retry)}>
              {ACTIONS.retry.label}
            </Button>
          </div>
        </div>
      ) : null}
      {m.login ? (
        <>
          <div className="note">
            <Spinner />
            <span className="note-text">
              <AgentName name={m.login.name} /> sign-in · {loginStep(m.login)}
            </span>
            {canCancelLogin(m.login) ? (
              <InlineButton onClick={onCancelLogin}>
                Cancel
              </InlineButton>
            ) : null}
          </div>
          {m.login.code ? <DeviceCode code={m.login.code} /> : null}
        </>
      ) : m.id && m.state !== "missing" && toSignIn.length ? (
        <div className="note">
          <span className="note-text">
            {toSignIn.length === 1 ? (
              <>
                <AgentName name={toSignIn[0].name} /> needs a sign-in
              </>
            ) : (
              "No agent is signed in"
            )}
          </span>
          {toSignIn.map((agent) => (
            <InlineButton key={agent.instanceId} disabled={!!pending} onClick={() => onLogin(signInTo(agent))}>
              {toSignIn.length > 1 ? <AgentName name={agent.name} /> : "Sign in"}
            </InlineButton>
          ))}
        </div>
      ) : null}
      {needsProject(m) && onOpen ? (
        <div className="note">
          <span className="note-text">No projects yet</span>
          <InlineButton onClick={() => onOpen(true)}>
            Add one
          </InlineButton>
        </div>
      ) : null}
      {m.projects
        .filter((p) => p.status)
        .map((p) => (
          <div key={p.id} className="note">
            <Spinner />
            <span className="note-text" title={`${p.title} · ${p.status}`}>
              {p.title} · {p.status}
            </span>
          </div>
        ))}
    </li>
  );
}

const MENU_GAP = 4; // between button and menu
const MENU_MARGIN = 8; // menu ↔ window edge

function RowMenu({ machine, actions, onAction }: { machine: MachineView; actions: MenuItem[]; onAction: (a: MenuItem) => void }) {
  const [open, setOpen] = useState(false);
  const [confirm, setConfirm] = useState(false);
  // anchored to the button's edge, opening toward the side with more room; scrolls if neither fits
  const [pos, setPos] = useState<{ up: boolean; edge: number; right: number; maxHeight: number } | null>(null);
  const button = useRef<HTMLButtonElement>(null);
  const menu = useRef<HTMLDivElement>(null);

  useLayoutEffect(() => {
    if (!open || !button.current || !menu.current) return;
    const r = button.current.getBoundingClientRect();
    const below = window.innerHeight - r.bottom - MENU_GAP - MENU_MARGIN;
    const above = r.top - MENU_GAP - MENU_MARGIN;
    const up = menu.current.offsetHeight > below && above > below;
    setPos({
      up,
      edge: up ? window.innerHeight - r.top + MENU_GAP : r.bottom + MENU_GAP,
      right: window.innerWidth - r.right,
      maxHeight: up ? above : below,
    });
  }, [open]);

  useEffect(() => {
    if (!open) return;
    const close = (e: Event) => {
      if (e instanceof KeyboardEvent && e.key !== "Escape") return;
      if (e.type !== "resize" && e.type !== "keydown" && (menu.current?.contains(e.target as Node) || button.current?.contains(e.target as Node))) return;
      setOpen(false);
      setConfirm(false);
      if (e instanceof KeyboardEvent) button.current?.focus();
    };
    // the menu is fixed-position: scrolling the list or resizing would leave it detached
    document.addEventListener("pointerdown", close);
    document.addEventListener("keydown", close);
    document.addEventListener("scroll", close, true);
    window.addEventListener("resize", close);
    return () => {
      document.removeEventListener("pointerdown", close);
      document.removeEventListener("keydown", close);
      document.removeEventListener("scroll", close, true);
      window.removeEventListener("resize", close);
    };
  }, [open]);

  useEffect(() => {
    if (open && pos) menu.current?.querySelector("button")?.focus({ preventScroll: true });
  }, [open, pos]);

  const choose = (a: MenuItem) => {
    setOpen(false);
    setConfirm(false);
    onAction(a);
  };

  return (
    <>
      <Button
        ref={button}
        size="icon-sm" variant="ghost-muted" data-pressed={open || undefined}
        aria-label={`More for ${machine.name}`}
        aria-haspopup="menu"
        aria-expanded={open}
        onClick={() => setOpen((o) => !o)}
      >
        <Icon name="more" />
      </Button>
      {open ? (
        <div
          ref={menu}
          role="menu"
          className={`menu${pos?.up ? " is-up" : ""}`}
          style={
            pos
              ? { [pos.up ? "bottom" : "top"]: pos.edge, right: pos.right, maxHeight: pos.maxHeight }
              : { visibility: "hidden" }
          }
        >
          {actions.map((a) => (
            <button key={a.label} role="menuitem" className="menu-item" onClick={() => choose(a)}>
              {a.label}
            </button>
          ))}
          <div className="menu-sep" />
          <button
            role="menuitem"
            className={`menu-item danger${confirm ? " is-armed" : ""}`}
            onClick={() => (confirm ? choose(ACTIONS.del) : setConfirm(true))}
          >
            {machine.detachOnly ? (confirm ? "Confirm detach" : "Detach host…") : confirm ? "Click again to delete forever" : "Delete machine…"}
          </button>
        </div>
      ) : null}
    </>
  );
}
