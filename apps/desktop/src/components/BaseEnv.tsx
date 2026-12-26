import { useState } from "react";
import type { BaseEnvStep, BaseEnvStepId, BaseEnvView as BaseEnv } from "../types";
import { hourly } from "../machine";
import { Confirm, DeviceCode, ExternalLink, Spinner } from "./common";
import { Icon } from "./Icons";
import { SubHeader } from "./SubHeader";

const STATES: Record<BaseEnv["state"], { label: string; tone: string }> = {
  creating: { label: "Setting up", tone: "waking" },
  ready: { label: "Running", tone: "idle" },
  saving: { label: "Saving", tone: "waking" },
  failed: { label: "Failed", tone: "missing" },
};

function BaseEnvPill({ state }: { state: BaseEnv["state"] }) {
  return (
    <span className={`pill status-${STATES[state].tone}`}>
      <i className="dot" aria-hidden />
      {STATES[state].label}
    </span>
  );
}

/** On the list while there is no template yet. */
export function SetupBaseEnvCard({ onSetUp, onDismiss }: { onSetUp: () => void; onDismiss: () => void }) {
  return (
    <section className="card promo" aria-label="Set up your base env">
      <div className="promo-head">
        <h2>Set up your base env</h2>
        <button className="btn btn-icon btn-xs btn-ghost" onClick={onDismiss} aria-label="Dismiss">
          <Icon name="close" size={14} />
        </button>
      </div>
      <p className="hint">Sign in to GitHub, Claude and Codex once; every new machine starts signed in.</p>
      <button className="btn btn-sm btn-primary self-start" onClick={onSetUp}>
        Set up
      </button>
    </section>
  );
}

/** On the list while the base env exists: it costs money until saved or discarded. */
export function BaseEnvCard({ baseEnv, onOpen }: { baseEnv: BaseEnv; onOpen: () => void }) {
  return (
    <button className="card base-card" onClick={onOpen}>
      <span className="base-card-icon">
        <Icon name="layers" />
      </span>
      <span className="line-text">
        <span className="base-card-title">
          Base env
          <BaseEnvPill state={baseEnv.state} />
        </span>
        <span className="hint">
          {hourly(baseEnv.hourly)} until you {baseEnv.fromTemplate ? "save or discard it" : "save it as your template"}
        </span>
      </span>
      <span className="base-card-go">
        <Icon name="chevron" size={14} />
      </span>
    </button>
  );
}

interface Props {
  /** null: asked for, not in the state yet */
  baseEnv: BaseEnv | null;
  /** the step, save or discard a command is running for */
  pending: BaseEnvStepId | "save" | "discard" | null;
  onStep: (step: BaseEnvStepId) => void;
  onCancelLogin: () => void;
  onTerminal: () => void;
  onSave: () => void;
  onDiscard: () => void;
  onBack: () => void;
}

export function BaseEnvView({ baseEnv, pending, onStep, onCancelLogin, onTerminal, onSave, onDiscard, onBack }: Props) {
  const [confirm, setConfirm] = useState<"save" | "discard" | null>(null);

  if (!baseEnv) {
    return (
      <div className="view">
        <SubHeader title="Base env" onBack={onBack} />
        <div className="view-body center">
          <p className="busy">
            <Spinner /> Starting your base env…
          </p>
        </div>
      </div>
    );
  }

  const { state, steps, login } = baseEnv;
  const ready = state === "ready";
  const saving = state === "saving" || pending === "save";
  const discarding = pending === "discard";
  const open = steps.filter((s) => s.done !== true);
  const githubMissing = steps.some((s) => s.id === "github" && s.done === false);
  // one thing runs there at a time
  const running = login?.step ?? (pending === "save" || pending === "discard" ? null : pending);

  return (
    <div className="view">
      <SubHeader title="Base env" onBack={onBack}>
        <BaseEnvPill state={state} />
      </SubHeader>
      <div className="view-body">
        <p className="lede">
          {baseEnv.fromTemplate ? "Change your template here." : "Set this up once."} New machines start from what you save.
          It doesn't sleep and costs {hourly(baseEnv.hourly)} until you save or discard it.
        </p>

        {ready && !baseEnv.detail ? null : (
          <div className={`card status-card${state === "failed" ? " is-danger" : ""}`} role="status">
            {state === "failed" ? <Icon name="alert" size={15} /> : ready ? null : <Spinner />}
            <span>{baseEnv.detail || (saving ? "Saving your template…" : "Starting…")}</span>
          </div>
        )}

        {state === "failed" ? null : (
          <section className="section">
            <h2 className="section-title">
              Checklist
              <span className="count">
                {steps.length - open.length}/{steps.length}
              </span>
            </h2>
            <ul className="card group">
              {steps.map((s) => (
                <Step
                  key={s.id}
                  step={s}
                  login={login?.step === s.id ? login : null}
                  running={running === s.id}
                  disabled={!ready || running !== null || saving || discarding}
                  needsGithub={s.id === "ssh" && githubMissing}
                  onRun={() => onStep(s.id)}
                  onCancel={onCancelLogin}
                />
              ))}
            </ul>
          </section>
        )}

        {state === "failed" || state === "creating" ? null : (
          <div className="terminal-row">
            <button className="btn btn-sm btn-outline" disabled={!baseEnv.id || saving || discarding} onClick={onTerminal}>
              <Icon name="terminal" size={14} />
              Open terminal
            </button>
            <span className="hint">For anything else: tools, dotfiles.</span>
          </div>
        )}
      </div>

      <div className="view-foot">
        {confirm === "discard" ? (
          <Confirm
            action="Discard"
            danger
            onAction={() => {
              setConfirm(null);
              onDiscard();
            }}
            onCancel={() => setConfirm(null)}
          >
            Discard the base env? Nothing on it is saved{baseEnv.fromTemplate ? "; your template stays as it is" : ""}.
          </Confirm>
        ) : confirm === "save" ? (
          <Confirm
            action="Save anyway"
            cancel="Keep setting up"
            onAction={() => {
              setConfirm(null);
              onSave();
            }}
            onCancel={() => setConfirm(null)}
          >
            Not done yet: {open.map((s) => s.label).join(", ")}. New machines will start without{" "}
            {open.length === 1 ? "it" : "them"}.
          </Confirm>
        ) : (
          <div className="foot-row">
            <button
              className="btn btn-lg btn-danger-outline"
              disabled={saving || discarding}
              onClick={() => setConfirm("discard")}
            >
              {discarding ? (
                <>
                  <Spinner /> Discarding…
                </>
              ) : (
                "Discard"
              )}
            </button>
            {state === "failed" ? null : (
              <button
                className="btn btn-lg btn-primary grow"
                disabled={!ready || saving || discarding || running !== null}
                aria-busy={saving}
                onClick={() => (open.length ? setConfirm("save") : onSave())}
              >
                {saving ? (
                  <>
                    <Spinner /> Saving…
                  </>
                ) : (
                  "Save as template"
                )}
              </button>
            )}
          </div>
        )}
      </div>
    </div>
  );
}

const PHASES = {
  starting: "Opening sign-in…",
  browser: "Approve in your browser",
  finishing: "Finishing…",
} as const;

function Step({
  step: s,
  login,
  running,
  disabled,
  needsGithub,
  onRun,
  onCancel,
}: {
  step: BaseEnvStep;
  login: BaseEnv["login"];
  running: boolean;
  disabled: boolean;
  needsGithub: boolean;
  onRun: () => void;
  onCancel: () => void;
}) {
  const action = s.id === "ssh" ? "Add key" : "Sign in";
  const status = s.done === null ? "checking" : s.done ? "done" : "todo";
  const detail = s.detail ?? (status === "checking" ? "Checking…" : needsGithub ? "Sign in to GitHub first" : status === "done" ? "Done" : "Not done");
  return (
    <li className={`line step is-${status}`}>
      <span className="step-mark" role="img" aria-label={status === "todo" ? "Not done" : status === "done" ? "Done" : "Checking"}>
        {status === "done" ? <Icon name="check" size={12} /> : status === "checking" ? <Spinner /> : null}
      </span>
      <span className="line-text">
        <span className="line-title">{s.label}</span>
        <span className="hint step-detail" title={detail}>
          {detail}
        </span>
      </span>
      {status === "done" || login ? null : (
        <button className="btn btn-sm btn-outline" disabled={disabled || status === "checking" || needsGithub} onClick={onRun}>
          {running ? (
            <>
              <Spinner /> Working…
            </>
          ) : (
            action
          )}
        </button>
      )}
      {login ? (
        <div className="login-panel" role="status">
          <div className="login-phase">
            <Spinner />
            <span>{login.code && login.phase === "browser" ? "Enter this code in your browser" : PHASES[login.phase]}</span>
            {login.phase === "finishing" ? null : (
              <button className="btn btn-link" onClick={onCancel}>
                Cancel
              </button>
            )}
          </div>
          {login.code ? <DeviceCode code={login.code} /> : null}
          {login.url ? <ExternalLink href={login.url}>{login.url.replace(/^https:\/\//, "").split("?")[0]}</ExternalLink> : null}
        </div>
      ) : null}
    </li>
  );
}
