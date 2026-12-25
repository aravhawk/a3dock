import { useState, type FormEvent } from "react";
import { call, errorText } from "../api";
import { OTHER_WORKSPACE, type Setup, type SetupAction } from "../types";
import { DASHBOARD_URL } from "../machine";
import { ExternalLink, Spinner } from "./common";

export function SetupView({
  setup,
  busy,
  onAction,
}: {
  setup: Setup;
  busy: boolean;
  onAction: (a: SetupAction) => void;
}) {
  if (setup === "apiKey") return <ApiKeyStep busy={busy} />;
  if (setup !== "installT3") {
    return (
      <div className="view">
        <div className="view-body center">
          <p className="busy">
            <Spinner /> Checking your setup…
          </p>
        </div>
      </div>
    );
  }
  return (
    <div className="view">
      <div className="view-body setup">
        <p className="setup-step">Step 2 of 2</p>
        <h1 className="title">Install T3 Code</h1>
        <p className="lede">Your agents' chats live there. t337 adds machines to it.</p>
        <button className="btn btn-primary btn-lg" disabled={busy} aria-busy={busy} onClick={() => onAction("installT3")}>
          {busy ? (
            <>
              <Spinner /> Installing…
            </>
          ) : (
            "Install T3 Code"
          )}
        </button>
        <button className="btn btn-link self-center" disabled={busy} onClick={() => onAction("recheck")}>
          Installed already? Check again
        </button>
      </div>
    </div>
  );
}

/** The one thing t337 needs from Agent37: a key. */
function ApiKeyStep({ busy }: { busy: boolean }) {
  const [key, setKey] = useState("");
  const [checking, setChecking] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const waiting = checking || busy;

  const otherWorkspace = !!error?.startsWith(OTHER_WORKSPACE);

  const send = (confirm: boolean) => {
    setChecking(true);
    setError(null);
    call("set_api_key", { key: key.trim(), confirm }).then(
      () => setChecking(false),
      (err) => {
        setChecking(false);
        setError(errorText(err));
      },
    );
  };

  const submit = (e: FormEvent) => {
    e.preventDefault();
    if (!key.trim() || waiting) return;
    send(false);
  };

  return (
    <form className="view" onSubmit={submit}>
      <div className="view-body setup">
        <p className="setup-step">Step 1 of 2</p>
        <h1 className="title">Connect Agent37</h1>
        <p className="lede">Machines run on Agent37 and bill to your own wallet there.</p>
        <p>
          <ExternalLink href={DASHBOARD_URL}>Get an API key</ExternalLink>
        </p>
        <div className="field">
          <label className="section-title" htmlFor="api-key">
            API key
          </label>
          <input
            id="api-key"
            className="input mono"
            type="password"
            autoFocus
            placeholder="sk_live_…"
            autoComplete="off"
            spellCheck={false}
            value={key}
            disabled={waiting}
            aria-invalid={!!error}
            aria-describedby="api-key-hint"
            onChange={(e) => {
              setKey(e.target.value);
              setError(null);
            }}
          />
          <span id="api-key-hint" className={`hint${error ? " is-error" : ""}`} role={error ? "alert" : undefined}>
            {error ?? "Kept in your system keychain."}
          </span>
        </div>
        <button type="submit" className="btn btn-primary btn-lg" disabled={!key.trim() || waiting} aria-busy={waiting}>
          {waiting ? (
            <>
              <Spinner /> Checking…
            </>
          ) : (
            "Continue"
          )}
        </button>
        {otherWorkspace && (
          <button type="button" className="btn btn-link self-center" disabled={waiting} onClick={() => send(true)}>
            Use this key anyway
          </button>
        )}
      </div>
    </form>
  );
}
