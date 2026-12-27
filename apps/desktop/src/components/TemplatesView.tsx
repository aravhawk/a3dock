import { useState } from "react";
import { call, errorText } from "../api";
import { currentProvider, type TemplateAction } from "../cloud";
import { shortDate } from "../machine";
import type { UiState } from "../types";
import { Confirm, ExternalLink, Spinner } from "./common";
import { Icon } from "./Icons";
import { SubHeader } from "./SubHeader";

export function TemplatesView({ state, onBack, onSync }: { state: UiState; onBack: () => void; onSync: () => void }) {
  const provider = currentProvider(state);
  const { images, active, draft } = state.catalog;
  const [name, setName] = useState("");
  const [source, setSource] = useState(active);
  const [tools, setTools] = useState(true);
  const [discard, setDiscard] = useState(false);
  const [action, setAction] = useState<TemplateAction["action"] | null>(null);
  const [error, setError] = useState("");
  const busy = !!action || state.templateBusy;
  const run = async (request: TemplateAction) => {
    setAction(request.action);
    setError("");
    setDiscard(false);
    try {
      await call("template_action", { request });
      if (request.action === "save" || request.action === "discard") setName("");
    } catch (e) {
      setError(errorText(e));
    } finally {
      setAction(null);
    }
  };
  return (
    <div className="view">
      <SubHeader title={provider.name + " templates"} onBack={onBack} />
      <div className="view-body">
        {draft ? (
          <section className="section">
            <div className="summary-line"><h2 className="line-title truncate">{draft.name}</h2>
              {draft.id && <span className="hint selectable truncate">{draft.id}</span>}</div>
            <div className="card group">
              <div className="line is-stacked">
                <p className={draft.paused ? "line-title" : "billing-alert"} role="status">
                  {draft.cleanup ? "Cleanup pending. Check billing." : draft.warning ? "Sleep unconfirmed. Check billing." :
                    draft.paused ? "Setup VM paused" : "This setup VM may still be billing."}
                </p>
                {draft.cleanup ? <button disabled={busy} className="btn btn-primary" onClick={() => void run({ action: "discard" })}>Finish cleanup</button> :
                  <><p className="hint">Use the terminal to install tools and sign in. Close its tab before saving the template.</p>
                    <div className="foot-row">
                      <button disabled={busy} className="btn btn-outline grow" onClick={() => void run({ action: "open" })}>
                        {draft.paused ? "Wake and open terminal" : draft.prepared ? "Open terminal" : "Continue setup"}
                      </button>
                      {provider.capabilities.autoSleep && draft.id && !draft.paused &&
                        <button disabled={busy} className="btn btn-outline" onClick={() => void run({ action: "pause" })}>Pause</button>}
                    </div>
                  </>}
              </div>
              {!draft.cleanup && (discard ? <div className="line is-stacked">
                <Confirm action="Discard draft" danger onCancel={() => setDiscard(false)} onAction={() => void run({ action: "discard" })}>
                  Delete this setup VM and lose its unsaved changes?
                </Confirm></div> : <div className="line">
                  <button className="btn btn-sm btn-danger-outline" disabled={busy} onClick={() => setDiscard(true)}>Discard draft…</button>
                </div>)}
            </div>
            <p className="hint">Saved templates include the VM’s files and sign-ins. Keep them private. {provider.idleCost}</p>
          </section>
        ) : (
          <section className="section">
            <h2 className="section-title">New template</h2>
            <input aria-label="Template name" className="input" placeholder="Template name" value={name} maxLength={64} onChange={(e) => setName(e.target.value)} />
            {!!images.length && <select className="input" aria-label="Start from" value={source} onChange={(e) => setSource(e.target.value)}>
              <option value="">Start fresh</option>
              {images.map((i) => <option key={i.reference} value={i.reference}>Start from {i.name}</option>)}
            </select>}
            <label className="card line is-toggle">
              <span className="line-text"><span className="line-title">Install developer tools</span><span className="hint">Claude Code, Codex, GitHub CLI and SSH</span></span>
              <input type="checkbox" role="switch" className="switch" checked={tools} onChange={(e) => setTools(e.target.checked)} />
            </label>
            <p className="hint">Opens a billable setup VM. Sign in once and customize it in the terminal. Save the template to reuse it.</p>
            {provider.id === "instabox" && <p className="hint">InstaBox requires a workspace VM for snapshots. Only sign in if you trust everyone with workspace access.</p>}
            <p className="hint">{provider.id === "sprites" ? "Saved checkpoints retain their source Sprite and its storage charges." : provider.idleCost}</p>
          </section>
        )}
        {!!images.length && <section className="section">
          <h2 className="section-title">Default for new machines</h2>
          <div className="card group">
            {[{ reference: "", name: "Provider default", savedAt: 0 }, ...images].map((item) => (
              <button key={item.reference} className="line nav-line" disabled={busy} aria-pressed={active === item.reference}
                onClick={() => void run({ action: "select", reference: item.reference })}>
                <span className="line-text"><span className="line-title truncate">{item.name}</span>
                  {!!item.savedAt && <span className="hint truncate" title={item.reference}>{shortDate(item.savedAt * 1000)} · {item.reference}</span>}
                </span>
                {active === item.reference && <Icon name="check" size={16} />}
              </button>
            ))}
          </div>
          <p className="hint">Manage stored images and charges in <ExternalLink href={provider.keyUrl}>{provider.name}</ExternalLink>.</p>
        </section>}
        <button className="btn btn-outline" onClick={onSync}>Sync credentials and keys</button>
      </div>
      <div className="view-foot">
        {error && <span className="hint is-error" role="alert">{error}</span>}
        {busy ? <p className="busy"><Spinner /> {action === "save" ? "Saving template…" : "Updating setup VM…"}</p> :
          draft ? !draft.cleanup && <button disabled={!draft.prepared} className="btn btn-lg btn-primary" onClick={() => void run({ action: "save" })}>Save template</button> :
            <button disabled={!name.trim()} className="btn btn-lg btn-primary" onClick={() => void run({ action: "start", name, source, tools })}>Create and open terminal</button>}
      </div>
    </div>
  );
}
