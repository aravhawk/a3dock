# UI ↔ backend contract

The UI is one frameless popover window (label `panel`, 380×560, fixed size) opened from the tray icon. It hides when it loses focus. Backend: `src-tauri/src/tray.rs`.

## Accounts and capabilities

The checked contract is in [types.ts](../src/types.ts) and [cloud.ts](../src/cloud.ts). `providers` is the shared catalog. `activeProvider` includes endpoint-specific overrides for the current account. A compatible E2B host may accept named templates without offering the image builder.

`accounts` has nonsecret profiles, readiness, awake counts and billing warnings. `activeProfile` selects the displayed account. Machine IDs and template references are account-local. Changing the selection remounts the active panel. `catalog` holds images, the default reference and any in-progress setup VM. `templateBusy` locks conflicting operations. Credentials and developer profile values never appear in state events.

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
  id: string;          // never changes (provider instance id), "" while creating
  name: string;
  size: "small" | "large"; // VMs: small 2 vCPU / 4 GB, large 4 vCPU / 8 GB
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
           code?: string | null } | null;
                       // code: the device code to type into the page, when the tool shows one
                       // (`gh auth login` does): shown big with Copy. May be left out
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
  disk: {              // its billed disk (the home folder); null while unknown
    usedGb: number; sizeGb: number; maxGb: number; // maxGb = 30
    warning: "nearlyFull" | "atMax" | "growing" | null;
                       // nearlyFull: over 95% while it's in use (A3Dock grows it, a reboot, only once nobody is using it);
                       // atMax: 30 GB and over 80% full; growing: being grown now (the VM reboots).
                       // usedGb: of /root, as the watchdog last read it (GB of 10^9 bytes); sizeGb: the
                       // billed disk. null until the machine was first read running
  } | null;
  github: boolean | null; // gh is signed in there; null while unknown. Not signed in → "Sign in" (sign_in_github)
  fromTemplate: boolean;  // created from the user's base env template
}

interface UiState {
  appName: string;
  providers: Provider[];
  activeProvider: Provider | null;
  activeProfile: Profile | null;
  accounts: AccountView[];
  oauthClientId: string | null;
  catalog: Catalog;
  templateBusy: boolean;
  setup: Setup;
  setupBusy: boolean;              // an install / sign-in started from the UI is running
  account: { workspace: string | null; balance: number; autoTopUp: boolean } | null; // Agent37 wallet
  machines: MachineView[];
  costs: { today: number; month: number; current: boolean; source: "billed" | "estimated" | null }; // dollars, A3Dock's machines (deleted ones included in their period),
                                   // the base env VM and the template's storage, by UTC day as Agent37 bills (settling within 2 h).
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
  sizes: { id: "small" | "large"; spec: string; hourly: number }[]; // {id:"small", spec:"2 vCPU · 4 GB", hourly:0.0151}
  diskMonthlyPerGb: number;        // 0.08: disk bills while asleep too
  template: { savedAt: number; sizeGb: number; monthly: number; diskGb: number } | null;
                                   // the user's one base env template; null: none yet → the list offers "Set up your base env"
  baseEnv: BaseEnvView | null;     // the setup VM, while one exists (see below)
  mcp: { claudeCode: boolean | null; codex: boolean | null };
                                   // A3Dock registered as an MCP server in that CLI; null = CLI not installed
                                   // (Settings → "Coding agents" disables its button with a hint)
}
```

### Base env

The user's template is made on a setup VM, the base env: a plain Ubuntu VM (or one made from the current template, to edit it) with no T3 on it. A checklist walks the user through signing in there; then "Save as template" snapshots it and deletes it. Machines are made from the template, then A3Dock installs T3 on them. One template per user: a save makes a new one and deletes the old one once the new one is saved.

```ts
interface BaseEnvView {
  id: string;                                   // Agent37 instance id, "" while creating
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

## Commands (`invoke(name, args)`), all reject with a string message on failure (Agent37's refusals in plain words)

| command | args | notes |
|---|---|---|
| `get_state` | – | Returns the current account view and catalog |
| `select_account` | `{ id }` | Select a connected `provider/account` without stopping other accounts |
| `listening_ports` | `{ id }` | Find dev ports on demand |
| `open_preview` | `{ id, port }` | Open a local HTTP and WebSocket preview |
| `grow_disk` | `{ id, gib }` | Grow an eligible running data disk without a reboot. Shrink requests are rejected |
| `template_action` | `{ request }` | Actions are `start`, `open`, `pause`, `save`, `discard` and `select` |
| `developer_targets` | – | Account and template references with a boolean indicating enrollment |
| `sync_developer` | `{ targets, settings }` | Set or clear launch provisioning for the chosen references. Returns the count. Null clears it |
| `git_identity` | – | Read global Git name and email when explicitly requested |
| `set_api_key` | `{ key, profile, confirm?, oauthClient? }` | Validates and saves the selected connection. For Agent37, with machines tracked (in the saved state), the key must reach one of them: a key for another workspace rejects with a message starting `None of your A3Dock machines are in this key's Agent37 workspace` (`OTHER_WORKSPACE` in types.ts), and the UI offers to use it anyway with `confirm: true`. Under such a key no machine shows as deleted and no pending delete is dropped: their rows read "Not in this key's Agent37 workspace" until a key for their workspace is set again. Rejects while the base env is being set up or saved, or a sign-in is open on it. When the new key's workspace has none of the base env's records, they are set aside (template null) and a notification names the template |
| `clear_api_key` | – | Disconnects the selected account and forgets its key. Machines and templates remain with the provider |
| `create_machine` | `{ name, size, template, projects?, options? }` | `options` includes an image reference, Org Secrets names and optional GPU. `template: true` starts it from the user's template (the default when there is one; rejects when there is none). Resolves when done (~15–30 s); a `creating` row shows progress meanwhile; at the end T3 Code shows its own "Add backend?" dialog. `projects`: `local_projects` ids, added one after another once it is up (progress in `projects`; a failure notifies) |
| `local_projects` | – | → `{ id, title, path, repoKey, icon: string \| null }[]`: this computer's T3 Code projects that have a git remote (what T3's own "Add to another machine" accepts), pinned first then most recent, read from T3 Code's server with A3Dock's own session. `icon`: favicon as a `data:` URL, null if none (UI shows a letter tile). A project counts as on a machine when one of its `projects` has the same `repoKey` |
| `add_project` | `{ id, projectId }` | adds that project the way T3 Code's "Add to another machine" does: `projectClone.start` on the machine (clone over HTTPS from its remote, registered as a T3 project, progress in T3 Code too), then the branch and committed changes on a fresh clone and its `.env` files via `projects.writeFile`. Resolves once cloned; not a tracked action, the machine's `projects` show progress. A clone GitHub refuses rejects with a pointer to signing in to GitHub on that machine (`sign_in_github`): its git uses the GitHub login made there |
| `wake_machine` | `{ id }` | tries again even right after a failed wake |
| `sleep_machine` | `{ id }` | drains it; it sleeps on Agent37 a few seconds later. Rejects with "an agent is working" mid-turn; a run waiting only on the user does sleep, and the approval it waits on survives (Agent37 keeps memory) unless the next wake boots cold |
| `open_machine` | `{ id, thread? }` | brings T3 Code forward, into `thread` (an id from `latest_thread`) if given; re-sends the "add to T3 Code" dialog if not paired |
| `pair_machine` | `{ id }` | re-sends T3 Code's "add backend" dialog (secondary "Add to T3 Code again") |
| `sign_in_agent` | `{ id, instanceId }` | instanceId = an `agents` one's with `canSignIn`; resolves `true` once signed in (user finishes in the browser, up to 10 min), `false` when cancelled. Not a tracked action: the machine's `login` shows it |
| `sign_in_github` | `{ id }` | `gh auth login` there (device code in the browser), then `gh auth setup-git`; resolves `true` once signed in, `false` when cancelled; shown in `login` like an agent sign-in (`name` "GitHub", `instanceId` "github") |
| `open_terminal` | `{ id }` | a machine's or the base env's id: opens a shell there in the system terminal (Terminal.app on macOS), over Agent37's SSH with `a3dock` as the ProxyCommand |
| `start_base_env` | `{ edit }` | creates the base env VM (from the template if `edit`) and installs the tools there; resolves once it is ready (about 20–30 s), or once discarded meanwhile; `baseEnv` shows `creating` with the step in `detail` until then. One base env operation runs at a time: another rejects with a plain message (e.g. "your base env is still being set up"). While a base env is being set up or saved, or a sign-in is open on it, `set_api_key` and `clear_api_key` reject too. Its checklist is read again every 20 s while the panel is shown |
| `base_env_step` | `{ step }` | runs that checklist step there; resolves `true` when done, `false` when cancelled. `github`, `claude`, `codex` open the sign-in page in the browser (`login` shows it, with GitHub's device code); `ssh` rejects with "Sign in to GitHub first" until GitHub is signed in |
| `cancel_base_env_login` | – | ends the sign-in running there (its step resolves `false`), unless it is already finishing |
| `save_base_env` | – | snapshot as the template, delete the previous template once saved, delete the VM |
| `discard_base_env` | – | deletes the VM without saving, stopping a setup or sign-in first; rejects during a save |
| `delete_template` | – | machines made from it keep running |
| `turn_on_connect` | `{ id }` | turns on T3 Connect with T3's own `t3 connect link` on the machine, then restarts T3 there under A3Dock's supervisor, which starts the tunnel: T3's sign-in page opens in the browser (its code in `login.code`), the user approves it, T3 restarts (no longer cancellable); resolves `true` once other devices can reach it (up to ~15 min), `false` when cancelled; not a tracked action, the machine's `login` shows it. Rejects while an agent works or waits on the user there, before the sign-in and again before the restart (the restart would stop it, or expire the approval it waits on). Details shows "other devices · T3 Connect" with Turn on, or "on" |
| `cancel_login` | `{ id }` | ends the sign-in running there (`login`): stops it on the machine, and its keeping the machine awake |
| `keep_awake` | `{ id, minutes }` | keeps the machine up that long even unused (`null`: until stopped, i.e. no auto sleep; 0 ends it; "Sleep now" ends it too); wakes it if asleep; enforced on the machine, so it holds with the laptop closed. Details has an **Auto sleep** switch (on = `!keepAwakeForever`; off → `null`, on → `0`) and, while auto sleep is on, a one-time "Stay awake for…" (15m · 30m · 1h · 2h) that runs out by itself, with Stop (`0`) while `keepAwakeUntil` is set |
| `resize_machine` | `{ id, size }` | Agent37 resizes only an awake VM, and the resize reboots it (T3 back in ~10 s). Idle or asleep: resized now (woken first if asleep), keeping a "keep awake"; working (an agent or a build), or an agent there waits on the user: resized once it next goes idle, never mid-turn. Resolves once resized, or once the resize is queued |
| `delete_machine` | `{ id, discard? }` | permanent; UI must confirm first. Rejects while an agent or build works on it, or while its state can't be told yet (e.g. mid-wake); then offer "Delete anyway" = `discard: true`. An agent there waiting on the user doesn't stop it. T3 Code cannot be told to forget a backend, so deleting a paired machine brings T3 Code to the front with a notification naming the entry to remove under Settings → Environments. Its local port is never given to another machine, so that entry can't reach one. Resolves once the machine is gone here; its instance is deleted on Agent37 in the background until Agent37 confirms (retried, also across launches) |
| `latest_thread` | `{ id }` | → thread id or null: the machine's most recent non-subagent thread; never wakes it. The details footer reads “Open last thread in T3 Code” (“Open T3 Code” if none) and calls `open_machine` with that id |
| `get_machine_details` | `{ id }` | → `MachineDetails`; should work while asleep (from cache / the Agent37 API, without waking it). Rejection = toast, last data stays |
| `add_mcp` | `{ client }` | `"claudeCode" \| "codex"`: registers A3Dock as an MCP server in that CLI's config so its agents can control A3Dock; resolves when done, then `UiState.mcp[client]` is `true` |
| `update_settings` | `{ settings }` | full settings object |
| `open_url` | `{ url }` | opens an `https:` page in the default browser (reject anything else). The webview doesn't follow links: the UI uses it for the Agent37 dashboard, billing, and a sign-in's page |
| `setup_action` | `{ action }` | `"installT3" \| "recheck"` |
| `quit_app` | – | |

The default idle delay is 3 minutes. `idleMinutes` accepts 1–1440. A long rate-limit wait can shorten the target to 30 seconds. Display `sleepWarning` until the provider confirms the transition. Show estimated costs as estimates and distinguish an unavailable meter from a confirmed zero. Account and machine limits reset on UTC month boundaries.

Agent37 disks start at 10 GB or the template size and grow by 5 GB up to 30 GB while idle once over 80% full. Hide disk growth and wallet controls on providers without those capabilities. See [providers.md](providers.md) for the matrix.
