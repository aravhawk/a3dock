import { Checkbox } from "./ui/checkbox";
import { NativeSelect } from "./ui/native-select";
import { Button, InlineButton } from "./ui/button";
import { Input } from "./ui/input";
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

function accountLabel(id: string) {
  const [provider, account] = id.split("/");
  return `${providerFor(provider as ProviderId).name} · ${account}`;
}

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
  const [sourceIndex, setSource] = useState(-1);
  const [selected, setSelected] = useState<number[]>([]);
  const [include, setInclude] = useState<string[]>([]);
  const [config, set] = useState(empty);
  const [error, setError] = useState("");
  const [message, setMessage] = useState("");
  const [busy, setBusy] = useState(false);
  useEffect(() => {
    call("developer_targets", { includeMachines: true }).then(setChoices, (e) => setError(errorText(e)));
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
  const source = choices?.[sourceIndex];
  const saved = choices?.flatMap((c, i) => c.enabled && !c.target.machine ? [i] : []) ?? [];
  const profiles = choices?.flatMap((c, i) => !c.target.machine && sourceIndex !== i ? [i] : []) ?? [];
  const hasMachine = selected.some((i) => !!choices?.[i]?.target.machine);
  const eligible = (!!source || (!incomplete && (include.length > 0 || config.signCommits))) && selected.length > 0;
  const save = async (remove: boolean) => {
    if (!choices || busy || !selected.length || (!eligible && !remove)) return;
    setBusy(true);
    setError("");
    setMessage("");
    const settings = { ...empty, signCommits: config.signCommits };
    for (const [key] of fields) if (include.includes(key)) settings[key] = config[key].trim();
    if (include.includes("git")) Object.assign(settings, { gitName: config.gitName.trim(), gitEmail: config.gitEmail.trim() });
    try {
      const count = await call("sync_developer", {
        targets: selected.map((i) => choices[i].target),
        settings: remove || source ? null : settings,
        source: remove ? undefined : source?.target,
      });
      set(empty);
      setInclude([]);
      setSelected([]);
      setSource(-1);
      setChoices(await call("developer_targets", { includeMachines: true }));
      setMessage(`${remove ? "Disabled sync for" : "Updated"} ${count} ${count === 1 ? "destination" : "destinations"}.${remove || hasMachine ? "" : " Applies to new machines."}`);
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
        <p className="hint">Save a separate Keychain profile for each image or apply it to selected machines. Private SSH keys and browser sign-ins stay in place.</p>
        {!!saved.length && choices && <label className="field">
          <span className="section-title">Source</span>
          <NativeSelect disabled={busy} value={sourceIndex} onChange={(e) => {
            setSource(Number(e.target.value));
            setSelected([]);
            setError("");
            setMessage("");
            set(empty);
            setInclude([]);
          }}>
            <option value="-1">Enter new settings</option>
            {saved.map((index) => <option value={index} key={index}>
              {accountLabel(choices[index].target.account)} · {choices[index].name}
            </option>)}
          </NativeSelect>
        </label>}
        {!source && <fieldset disabled={busy} className="card group sync-fields">
          {fields.map(([key, title, label]) => <div className="line is-stacked" key={key}>
            <label className="summary-line">
              <span>{title}</span>
              <Checkbox checked={include.includes(key)} onCheckedChange={() => { change({ [key]: "" }); toggle(key); }} />
            </label>
            {include.includes(key) && <Input nativeInput size="compact" font="mono" type={key === "publicKey" ? "text" : "password"}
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
              <InlineButton type="button" className="self-start" onClick={() => picker.current?.click()}>Choose a .pub file…</InlineButton>
              <span className="hint">Adds the public key to authorized_keys. SSH access also requires a provider SSH endpoint.</span>
            </>}
          </div>)}
          <div className="line is-stacked">
            <label className="summary-line">Git identity
              <Checkbox checked={include.includes("git")} onCheckedChange={() => toggle("git")} />
            </label>
            {include.includes("git") && <>
              <InlineButton type="button" className="self-start" onClick={() => void importGit()}>Use my local Git identity</InlineButton>
              <Input nativeInput size="compact" aria-label="Git name" placeholder="Name" value={config.gitName} onChange={(e) => change({ gitName: e.target.value })} />
              <Input nativeInput size="compact" aria-label="Git email" placeholder="Email" value={config.gitEmail} onChange={(e) => change({ gitEmail: e.target.value })} />
            </>}
          </div>
          <label className="line is-toggle"><span className="line-text">Sign Git commits
            <span className="hint">Generate a new Ed25519 key on each VM.</span></span>
            <Checkbox checked={config.signCommits} onCheckedChange={(signCommits) => change({ signCommits })} />
          </label>
        </fieldset>}
        <section className="section">
          <div className="summary-line">
            <h2 className="section-title">Destinations</h2>
            {choices && <InlineButton type="button" disabled={busy}
              onClick={() => setSelected(selected.length ? [] : profiles)}>
              {selected.length ? "Clear" : "Select all images"}
            </InlineButton>}
          </div>
          {choices ? <div className="card group">
            {choices.map(({ target, name, enabled }, index) => {
              if (index === sourceIndex) return null;
              return <label className="line is-toggle" key={JSON.stringify([target.account, target.reference, target.machine])}>
                <span className="line-text">
                  <span className="line-title truncate">{accountLabel(target.account)}</span>
                  <span className="hint truncate">{name}{enabled && " · Sync on"}</span>
                </span>
                <Checkbox disabled={busy} checked={selected.includes(index)}
                  onCheckedChange={() => setSelected((s) => s.includes(index) ? s.filter((i) => i !== index) : [...s, index])} />
              </label>;
            })}
          </div> : !error && <Spinner />}
          <span className="hint">Only choose images you trust. Sync replaces previous settings for selected destinations.</span>
          {hasMachine && <p className="hint billing-alert" role="status">
            Selected machines wake and may incur charges. Applying keys restarts T3. Busy machines are skipped.
          </p>}
          {choices && !hasMachine && selected.some((i) => choices[i]?.enabled) && <Button type="button" variant="destructive-outline" size="compact"
            disabled={busy} onClick={() => void save(true)}>Disable sync for selection</Button>}
        </section>
      </div>
      <div className="view-foot">
        {error && <p className="hint is-error" role="alert">{error}</p>}
        {message && <p className="hint" role="status">{message}</p>}
        <Button disabled={busy || !eligible} type="submit">
          {busy ? <><Spinner /> Updating…</> : "Sync selected destinations"}
        </Button>
      </div>
    </form>
  );
}
