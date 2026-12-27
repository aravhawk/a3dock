import { capabilities, costSource, currentProvider } from "../cloud";
import { PortPreviews } from "./PortPreviews";
import { useCallback, useEffect, useRef, useState, type ReactNode } from "react";
import { call, errorText, useMachineDetails, useLatestThread } from "../api";
import type { MachineDetails as Details, LocalProject, MachineLogin, MachineView, UiState } from "../types";
import {
  ACTIONS,
  autoSleep,
  duration,
  gb,
  GITHUB_LOGIN,
  hourly,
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
        {!gone && capabilities(m).autoSleep && <Power wake={currentProvider(state).wake} idle={state.settings.idleMinutes} m={m} busy={busy} onAction={onAction} />}
        {!gone && capabilities(m).previews && <div className="card group"><PortPreviews machine={m} /></div>}
        {gone ? null : (
          <>
            <SignIns m={m} busy={busy} onLogin={onLogin} onCancelLogin={onCancelLogin} />
            <Connect m={m} busy={busy} onLogin={onLogin} onCancelLogin={onCancelLogin} />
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
              {m.fromTemplate ? <span>{capabilities(m).baseEnv ? "From base env" : "From template"}</span> : null}
              <span className="selectable details-id">{m.id}</span>
            </>
          ) : (
            <span className="skel skel-meta" />
          )}
        </p>
      </div>
      <div className="view-foot is-row">
        {gone ? null : (
          <button className="btn btn-lg btn-outline" disabled={busy} onClick={() => onAction(ACTIONS.terminal)}>
            <Icon name="terminal" size={15} />
            {ACTIONS.terminal.label}
          </button>
        )}
        <button
          className={`btn btn-lg grow ${primaryArmed || gone ? "btn-danger" : "btn-primary"}`}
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
        </button>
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
  const size = capabilities(m).resize && sizeOf(state.sizes, m.size);
  return (
    <section className="card glance" aria-label={`${m.name}: ${detail}`}>
      <div className="glance-state">
        <StatusDot state={m.state} label />
        <span className="glance-detail">{rest.join(" · ")}</span>
      </div>
      <p className="glance-spec">
        <span className="badge provider-badge">{currentProvider(state).name}</span>
        {!size && <span>{currentProvider(state).session}</span>}
        {size ? (
          <span>
            {size.spec} · {hourly(size.hourly)} awake
          </span>
        ) : null}
      </p>
      {costSource(state) && <div className="stats">
        <Stat label={costSource(state) === "estimated" ? "Est. today" : "Today"} value={m.monthCost == null ? "—" : d && money(d.costToday)} />
        <Stat label={costSource(state) === "estimated" ? "Est. month" : "This month"} value={m.monthCost == null ? "—" : d && money(d.costMonth)} />
        {!(["sprites", "instabox"].includes(m.provider)) && <Stat label="Awake today" value={m.monthCost == null ? "—" : d && duration(d.awakeSecsToday)} />}
      </div>}
      {m.state !== "missing" && capabilities(m).diskResize && !capabilities(m).onlineDiskGrowth ? <DiskMeter m={m} perGb={state.diskMonthlyPerGb} /> :
        <p className="hint glance-charge">{currentProvider(state).idleCost}</p>}
      {m.dataDiskGib && capabilities(m).onlineDiskGrowth && m.state !== "missing" ?
        <DataDisk key={m.id} m={m} current={m.dataDiskGib} /> : null}
    </section>
  );
}

function DataDisk({ m, current }: { m: MachineView; current: number }) {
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
        <input type="number" min={current + 1} max={1024} required step={1} className="input" aria-label="New size in GiB"
          placeholder="New size (GiB)" value={size} disabled={busy} onChange={(e) => setSize(e.target.value)} />
        <button className="btn btn-outline" disabled={busy || !valid}>{busy ? "Growing…" : "Grow disk"}</button>
      </form> : <p className="hint">A running machine with no billing warnings is required.</p>)}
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
  atMax: "At the 30 GB maximum. Free up space.",
  growing: "Growing disk, restarting…",
} as const;

function DiskMeter({ m, perGb }: { m: MachineView; perGb: number }) {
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
        {money(disk.sizeGb * perGb)} a month, also while asleep
        {disk.sizeGb < disk.maxGb ? ` · grows up to ${gb(disk.maxGb)} GB` : ""}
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
        <input
          type="checkbox"
          role="switch"
          className="switch"
          checked={on}
          disabled={busy}
          onChange={(e) => {
            setWant(e.target.checked);
            onAction(autoSleep(e.target.checked));
          }}
        />
      </label>
      <div className="line power-row">
        {/* the wake-failure note below has the same action as "Try again" */}
        {m.wakeError && power === ACTIONS.wake ? null : (
          <button className="btn btn-sm btn-outline" disabled={busy || !power} onClick={() => power && onAction(power)}>
            {(power ?? ACTIONS.sleep).label}
          </button>
        )}
        {on ? <StayAwake m={m} busy={busy} onAction={onAction} /> : null}
      </div>
      {m.wakeError ? (
        <div className="line">
          <div className="note is-danger is-block" role="alert">
            <span className="note-text">Couldn't wake: {m.wakeError}</span>
            <div className="note-actions">
              <button className="btn btn-xs btn-outline" disabled={busy} onClick={() => onAction(ACTIONS.retry)}>
                {ACTIONS.retry.label}
              </button>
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
        <button className="btn btn-link" disabled={busy} onClick={() => onAction(keepAwake(0))}>
          Stop
        </button>
      </div>
    );
  }
  return (
    <div className="stay-awake">
      <button
        className={`btn btn-sm btn-ghost stay-awake-btn${open ? " is-open" : ""}`}
        aria-expanded={open}
        disabled={busy}
        onClick={() => setOpen((o) => !o)}
      >
        Stay awake for…
        <Icon name="chevron" size={13} />
      </button>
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

/** Where a sign-in is, with a way out: it can wait on a browser tab that was left. */
function LoginRunning({ login, onCancel }: { login: MachineLogin; onCancel: () => void }) {
  return (
    <span className="line-status">
      <Spinner /> <span className="line-status-text">{loginStep(login)}</span>
      {canCancelLogin(login) ? (
        <button className="btn btn-link" onClick={onCancel}>
          Cancel
        </button>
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
            <button className="btn btn-sm btn-outline" disabled={busy || !!login} onClick={() => onLogin(signInTo(a))}>
              Sign in
            </button>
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
          <button className="btn btn-sm btn-outline" disabled={busy || !!login} onClick={() => onLogin(SIGN_IN_GITHUB)}>
            Sign in
          </button>
        ) : (
          <span className="muted">Not known yet</span>
        )}
        {githubLogin?.code ? <DeviceCode code={githubLogin.code} /> : null}
      </div>
    </Section>
  );
}

/** T3 Connect: the user's phone or a browser reach the machine with their T3 account. */
function Connect({ m, busy, onLogin, onCancelLogin }: LoginProps) {
  return (
    <Section title="Other devices">
      <div className="line">
        <span className="line-text">
          <span className="line-title">T3 Connect</span>
          {m.connect ? null : <span className="hint">T3 Code on your phone or in a browser</span>}
        </span>
        {m.connect ? (
          <SignedIn text="On" />
        ) : m.login && m.login.instanceId === null ? (
          <LoginRunning login={m.login} onCancel={onCancelLogin} />
        ) : (
          <button
            className="btn btn-sm btn-outline"
            disabled={busy || !!m.login}
            onClick={() => onLogin(TURN_ON_CONNECT)}
          >
            Turn on
          </button>
        )}
        {m.login && m.login.instanceId === null && m.login.code ? <DeviceCode code={m.login.code} /> : null}
      </div>
    </Section>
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
  const size = capabilities(m).resize && sizeOf(state.sizes, m.size);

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
        <span className="line-main line-title">{size ? "Size and delete" : m.provider === "ssh" ? "Detach host" : "Delete machine"}</span>
        {size && <span className="muted">{m.size} · {hourly(size.hourly)}</span>}
        <Icon name="chevron" size={14} />
      </summary>
      {size && <div className="line is-stacked">
        <div className="segmented is-tall" role="radiogroup" aria-label="Size">
          {state.sizes.map((s) => (
            <button
              key={s.id}
              role="radio"
              aria-checked={s.id === m.size}
              className={s.id === m.size ? "is-on" : undefined}
              disabled={busy}
              onClick={() => s.id !== m.size && onAction(resizeTo(s.id))}
            >
              <span className="capitalize">{s.id}</span>
              <small>{s.spec}</small>
              <small>{hourly(s.hourly)}</small>
            </button>
          ))}
        </div>
        <span className="hint">{resizeHint(m)}</span>
      </div>}
      {m.provider === "ssh" && <p className="line hint">Leaves the server, files, installed tools and hosting charges in place.</p>}
      <div className="line is-stacked">
        <button
          className={`btn btn-sm self-start ${deleteArmed ? "btn-danger" : "btn-danger-outline"}`}
          disabled={busy}
          onClick={() => armDelete(() => onAction(ACTIONS.del))}
        >
          {m.provider === "ssh" ? (deleteArmed ? "Confirm detach" : "Detach host…") : deleteArmed ? "Click again to delete forever" : "Delete machine…"}
        </button>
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
