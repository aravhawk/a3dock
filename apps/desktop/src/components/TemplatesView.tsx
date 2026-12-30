import { NativeSelect } from "./ui/native-select";
import { Button } from "./ui/button";
import { Input } from "./ui/input";
import { Switch } from "./ui/switch";
import { Step } from "./BaseEnv";
import { TemplateSync } from "./TemplateSync";
import { useEffect, useState } from "react";
import { useAccountCall, errorText } from "../api";
import { currentProvider, type TemplateAction } from "../cloud";
import { shortDate } from "../machine";
import type { UiState } from "../types";
import { Confirm, ExternalLink, Spinner } from "./common";
import { Icon } from "./Icons";
import { SubHeader } from "./SubHeader";

export function TemplatesView({ state, onBack, onSync }: { state: UiState; onBack: () => void; onSync: () => void }) {
  const call = useAccountCall();
  const provider = currentProvider(state);
  const { images, active, draft } = state.catalog;
  const [name, setName] = useState("");
  const [selection, setSource] = useState(active);
  const [tools, setTools] = useState(true);
  const [portable, setPortable] = useState(!provider.capabilities.templateBuilder);
  const choices = images.filter((image) => !portable || image.recipe);
  const source = choices.some((image) => image.reference === selection) ? selection : "";
  const [packages, setPackages] = useState("");
  const [sync, setSync] = useState(false);
  const [forget, setForget] = useState("");
  const [discard, setDiscard] = useState(false);
  const [action, setAction] = useState<TemplateAction["action"] | null>(null);
  const [error, setError] = useState("");
  const busy = !!action || state.templateBusy;
  const { steps, login } = state.checklist;
  const github = steps.some((step) => step.id === "github" && step.done);
  const refresh = !!draft?.prepared && !draft.cleanup && !draft.paused && !steps.length;

  useEffect(() => {
    if (refresh && !state.templateBusy) {
      call("template_action", { request: { action: "refresh" } }).catch((e) => setError(errorText(e)));
    }
  }, [call, draft?.id, refresh]);

  if (sync) return <TemplateSync state={state} onBack={() => setSync(false)} />;
  const run = async (request: TemplateAction) => {
    setAction(request.action);
    setError("");
    setDiscard(false);
    try {
      await call("template_action", { request });
      if (request.action === "save" || request.action === "discard" || request.action === "saveRecipe") {
        setName("");
        setPackages("");
        setSource("");
      }
      if (request.action === "forget") { setForget(""); if (source === request.reference) setSource(""); }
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
                {draft.cleanup ? <Button disabled={busy} size="compact" onClick={() => void run({ action: "discard" })}>Finish cleanup</Button> :
                  <><p className="hint">Use the terminal to install tools and sign in. Close its tab before saving the template.</p>
                    <div className="foot-row">
                      <Button disabled={busy} variant="outline" size="compact" className="grow" onClick={() => void run({ action: "open" })}>
                        {draft.paused ? "Wake and open terminal" : draft.prepared ? "Open terminal" : "Continue setup"}
                      </Button>
                      {draft.id && !draft.paused &&
                        <Button disabled={busy} variant="outline" size="compact" onClick={() => void run({ action: "pause" })}>Pause</Button>}
                    </div>
                  </>}
              </div>
              {!draft.cleanup && (discard ? <div className="line is-stacked">
                <Confirm action="Discard draft" danger onCancel={() => setDiscard(false)} onAction={() => void run({ action: "discard" })}>
                  Delete this setup VM and lose its unsaved changes?
                </Confirm></div> : <div className="line">
                  <Button variant="destructive-outline" size="compact" disabled={busy} onClick={() => setDiscard(true)}>Discard draft…</Button>
                </div>)}
            </div>
            {!draft.cleanup && draft.prepared && <section className="section">
              <div className="summary-line">
                <h2 className="section-title">Sign in once</h2>
                <Button size="xs" variant="ghost" disabled={busy} onClick={() => void run({ action: draft.paused ? "resume" : "refresh" })}>
                  {draft.paused ? "Resume setup" : "Refresh"}
                </Button>
              </div>
              {!draft.paused && steps.length > 0 && <ul className="card group">
                {steps.map((step) => <Step key={step.id} step={step} login={login?.step === step.id ? login : null}
                  running={action === "signIn" && !login && step.id === "ssh"} disabled={busy}
                  needsGithub={step.id === "ssh" && !github} onRun={() => void run({ action: "signIn", step: step.id })}
                  onCancel={() => void run({ action: "cancelLogin" })} />)}
              </ul>}
            </section>}
            <p className="hint">Saved templates include the VM’s files and sign-ins. Keep them private. {provider.idleCost}</p>
          </section>
        ) : (
          <section className="section">
            <h2 className="section-title">New template</h2>
            <Input nativeInput size="compact" aria-label="Template name" placeholder="Template name" value={name} maxLength={64} onChange={(e) => setName(e.target.value)} />
            {provider.capabilities.templateBuilder && <label className="card line is-toggle">
              <span className="line-text">
                <span className="line-title">Portable template</span>
                <span className="hint">Save tools and packages without starting a machine.</span>
              </span>
              <Switch size="sm" checked={portable} onCheckedChange={(checked) => {
                setPortable(checked);
                if (checked && !images.find((i) => i.reference === source)?.recipe) setSource("");
              }} />
            </label>}
            {!!choices.length && <NativeSelect aria-label="Start from" value={source} onChange={(e) => setSource(e.target.value)}>
              <option value="">Start fresh</option>
              {choices.map((i) => <option key={i.reference} value={i.reference}>Start from {i.name}</option>)}
            </NativeSelect>}
            <label className="card line is-toggle">
              <span className="line-text"><span className="line-title">Install developer tools</span><span className="hint">Claude Code, Codex, GitHub CLI and SSH</span></span>
              <Switch size="sm" checked={tools} onCheckedChange={(checked) => setTools(checked)} />
            </label>
            <label className="field">
              <span className="line-title">Additional packages</span>
              <Input nativeInput size="compact" font="mono" placeholder="jq ripgrep tmux" value={packages}
                autoComplete="off" spellCheck={false} onChange={(e) => setPackages(e.target.value)} />
              <span className="hint">Optional package names for apt or dnf. Synced templates install these on launch.</span>
            </label>
            {portable ? <p className="hint">On launch, install the declared tools on this account’s base image. Use credential sync for sign-ins. Terminal edits and private keys stay on the original image.</p> : <>
            <p className="hint">Creates a billable setup machine. Use the sign-in checklist or terminal, then save it as a private template.</p>
            {provider.id === "instabox" && <p className="hint">InstaBox requires a workspace VM for snapshots. Only sign in if you trust everyone with workspace access.</p>}
            <p className="hint">{provider.id === "sprites" ? "Saved checkpoints retain their source Sprite and its storage charges." : provider.idleCost}</p>
            </>}
          </section>
        )}
        {!!images.length && <section className="section">
          <h2 className="section-title">Default for new machines</h2>
          <div className="card group">
            {[{ reference: "", name: "Provider default", savedAt: 0, portable: false }, ...images].map((item) => (
              <button key={item.reference} className="line nav-line" disabled={busy} aria-pressed={active === item.reference}
                onClick={() => void run({ action: "select", reference: item.reference })}>
                <span className="line-text"><span className="line-title truncate">{item.name}</span>
                  {!!item.savedAt && <span className="hint truncate" title={item.reference}>{shortDate(item.savedAt * 1000)} · {item.portable ? "Portable template" : item.reference}</span>}
                </span>
                {active === item.reference && <Icon name="check" size={16} />}
              </button>
            ))}
          </div>
          {images.some((i) => i.recipe) && <Button variant="outline" size="compact" disabled={busy} onClick={() => setSync(true)}>
            Sync template across accounts
          </Button>}
          {active && images.some((i) => i.reference === active && !i.source) && (forget === active ? (
            <Confirm action="Remove from list" danger onCancel={() => setForget("")} onAction={() => void run({ action: "forget", reference: active })}>
              Forget this template locally? Stored images and their charges remain with the provider.
            </Confirm>
          ) : <Button size="xs" variant="ghost-destructive" disabled={busy} onClick={() => setForget(active)}>Forget selected template…</Button>)}
          <p className="hint">Manage stored images and charges {provider.keyUrl ?
            <>in <ExternalLink href={provider.keyUrl}>{provider.name}</ExternalLink></> : "on your host"}.</p>
        </section>}
        <Button variant="outline" size="compact" onClick={onSync}>Sync credentials and keys</Button>
      </div>
      <div className="view-foot">
        {error && <span className="hint is-error" role="alert">{error}</span>}
        {busy ? <p className="busy"><Spinner /> {action === "save" || action === "saveRecipe" ? "Saving template…" : "Updating setup VM…"}</p> :
          draft ? !draft.cleanup && <Button disabled={!draft.prepared} onClick={() => void run({ action: "save" })}>Save template</Button> :
            <Button disabled={!name.trim()} onClick={() => void run({ action: portable ? "saveRecipe" : "start", name, source, tools, packages: packages.split(/[\s,]+/).filter(Boolean) })}>{portable ? "Save portable template" : "Create template"}</Button>}
      </div>
    </div>
  );
}
