# UI ↔ backend contract

The UI is one frameless popover window (label `panel`, 380×560, fixed size) opened from the tray icon. It hides when it loses focus. Backend: `src-tauri/src/tray.rs`.

## Accounts and capabilities

The checked contract is in [types.ts](../src/types.ts) and [cloud.ts](../src/cloud.ts). `providers` is the shared catalog. `activeProvider` includes endpoint-specific overrides for the current account. A compatible E2B host may accept named templates without offering the image builder.

`accounts` holds nonsecret profiles, readiness, awake counts and billing warnings. `activeProfile` selects the displayed account. The panel remounts when `connection` changes. `useAccountCall` includes that connection in each scoped command so stale work cannot address another account’s machine with the same ID. Cross-account actions validate the connection on every target. `catalog`, `checklist` and `templateBusy` describe setup progress. Credentials stay out of state events.

## State

`invoke("get_state")` returns `UiState`; the backend also emits event `"state"` with the same payload whenever it differs from what the panel was last sent: as it changes while the panel is shown, and as the panel opens if it changed while hidden. An unchanged state is not sent again.

```ts
type Setup = "starting" | "ready" | "apiKey" | "installT3"; // apiKey: no connected account yet

type MachineState =
  | "working"   // agent running on it
  | "idle"      // up, nobody working; detail says when it sleeps
  | "sleeping"  // going to sleep right now
  | "asleep"    // sleep confirmed by the provider
  | "waking"    // waking (about a second; a fresh boot takes longer)
  | "creating"  // being created (~1 min); detail = current step; id is ""
  | "missing"   // removed by the provider or outside the app
  | "unknown";  // checking

interface MachineView {
  provider: ProviderId;
  sleepWarning: string | null;
  budgetWarning: string | null;
  monthCost: number | null;
  dataDiskGib: number | null;
  id: string;          // stable logical ID, empty during allocation
  name: string;
  size: "small" | "large";
  sizeSelected: boolean; // false on older placeholder sizes
  workload: boolean;     // guest profile within fixed hardware
  detachOnly: boolean;   // earlier direct host attachment
  state: MachineState;
  detail: string;      // human line, e.g. "Idle · sleeps in 2m"
  wakeError: string | null; // why the last wake failed, in plain words, until one succeeds or T3
                       // answers anyway (not while it wakes again); the row and details show it as a note with
                       // "Try again" (wake_machine). `state` follows provider observations meanwhile
  countdown: { template: string; endsAt: number } | null;
                       // set while detail counts down: template ("Idle · sleeps in {left}") with
                       // {left} = time until endsAt (unix ms); the UI ticks it between state events
  paired: boolean;     // false: T3 Code has not accepted it yet → show "Add to T3 Code"
  agents: { instanceId: string; name: string; signedIn: boolean; canSignIn: boolean }[];
                       // its agents whose sign-in is known. instanceId: T3's provider instance id,
                       // what sign_in_agent takes; name: T3's display name, the user's to edit: only
                       // for showing; canSignIn: A3Dock can sign it in, i.e. T3's default Claude and
                       // Codex instances (instanceId "claudeAgent", "codex") → Sign in, else "signed out".
                       // Sign in → sign_in_agent: the vendor's own login runs on the machine, the
                       // browser opens, the user authorizes, done.
  needsSignIn: boolean; // no agent there is signed in (one T3 can't tell counts as maybe signed in), and
                       // A3Dock can sign one in: the row offers those with canSignIn
  login: { instanceId: string | null; name: string; step: "waking" | "starting" | "browser" | "finishing";
           code?: string | null; url?: string | null } | null;
                       // code: the device code to type into the page, when the tool shows one
                       // (`gh auth login` does): shown big with Copy. May be left out
                       // url: the sign-in page once open: "Open it again" (open_url) for a missed tab
                       // a sign-in A3Dock runs there (sign_in_agent, sign_in_github, turn_on_connect):
                       // instanceId = the agent's (match rows by it), "github", or null for T3 Connect;
                       // name = the agent's display name, "GitHub" or "T3 Connect", only for showing; step: "Waking…", "Opening sign-in…", then
                       // "Approve in browser…" once its page is open, then "Finishing…" once
                       // signed in. Shown with Cancel → cancel_login, except while finishing.
                       // One at a time per machine; it does not lock the machine's other controls
  t3Version: string;   // T3 server version on the machine, e.g. "0.0.21"; "" while unknown
  projects: { title: string; repoKey: string | null; status: string | null }[];
                       // its T3 projects as last seen (never wakes it), then those A3Dock is adding:
                       // status = clone progress in T3's words ("Receiving objects · 42%"), null once
                       // there. repoKey = T3's repository key. Paired with none → "No projects yet · Add one"
  keepAwakeUntil: number | null; // when a "keep awake" runs out (unix ms); null when off or until stopped
  keepAwakeForever: boolean; // kept awake until stopped: no auto sleep
  waiting: boolean; // an agent there waits on the user: a resize waits until it next goes idle
  connect: boolean; // T3 Connect is on: the user's phone or a browser reach it with their T3 account
  connectProblem: string | null; // why other devices can't reach it through T3 Connect, as last checked while it ran
  directLink: boolean; // its direct link is open: other devices pair at its public address (capability publicUrl)
  mcpUrl: string | null; // its public MCP URL while outside MCP access is on (capability mcpAccess)
  disk: {              // its billed disk (the home folder); null while unknown
    usedGb: number; sizeGb: number; maxGb: number; // maxGb = 30 small, 60 large (or sizeGb if more)
    warning: "nearlyFull" | "atMax" | "growing" | null;
    resizable: boolean;       // A3Dock sizes this disk: the user can add space up to maxGb (resize_disk)
    wantedGb: number | null;  // the size the user asked for, until the machine is idle to grow onto it
                       // nearlyFull: over 95% while it's in use (A3Dock grows it, a reboot, only once nobody is using it);
                       // atMax: at maxGb and over 80% full; growing: being grown now (the VM reboots).
                       // usedGb: of /root, as the watchdog last read it (GB of 10^9 bytes); sizeGb: the
                       // billed disk. null until the machine was first read running
  } | null;
  github: boolean | null; // gh is signed in there; null while unknown. Not signed in → "Sign in" (sign_in_github)
  fromTemplate: boolean;  // created from a saved image or synced recipe
}

interface UiState {
  appName: string;
  providers: Provider[];
  activeProvider: Provider | null;
  activeProfile: Profile | null;
  connection: string | null;
  accounts: AccountView[];
  oauthClientId: string | null;
  catalog: Catalog;
  checklist: Pick<BaseEnvView, "steps" | "login">;
  templateBusy: boolean;
  setup: Setup;
  setupBusy: boolean;              // an install / sign-in started from the UI is running
  account: { balance: number; autoTopUp: boolean | null } | null; // prepaid balance when available
  machines: MachineView[];
  costs: { today: number; month: number; current: boolean; source: "billed" | "estimated" | null }; // dollars, A3Dock's machines (deleted ones included in their period),
                                   // setup machines and metered image storage, by UTC day
                                   // Looked up every 5 min, when a machine starts or stops,
                                   // and as the panel opens (at most every 30 s)
  settings: {
    startAtLogin: boolean;
    idleMinutes: number;
    sleepOnLimit: boolean;
    monthlyLimit: number | null;
    machineLimits: Record<string, number>;
    hourlyRate: number | null;
  };
  sizes: { id: "small" | "large"; spec: string; hourly: number; diskGb: number | null }[]; // {id:"small", spec:"2 vCPU · 4 GB", hourly:0.0151, diskGb:10}; diskGb: a new machine's disk, where the provider makes the disk asked for (small 10, large 20)
  diskMonthlyPerGb: number;        // 0.08: disk bills while asleep too
  template: { savedAt: number; sizeGb: number; monthly: number; diskGb: number } | null;
                                   // the user's one base env template; null: none yet → the list offers "Set up your base env"
  baseEnv: BaseEnvView | null;     // the setup VM, while one exists (see below)
  mcp: { claudeCode: boolean | null; codex: boolean | null };
                                   // A3Dock registered as an MCP server in that CLI; null = CLI not installed
                                   // (Settings → "Coding agents" disables its button with a hint)
}
```

### Templates and earlier setups

Each account gets a setup draft and a list of native and synced images. See `Catalog` in `cloud.ts`. The checklist uses the step and login fields below. `BaseEnvView` also lets users finish, edit or delete an earlier setup from before the shared catalog.

```ts
interface BaseEnvView {
  id: string;                                   // setup instance ID, empty during creation
  state: "creating" | "ready" | "saving" | "failed"; detail: string;
  fromTemplate: boolean;                        // editing the existing template
  size: "small" | "large";
  steps: { id: "github" | "ssh" | "claude" | "codex"; label: string; done: boolean | null; detail: string | null }[];
                                                // done null: checking; detail: e.g. the signed-in account
  login: { step: StepId; phase: "starting" | "browser" | "finishing"; code: string | null; url: string | null } | null;
                                                // a sign-in running there; code = device code to type, when there is one
  hourly: number;                               // it never sleeps: delete it when done
}
```

"Open terminal" (`open_terminal` with the base env's id) is for anything else the user wants on it: tools, dotfiles.

### Machine details

Clicking a machine row opens a details view. On open, and again on every `"state"` event while it's open, the UI calls `get_machine_details({ id })`; everything else on that view comes from `MachineView` + `UiState.sizes`.

```ts
interface MachineDetails {
  id: string;
  costToday: number;          // dollars, this machine only
  costMonth: number;
  awakeSecsToday: number;
  createdAt: number;          // unix secs
}
```

## Commands

Use `invoke(name, args)`. Failures reject with a message. The table omits the `connection` argument added automatically for account-scoped calls. The earlier `base_env` commands handle persisted setups only.

| command | args | notes |
|---|---|---|
| `get_state` | – | Returns the current account view and catalog |
| `select_account` | `{ id }` | Select a connected `provider/account` without stopping other accounts |
| `listening_ports` | `{ id }` | Find dev ports on demand |
| `open_preview` | `{ id, port }` | Open a local HTTP and WebSocket preview |
| `grow_disk` | `{ id, gib }` | Grow an eligible running data disk without a reboot. Shrink requests are rejected |
| `resize_disk` | `{ id, gb }` | Grow a resizable home disk to `gb` in all, up to its size's maximum. Wakes an asleep machine, applies while idle with a reboot, and waits for agents to finish. Shrink requests are rejected |
| `template_action` | `{ request }` | Start, open, pause, resume, refresh, sign in, cancel login, save, discard, select or forget a template. `saveRecipe` records tools and packages without allocating a sandbox |
| `developer_targets` | `{ includeMachines? }` | Account defaults, templates and optionally live machines, with connection and enrollment status |
| `sync_developer` | `{ targets, settings, source? }` | Apply new settings or one saved enrollment. Null without a source clears future provisioning. Live machines must be selected individually |
| `sync_template` | `{ source, targets, credentials }` | Upsert a portable package and tool recipe on selected accounts. Optionally enroll the destination copies. Returns the number of accounts |
| `git_identity` | – | Read global Git name and email when explicitly requested |
| `set_api_key` | `{ key, profile, confirm?, oauthClient? }` | Validate the connection before saving it. Warn if the credential reaches none of the tracked machines. An explicit confirmation can retain the prior records for reconnection. Block changes while setup or login is in progress |
| `clear_api_key` | – | Disconnects the selected account and forgets its key. Machines and templates remain with the provider |
| `create_machine` | `{ name, size, template, projects?, options? }` | `options` includes an image reference, optional account-local base for a portable recipe, Org Secrets names and optional GPU. `template: true` starts it from the user's template (the default when there is one; rejects when there is none). Resolves when done (~15–30 s); a `creating` row shows progress meanwhile; at the end T3 Code shows its own "Add backend?" dialog. `projects`: `local_projects` ids, added one after another once it is up (progress in `projects`; a failure notifies) |
| `local_projects` | – | → `{ id, title, path, repoKey, icon: string \| null }[]`: this computer's T3 Code projects that have a git remote (what T3's own "Add to another machine" accepts), pinned first then most recent, read from T3 Code's server with A3Dock's own session. `icon`: favicon as a `data:` URL, null if none (UI shows a letter tile). A project counts as on a machine when one of its `projects` has the same `repoKey` |
| `add_project` | `{ id, projectId }` | adds that project the way T3 Code's "Add to another machine" does: `projectClone.start` on the machine (clone over HTTPS from its remote, registered as a T3 project, progress in T3 Code too), then the branch and committed changes on a fresh clone and its `.env` files via `projects.writeFile`. Resolves once cloned; not a tracked action, the machine's `projects` show progress. A clone GitHub refuses rejects with a pointer to signing in to GitHub on that machine (`sign_in_github`): its git uses the GitHub login made there |
| `wake_machine` | `{ id }` | tries again even right after a failed wake |
| `sleep_machine` | `{ id }` | Reject during active work. Drain connections, request sleep, then confirm the provider state. Disk restores restart processes |
| `open_machine` | `{ id, thread? }` | brings T3 Code forward, into `thread` (an id from `latest_thread`) if given; re-sends the "add to T3 Code" dialog if not paired |
| `pair_machine` | `{ id }` | re-sends T3 Code's "add backend" dialog (secondary "Add to T3 Code again") |
| `sign_in_agent` | `{ id, instanceId }` | instanceId = an `agents` one's with `canSignIn`; resolves `true` once signed in (user finishes in the browser, up to 10 min), `false` when cancelled. Not a tracked action: the machine's `login` shows it |
| `sign_in_github` | `{ id }` | `gh auth login` there (device code in the browser), then `gh auth setup-git`; resolves `true` once signed in, `false` when cancelled; shown in `login` like an agent sign-in (`name` "GitHub", `instanceId` "github") |
| `open_terminal` | `{ id, request? }` | Authenticated browser session. `TerminalRequest` selects a shell, tmux session, custom command, service logs or diagnostics. Omitting it opens a shell |
| `start_base_env` | `{ edit }` | creates the base env VM (from the template if `edit`) and installs the tools there; resolves once it is ready (about 20–30 s), or once discarded meanwhile; `baseEnv` shows `creating` with the step in `detail` until then. One base env operation runs at a time: another rejects with a plain message (e.g. "your base env is still being set up"). While a base env is being set up or saved, or a sign-in is open on it, `set_api_key` and `clear_api_key` reject too. Its checklist is read again every 20 s while the panel is shown |
| `base_env_step` | `{ step }` | runs that checklist step there; resolves `true` when done, `false` when cancelled. `github`, `claude`, `codex` open the sign-in page in the browser (`login` shows it, with GitHub's device code); `ssh` rejects with "Sign in to GitHub first" until GitHub is signed in |
| `cancel_base_env_login` | – | ends the sign-in running there (its step resolves `false`), unless it is already finishing |
| `save_base_env` | – | snapshot as the template, delete the previous template once saved, delete the VM |
| `discard_base_env` | – | deletes the VM without saving, stopping a setup or sign-in first; rejects during a save |
| `delete_template` | – | machines made from it keep running |
| `turn_on_connect` | `{ id }` | turns on T3 Connect with T3's own `t3 connect link` on the machine, then restarts T3 there under A3Dock's supervisor, which starts the tunnel: T3's sign-in page opens in the browser (its code in `login.code`), the user approves it, T3 restarts (no longer cancellable); resolves `true` once other devices can reach it (up to ~15 min), `false` when cancelled; not a tracked action, the machine's `login` shows it. Rejects while an agent works or waits on the user there, before the sign-in and again before the restart (the restart would stop it, or expire the approval it waits on). A sign-in finished before (then an error or a sleep) is still saved there: it goes straight to the restart. "On" means T3 Connect's own reachability check passed, not only a configured tunnel. Details shows "Other devices" with the direct link (where the provider has `publicUrl`) and T3 Connect: Turn on, Repair while `connectProblem` is set, waiting devices with Approve, Turn off |
| `repair_connect` | `{ id }` | restarts T3 there (`boot.sh restart-t3`), which brings T3 Connect's tunnel back, and resolves once T3 Connect's reachability check passes. Rejects while an agent works or waits on the user. Details shows it as Repair beside `connectProblem` |
| `turn_off_connect` | `{ id }` | wakes it, unlinks T3 Connect there (`POST /api/connect/unlink`); the sign-in stays saved, so `turn_on_connect` later needs no browser |
| `connect_status` | `{ id }` | → `{ on, reachable, problem, waiting: { code, client }[] }`: T3 Connect checked now through T3 Connect itself, with the devices it holds for approval. Never wakes it: rejects while it isn't running |
| `approve_connect_device` | `{ id, code }` | lets in the waiting device showing `code` (`t3 auth connect-device approve`) |
| `pair_device` | `{ id }` | → `{ pairingUrl, appLink, expiresAt, qr: { size, modules } }`. Wakes it, opens its direct link if needed (an Agent37 public port on T3's port, random slug, kept in the record) and makes a one-time T3 pairing code for it (`t3 auth pairing create --ttl 15m --base-url <address>`). `qr` is the pairing URL's QR code, `size`² modules row by row, "1" dark. Rejects for providers without `publicUrl` |
| `close_direct_link` | `{ id }` | deletes the public address; devices paired through it lose access. Wakes the machine only where its gateway must be told |
| `enable_mcp` | `{ id }` | → the MCP URL. Wakes it, opens a public address for the guest gateway and checks T3 names it in its OAuth metadata. Rejects for providers without `mcpAccess` |
| `disable_mcp` | `{ id }` | takes that address down; wakes the machine only where its gateway must be told |
| `mcp_sign_in` | `{ id }` | → `{ code, expiresAt }`: a one-time code for the sign-in page the MCP client opens. Wakes it |
| `cancel_login` | `{ id }` | ends the sign-in running there (`login`): stops it on the machine, and its keeping the machine awake |
| `keep_awake` | `{ id, minutes }` | keeps the machine up that long even unused (`null`: until stopped, i.e. no auto sleep; 0 ends it; "Sleep now" ends it too); wakes it if asleep; enforced on the machine, so it holds with the laptop closed. Details has an **Auto sleep** switch (on = `!keepAwakeForever`; off → `null`, on → `0`) and, while auto sleep is on, a one-time "Stay awake for…" (15m · 30m · 1h · 2h) that runs out by itself, with Stop (`0`) while `keepAwakeUntil` is set |
| `resize_machine` | `{ id, size }` | Set a work profile. Wait for an idle guest before changing VM, container, session or workload limits |
| `delete_machine` | `{ id, discard? }` | Confirm in the UI. Active work or an unknown state requires a separate discard confirmation. The background queue retries until deletion is confirmed. A retired T3 pairing keeps its address reserved. Earlier direct SSH attachments detach without deleting the host |
| `latest_thread` | `{ id }` | → thread id or null: the machine's most recent non-subagent thread; never wakes it. The details footer reads “Open last thread in T3 Code” (“Open T3 Code” if none) and calls `open_machine` with that id |
| `get_machine_details` | `{ id }` | → `MachineDetails`; should work while asleep (from cache / the provider API, without waking it). Rejection = toast, last data stays |
| `add_mcp` | `{ client }` | `"claudeCode" \| "codex"`: registers A3Dock as an MCP server in that CLI's config so its agents can control A3Dock; resolves when done, then `UiState.mcp[client]` is `true` |
| `update_settings` | `{ settings }` | full settings object |
| `open_url` | `{ url }` | opens an `https:` page in the default browser (reject anything else). The webview doesn't follow links: the UI uses it for the Agent37 dashboard, billing, and a sign-in's page |
| `setup_action` | `{ action }` | `"installT3" \| "recheck"` |
| `quit_app` | – | |

The default idle delay is 3 minutes. `idleMinutes` accepts 1–1440. A long rate-limit wait can shorten the target to 30 seconds. Display `sleepWarning` until the provider confirms the transition. Show estimated costs as estimates and distinguish an unavailable meter from a confirmed zero. Account and machine limits reset on UTC month boundaries.

Display home storage usage and pressure on every machine. Resizable home disks start at 10 GB (small) or 20 GB (large) and grow by 5 GB while idle over 80% use, up to 30 GB (small) or 60 GB (large). Users can add space to a resizable home disk up to the same maximum, or explicitly grow an eligible separate data disk. Moving a machine to large grows its disk to at least 20 GB. Disks never shrink. A monthly budget is available with provider charges or an estimate. Show prepaid balances only when returned. See [providers.md](providers.md).
