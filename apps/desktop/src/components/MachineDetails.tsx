import { Button, InlineButton } from "./ui/button";
import { Input } from "./ui/input";
import { Badge } from "./ui/badge";
import { Switch } from "./ui/switch";
import { SizePicker } from "./SizePicker";
import { TerminalPanel } from "./TerminalPanel";
import { capabilities, costSource, currentProvider, sizeSpec, sizingHint } from "../cloud";
import { PortPreviews } from "./PortPreviews";
import { useCallback, useEffect, useRef, useState, type ReactNode } from "react";
import { call, useAccountCall, errorText, useMachineDetails, useLatestThread } from "../api";
import type { ConnectStatus, DevicePairing, MachineDetails as Details, McpSignIn, LocalProject, MachineLogin, MachineView, UiState } from "../types";
import {
  ACTIONS,
  autoSleep,
  duration,
  gb,
  GITHUB_LOGIN,
  hourlyLabel,
  STAY_AWAKE,
  keepAwake,
  canCancelLogin,
  loginStep,
  money,
  powerAction,
  openIn,
  primaryAction,
  resizeHint,
  resizeTo,
  shortDate,
  SIGN_IN_GITHUB,
  STATE_LABELS,
  signInTo,
  sizeOf,
  timeLeft,
  TURN_ON_CONNECT,
  type Action,
  type LoginAction,
} from "../machine";
import { AgentName } from "./AgentLogos";
import { DeleteErrorNote, DeviceCode, Spinner, StatusDot, useArmed, useDetail, useEscape, useSecsLeft } from "./common";
import { Icon } from "./Icons";
import { ProjectPicker } from "./ProjectPicker";
import { SubHeader } from "./SubHeader";

interface Props {
  machine: MachineView;
  /** latest UiState; every new one triggers a details refetch */
  state: UiState;
  pending: string | null;
  deleteError: string | null;
  /** opened from the row's "Add a project…" or "Add one": start with the project picker open */
  pickProject: boolean;
  onAction: (a: Action) => void;
  onLogin: (l: LoginAction) => void;
  onCancelLogin: () => void;
  onAddProject: (p: LocalProject) => void;
  onDismissDeleteError: () => void;
  onError: (text: string) => void;
  onBack: () => void;
}

export function MachineDetails({
  machine: m,
  state,
  pending,
  deleteError,
  pickProject,
  onAction,
  onLogin,
  onCancelLogin,
  onAddProject,
  onDismissDeleteError,
  onError,
  onBack,
}: Props) {
  const d = useMachineDetails(m.id, state, onError);
  const busy = !!pending;
  const gone = m.state === "missing";
  const latestThread = useLatestThread(m.id);
  const primary = primaryAction(m) ?? (m.paired ? openIn(latestThread) : ACTIONS.pair);
  const [primaryArmed, armPrimary] = useArmed();

  const runPrimary = () =>
    primary.cmd === "delete_machine" ? armPrimary(() => onAction(primary)) : onAction(primary);

  return (
    <div className={`view details state-${m.state}`}>
      <SubHeader title={m.name} onBack={onBack} />
      <div className="view-body">
        <Glance m={m} state={state} d={d} />
        {(m.sleepWarning || m.budgetWarning) && <p role="alert" className="note is-danger">{m.sleepWarning || m.budgetWarning}</p>}
        {!gone && <Power wake={currentProvider(state).wake} idle={state.settings.idleMinutes} m={m} busy={busy} onAction={onAction} />}
        {!gone && <TerminalPanel key={m.id} id={m.id} disabled={busy} />}
        {!gone && <div className="card group"><PortPreviews machine={m} /></div>}
        {gone ? null : (
          <>
            <SignIns m={m} busy={busy} onLogin={onLogin} onCancelLogin={onCancelLogin} />
            <OtherDevices m={m} busy={busy} onLogin={onLogin} onCancelLogin={onCancelLogin} />
          </>
        )}
        <Projects m={m} pickProject={pickProject} onAddProject={onAddProject} />
        {gone ? null : (
          <MachineMore
            m={m}
            state={state}
            busy={busy}
            deleteError={deleteError}
            onAction={onAction}
            onDismissDeleteError={onDismissDeleteError}
          />
        )}
        <p className="details-meta">
          {d ? (
            <>
              {m.t3Version ? <span>T3 {m.t3Version}</span> : null}
              <span>Created {shortDate(d.createdAt * 1000)}</span>
              {m.fromTemplate ? <span>From template</span> : null}
              <span className="selectable details-id">{m.id}</span>
            </>
          ) : (
            <span className="skel skel-meta" />
          )}
        </p>
      </div>
      <div className="view-foot is-row">
        {gone ? null : (
          <Button variant="outline" disabled={busy} onClick={() => onAction(ACTIONS.terminal)}>
            <Icon name="terminal" size={15} />
            {ACTIONS.terminal.label}
          </Button>
        )}
        <Button
          className="grow" variant={primaryArmed || gone ? "destructive" : "default"}
          disabled={busy}
          aria-busy={busy}
          onClick={runPrimary}
        >
          {pending ? (
            <>
              <Spinner /> {pending}
            </>
          ) : primaryArmed ? (
            "Confirm"
          ) : (
            primary.label
          )}
        </Button>
      </div>
    </div>
  );
}

/** What a user scans for first: is it working, what is it, what does it cost, is the disk fine. */
function Glance({ m, state, d }: { m: MachineView; state: UiState; d: Details | null }) {
  // "Working · 2 threads · 3 subagents" → the pill says "Working", the rest goes beside it
  const detail = useDetail(m);
  const rest = detail.split(" · ");
  if (rest[0] === STATE_LABELS[m.state]) rest.shift();
  const size = m.sizeSelected ? sizeOf(state.sizes, m.size) : undefined;
  return (
    <section className="card glance" aria-label={`${m.name}: ${detail}`}>
      <div className="glance-state">
        <StatusDot state={m.state} label />
        <span className="glance-detail">{rest.join(" · ")}</span>
      </div>
      <p className="glance-spec">
        <Badge size="sm" variant="outline" className="provider-badge">{currentProvider(state).name}</Badge>
        {!size && <span>{currentProvider(state).session}</span>}
        {size ? (
          <span>
            {m.workload ? "Work profile · " + m.size : sizeSpec(currentProvider(state), size, m.workload)}
            {hourlyLabel(size, state.settings.hourlyRate) && " · " + hourlyLabel(size, state.settings.hourlyRate) + " awake"}
          </span>
        ) : null}
      </p>
      {costSource(state) && <div className="stats">
        <Stat label={costSource(state) === "estimated" ? "Est. today" : "Today"} value={m.monthCost == null ? "—" : d && money(d.costToday)} />
        <Stat label={costSource(state) === "estimated" ? "Est. month" : "This month"} value={m.monthCost == null ? "—" : d && money(d.costMonth)} />
        {!currentProvider(state).capabilities.estimatedCost && <Stat label="Awake today" value={m.monthCost == null ? "—" : d && duration(d.awakeSecsToday)} />}
      </div>}
      {m.state !== "missing" && <DiskMeter m={m} perGb={state.diskMonthlyPerGb} />}
      {m.disk?.resizable && m.disk.sizeGb < m.disk.maxGb && m.state !== "missing" ?
        <AddDisk key={m.id} m={m} size={m.disk.sizeGb} max={m.disk.maxGb} perGb={state.diskMonthlyPerGb} /> : null}
      <p className="hint glance-charge">{currentProvider(state).idleCost}</p>
      {m.dataDiskGib && m.state !== "missing" ?
        <DataDisk key={m.id} m={m} current={m.dataDiskGib} /> : null}
    </section>
  );
}

function DataDisk({ m, current }: { m: MachineView; current: number }) {
  const call = useAccountCall();
  const [size, setSize] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const enabled = (m.state === "idle" || m.state === "working") && !m.budgetWarning && !m.sleepWarning;
  const valid = Number.isInteger(Number(size)) && Number(size) > current && Number(size) <= 1024;

  return (
    <details className="glance-charge data-disk">
      <summary>Data disk · {current} GiB</summary>
      <p className="hint">Paid plans can grow /data online. Additional storage may cost extra, including during sleep. You can’t shrink it here.</p>
      {current < 1024 && (enabled ? <form className="foot-row" onSubmit={async (event) => {
        event.preventDefault();
        if (!valid || busy) return;
        setBusy(true);
        setError("");
        try {
          await call("grow_disk", { id: m.id, gib: Number(size) });
          setSize("");
        } catch (e) {
          setError(errorText(e));
        } finally {
          setBusy(false);
        }
      }}>
        <Input nativeInput size="compact" type="number" min={current + 1} max={1024} required step={1} aria-label="New size in GiB"
          placeholder="New size (GiB)" value={size} disabled={busy} onChange={(e) => setSize(e.target.value)} />
        <Button variant="outline" size="compact" disabled={busy || !valid}>{busy ? "Growing…" : "Grow disk"}</Button>
      </form> : <p className="hint">A running machine with no billing warnings is required.</p>)}
      {error && <p role="alert" className="hint is-error">{error}</p>}
    </details>
  );
}

function addDiskHint(m: MachineView): string {
  if (m.state === "asleep") return "Wakes the machine and restarts it to apply.";
  if (m.state === "working" || m.waiting) return "Restarts the machine once agents finish, never mid-turn.";
  return "Restarts the machine to apply.";
}

/** More space on the home disk, in GB on top of what it has. It reboots once idle. */
function AddDisk({ m, size, max, perGb }: { m: MachineView; size: number; max: number; perGb: number | null }) {
  const call = useAccountCall();
  const [add, setAdd] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const room = max - size;
  const gbToAdd = Number(add);
  const valid = Number.isInteger(gbToAdd) && gbToAdd >= 1 && gbToAdd <= room;
  const enabled = (m.state === "idle" || m.state === "working" || m.state === "asleep") && !m.budgetWarning && !m.sleepWarning;
  const wanted = m.disk?.wantedGb;

  return (
    <details className="glance-charge data-disk">
      <summary>Add disk space</summary>
      <p className="hint">
        Up to {gb(max)} GB in all for a {m.size} machine. {addDiskHint(m)} Disks can’t shrink.
        {perGb != null && valid && ` Adds ${money(gbToAdd * perGb)} a month, including sleep.`}
      </p>
      {wanted ? <p className="hint" role="status">Growing to {gb(wanted)} GB once the machine is idle.</p> : null}
      {enabled ? <form className="foot-row" onSubmit={async (event) => {
        event.preventDefault();
        if (!valid || busy) return;
        setBusy(true);
        setError("");
        try {
          await call("resize_disk", { id: m.id, gb: size + gbToAdd });
          setAdd("");
        } catch (e) {
          setError(errorText(e));
        } finally {
          setBusy(false);
        }
      }}>
        <Input nativeInput size="compact" type="number" min={1} max={room} required step={1} aria-label="GB to add"
          placeholder={`GB to add (up to ${room})`} value={add} disabled={busy} onChange={(e) => setAdd(e.target.value)} />
        <Button variant="outline" size="compact" disabled={busy || !valid}>{busy ? "Adding…" : valid ? `Add ${gbToAdd} GB` : "Add space"}</Button>
      </form> : <p className="hint">{m.budgetWarning || m.sleepWarning ? "Resolve the billing warning first." : "Available once the machine is awake or asleep."}</p>}
      {error && <p role="alert" className="hint is-error">{error}</p>}
    </details>
  );
}

function Stat({ label, value }: { label: string; value: string | null }) {
  return (
    <div className="stat">
      <span className="stat-label">{label}</span>
      <span className="stat-value">{value ?? <span className="skel skel-value" />}</span>
    </div>
  );
}

const DISK_WARNINGS = {
  nearlyFull: "Almost full. The disk will grow when the machine is idle.",
  atMax: "At the current capacity. Free up space.",
  growing: "Growing disk, restarting…",
} as const;

function DiskMeter({ m, perGb }: { m: MachineView; perGb: number | null }) {
  const disk = m.disk;
  if (!disk) {
    return (
      <div className="disk">
        <div className="disk-top">
          <span>Disk</span>
          <span className="muted">Size not known yet</span>
        </div>
      </div>
    );
  }
  const full = Math.min(1, disk.sizeGb ? disk.usedGb / disk.sizeGb : 0);
  return (
    <div className={`disk${disk.warning ? ` is-${disk.warning}` : ""}`}>
      <div className="disk-top">
        <span>Disk</span>
        <span className="disk-size">
          {gb(disk.usedGb)} of {gb(disk.sizeGb)} GB
        </span>
      </div>
      <div
        className="meter"
        role="meter"
        aria-label="Disk used"
        aria-valuemin={0}
        aria-valuemax={disk.sizeGb}
        aria-valuenow={disk.usedGb}
      >
        <span style={{ width: `${full * 100}%` }} />
      </div>
      {disk.warning ? (
        <p className="disk-note" role="status">
          {disk.warning === "growing" ? <Spinner /> : <Icon name="alert" size={13} />}
          {DISK_WARNINGS[disk.warning]}
        </p>
      ) : null}
      <p className="hint">
        {perGb != null && money(disk.sizeGb * perGb) + " a month · "}
        {disk.sizeGb < disk.maxGb ? `Grows while idle up to ${gb(disk.maxGb)} GB` : "Host filesystem"}
      </p>
    </div>
  );
}

function Section({ title, count, children }: { title: string; count?: number; children: ReactNode }) {
  return (
    <section className="section">
      <h2 className="section-title">
        {title}
        {count ? <span className="count">{count}</span> : null}
      </h2>
      <div className="card group">{children}</div>
    </section>
  );
}

function Power({ m, idle, wake, busy, onAction }: { m: MachineView; idle: number; wake: string; busy: boolean; onAction: (a: Action) => void }) {
  const power = powerAction(m);
  // optimistic, so the switch moves on click; the next state is the source of truth
  const [want, setWant] = useState<boolean | null>(null);
  useEffect(() => {
    if (!busy) setWant(null);
  }, [busy]);
  const on = want ?? !m.keepAwakeForever;

  return (
    <Section title="Power">
      <label className="line is-toggle">
        <span className="line-text">
          <span className="line-title">Auto sleep</span>
          <span className="hint">
            {on ? "Sleeps after " + idle + " min idle. " + wake + "." : "Stays up and bills until you turn this on."}
          </span>
        </span>
        <Switch size="sm"
          checked={on}
          disabled={busy}
          onCheckedChange={(checked) => {
            setWant(checked);
            onAction(autoSleep(checked));
          }}
        />
      </label>
      <div className="line power-row">
        {/* the wake-failure note below has the same action as "Try again" */}
        {m.wakeError && power === ACTIONS.wake ? null : (
          <Button variant="outline" size="compact" disabled={busy || !power} onClick={() => power && onAction(power)}>
            {(power ?? ACTIONS.sleep).label}
          </Button>
        )}
        {on ? <StayAwake m={m} busy={busy} onAction={onAction} /> : null}
      </div>
      {m.wakeError ? (
        <div className="line">
          <div className="note is-danger is-block" role="alert">
            <span className="note-text">Couldn't wake: {m.wakeError}</span>
            <div className="note-actions">
              <Button variant="outline" size="xs" disabled={busy} onClick={() => onAction(ACTIONS.retry)}>
                {ACTIONS.retry.label}
              </Button>
            </div>
          </div>
        </div>
      ) : null}
    </Section>
  );
}

/** Like caffeinate: a one-time "stay up at least this long", which simply runs out. */
function StayAwake({ m, busy, onAction }: { m: MachineView; busy: boolean; onAction: (a: Action) => void }) {
  const [open, setOpen] = useState(false);
  const close = useCallback(() => setOpen(false), []);
  useEscape(open, close);
  const left = useSecsLeft(m.keepAwakeUntil);

  if (m.keepAwakeUntil !== null) {
    return (
      <div className="stay-awake is-on" role="status">
        <span>Awake · {timeLeft(left)} left</span>
        <InlineButton disabled={busy} onClick={() => onAction(keepAwake(0))}>
          Stop
        </InlineButton>
      </div>
    );
  }
  return (
    <div className="stay-awake">
      <Button
        size="compact" variant="ghost" className={`stay-awake-btn${open ? " is-open" : ""}`}
        aria-expanded={open}
        disabled={busy}
        onClick={() => setOpen((o) => !o)}
      >
        Stay awake for…
        <Icon name="chevron" size={13} />
      </Button>
      {open ? (
        <div className="segmented" role="menu">
          {STAY_AWAKE.map((min) => (
            <button
              key={min}
              role="menuitem"
              onClick={() => {
                setOpen(false);
                onAction(keepAwake(min));
              }}
            >
              {duration(min * 60)}
            </button>
          ))}
        </div>
      ) : null}
    </div>
  );
}

interface LoginProps {
  m: MachineView;
  /** a tracked action runs for this machine */
  busy: boolean;
  onLogin: (l: LoginAction) => void;
  onCancelLogin: () => void;
}

/** Where a sign-in is, with a way out: it can wait on a browser tab that was left or never opened. */
function LoginRunning({ login, onCancel }: { login: MachineLogin; onCancel: () => void }) {
  const url = login.step === "browser" ? login.url : null;
  return (
    <span className="line-status">
      <Spinner /> <span className="line-status-text">{loginStep(login)}</span>
      {url ? (
        <InlineButton title="Open the sign-in page again" onClick={() => void call("open_url", { url }).catch(() => undefined)}>
          Open page
        </InlineButton>
      ) : null}
      {canCancelLogin(login) ? (
        <InlineButton onClick={onCancel}>
          Cancel
        </InlineButton>
      ) : null}
    </span>
  );
}

const SignedIn = ({ text = "Signed in" }: { text?: string }) => (
  <span className="line-ok">
    <Icon name="check" size={13} /> {text}
  </span>
);

/** Its agents' accounts and GitHub. */
function SignIns({ m, busy, onLogin, onCancelLogin }: LoginProps) {
  const login = m.login;
  const agentLogin = login?.instanceId != null && login.instanceId !== GITHUB_LOGIN ? login : null;
  // A running sign-in keeps its row even when the list was cleared meanwhile (T3 upgraded during the wake).
  const agents =
    agentLogin && !m.agents.some((a) => a.instanceId === agentLogin.instanceId)
      ? [...m.agents, { instanceId: agentLogin.instanceId!, name: agentLogin.name, signedIn: false, canSignIn: false }]
      : m.agents;
  const githubLogin = login?.instanceId === GITHUB_LOGIN ? login : null;
  return (
    <Section title="Sign-ins">
      {agents.map((a) => (
        <div key={a.instanceId} className="line">
          <span className="line-main">
            <AgentName name={a.name} />
          </span>
          {login?.instanceId === a.instanceId ? (
            <LoginRunning login={login} onCancel={onCancelLogin} />
          ) : a.signedIn ? (
            <SignedIn />
          ) : a.canSignIn ? (
            <Button variant="outline" size="compact" disabled={busy || !!login} onClick={() => onLogin(signInTo(a))}>
              Sign in
            </Button>
          ) : (
            <span className="muted">Signed out</span>
          )}
          {login?.instanceId === a.instanceId && login.code ? <DeviceCode code={login.code} /> : null}
        </div>
      ))}
      <div className="line">
        <span className="line-main">GitHub</span>
        {githubLogin ? (
          <LoginRunning login={githubLogin} onCancel={onCancelLogin} />
        ) : m.github ? (
          <SignedIn />
        ) : m.github === false ? (
          <Button variant="outline" size="compact" disabled={busy || !!login} onClick={() => onLogin(SIGN_IN_GITHUB)}>
            Sign in
          </Button>
        ) : (
          <span className="muted">Not known yet</span>
        )}
        {githubLogin?.code ? <DeviceCode code={githubLogin.code} /> : null}
      </div>
    </Section>
  );
}

/** The user's phone or a browser: a direct link where the provider gives a public address, and T3 Connect. */
function OtherDevices(props: LoginProps) {
  return (
    <Section title="Other devices">
      {capabilities(props.m).publicUrl ? <DirectLink m={props.m} busy={props.busy} /> : null}
      {capabilities(props.m).mcpAccess ? <McpAccess m={props.m} busy={props.busy} /> : null}
      <Connect {...props} />
    </Section>
  );
}

/**
 * An MCP client elsewhere (a remote connector in another app) uses this machine's T3 at a public
 * URL and signs in through T3's own page with a one-time code.
 */
function McpAccess({ m, busy }: { m: MachineView; busy: boolean }) {
  const call = useAccountCall();
  const caps = capabilities(m);
  const [signIn, setSignIn] = useState<McpSignIn | null>(null);
  const [working, setWorking] = useState<"on" | "off" | "code" | null>(null);
  const [error, setError] = useState("");
  const [offArmed, armOff] = useArmed();
  const left = useSecsLeft(signIn ? Date.parse(signIn.expiresAt) : null);
  const run = async (what: "on" | "off" | "code") => {
    setWorking(what);
    setError("");
    try {
      if (what === "on") await call("enable_mcp", { id: m.id });
      else if (what === "code") setSignIn(await call("mcp_sign_in", { id: m.id }));
      else {
        await call("disable_mcp", { id: m.id });
        setSignIn(null);
      }
    } catch (e) {
      setError(errorText(e));
    } finally {
      setWorking(null);
    }
  };
  const disabled = busy || working !== null;
  return (
    <div className="line is-stacked direct-link">
      <div className="summary-line">
        <span className="line-text">
          <span className="line-title">Outside MCP clients</span>
          <span className="hint">
            {!m.mcpUrl
              ? "Let an MCP client in another app use this machine's T3."
              : caps.wakeOnRequest
                ? "On · a request wakes the machine"
                : "On · works while the machine is awake"}
          </span>
        </span>
        <Button variant="outline" size="compact" disabled={disabled} onClick={() => void run(m.mcpUrl ? "code" : "on")}>
          {(working === "on" || working === "code") && <Spinner />}
          {m.mcpUrl ? "Sign-in code" : working === "on" ? "Turning on…" : "Get MCP URL"}
        </Button>
      </div>
      {m.mcpUrl ? <DeviceCode code={m.mcpUrl} /> : null}
      {signIn && left > 0 ? (
        <>
          <span className="hint">Enter this on the sign-in page the client opens. Works once, for {timeLeft(left)}.</span>
          <DeviceCode code={signIn.code} />
        </>
      ) : null}
      {error ? <p className="hint is-error" role="alert">{error}</p> : null}
      {m.mcpUrl ? (
        <span className="hint direct-link-off">
          {/* Neither permanent nor fixed at creation: it does not outlast a session. */}
          {!caps.publicUrl && !caps.publicAtCreation ? "The URL can change when the machine wakes. " : null}
          <InlineButton disabled={disabled} onClick={() => armOff(() => void run("off"))}>
            {working === "off" ? "Turning off…" : offArmed ? "Click again to turn off" : "Turn off"}
          </InlineButton>
        </span>
      ) : null}
    </div>
  );
}

/**
 * Another device pairs with T3 on the machine at its permanent public address: no T3 account.
 * Each pairing is a new one-time code.
 */
function DirectLink({ m, busy }: { m: MachineView; busy: boolean }) {
  const call = useAccountCall();
  const [pairing, setPairing] = useState<DevicePairing | null>(null);
  const [working, setWorking] = useState<"pair" | "close" | null>(null);
  const [error, setError] = useState("");
  const [closeArmed, armClose] = useArmed();
  const left = useSecsLeft(pairing ? Date.parse(pairing.expiresAt) : null);
  const run = async (what: "pair" | "close") => {
    setWorking(what);
    setError("");
    try {
      if (what === "pair") setPairing(await call("pair_device", { id: m.id }));
      else {
        await call("close_direct_link", { id: m.id });
        setPairing(null);
      }
    } catch (e) {
      setError(errorText(e));
    } finally {
      setWorking(null);
    }
  };
  const disabled = busy || working !== null;
  return (
    <div className="line is-stacked direct-link">
      <div className="summary-line">
        <span className="line-text">
          <span className="line-title">Direct link</span>
          <span className="hint">
            {!m.directLink
              ? "Pair T3 Code on your phone with a QR code. No T3 account needed."
              : capabilities(m).wakeOnRequest
                ? "On · works while it sleeps: opening it wakes the machine"
                : "On · works while the machine is awake"}
          </span>
        </span>
        <Button variant="outline" size="compact" disabled={disabled} onClick={() => void run("pair")}>
          {working === "pair" && <Spinner />}
          {working === "pair" ? (m.state === "asleep" ? "Waking…" : "Making a code…") : pairing ? "New code" : "Pair a device"}
        </Button>
      </div>
      {pairing && left > 0 ? <PairingCode pairing={pairing} secsLeft={left} /> : null}
      {pairing && left <= 0 ? <p className="hint">That code expired. Make a new one.</p> : null}
      {error ? <p className="hint is-error" role="alert">{error}</p> : null}
      {m.directLink ? (
        <span className="hint direct-link-off">
          Anyone with the address reaches T3&apos;s sign-in, not your machine.{" "}
          <InlineButton disabled={disabled} onClick={() => armClose(() => void run("close"))}>
            {working === "close" ? "Turning off…" : closeArmed ? "Click again to turn off" : "Turn off"}
          </InlineButton>
        </span>
      ) : null}
    </div>
  );
}

function PairingCode({ pairing, secsLeft }: { pairing: DevicePairing; secsLeft: number }) {
  return (
    <div className="pairing">
      <QrCode qr={pairing.qr} label="Pairing QR code" />
      <div className="pairing-text">
        <span className="hint">
          Scan it with your phone&apos;s camera or in T3 Code. Works once, for {timeLeft(secsLeft)}.
        </span>
        <DeviceCode code={pairing.pairingUrl} />
      </div>
    </div>
  );
}

function QrCode({ qr, label }: { qr: DevicePairing["qr"]; label: string }) {
  const quiet = 4;
  let path = "";
  for (let y = 0; y < qr.size; y++)
    for (let x = 0; x < qr.size; x++) if (qr.modules[y * qr.size + x] === "1") path += `M${x + quiet} ${y + quiet}h1v1h-1z`;
  const box = qr.size + quiet * 2;
  return (
    <svg className="qr" role="img" aria-label={label} viewBox={`0 0 ${box} ${box}`} shapeRendering="crispEdges">
      <rect width={box} height={box} fill="#fff" />
      <path d={path} fill="#000" />
    </svg>
  );
}

/** How often open details check T3 Connect again, for devices waiting for approval. */
const CONNECT_POLL_MS = 10_000;

/** T3 Connect: the user's phone or a browser reach the machine with their T3 account. */
function Connect({ m, busy, onLogin, onCancelLogin }: LoginProps) {
  const call = useAccountCall();
  const login = m.login && m.login.instanceId === null ? m.login : null;
  const awake = m.state === "idle" || m.state === "working";
  const [status, setStatus] = useState<ConnectStatus | null>(null);
  const [working, setWorking] = useState<string | null>(null);
  const [error, setError] = useState("");
  const [offArmed, armOff] = useArmed();

  const check = useCallback(async () => {
    try {
      setStatus(await call("connect_status", { id: m.id }));
    } catch {
      setStatus(null);
    }
  }, [call, m.id]);
  // Checked as the details open, whenever it comes up or T3 Connect changes, and every few
  // seconds while open: a phone asking for approval changes nothing else the panel sees.
  useEffect(() => {
    if (!awake || !m.connect) return setStatus(null);
    void check();
    const t = setInterval(() => void check(), CONNECT_POLL_MS);
    return () => clearInterval(t);
  }, [awake, m.connect, m.connectProblem, check]);

  const run = async (what: string, f: () => Promise<unknown>) => {
    setWorking(what);
    setError("");
    try {
      await f();
      if (awake) await check();
    } catch (e) {
      setError(errorText(e));
    } finally {
      setWorking(null);
    }
  };
  const problem = status?.problem ?? m.connectProblem;
  const disabled = busy || !!m.login || working !== null;

  return (
    <div className="line is-stacked">
      <div className="summary-line">
        <span className="line-text">
          <span className="line-title">T3 Connect</span>
          <span className={`hint${m.connect && problem ? " is-error" : ""}`}>
            {!m.connect ? "With your T3 account, through T3's relay" : problem ? problem : status?.reachable ? "Other devices reach it now" : "With your T3 account"}
          </span>
        </span>
        {login ? (
          <LoginRunning login={login} onCancel={onCancelLogin} />
        ) : !m.connect ? (
          <Button variant="outline" size="compact" disabled={disabled} onClick={() => onLogin(TURN_ON_CONNECT)}>
            Turn on
          </Button>
        ) : problem ? (
          <Button variant="outline" size="compact" disabled={disabled} onClick={() => void run("repair", () => call("repair_connect", { id: m.id }))}>
            {working === "repair" && <Spinner />}
            {working === "repair" ? "Repairing…" : "Repair"}
          </Button>
        ) : (
          <SignedIn text="On" />
        )}
      </div>
      {login?.code ? <DeviceCode code={login.code} /> : null}
      {status?.waiting.map((d) => (
        <div key={d.code} className="summary-line">
          <span className="line-text">
            <span className="mono">{d.code}</span>
            <span className="hint">{d.client || "A device"} is waiting for approval</span>
          </span>
          <Button variant="outline" size="compact" disabled={disabled}
            onClick={() => void run(d.code, () => call("approve_connect_device", { id: m.id, code: d.code }))}>
            {working === d.code && <Spinner />}Approve
          </Button>
        </div>
      ))}
      {error ? <p className="hint is-error" role="alert">{error}</p> : null}
      {m.connect && !login ? (
        <span className="hint">
          {!awake ? "Phones can't wake it through T3 Connect. " : null}
          <InlineButton disabled={disabled} onClick={() => armOff(() => void run("off", () => call("turn_off_connect", { id: m.id })))}>
            {working === "off" ? "Turning off…" : offArmed ? "Click again to turn off" : "Turn off"}
          </InlineButton>
        </span>
      ) : null}
    </div>
  );
}

/** Its T3 projects, and adding one the way T3 Code's "Add to another machine" does. */
function Projects({
  m,
  pickProject,
  onAddProject,
}: {
  m: MachineView;
  pickProject: boolean;
  onAddProject: (p: LocalProject) => void;
}) {
  const gone = m.state === "missing";
  if (gone && !m.projects.length) return null;
  return (
    <Section title="Projects" count={m.projects.length}>
      {m.projects.map((p) => (
        <div key={p.id} className="line">
          <span className="line-main" title={p.title}>
            {p.title}
          </span>
          {p.status ? (
            <span className="line-status" title={p.status}>
              <Spinner /> <span className="line-status-text">{p.status}</span>
            </span>
          ) : null}
        </div>
      ))}
      {!m.projects.length && !gone ? (
        <div className="line">
          <span className="hint">Cloned from its git remote, .env files included.</span>
        </div>
      ) : null}
      {gone ? null : (
        <div className="line is-stacked">
          <ProjectPicker m={m} initialOpen={pickProject} onAdd={onAddProject} />
        </div>
      )}
    </Section>
  );
}

/** The rare stuff: size and delete, folded away. */
function MachineMore({
  m,
  state,
  busy,
  deleteError,
  onAction,
  onDismissDeleteError,
}: {
  m: MachineView;
  state: UiState;
  busy: boolean;
  deleteError: string | null;
  onAction: (a: Action) => void;
  onDismissDeleteError: () => void;
}) {
  const ref = useRef<HTMLDetailsElement>(null);
  const [deleteArmed, armDelete] = useArmed();
  const size = sizeOf(state.sizes, m.size);

  // a refused delete (from here or the list) must be visible
  useEffect(() => {
    if (deleteError && ref.current) ref.current.open = true;
  }, [deleteError]);

  return (
    <details
      ref={ref}
      className="card more"
      onToggle={(e) => e.currentTarget.open && e.currentTarget.scrollIntoView({ block: "nearest" })}
    >
      <summary className="line">
        <span className="line-main line-title">{m.detachOnly ? "Size and detach" : "Size and delete"}</span>
        {size && m.sizeSelected && <span className="muted">{m.size}{hourlyLabel(size, state.settings.hourlyRate) && " · " + hourlyLabel(size, state.settings.hourlyRate)}</span>}
        <Icon name="chevron" size={14} />
      </summary>
      {size && <div className="line is-stacked">
        <SizePicker state={state} value={m.sizeSelected ? m.size : null} workload={m.workload}
          disabled={busy} onChange={(id) => onAction(resizeTo(id))} />
        <span className="hint">{resizeHint(m)}. {sizingHint(currentProvider(state), m.workload)}</span>
      </div>}
      {m.detachOnly && <p className="line hint">Leaves the server, files, installed tools and hosting charges in place.</p>}
      <div className="line is-stacked">
        <Button
          size="compact" className="self-start" variant={deleteArmed ? "destructive" : "destructive-outline"}
          disabled={busy}
          onClick={() => armDelete(() => onAction(ACTIONS.del))}
        >
          {m.detachOnly ? (deleteArmed ? "Confirm detach" : "Detach host…") : deleteArmed ? "Click again to delete forever" : "Delete machine…"}
        </Button>
        {deleteError ? (
          <DeleteErrorNote
            error={deleteError}
            busy={busy}
            onDeleteAnyway={() => onAction(ACTIONS.deleteAnyway)}
            onKeep={onDismissDeleteError}
          />
        ) : null}
      </div>
    </details>
  );
}
