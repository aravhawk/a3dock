import { useState, type FormEvent } from "react";
import { call, errorText } from "../api";
import {
  accountId, accountName, defaultProfile, profileHelp, validateProfile,
  workspaceLabel, type Profile, type Provider, type ProviderId,
} from "../cloud";
import { OTHER_WORKSPACE, type UiState } from "../types";
import { ExternalLink, Spinner } from "./common";
import { Icon } from "./Icons";
import { Header, SubHeader } from "./SubHeader";

const sessionLimit: Record<ProviderId,string> = {
  agent37: "No cap", boat: "Trial 2 h", instabox: "Plan limit", daytona: "Workspace",
  e2b: "1–24 h", sprites: "No cap", blaxel: "Workspace", modal: "24 h",
  vercel: "45 m–24 h", ssh: "Host",
};

export function ProviderSummary({ provider: p }: { provider: Provider }) {
  const caps = p.capabilities;
  const auth = caps.oauthAuth ? "OAuth or API key" : caps.apiKeyAuth ? "API key" : "SSH config";
  const sleep = p.sleep === "Memory" ? "Memory preserved" : p.sleep === "Disk" ? "Disk only" : "No suspend";
  return (
    <div className="provider-summary" aria-live="polite">
      <div className="summary-line"><strong>{p.name}</strong><span>{auth}</span></div>
      <p>{sleep} · {p.wake} · {p.session}</p>
      <p>{p.idleCost}</p>
    </div>
  );
}

export function ProviderMatrix({ list, selected, onSelect }: {
  list: Provider[]; selected: ProviderId; onSelect: (id: ProviderId) => void;
}) {
  return (
    <fieldset className="provider-matrix" aria-label="Choose a provider">
      <div className="matrix-row matrix-labels" aria-hidden="true">
        <span>Provider</span><span>Sleep</span><span>Session</span>
      </div>
      {list.map((p) => (
        <label key={p.id} className={`matrix-row${p.id === selected ? " chosen" : ""}`} title={p.wake + " · " + p.idleCost}>
          <span><input type="radio" name="provider" value={p.id} checked={p.id === selected} onChange={() => onSelect(p.id)} />
            {p.id === "ssh" ? "SSH / Hetzner" : p.name}</span>
          <span>{p.sleep}</span>
          <span>{sessionLimit[p.id]}</span>
        </label>
      ))}
    </fieldset>
  );
}

export function ProviderPicker({ state, onBack, reconnect }: {
  state: UiState; onBack?: () => void; reconnect?: Profile;
}) {
  const [id, setId] = useState<ProviderId>(reconnect?.provider ?? state.activeProfile?.provider ?? "agent37");
  const [entering, setEntering] = useState(!!reconnect);
  const p = state.providers.find((provider) => provider.id === id)!;
  if (entering) return (
    <Credentials key={id} state={state} provider={p} reconnect={reconnect}
      onBack={reconnect && onBack ? onBack : () => setEntering(false)} onConnected={onBack} />
  );
  return (
    <>
      {onBack ? <SubHeader title="Add provider" onBack={onBack} /> : <Header />}
      <div className="view">
        <div className="view-body provider-body">
          <h1 className="title">Choose a provider</h1>
          <ProviderMatrix list={state.providers} selected={id} onSelect={setId} />
        </div>
        <div className="view-foot provider-foot">
          <ProviderSummary provider={p} />
          <button className="btn btn-primary btn-lg" onClick={() => setEntering(true)}>Connect {p.name}</button>
        </div>
      </div>
    </>
  );
}

function Credentials({ state, provider: p, reconnect, onBack, onConnected }: {
  state: UiState; provider: Provider; reconnect?: Profile; onBack: () => void; onConnected?: () => void;
}) {
  const [profile, setProfile] = useState(() => reconnect ?? defaultProfile(p.id, state.accounts));
  const [key, setKey] = useState("");
  const [tokenId, setTokenId] = useState("");
  const [oauth, setOauth] = useState(!!state.oauthClientId && !!p.capabilities.oauthAuth);
  const [client, setClient] = useState(state.oauthClientId ?? "");
  const [checking, setChecking] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const waiting = checking || state.setupBusy;
  const workspace = workspaceLabel(p.id);
  const ssh = p.id === "ssh";
  const duplicate = !reconnect && state.accounts.some((a) => accountId(a.profile) === accountId(profile));
  const problem = validateProfile(profile) ?? (duplicate ? "This account already exists. Choose another name or edit its connection in Settings." : null);
  const incomplete = ssh ? !profile.workspace : oauth ? !client.trim() : !key.trim() || (p.id === "modal" && !tokenId.trim());
  const change = (patch: Partial<Profile>) => {
    setProfile((old) => ({ ...old, ...patch }));
    setError(null);
  };
  const send = async (confirm: boolean) => {
    if (waiting || incomplete) return;
    if (problem) return setError(problem);
    setChecking(true);
    setError(null);
    try {
      const credential = p.id === "modal" ? tokenId.trim() + ":" + key.trim() : key.trim();
      await call("set_api_key", { key: oauth ? "" : credential, profile, confirm, oauthClient: oauth ? client.trim() : undefined });
      setKey("");
      onConnected?.();
    } catch (e) {
      setError(errorText(e));
    } finally {
      setChecking(false);
    }
  };
  const submit = (e: FormEvent) => { e.preventDefault(); void send(false); };
  return (
    <form className="view" onSubmit={submit}>
      <SubHeader title={`${reconnect ? "Edit" : "Connect"} ${p.name}`} onBack={waiting ? () => {} : onBack} />
      <div className="view-body connection">
        <label className="field">
          <span className="section-title">Account name</span>
          <input className="input" autoComplete="off" value={profile.account} disabled={waiting || !!reconnect}
            onChange={(e) => change({ account: e.target.value })} maxLength={64} />
        </label>
        {workspace && <label className="field">
          <span className="section-title">{workspace}</span>
          <input className="input mono" autoComplete="off" value={profile.workspace} disabled={waiting || !!reconnect}
            onChange={(e) => change({ workspace: e.target.value.trim() })} />
        </label>}
        {p.id === "e2b" && <label className="field">
          <span className="section-title">API endpoint</span>
          <input type="url" className="input mono" value={profile.endpoint} disabled={waiting || !!reconnect}
            placeholder="https://api.e2b.app" onChange={(e) => { change({ endpoint: e.target.value.trim() }); setKey(""); }} />
          {!reconnect && <span className="hint">Leave blank for E2B or use <button type="button" className="btn btn-link"
            disabled={waiting} onClick={() => { change({ endpoint: "https://api.machines.minitap.ai" }); setKey(""); }}>Minitap Machines</button>.</span>}
        </label>}
        {p.capabilities.oauthAuth && <label className="field">
          <span className="section-title">Sign-in method</span>
          <select className="input" value={oauth ? "oauth" : "key"} disabled={waiting}
            onChange={(e) => { setKey(""); setError(null); setOauth(e.target.value === "oauth"); }}>
            <option value="key">API key</option><option value="oauth">Sign in with InstaBox</option>
          </select>
        </label>}
        {oauth && !state.oauthClientId && <label className="field">
          <span className="section-title">OAuth client ID</span>
          <input className="input mono" placeholder="ibapp_…" value={client} disabled={waiting} onChange={(e) => setClient(e.target.value)} />
          <span className="hint">Use your registered desktop client ID. You can also connect with a workspace key.</span>
        </label>}
        {p.id === "modal" && <label className="field">
          <span className="section-title">Token ID</span>
          <input className="input mono" autoComplete="off" value={tokenId} disabled={waiting} onChange={(e) => setTokenId(e.target.value)} />
        </label>}
        {!oauth && !ssh && <div className="field">
          <div className="summary-line">
            <label className="section-title" htmlFor="provider-key">{p.id === "modal" ? "Token secret" : "API key"}</label>
            <ExternalLink href={p.keyUrl}>Get a key</ExternalLink>
          </div>
          <input id="provider-key" className="input mono" type="password" autoFocus autoComplete="off" spellCheck={false}
            value={key} disabled={waiting} placeholder="Paste your key" aria-invalid={!!error}
            onChange={(e) => { setKey(e.target.value); setError(null); }} />
        </div>}
        <div className="line-text">
          {oauth ? <p className="hint">Approve machine and template access in your browser.</p> :
            profileHelp[p.id] && <p className="hint">{profileHelp[p.id]}</p>}
          {!ssh && <p className="hint">Stored in your system keychain.</p>}
        </div>
        <div className="card provider-facts">
          <span>{p.transport}</span>
          <span>{p.capabilities.templateBuilder || p.capabilities.baseEnv ? "Custom templates" : "Existing host"} · {p.capabilities.diskResize ? "Disk resize" : "Fixed disk"}</span>
          <span>{p.capabilities.billingAndCost ? "Usage tracking" : "Optional hourly estimate"}</span>
        </div>
      </div>
      <div className="view-foot">
        {error && <p className="hint is-error" role="alert">{error}</p>}
        {error?.startsWith(OTHER_WORKSPACE) && <button type="button" className="btn btn-link" disabled={waiting} onClick={() => void send(true)}>
          Use this key anyway
        </button>}
        <button type="submit" className="btn btn-primary btn-lg" disabled={incomplete || waiting}>
          {waiting ? <><Spinner /> {oauth ? "Waiting for approval…" : "Checking connection…"}</> :
            oauth ? "Sign in with InstaBox" : ssh ? "Check SSH connection" : "Verify and connect"}
        </button>
      </div>
    </form>
  );
}

export function AccountSwitch({ state, onAdd, onError }: { state: UiState; onAdd: () => void; onError: (s: string) => void }) {
  const active = state.activeProfile;
  if (!active) return null;
  return (
    <div className="account-switch">
      <span className="truncate">{accountName(active)}</span>
      <Icon name="chevron" size={13} />
      <select value={accountId(active)} aria-label="Provider account" onChange={(e) => {
        const id = e.target.value;
        if (id === "+") return onAdd();
        call("select_account", { id }).catch((e) => onError(errorText(e)));
      }}>
        {state.accounts.map((a) => <option key={accountId(a.profile)} value={accountId(a.profile)}>
          {accountName(a.profile)} · {a.awake} awake{a.warnings ? " · Check billing" : ""}
        </option>)}
        <option value="+">Add provider…</option>
      </select>
    </div>
  );
}
