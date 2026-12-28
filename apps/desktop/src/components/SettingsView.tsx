import { Button } from "./ui/button";
import { Switch } from "./ui/switch";
import { accountId, accountName, currentProvider } from "../cloud";
import { call, errorText } from "../api";
import { useState } from "react";
import type { McpClient, Settings, UiState } from "../types";
import { gb, money, shortDate } from "../machine";
import { AgentName, AgentNames } from "./AgentLogos";
import { Confirm, ExternalLink, Spinner } from "./common";
import { Icon } from "./Icons";
import { supportsUpdates } from "../updates";
import { UpdateSettings } from "./Updates";
import { SubHeader } from "./SubHeader";

const CLIENTS: { id: McpClient; name: string }[] = [
  { id: "claudeCode", name: "Claude Code" },
  { id: "codex", name: "Codex" },
];

interface Props {
  state: UiState;
  onShow: (view: "providers" | "connection" | "templates" | "spending" | "developer") => void;
  /** rejects once the caller showed the error */
  onSave: (s: Settings) => Promise<void>;
  /** never rejects; errors are shown by the caller */
  onAddMcp: (client: McpClient) => Promise<void>;
  /** opens the base env view, creating the VM unless one exists */
  onBaseEnv: (edit: boolean) => void;
  onDeleteTemplate: () => Promise<void>;
  onSignOut: () => Promise<void>;
  onQuit: () => void;
  onBack: () => void;
}

export function SettingsView({ state, onShow, onSave, onAddMcp, onBaseEnv, onDeleteTemplate, onSignOut, onQuit, onBack }: Props) {
  // optimistic while saving; the backend sends the new state before the save resolves
  const [saving, setSaving] = useState<Settings | null>(null);
  const s = saving ?? state.settings;
  const account = state.account;
  const provider = currentProvider(state);
  const [connectionError, setConnectionError] = useState("");

  const [adding, setAdding] = useState<McpClient | null>(null);
  const add = (client: McpClient) => {
    setAdding(client);
    onAddMcp(client).finally(() => setAdding(null));
  };
  const missing = CLIENTS.filter((c) => state.mcp[c.id] === null).map((c) => c.name);

  const [confirm, setConfirm] = useState<"template" | "signOut" | null>(null);
  const [busy, setBusy] = useState<"template" | "signOut" | null>(null);
  const run = (what: "template" | "signOut", job: () => Promise<void>) => {
    setConfirm(null);
    setBusy(what);
    job().finally(() => setBusy(null));
  };

  const change = (p: Partial<Settings>) => {
    const next = { ...s, ...p };
    setSaving(next);
    // either way the props now hold the latest confirmed settings
    const done = () => setSaving(null);
    onSave(next).then(done, done);
  };

  const template = state.template;

  return (
    <div className="view">
      <SubHeader title="Settings" onBack={onBack} />
      <div className="view-body">
        {supportsUpdates && <UpdateSettings />}
        <section className="section">
          <h2 className="section-title">Provider accounts</h2>
          <div className="card group">
            {state.accounts.map((a) => {
              const id = accountId(a.profile);
              const active = state.activeProfile && id === accountId(state.activeProfile);
              return <button key={id} className="line nav-line" aria-pressed={!!active} onClick={() => {
                if (active) onShow("connection");
                else call("select_account", { id }).catch((e) => setConnectionError(errorText(e)));
              }}>
                <span className="line-text">
                  <span className="line-title truncate">{accountName(a.profile)}</span>
                  <span className={a.warnings ? "billing-alert" : "hint"}>{!a.ready ? "Reconnect" : a.warnings ? "Check billing" :
                    a.machines + (a.machines === 1 ? " machine" : " machines") + " · " + a.awake + " awake"}</span>
                </span>
                {active ? <span className="link">Edit</span> : <span className="muted">Switch</span>}
              </button>;
            })}
            <button className="line nav-line link" onClick={() => onShow("providers")}><Icon name="plus" size={14} /> Add provider</button>
          </div>
          {connectionError && <p role="alert" className="hint is-error">{connectionError}</p>}
        </section>

        <div className="card group">
          <button className="line nav-line" onClick={() => onShow("spending")}>
            <span className="line-main">Sleep and spending</span>
            <span className="muted">{s.monthlyLimit ? money(s.monthlyLimit) + "/mo" : null}</span><Icon name="chevron" size={14} />
          </button>
          <button className="line nav-line" onClick={() => onShow("templates")}>
            <span className="line-main">Templates</span>
            <span className="muted">{state.catalog.draft ? "Finish setup" : state.catalog.images.length || "Set up"}</span><Icon name="chevron" size={14} />
          </button>
          <button className="line nav-line" onClick={() => onShow("developer")}>
            <span className="line-main">Sync credentials and keys</span><Icon name="chevron" size={14} />
          </button>
        </div>

        <section className="section">
          <h2 className="section-title">{provider.name} account</h2>
          <div className="card group">
            <div className="line">
              <span className="line-main">Monthly budget left</span>
              <span className="value">{s.monthlyLimit == null ? "No cap" : state.costs.current
                ? money(Math.max(0, s.monthlyLimit - state.costs.month)) : "Pending"}</span>
            </div>
            {account && <>
              <div className="line"><span className="line-main">Wallet balance</span><span className="value">{money(account.balance)}</span></div>
              {account.autoTopUp != null && <div className="line"><span className="line-main">Auto top-up</span><span className="muted">{account.autoTopUp ? "On" : "Off"}</span></div>}
            </>}
            <div className="line">
              <span className="hint">{provider.idleCost}</span>
              {provider.keyUrl && <ExternalLink href={provider.billingUrl ?? provider.keyUrl}>Dashboard</ExternalLink>}
            </div>
          </div>
        </section>

        {(template || state.baseEnv) && <section className="section">
          <h2 className="section-title">Earlier template</h2>
          <div className="card group">
            {template ? (
              <div className="line is-stacked">
                <span className="line-text">
                  <span className="line-title">Saved {shortDate(template.savedAt)}</span>
                  <span className="hint">
                    {gb(template.sizeGb)} GB · {money(template.monthly)} a month to store
                  </span>
                </span>
              </div>
            ) : (
              <div className="line">
                <span className="line-text">
                  <span className="line-title">None yet</span>
                  <span className="hint">Sign in once for all new machines.</span>
                </span>
              </div>
            )}
            {state.baseEnv ? (
              <div className="line">
                <span className="line-main muted">A base env is running</span>
                <Button variant="outline" size="compact" onClick={() => onBaseEnv(state.baseEnv!.fromTemplate)}>
                  Open
                </Button>
              </div>
            ) : null}
            {template && confirm === "template" ? (
              <div className="line is-stacked">
                <Confirm
                  action="Delete template"
                  danger
                  onAction={() => run("template", onDeleteTemplate)}
                  onCancel={() => setConfirm(null)}
                >
                  New machines will start fresh. Machines already made from it keep running.
                </Confirm>
              </div>
            ) : template ? (
              <div className="line">
                {state.baseEnv ? null : (
                  <Button variant="outline" size="compact" disabled={busy !== null} onClick={() => onBaseEnv(true)}>
                    Edit
                  </Button>
                )}
                <Button
                  variant="destructive-outline" size="compact"
                  disabled={busy !== null}
                  onClick={() => setConfirm("template")}
                >
                  {busy === "template" ? (
                    <>
                      <Spinner /> Deleting…
                    </>
                  ) : (
                    "Delete"
                  )}
                </Button>
              </div>
            ) : null}
          </div>
        </section>}

        <section className="section">
          <h2 className="section-title">App</h2>
          <div className="card group">
            <label className="line is-toggle">
              <span className="line-main">Start at login</span>
              <Switch size="sm"
                checked={s.startAtLogin}
                disabled={saving !== null}
                onCheckedChange={(checked) => change({ startAtLogin: checked })}
              />
            </label>
            <div className="line is-stacked">
              <span className="line-text">
                <span className="line-title">
                  Let <AgentNames names={CLIENTS.map((c) => c.name)} /> control {state.appName}
                </span>
                <span className="hint">
                  {missing.length ? (
                    <>
                      <AgentNames names={missing} /> {missing.length === 1 ? "isn't" : "aren't"} installed on this computer.
                    </>
                  ) : (
                    "Their agents can then create, wake and send work to machines."
                  )}
                </span>
              </span>
              <div className="two">
                {CLIENTS.map((c) => {
                  const added = state.mcp[c.id];
                  return added ? (
                    <span key={c.id} className="added">
                      <Icon name="check" size={13} />
                      <span>
                        Added to <AgentName name={c.name} />
                      </span>
                    </span>
                  ) : (
                    <Button
                      key={c.id}
                      variant="outline" size="compact"
                      disabled={added === null || adding !== null}
                      aria-busy={adding === c.id}
                      onClick={() => add(c.id)}
                    >
                      {adding === c.id ? (
                        <>
                          <Spinner /> Adding…
                        </>
                      ) : (
                        <span>
                          Add to <AgentName name={c.name} />
                        </span>
                      )}
                    </Button>
                  );
                })}
              </div>
            </div>
          </div>
        </section>

        {confirm === "signOut" ? (
          <Confirm action="Disconnect" danger onAction={() => run("signOut", onSignOut)} onCancel={() => setConfirm(null)}>
            Disconnecting removes the saved credentials for this account. Its machines can keep running and billing without sleep monitoring.
          </Confirm>
        ) : (
          <div className="settings-end">
            <Button variant="destructive-outline" size="compact" disabled={busy !== null} onClick={() => setConfirm("signOut")}>
              {busy === "signOut" ? (
                <>
                  <Spinner /> Signing out…
                </>
              ) : (
                "Disconnect account"
              )}
            </Button>
            <Button variant="outline" size="compact" onClick={onQuit}>
              Quit {state.appName}
            </Button>
          </div>
        )}
      </div>
    </div>
  );
}
