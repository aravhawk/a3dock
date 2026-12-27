import { useEffect, useRef, useState, type FormEvent } from "react";
import { call, errorText } from "../api";
import { providerFor, type Choice, type Developer, type ProviderId } from "../cloud";
import { Spinner } from "./common";
import { SubHeader } from "./SubHeader";

const fields = [
  ["claudeKey", "Claude Code", "Anthropic API key"],
  ["codexKey", "Codex", "OpenAI API key"],
  ["githubToken", "GitHub CLI and Git", "GitHub token"],
  ["publicKey", "SSH access", "OpenSSH public key (.pub)"],
] as const;

const empty: Developer = {
  claudeKey: "", codexKey: "", githubToken: "", gitName: "", gitEmail: "", publicKey: "", signCommits: false,
};

/** Accept a single OpenSSH public key. Discard its optional identifying comment. */
export async function readPublicKey(file: File): Promise<string> {
  if (!file.name.endsWith(".pub") || file.size > 16_384) throw new Error("Choose an OpenSSH .pub file.");
  const text = (await file.text()).trim();
  const key = /^(ssh-ed25519|ssh-rsa|ecdsa-sha2-nistp(?:256|384|521))[ \t]+([A-Za-z0-9+/]+=*)(?:[ \t]+[^\r\n]*)?$/.exec(text);
  if (!key) throw new Error("Choose a file containing one public SSH key.");
  return key[1] + " " + key[2];
}

export function DeveloperView({ onBack }: { onBack: () => void }) {
  const picker = useRef<HTMLInputElement>(null);
  const [choices, setChoices] = useState<Choice[] | null>(null);
  const [selected, setSelected] = useState<number[]>([]);
  const [include, setInclude] = useState<string[]>([]);
  const [config, set] = useState(empty);
  const [error, setError] = useState("");
  const [message, setMessage] = useState("");
  const [busy, setBusy] = useState(false);
  useEffect(() => {
    call("developer_targets", undefined).then(setChoices, (e) => setError(errorText(e)));
  }, []);
  const toggle = (id: string) => {
    setInclude((old) => old.includes(id) ? old.filter((s) => s !== id) : [...old, id]);
    setMessage("");
  };
  const change = (values: Partial<Developer>) => { set((old) => ({ ...old, ...values })); setError(""); };
  const importGit = async () => {
    try {
      const [gitName, gitEmail] = await call("git_identity", undefined);
      change({ gitName, gitEmail });
      if (!gitName || !gitEmail) setError("Enter the missing Git name or email.");
    } catch (e) {
      setError(errorText(e));
    }
  };
  const incomplete = fields.some(([key]) => include.includes(key) && !config[key].trim()) ||
    (include.includes("git") && (!config.gitName.trim() || !config.gitEmail.trim()));
  const eligible = !incomplete && (include.length > 0 || config.signCommits) && selected.length > 0;
  const save = async (remove: boolean) => {
    if (!choices || busy || !selected.length || (!eligible && !remove)) return;
    setBusy(true);
    setError("");
    setMessage("");
    const settings = { ...empty, signCommits: config.signCommits };
    for (const [key] of fields) if (include.includes(key)) settings[key] = config[key].trim();
    if (include.includes("git")) Object.assign(settings, { gitName: config.gitName.trim(), gitEmail: config.gitEmail.trim() });
    try {
      const count = await call("sync_developer", { targets: selected.map((i) => choices[i].target), settings: remove ? null : settings });
      set(empty);
      setInclude([]);
      setSelected([]);
      setChoices(await call("developer_targets", undefined));
      setMessage(`${remove ? "Disabled sync for" : "Updated"} ${count} ${count === 1 ? "destination" : "destinations"}.${remove ? "" : " Applies to new machines."}`);
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };
  const submit = (e: FormEvent) => { e.preventDefault(); void save(false); };
  return (
    <form className="view" onSubmit={submit}>
      <SubHeader title="Sync credentials and keys" onBack={onBack} />
      <div className="view-body">
        <p className="hint">Choose what to provision on new machines. Your system keychain keeps a separate profile for each destination. Existing machines and tools stay as they are.</p>
        <fieldset disabled={busy} className="card group sync-fields">
          {fields.map(([key, title, label]) => <div className="line is-stacked" key={key}>
            <label className="summary-line">
              <span>{title}</span>
              <input type="checkbox" checked={include.includes(key)} onChange={() => { change({ [key]: "" }); toggle(key); }} />
            </label>
            {include.includes(key) && <input className="input mono" type={key === "publicKey" ? "text" : "password"}
              autoComplete="off" spellCheck={false} placeholder={label} aria-label={label}
              value={config[key]} onChange={(e) => change({ [key]: e.target.value })} />}
            {key === "publicKey" && include.includes(key) && <>
              <input ref={picker} type="file" hidden accept=".pub" aria-label="SSH public key file" onChange={async (event) => {
                const file = event.target.files?.[0];
                event.target.value = "";
                if (!file) return;
                try {
                  change({ publicKey: await readPublicKey(file) });
                } catch (e) {
                  change({ publicKey: "" });
                  setError(errorText(e));
                }
              }} />
              <button type="button" className="btn btn-link self-start" onClick={() => picker.current?.click()}>Choose a .pub file…</button>
              <span className="hint">Adds the public key to authorized_keys. SSH access also requires a provider SSH endpoint.</span>
            </>}
          </div>)}
          <div className="line is-stacked">
            <label className="summary-line">Git identity
              <input type="checkbox" checked={include.includes("git")} onChange={() => toggle("git")} />
            </label>
            {include.includes("git") && <>
              <button type="button" className="btn btn-link self-start" onClick={() => void importGit()}>Use my local Git identity</button>
              <input className="input" aria-label="Git name" placeholder="Name" value={config.gitName} onChange={(e) => change({ gitName: e.target.value })} />
              <input className="input" aria-label="Git email" placeholder="Email" value={config.gitEmail} onChange={(e) => change({ gitEmail: e.target.value })} />
            </>}
          </div>
          <label className="line is-toggle"><span className="line-text">Sign Git commits
            <span className="hint">Generate a new Ed25519 key on each VM.</span></span>
            <input type="checkbox" checked={config.signCommits} onChange={(e) => change({ signCommits: e.target.checked })} />
          </label>
        </fieldset>
        <section className="section">
          <div className="summary-line">
            <h2 className="section-title">Destinations</h2>
            {choices && <button type="button" className="btn btn-link" disabled={busy}
              onClick={() => setSelected(selected.length === choices.length ? [] : choices.map((_, i) => i))}>
              {selected.length === choices.length ? "Clear" : "Select all"}
            </button>}
          </div>
          {choices ? <div className="card group">
            {choices.map(({ target, name, enabled }, index) => {
              const [provider, account] = target.account.split("/");
              return <label className="line is-toggle" key={target.account + "/" + target.reference}>
                <span className="line-text">
                  <span className="line-title truncate">{providerFor(provider as ProviderId).name} · {account}</span>
                  <span className="hint truncate">{name}{enabled && " · Sync on"}</span>
                </span>
                <input type="checkbox" disabled={busy} checked={selected.includes(index)}
                  onChange={() => setSelected((s) => s.includes(index) ? s.filter((i) => i !== index) : [...s, index])} />
              </label>;
            })}
          </div> : !error && <Spinner />}
          <span className="hint">Only choose images you trust. Sync replaces previous settings for selected destinations.</span>
          {choices && selected.some((i) => choices[i]?.enabled) && <button type="button" className="btn btn-sm btn-danger-outline"
            disabled={busy} onClick={() => void save(true)}>Disable sync for selection</button>}
        </section>
      </div>
      <div className="view-foot">
        {error && <p className="hint is-error" role="alert">{error}</p>}
        {message && <p className="hint" role="status">{message}</p>}
        <button disabled={busy || !eligible} className="btn btn-lg btn-primary" type="submit">
          {busy ? <><Spinner /> Updating…</> : "Sync credentials & keys across providers"}
        </button>
      </div>
    </form>
  );
}
