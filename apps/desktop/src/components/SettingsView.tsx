import { useState } from "react";
import type { McpClient, Settings, UiState } from "../types";
import { BILLING_URL, gb, money, shortDate } from "../machine";
import { AgentName, AgentNames } from "./AgentLogos";
import { Confirm, ExternalLink, Spinner } from "./common";
import { Icon } from "./Icons";
import { SubHeader } from "./SubHeader";

const CLIENTS: { id: McpClient; name: string }[] = [
  { id: "claudeCode", name: "Claude Code" },
  { id: "codex", name: "Codex" },
];

interface Props {
  state: UiState;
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

export function SettingsView({ state, onSave, onAddMcp, onBaseEnv, onDeleteTemplate, onSignOut, onQuit, onBack }: Props) {
  // optimistic while saving; the backend sends the new state before the save resolves
  const [saving, setSaving] = useState<Settings | null>(null);
  const s = saving ?? state.settings;
  const account = state.account;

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
        <section className="section">
          <h2 className="section-title">Agent37 account</h2>
          <div className="card group">
            {account ? (
              <>
                {account.workspace ? (
                  <div className="line">
                    <span className="line-main">Workspace</span>
                    <span className="muted truncate">{account.workspace}</span>
                  </div>
                ) : null}
                <div className="line">
                  <span className="line-main">Wallet balance</span>
                  <span className="value">{money(account.balance)}</span>
                </div>
                <div className="line">
                  <span className="line-main">Auto top-up</span>
                  <span className="muted">{account.autoTopUp ? "On" : "Off"}</span>
                </div>
              </>
            ) : (
              <div className="line">
                <span className="muted">Account not loaded yet</span>
              </div>
            )}
            <div className="line">
              <ExternalLink href={BILLING_URL}>Billing dashboard</ExternalLink>
            </div>
          </div>
        </section>

        <section className="section">
          <h2 className="section-title">Base env template</h2>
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
                  <span className="hint">Sign in once; new machines start signed in.</span>
                </span>
                {state.baseEnv ? null : (
                  <button className="btn btn-sm btn-outline" onClick={() => onBaseEnv(false)}>
                    Set up
                  </button>
                )}
              </div>
            )}
            {state.baseEnv ? (
              <div className="line">
                <span className="line-main muted">A base env is running</span>
                <button className="btn btn-sm btn-outline" onClick={() => onBaseEnv(state.baseEnv!.fromTemplate)}>
                  Open
                </button>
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
                  <button className="btn btn-sm btn-outline" disabled={busy !== null} onClick={() => onBaseEnv(true)}>
                    Edit
                  </button>
                )}
                <button
                  className="btn btn-sm btn-danger-outline"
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
                </button>
              </div>
            ) : null}
          </div>
        </section>

        <section className="section">
          <h2 className="section-title">App</h2>
          <div className="card group">
            <label className="line is-toggle">
              <span className="line-main">Start at login</span>
              <input
                type="checkbox"
                role="switch"
                className="switch"
                checked={s.startAtLogin}
                disabled={saving !== null}
                onChange={(e) => change({ startAtLogin: e.target.checked })}
              />
            </label>
            <div className="line is-stacked">
              <span className="line-text">
                <span className="line-title">
                  Let <AgentNames names={CLIENTS.map((c) => c.name)} /> control t337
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
                    <button
                      key={c.id}
                      className="btn btn-sm btn-outline"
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
                    </button>
                  );
                })}
              </div>
            </div>
          </div>
        </section>

        {confirm === "signOut" ? (
          <Confirm action="Sign out" danger onAction={() => run("signOut", onSignOut)} onCancel={() => setConfirm(null)}>
            t337 forgets your API key. Machines stay on Agent37 and keep billing your wallet.
          </Confirm>
        ) : (
          <div className="settings-end">
            <button className="btn btn-sm btn-danger-outline" disabled={busy !== null} onClick={() => setConfirm("signOut")}>
              {busy === "signOut" ? (
                <>
                  <Spinner /> Signing out…
                </>
              ) : (
                "Sign out of Agent37"
              )}
            </button>
            <button className="btn btn-sm btn-outline" onClick={onQuit}>
              Quit t337
            </button>
          </div>
        )}
      </div>
    </div>
  );
}
