import { Button } from "./ui/button";
import { Input } from "./ui/input";
import { Switch } from "./ui/switch";
import { useState, type FormEvent } from "react";
import { useAccountCall, errorText } from "../api";
import { costSource, currentProvider } from "../cloud";
import { money } from "../machine";
import type { Settings, UiState } from "../types";
import { Spinner } from "./common";
import { SubHeader } from "./SubHeader";

function Amount({ label, amount, onChange, rate }: {
  label: string; amount?: number | null; onChange: (amount: number | null) => void; rate?: boolean;
}) {
  return (
    <label className="line">
      <span className="line-main">{label}</span>
      <span className="amount">$<Input nativeInput size="compact" type="number" inputMode="decimal" placeholder={rate ? "Rate" : "No cap"}
        min={rate ? 0.000001 : 0.01} max={1000000} step={rate ? "any" : "0.01"} defaultValue={amount ?? ""}
        onChange={(e) => onChange(e.target.value ? Number(e.target.value) : null)} /></span>
    </label>
  );
}

export function SpendingView({ state, onBack }: { state: UiState; onBack: () => void }) {
  const call = useAccountCall();
  const p = currentProvider(state);
  const caps = p.capabilities;
  const [settings, set] = useState(state.settings);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const change = (patch: Partial<Settings>) => { set((s) => ({ ...s, ...patch })); setError(""); };
  const setLimit = (id: string, amount: number | null) => {
    const machineLimits = { ...settings.machineLimits };
    if (amount === null) delete machineLimits[id];
    else machineLimits[id] = amount;
    change({ machineLimits });
  };
  const submit = async (event: FormEvent) => {
    event.preventDefault();
    setBusy(true);
    try {
      await call("update_settings", { settings });
      onBack();
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };
  const machines = state.machines.filter((m) => m.id && m.state !== "missing");
  return (
    <form className="view" onSubmit={submit}>
      <SubHeader title="Sleep and spending" onBack={onBack} />
      <div className="view-body">
        <section className="section">
          <h2 className="section-title">Auto sleep</h2>
          <div className="card group">
            <label className="line">
              <span className="line-main">When idle for</span>
              <Input nativeInput size="compact" type="number" className="idle-minutes" required min={1} max={1440} defaultValue={settings.idleMinutes}
                onChange={(e) => change({ idleMinutes: Number(e.target.value) })} />
              min
            </label>
            <label className="line is-toggle">
              <span className="line-text"><span className="line-title">Sleep during rate limits</span>
                <span className="hint">After 30 seconds if no other agent is working.</span></span>
              <Switch size="sm" checked={settings.sleepOnLimit}
                onCheckedChange={(checked) => change({ sleepOnLimit: checked })} />
            </label>
          </div>
          <p className="hint">{p.idleCost}</p>
        </section>
        <section className="section">
          <h2 className="section-title">{p.name} · Monthly spending</h2>
          <div className="card group">
            {!caps.billingAndCost && <Amount label="Estimated hourly rate" rate amount={settings.hourlyRate} onChange={(hourlyRate) => change({ hourlyRate })} />}
            <Amount label="Account limit" amount={settings.monthlyLimit} onChange={(monthlyLimit) => change({ monthlyLimit })} />
            {machines.map((m) => <Amount key={m.id} label={m.name} amount={settings.machineLimits[m.id]} onChange={(value) => setLimit(m.id, value)} />)}
          </div>
          <p className="hint">
            {!caps.billingAndCost ? "Enter a rate to estimate costs from observed running time. Offline hours and storage are excluded." :
              costSource(state) === "estimated" ? "Estimates use metered usage at list prices." : "Provider charges can arrive late."}
            {" "}Limits reset monthly in UTC. Leave blank to remove a limit.
          </p>
          {costSource(state) && <p className="hint">This month · {state.costs.current ? money(state.costs.month) : "Waiting for usage"}</p>}
        </section>
        <p className="hint">
          {caps.nativeSpendLimit && "Sprites also enforces each machine limit at list price and can stop ongoing work. "}
          {state.appName} blocks new starts at the account limit and blocks wakes at either limit.
          {" "}It pauses idle machines while this app is running. Active work and storage can still incur charges.
        </p>
      </div>
      <div className="view-foot">
        {error && <p className="hint is-error" role="alert">{error}</p>}
        <Button disabled={busy} type="submit">{busy ? <><Spinner /> Saving…</> : "Save settings"}</Button>
      </div>
    </form>
  );
}
