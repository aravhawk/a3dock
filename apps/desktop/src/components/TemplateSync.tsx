import { Checkbox } from "./ui/checkbox";
import { NativeSelect } from "./ui/native-select";
import { useEffect, useState } from "react";
import { call, errorText } from "../api";
import { accountId, accountName, type Choice } from "../cloud";
import type { UiState } from "../types";
import { Spinner } from "./common";
import { SubHeader } from "./SubHeader";
import { Badge } from "./ui/badge";
import { Button, InlineButton } from "./ui/button";
import { Switch } from "./ui/switch";

export function TemplateSync({ state, onBack }: { state: UiState; onBack: () => void }) {
  const images = state.catalog.images.filter((i) => i.recipe);
  const [reference, choose] = useState(images.find((i) => i.reference === state.catalog.active)?.reference ?? images[0]?.reference);
  const image = images.find((i) => i.reference === reference);
  const [choices, setChoices] = useState<Choice[] | null>(null);
  const [selected, setSelected] = useState<string[]>([]);
  const [credentials, include] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [message, setMessage] = useState("");

  useEffect(() => {
    call("developer_targets", undefined).then(setChoices, (e) => setError(errorText(e)));
  }, []);

  const account = state.activeProfile && accountId(state.activeProfile);
  const source = choices?.find(({ target }) => target.account === account && target.reference === reference);
  const destinations = choices?.filter(({ target }) => !target.reference && target.account !== account) ?? [];
  const ready = destinations.filter(({ target }) =>
    state.accounts.some((a) => accountId(a.profile) === target.account && a.ready));
  const targets = ready.filter(({ target }) => selected.includes(target.account)).map((c) => c.target);
  const sync = async () => {
    if (busy || !source || !targets.length) return;
    setBusy(true);
    setError("");
    setMessage("");
    try {
      const count = await call("sync_template", { source: source.target, targets, credentials: credentials && !!source.enabled });
      setMessage(`Synced to ${count} ${count === 1 ? "account" : "accounts"}. Choose the template when creating a machine.`);
      setSelected([]);
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };
  return (
    <div className="view">
      <SubHeader title="Sync template" onBack={onBack} />
      <div className="view-body">
        <label className="field">
          <span className="section-title">Saved template</span>
          <NativeSelect disabled={busy} value={reference} onChange={(e) => {
            choose(e.target.value);
            include(false);
            setMessage("");
          }}>
            {images.map((i) => <option key={i.reference} value={i.reference}>{i.name}</option>)}
          </NativeSelect>
        </label>
        {image?.recipe && <div className="card line is-stacked">
          <div className="summary-line"><span className="line-title">Rebuild on launch</span><Badge size="sm" variant="info">Portable</Badge></div>
          <p className="hint">{image.recipe.tools ? "Claude Code, Codex, GitHub CLI and SSH" : "Base tools"}
            {image.recipe.packages.length > 0 && " · " + image.recipe.packages.join(", ")}</p>
          <p className="hint">Each account uses its own base image. Terminal edits, browser sessions and private keys stay on the original image.</p>
        </div>}
        <section className="section">
          <div className="summary-line">
            <h2 className="section-title">Destination accounts</h2>
            {ready.length > 0 && <InlineButton type="button" disabled={busy}
              onClick={() => setSelected(selected.length ? [] : ready.map((c) => c.target.account))}>
              {selected.length ? "Clear" : "Select all accounts"}
            </InlineButton>}
          </div>
          {!choices && !error ? <Spinner /> : !destinations.length ? <p className="hint">Connect another account in Settings.</p> :
            <div className="card group">
              {destinations.map(({ target }) => {
                const row = state.accounts.find((a) => accountId(a.profile) === target.account);
                return <label className="line is-toggle" key={target.account}>
                  <span className="line-main truncate">{row ? accountName(row.profile) : target.account}</span>
                  <Checkbox checked={selected.includes(target.account)} disabled={busy || !row?.ready}
                    onCheckedChange={() => setSelected((old) => old.includes(target.account)
                      ? old.filter((id) => id !== target.account) : [...old, target.account])} />
                </label>;
              })}
            </div>}
        </section>
        <label className="card line is-toggle">
          <span className="line-text">
            <span className="line-title">Include saved credentials</span>
            <span className="hint">{source?.enabled ? "Replaces the Keychain profile for these copies. Choose only trusted accounts."
              : "Use Sync credentials and keys to enroll this template first."}</span>
          </span>
          <Switch size="sm" disabled={busy || !source?.enabled} checked={credentials && !!source?.enabled} onCheckedChange={include} />
        </label>
      </div>
      <div className="view-foot">
        {error && <p className="hint is-error" role="alert">{error}</p>}
        {message && <p className="hint" role="status">{message}</p>}
        <Button disabled={busy || !source || !targets.length} onClick={() => void sync()}>
          {busy ? <><Spinner /> Syncing…</> : "Sync template"}
        </Button>
      </div>
    </div>
  );
}
