import { APP_NAME } from "./cloud";
import type { AccountView, Catalog, Choice, Developer, LaunchOptions, Profile, Provider, ProviderId, Target, TemplateAction, TerminalRequest } from "./cloud";

/**
 * apiKey: no connected provider yet (set_api_key).
 * installT3: T3 Code's desktop app isn't on this computer.
 */
export type Setup = "starting" | "ready" | "apiKey" | "installT3";

/** set_api_key rejects with a message starting so when the key reaches none of the machines A3Dock tracks (another workspace's); `confirm: true` takes it anyway. */
export const OTHER_WORKSPACE = `None of your ${APP_NAME} machines are in this key's workspace`;

export type MachineState =
  | "working"
  | "idle"
  | "sleeping"
  | "asleep"
  | "waking"
  | "creating"
  | "missing"
  | "unknown";

/** The two VM sizes A3Dock offers. */
export type SizeId = "small" | "large";

export interface MachineView {
  provider: ProviderId;
  detachOnly: boolean;
  workload: boolean;
  sleepWarning: string | null;
  budgetWarning: string | null;
  monthCost: number | null;
  dataDiskGib: number | null;
  id: string;
  name: string;
  size: SizeId;
  sizeSelected: boolean;
  state: MachineState;
  detail: string;
  wakeError: string | null; // why the last wake failed, in plain words, until one succeeds or T3 answers anyway; not while it wakes again
  countdown: Countdown | null; // set while `detail` counts down
  paired: boolean;
  agents: AgentLogin[]; // its agents whose sign-in is known
  needsSignIn: boolean; // no agent there is signed in: offer a sign-in for those it `canSignIn`
  login: MachineLogin | null; // a browser sign-in A3Dock runs there
  t3Version: string; // "" while unknown
  projects: MachineProject[]; // its T3 projects as last seen (never wakes it), then those being added
  keepAwakeUntil: number | null; // when a "keep awake" runs out (unix ms); null when off or until stopped
  keepAwakeForever: boolean; // kept awake until someone stops it: no auto sleep
  waiting: boolean; // an agent there waits on the user: a resize waits until it next goes idle
  connect: boolean; // T3 Connect is on: the user's other devices reach it with their T3 account
  connectProblem: string | null; // why other devices can't reach it through T3 Connect, as last checked; null when fine or unknown
  directLink: boolean; // its direct link is open: other devices pair with it at its public address (providers with `publicUrl`)
  mcpUrl: string | null; // its public MCP address, while outside MCP access is on (providers with `mcpAccess`)
  disk: DiskView | null; // null while unknown
  github: boolean | null; // `gh` is signed in there; null while unknown
  fromTemplate: boolean; // created from the user's base env template
}

/**
 * The machine's billed disk (its home folder). A3Dock grows it on its own, only while the machine
 * is idle, by DISK_STEP_GB up to maxGb, once it is over 80% full. The user can add space too
 * (resize_disk), and a machine moved onto a larger size gets at least that size's disk.
 */
export interface DiskView {
  usedGb: number;
  sizeGb: number;
  maxGb: number; // 30 small, 60 large, or sizeGb if more
  resizable: boolean; // A3Dock sizes this disk: the user can add space up to maxGb
  wantedGb: number | null; // the size the user asked for, until the machine is idle long enough to grow onto it
  /**
   * nearlyFull: over 95% while it's in use: A3Dock grows it (a reboot) only once nobody is using it.
   * atMax: at maxGb and over 80% full: it can't grow any further.
   * growing: being grown right now (the VM reboots).
   * null: fine, or a grow is queued for the next idle moment.
   */
  warning: "nearlyFull" | "atMax" | "growing" | null;
}

/** An agent provider on a machine: T3's `instanceId` picks it, its display `name` (the user's to edit) shows it. */
export interface AgentRef {
  instanceId: string;
  name: string;
}

export interface AgentLogin extends AgentRef {
  signedIn: boolean;
  canSignIn: boolean; // A3Dock can sign it in there (T3's default Claude and Codex)
}

/** A sign-in A3Dock runs on a machine: an agent's (`instanceId` as in `agents`), or T3 Connect's (`instanceId` null). */
export interface MachineLogin {
  instanceId: string | null;
  name: string; // the agent's display name, or "T3 Connect"
  // browser: its page is open, the user approves it there; finishing: signed in, no longer cancellable
  step: "waking" | "starting" | "browser" | "finishing";
  /** the device code to type into the page, when the tool shows one (`gh auth login` does) */
  code?: string | null;
  /** the sign-in page once it is open, to open again when the browser tab was missed */
  url?: string | null;
}

/** T3 Connect on a running machine, checked now (`connect_status`). */
export interface ConnectStatus {
  on: boolean;
  reachable: boolean | null; // other devices reach it now; null while off or when its T3 can't tell
  problem: string | null; // why they don't, in T3's words
  waiting: { code: string; client: string }[]; // devices T3 Connect holds until approved here
}

/** A one-time code for the sign-in page an outside MCP client opens (`mcp_sign_in`). */
export interface McpSignIn {
  code: string;
  expiresAt: string;
}

/** A one-time pairing for another device at the machine's public address (`pair_device`). */
export interface DevicePairing {
  pairingUrl: string; // https://…/pair#token=…: what the phone scans or opens
  appLink: string; // t3code://pair?pairingUrl=…
  expiresAt: string; // ISO 8601; the code works once, until then
  qr: { size: number; modules: string }; // size × size modules, row by row, "1" dark
}

export interface MachineProject {
  id: string; // T3's project id on the machine; while A3Dock adds it, the local project's id
  title: string;
  repoKey: string | null; // T3's repository key: the same repo has it on every machine
  status: string | null; // set while A3Dock adds it: clone progress as T3 Code words it
}

/** A T3 Code project on this computer that can go to a machine (it has a git remote). */
export interface LocalProject {
  id: string;
  title: string;
  path: string;
  repoKey: string;
  icon: string | null; // data: URL of the project's favicon in T3 Code
}

/** `detail` as `template` with `{left}` filled in: the time left until `endsAt` (unix ms). */
export interface Countdown {
  template: string;
  endsAt: number;
}

export interface Settings {
  startAtLogin: boolean;
  idleMinutes: number;
  sleepOnLimit: boolean;
  monthlyLimit: number | null;
  hourlyRate: number | null;
  machineLimits: Record<string, number>;
}

export interface Size {
  id: SizeId;
  spec: string; // "2 vCPU · 4 GB"
  hourly: number | null; // published compute price, when the adapter has one
  diskGb: number | null; // the disk a new machine of this size gets, where the provider makes the disk asked for
}

export type McpClient = "claudeCode" | "codex";

/** The user's one base env template: a snapshot of a VM they set up, without T3. */
export interface TemplateView {
  savedAt: number; // unix ms
  sizeGb: number; // allocated storage
  monthly: number; // dollars per month for storing it
  diskGb: number; // machines made from it start with at least this disk
}

/** A step of the base env checklist. */
export type BaseEnvStepId = "github" | "ssh" | "claude" | "codex";

export interface BaseEnvStep {
  id: BaseEnvStepId;
  label: string; // "GitHub", "SSH key for GitHub", "Claude Code", "Codex"
  done: boolean | null; // null while unknown (checking)
  detail: string | null; // e.g. the signed-in account, or the key's fingerprint
}

/**
 * The setup VM the user prepares their template on: created by start_base_env, gone after
 * save_base_env or discard_base_env. Has no T3 on it. Only one at a time.
 */
export interface BaseEnvView {
  id: string; // the setup instance id, "" while creating
  /** creating: VM starting (detail = step); ready: the checklist works; saving: snapshot running; failed: see detail */
  state: "creating" | "ready" | "saving" | "failed";
  detail: string;
  fromTemplate: boolean; // editing the existing template rather than starting fresh
  size: SizeId;
  steps: BaseEnvStep[];
  /** a sign-in running on it, as for machines; the device code to type in, when the tool shows one */
  login: { step: BaseEnvStepId; phase: "starting" | "browser" | "finishing"; code: string | null; url: string | null } | null;
  hourly: number; // what it costs while it exists (it never sleeps)
}

export interface Account {
  balance: number; // dollars in the prepaid wallet
  autoTopUp: boolean | null;
}

export interface UiState {
  providers: Provider[];
  activeProfile: Profile | null;
  connection: string | null;
  activeProvider: Provider | null;
  accounts: AccountView[];
  appName: string;
  oauthClientId: string | null;
  catalog: Catalog;
  templateBusy: boolean;
  checklist: Pick<BaseEnvView, "steps" | "login">;
  setup: Setup;
  setupBusy: boolean;
  account: Account | null;
  machines: MachineView[];
  /** dollars, all of this workspace's A3Dock machines and the template; deleted machines included in their period */
  costs: { today: number; month: number; current: boolean; source: "billed" | "estimated" | null };
  settings: Settings;
  sizes: Size[];
  diskMonthlyPerGb: number | null;
  template: TemplateView | null;
  baseEnv: BaseEnvView | null;
  /** null = that CLI isn't installed */
  mcp: Record<McpClient, boolean | null>;
}

export interface MachineDetails {
  id: string;
  costToday: number;
  costMonth: number;
  awakeSecsToday: number;
  createdAt: number; // unix secs
}

export type SetupAction = "installT3" | "recheck";

export interface Commands {
  get_state: [undefined, UiState];
  /** Validate a provider connection before saving it. Protect saved workspace bindings. */
  set_api_key: [{ key: string; profile: Profile; confirm?: boolean; oauthClient?: string }, void];
  select_account: [{ id: string }, void];
  listening_ports: [{ id: string }, number[]];
  open_preview: [{ id: string; port: number }, void];
  template_action: [{ request: TemplateAction }, void];
  developer_targets: [undefined | { includeMachines: boolean }, Choice[]];
  sync_template: [{ source: Target; targets: Target[]; credentials: boolean }, number];
  sync_developer: [{ targets: Target[]; settings: Developer | null; source?: Target }, number];
  git_identity: [undefined, [string, string]];
  /** Disconnect this profile and forget its credential. Remote resources remain with the provider. */
  clear_api_key: [undefined, void];
  /** template: true = start from the user's template (the default when they have one) */
  create_machine: [{ name: string; size: SizeId; template: boolean; projects?: string[]; options?: LaunchOptions }, void]; // projects: LocalProject ids to add once up
  local_projects: [undefined, LocalProject[]]; // pinned first, then most recent
  add_project: [{ id: string; projectId: string }, void]; // resolves once cloned
  wake_machine: [{ id: string }, void];
  sleep_machine: [{ id: string }, void];
  open_machine: [{ id: string; thread?: string }, void];
  pair_machine: [{ id: string }, void];
  delete_machine: [{ id: string; discard?: boolean }, void];
  resize_machine: [{ id: string; size: SizeId }, void];
  grow_disk: [{ id: string; gib: number }, void];
  resize_disk: [{ id: string; gb: number }, void]; // the home disk, gb in all: grows once idle, waking it first if asleep; never shrinks
  keep_awake: [{ id: string; minutes: number | null }, void]; // null: until stopped; 0: stop
  sign_in_agent: [{ id: string; instanceId: string }, boolean]; // false: cancelled
  sign_in_github: [{ id: string }, boolean]; // `gh auth login` on that machine; false: cancelled
  turn_on_connect: [{ id: string }, boolean]; // resolves once reachable, after the browser sign-in; false: cancelled
  repair_connect: [{ id: string }, void]; // restarts T3 there to bring the tunnel back; resolves once reachable
  turn_off_connect: [{ id: string }, void]; // keeps the sign-in: turning it on again needs no browser
  connect_status: [{ id: string }, ConnectStatus]; // never wakes it: rejects while it isn't running
  approve_connect_device: [{ id: string; code: string }, void];
  pair_device: [{ id: string }, DevicePairing]; // wakes it; opens the direct link if needed
  close_direct_link: [{ id: string }, void]; // takes the public address down
  enable_mcp: [{ id: string }, string]; // wakes it; gives its MCP server a public URL
  disable_mcp: [{ id: string }, void];
  mcp_sign_in: [{ id: string }, McpSignIn]; // wakes it; a one-time code for the sign-in page
  cancel_login: [{ id: string }, void];
  /** Opens an authenticated browser terminal. */
  open_terminal: [{ id: string; request?: TerminalRequest }, void];
  latest_thread: [{ id: string }, string | null]; // thread id
  get_machine_details: [{ id: string }, MachineDetails];
  /** Creates the setup VM: fresh Ubuntu, or from the template when there is one and `edit` is true. */
  start_base_env: [{ edit: boolean }, void];
  /** Runs that step on the base env. github/claude/codex: the tool's own login; ssh: makes a key there and adds it to GitHub with gh. false: cancelled */
  base_env_step: [{ step: BaseEnvStepId }, boolean];
  cancel_base_env_login: [undefined, void];
  /** Saves the base env as the template (replacing the old one once the new one is saved), then deletes the VM. */
  save_base_env: [undefined, void];
  /** Deletes the base env VM without saving. */
  discard_base_env: [undefined, void];
  /** Deletes the template; machines made from it keep running. */
  delete_template: [undefined, void];
  add_mcp: [{ client: McpClient }, void];
  update_settings: [{ settings: Settings }, void];
  /** Opens an https page in the default browser: the webview doesn't follow links itself. */
  open_url: [{ url: string }, void];
  setup_action: [{ action: SetupAction }, void];
  quit_app: [undefined, void];
}

export type CommandName = keyof Commands;
export type CommandArgs<C extends CommandName> = Commands[C][0];
export type CommandResult<C extends CommandName> = Commands[C][1];
