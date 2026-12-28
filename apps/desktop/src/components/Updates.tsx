import { Button } from "./ui/button";
import { useSyncExternalStore } from "react";
import { version } from "../../src-tauri/tauri.conf.json";
import { updates, type UpdateState } from "../updates";
import { Icon } from "./Icons";

export function UpdateIndicator({ onOpen }: { onOpen: () => void }) {
  const state = useSyncExternalStore(updates.subscribe, updates.snapshot, updates.snapshot);
  if (!("release" in state)) return null;
  return (
    <button className="card line nav-line link" onClick={onOpen}>
      <span className="line-main">Software update · v{state.release.version}</span>
      <Icon name="chevron" size={14} />
    </button>
  );
}

export function UpdateSettings() {
  const state = useSyncExternalStore(updates.subscribe, updates.snapshot, updates.snapshot);
  return <UpdateCard state={state} />;
}

export function UpdateCard({ state }: { state: UpdateState }) {
  const { phase } = state;
  const busy = phase === "downloading" || phase === "installing" || phase === "relaunching";
  return (
    <section className="section update-card" aria-label="Software update">
      <h2 className="section-title">Software update</h2>
      <div className="card line is-stacked">
        {"release" in state ? (
          <>
            <span className="line-title">Version {state.release.version}</span>
            {state.release.body?.trim() && <p className="hint update-notes">{state.release.body.trim()}</p>}
            {phase === "downloading" && (
              <progress aria-label="Download progress" max={100} value={state.percent} />
            )}
            {phase === "failed" && <p role="alert" className="hint is-error">
              Update failed. Check your connection and make sure the app is in Applications, then try again.
            </p>}
            {phase === "restart" && <p role="alert" className="hint">
              Update installed. Relaunch or quit and reopen the app to finish.
            </p>}
            <Button size="compact" disabled={busy} aria-busy={busy} onClick={() => updates.install()}>
              {phase === "downloading" ? (state.percent == null ? "Downloading…" : `Downloading ${state.percent}%`) :
                phase === "installing" ? "Installing…" : phase === "relaunching" ? "Relaunching…" :
                phase === "restart" ? "Relaunch" : "Install & Relaunch"}
            </Button>
          </>
        ) : (
          <>
            <div className="foot-row">
              <span className="line-main">Version {version}</span>
              <Button variant="outline" size="compact" disabled={phase === "checking"} onClick={() => updates.check()}>
                {phase === "checking" ? "Checking…" : "Check for updates"}
              </Button>
            </div>
            {phase === "current" && <span role="status" className="hint">You’re up to date.</span>}
            {phase === "unavailable" && <span role="status" className="hint">
              Couldn’t check for updates. You may be offline or no release has been published yet.
            </span>}
          </>
        )}
      </div>
    </section>
  );
}
