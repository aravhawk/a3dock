// Browser-only stand-in for the Tauri backend so `bun run dev` works without Tauri.
// URL params shape the starting state:
//   ?setup=apiKey|installT3|starting  (&busy=1)
//   ?machines=0|many|<count>          many: every state, disk warnings, a wake error, a creating row
//   ?template=1                       the user has a base env template
//   ?baseEnv=creating|ready|saving|failed|login   a base env already exists (login: a sign-in with a device code)
//   ?mcp=mixed                        Claude Code added, Codex not installed
//   ?projects=0|error                 T3 Code has no projects with a remote / listing them fails
// A key starting with "sk_live_" is accepted; "sk_live_other…" is another workspace's (needs confirm).
import type { Backend } from "./api";
import { accountId, APP_NAME, defaultProfile, providers, providerFor, type Profile, type ProviderId } from "./cloud";
import { OTHER_WORKSPACE } from "./types";
import type {
  BaseEnvStep,
  BaseEnvStepId,
  BaseEnvView,
  CommandArgs,
  CommandName,
  LocalProject,
  MachineDetails,
  MachineProject,
  MachineView,
  Setup,
  UiState,
} from "./types";

type Seed = Pick<MachineView, "id" | "name" | "size" | "state" | "detail" | "paired"> & Partial<MachineView>;

/** T3's default Claude and Codex instances (those A3Dock signs in), both signed in or neither. */
const agents = (signedIn: boolean): Pick<MachineView, "agents" | "needsSignIn"> => ({
  agents: [
    { instanceId: "claudeAgent", name: "Claude", signedIn, canSignIn: true },
    { instanceId: "codex", name: "Codex", signedIn, canSignIn: true },
  ],
  needsSignIn: !signedIn,
});

const disk = (usedGb: number, sizeGb: number, warning: NonNullable<MachineView["disk"]>["warning"] = null, maxGb = 30) => ({
  usedGb,
  sizeGb,
  maxGb: Math.max(maxGb, sizeGb),
  warning,
  resizable: true,
  wantedGb: null as number | null,
});

const machine = (m: Seed): MachineView => ({
  provider: providers[0].id,
  detachOnly: false,
  workload: false,
  budgetWarning: null, sleepWarning: null, monthCost: null, dataDiskGib: null,
  wakeError: null,
  countdown: null,
  ...agents(true),
  login: null,
  t3Version: "0.0.21",
  projects: [],
  keepAwakeUntil: null,
  keepAwakeForever: false,
  waiting: false,
  connect: false,
  connectProblem: null,
  directLink: false,
  mcpUrl: null,
  disk: disk(4.1, 10),
  github: true,
  fromTemplate: false,
  sizeSelected: true,
  ...m,
});

const onMachine = (title: string, repoKey: string): MachineProject => ({ id: title, title, repoKey, status: null });

/** T3 Code's projects with a git remote: pinned first, then most recent; most have no favicon. */
const LOCAL_PROJECTS: LocalProject[] = [
  { id: "p1", title: "t3code", path: "/Users/you/Documents/Dev/t3code", repoKey: "github.com/pingdotgg/t3code", icon: null },
  { id: "p2", title: "website", path: "/Users/you/Documents/Dev/website", repoKey: "github.com/you/website", icon: null },
  { id: "p3", title: "acme", path: "/Users/you/Documents/Dev/acme", repoKey: "github.com/you/acme", icon: null },
  { id: "p4", title: "dotfiles", path: "/Users/you/dotfiles", repoKey: "github.com/you/dotfiles", icon: null },
];

/** An idle machine's detail: sleeps 3 minutes from now. */
const idle = () => ({ detail: "Idle · sleeps in 3m", countdown: { template: "Idle · sleeps in {left}", endsAt: Date.now() + 3 * 60_000 } });

/** Looks like a QR code, for the browser preview only: the app gets a real one from Rust. */
const mockQr = (text: string) => {
  const size = 29;
  let h = 0;
  for (const c of text) h = (h * 31 + c.charCodeAt(0)) >>> 0;
  const finder = (x: number, y: number) => {
    const fx = x < 7 ? x : x >= size - 7 ? x - (size - 7) : -1;
    const fy = y < 7 ? y : y >= size - 7 ? y - (size - 7) : -1;
    if (fx < 0 || fy < 0 || (x >= size - 7 && y >= size - 7)) return null;
    const ring = Math.max(Math.abs(fx - 3), Math.abs(fy - 3));
    return ring !== 2;
  };
  let modules = "";
  for (let y = 0; y < size; y++)
    for (let x = 0; x < size; x++) {
      const f = finder(x, y);
      h = (h * 1103515245 + 12345) >>> 0;
      modules += (f ?? (h >>> 16) % 2 === 0) ? "1" : "0";
    }
  return { size, modules };
};

const WAKING = { state: "waking", detail: "Waking up…", wakeError: null, countdown: null } as const;

/** Kept awake until `endsAt` (unix ms). */
const keptAwake = (endsAt: number) => ({
  state: "idle" as const,
  keepAwakeForever: false,
  keepAwakeUntil: endsAt,
  detail: "Kept awake",
  countdown: { template: "Kept awake · {left} left", endsAt },
});

const seedMachines = (): MachineView[] => [
  // first: asleep until its T3 Code sends a turn
  machine({
    id: "inst_e4d1",
    name: "devbox",
    size: "small",
    state: "asleep",
    detail: "Asleep",
    paired: true,
    projects: [onMachine("acme", "github.com/you/acme")],
    fromTemplate: true,
  }),
  machine({
    id: "inst_7f2a",
    name: "t3-main",
    size: "large",
    state: "working",
    detail: "Working · 2 threads · 3 subagents",
    paired: true,
    projects: [onMachine("t3code", "github.com/pingdotgg/t3code"), onMachine("website", "github.com/you/website")],
    connect: true,
    disk: disk(11.8, 15),
  }),
  machine({
    id: "inst_19c0",
    name: "side-quest",
    size: "small",
    state: "idle",
    ...idle(),
    paired: true,
    ...agents(false),
    github: false,
  }),
  machine({
    id: "inst_02bb",
    name: "scratch",
    size: "small",
    state: "idle",
    detail: "Idle · not in T3 Code yet",
    paired: false,
    disk: null,
    github: null,
  }),
];

const manyExtra = (): MachineView[] => [
  machine({ id: "inst_aa01", name: "docs-site", size: "small", state: "waking", detail: "Waking up…", paired: true }),
  machine({
    id: "inst_aa02",
    name: "infra",
    size: "small",
    state: "asleep",
    detail: "Asleep",
    wakeError: "Your provider balance is empty. Add funds, then try again.",
    paired: true,
    projects: [onMachine("website", "github.com/you/website")],
  }),
  machine({
    id: "inst_aa03",
    name: "monorepo-build",
    size: "large",
    state: "working",
    detail: "Working · 1 thread",
    paired: true,
    projects: [onMachine("acme", "github.com/you/acme")],
    disk: disk(19.4, 20, "nearlyFull"),
  }),
  machine({
    id: "inst_aa04",
    name: "data-pipeline",
    size: "large",
    state: "idle",
    ...idle(),
    paired: true,
    projects: [onMachine("acme", "github.com/you/acme")],
    disk: disk(26.7, 30, "atMax"),
  }),
  machine({
    id: "inst_aa05",
    name: "ml-experiments",
    size: "small",
    state: "waking",
    detail: "Restarting…",
    paired: true,
    projects: [onMachine("acme", "github.com/you/acme")],
    disk: disk(8.6, 10, "growing"),
  }),
  machine({ id: "inst_aa06", name: "old-spike", size: "small", state: "missing", detail: "Deleted by provider", paired: true, disk: null }),
  machine({ id: "", name: "new-api", size: "small", state: "creating", detail: "Installing T3 Code…", paired: false, disk: null, github: null }),
];

/** Per-machine extras get_machine_details adds on top of MachineView. */
const seedDetails: Record<string, { awake: number; month: number; days: number }> = {
  inst_7f2a: { awake: 8040, month: 3.61, days: 13 },
  inst_19c0: { awake: 1260, month: 0.94, days: 4 },
  inst_e4d1: { awake: 0, month: 1.87, days: 30 },
};

const HOURLY = { small: 0.0151, large: 0.0302 };

const STEP_LABELS: Record<BaseEnvStepId, string> = {
  github: "GitHub",
  ssh: "SSH key for GitHub",
  claude: "Claude Code",
  codex: "Codex",
};

const STEP_DONE: Record<BaseEnvStepId, string> = {
  github: "Signed in as you",
  ssh: "SHA256:9yQ2…kT4w",
  claude: "you@example.com",
  codex: "you@example.com",
};

/** What a step's sign-in shows while the browser is open; `ssh` needs none. */
const STEP_PAGES: Record<Exclude<BaseEnvStepId, "ssh">, { code: string | null; url: string }> = {
  github: { code: "8F3A-2C91", url: "https://github.com/login/device" },
  claude: { code: null, url: "https://claude.ai/oauth/authorize?client_id=demo" },
  codex: { code: "QK7M-4TZP", url: "https://auth.openai.com/codex/device" },
};

const steps = (done: boolean | null): BaseEnvStep[] =>
  (Object.keys(STEP_LABELS) as BaseEnvStepId[]).map((id) => ({
    id,
    label: STEP_LABELS[id],
    done,
    detail: done ? STEP_DONE[id] : null,
  }));

const baseEnvSeed = (kind: string): BaseEnvView => {
  const base: BaseEnvView = {
    id: "inst_base",
    state: "ready",
    detail: "",
    fromTemplate: false,
    size: "small",
    steps: steps(false),
    login: null,
    hourly: HOURLY.small,
  };
  const first = steps(false).map((s) => (s.id === "github" ? { ...s, done: true, detail: STEP_DONE.github } : s));
  if (kind === "creating") return { ...base, id: "", state: "creating", detail: "Creating the VM…", steps: steps(null) };
  if (kind === "saving") return { ...base, state: "saving", detail: "Taking a snapshot…", steps: steps(true) };
  if (kind === "failed") return { ...base, state: "failed", detail: "The VM didn't start. Discard it and try again." };
  if (kind === "login") {
    return { ...base, steps: first, login: { step: "codex", phase: "browser", ...STEP_PAGES.codex } };
  }
  return { ...base, steps: first };
};

const TEMPLATE = { savedAt: Date.now() - 5 * 86_400_000, sizeGb: 7.4, monthly: 0.59, diskGb: 10 };

const ACCOUNT = { balance: 18.35, autoTopUp: null };

const costMeter = (id: ProviderId, rate?: number | null): UiState["costs"]["source"] => {
  const caps = providerFor(id).capabilities;
  return caps.estimatedCost || rate ? "estimated" : caps.billingAndCost ? "billed" : null;
};

export function seed(params: URLSearchParams): UiState {
  const m = params.get("machines");
  const all = [...seedMachines(), ...manyExtra()];
  const count = Number(m);
  const machines =
    m === "many"
      ? all
      : count >= 0 && m
        ? Array.from({ length: count }, (_, i) => {
            const base = all[i % all.length];
            const lap = Math.floor(i / all.length);
            return lap ? { ...base, id: base.id && `${base.id}-${lap}`, name: `${base.name}-${lap + 1}` } : base;
          })
        : seedMachines();
  const setup = (params.get("setup") as Setup | null) ?? "ready";
  const baseEnv = params.get("baseEnv");
  const provider = providers.find((p) => p.id === params.get("provider")) ?? providers[0];
  const profile = defaultProfile(provider.id, []);
  const configured = setup === "ready" || setup === "installT3";
  const preview = params.has("warning");
  for (const [index, m] of machines.entries()) {
    m.provider = provider.id;
    m.workload = provider.sizing === "workload";
    m.monthCost = provider.capabilities.billingAndCost ? [2.14, 0.43, 4.27][index] ?? null : null;
    m.dataDiskGib = provider.capabilities.onlineDiskGrowth ? 20 : null;
    if (m.disk && m.size === "large") m.disk.maxGb = Math.max(60, m.disk.sizeGb);
    if (m.disk && (!provider.capabilities.diskResize || provider.capabilities.onlineDiskGrowth)) {
      m.disk.maxGb = m.disk.sizeGb;
      m.disk.resizable = false;
    }
    if (preview && !index) {
      m.state = "idle";
      m.detail = "Waiting for sleep confirmation";
      m.sleepWarning = "Sleep unconfirmed. This machine may still be billing.";
    }
  }
  const sizedDisk = !!provider.capabilities.diskResize && !provider.capabilities.onlineDiskGrowth;
  const profiles: Profile[] = configured ? [profile] : [];
  for (const other of params.get("accounts")?.split(",") ?? []) {
    if (providers.some((p) => p.id === other) && other !== provider.id) profiles.push(defaultProfile(other as ProviderId, []));
  }
  const saved = params.has("template");
  return {
    setup,
    connection: configured ? "mock-" + accountId(profile) : null,
    providers, activeProvider: null, appName: APP_NAME, oauthClientId: null, activeProfile: configured ? profile : null,
    accounts: profiles.map((profile,i) => ({ profile, machines: i ? 0 : machines.length, awake: i ? 0 : machines.filter((m) => m.state === "working" || m.state === "idle").length, warnings: !i && preview ? 1 : 0, ready: true })),
    catalog: { active: saved ? "sample" : "", draft: null,
      images: saved ? [{ name: "Web development", reference: "sample", source: null, savedAt: Date.now() / 1000,
        portable: false, recipe: { tools: true, packages: ["jq"] } }] : [] },
    checklist: { steps: [], login: null },
    templateBusy: false,
    setupBusy: params.get("busy") === "1",
    account: provider.capabilities.wallet && configured ? { ...ACCOUNT } : null,
    machines,
    costs: { today: 0.21, month: 6.84, current: true, source: costMeter(provider.id) },
    settings: { startAtLogin: true, idleMinutes: 3, sleepOnLimit: true, monthlyLimit: null, hourlyRate: null, machineLimits: {} },
    sizes: [
      { id: "small", spec: "2 vCPU · 4 GB", hourly: provider.billingUrl ? HOURLY.small : null, diskGb: sizedDisk ? 10 : null },
      { id: "large", spec: "4 vCPU · 8 GB", hourly: provider.billingUrl ? HOURLY.large : null, diskGb: sizedDisk ? 20 : null },
    ],
    diskMonthlyPerGb: provider.billingUrl ? 0.08 : null,
    template: params.has("legacyTemplate") ? { ...TEMPLATE } : null,
    baseEnv: baseEnv ? baseEnvSeed(baseEnv) : null,
    mcp: params.get("mcp") === "mixed" ? { claudeCode: true, codex: null } : { claudeCode: false, codex: false },
  };
}

const wait = (ms: number) => new Promise((r) => setTimeout(r, ms));

export function mockBackend(params = new URLSearchParams(location.search)): Backend {
  let state = seed(params);
  const listeners = new Set<(s: UiState) => void>();

  const emit = () => {
    const snapshot = structuredClone(state);
    listeners.forEach((l) => l(snapshot));
  };
  const patch = (id: string, p: Partial<MachineView>) => {
    state.machines = state.machines.map((m) => (m.id === id ? { ...m, ...p } : m));
    emit();
  };
  const find = (id: string) => {
    const m = state.machines.find((x) => x.id === id);
    if (!m) throw "machine not found";
    return m;
  };

  /** Each machine's latest sign-in: a cancelled one's steps must not run on into the next. */
  const logins = new Map<string, symbol>();
  /** Machines whose waiting T3 Connect device was approved. */
  const approved = new Set<string>();
  const capabilitiesOf = (id: string) => providerFor(find(id).provider).capabilities;
  /** A browser sign-in as the backend runs it: waking, its page opening, the user approving, putting it to use. False once cancelled. */
  const browserLogin = async (id: string, instanceId: string | null, name: string, code: string | null = null) => {
    const running = find(id).login;
    if (running) throw `the ${running.name} sign-in is still open there; finish or cancel it first`;
    const mine = Symbol();
    logins.set(id, mine);
    for (const [step, ms] of [["waking", 1200], ["starting", 800], ["browser", 5000], ["finishing", 1000]] as const) {
      const url = step === "browser" ? "https://example.invalid/sign-in" : null;
      patch(id, { login: { instanceId, name, step, code: step === "browser" ? code : null, url } });
      await wait(ms);
      if (!find(id).login || logins.get(id) !== mine) return false;
    }
    patch(id, { login: null });
    return true;
  };

  /** Bumped by every new base env and cancel, so a stale run stops. */
  let baseRun = 0;
  const patchBase = (p: Partial<BaseEnvView>) => {
    if (!state.baseEnv) return;
    state.baseEnv = { ...state.baseEnv, ...p };
    emit();
  };

  const setupOrder: Setup[] = ["apiKey", "installT3", "ready"];
  const nextSetup = () => {
    state.setup = setupOrder[setupOrder.indexOf(state.setup) + 1] ?? "ready";
  };

  const synced = new Set<string>();
  const workspaces = new Map<string, UiState>();
  const workspaceFor = (profile: Profile) => {
    const id = accountId(profile);
    if (state.activeProfile && accountId(state.activeProfile) === id) return state;
    let workspace = workspaces.get(id);
    if (!workspace) {
      workspace = seed(new URLSearchParams({ provider: profile.provider, machines: "0" }));
      workspace.activeProfile = profile;
      workspace.connection = "mock-" + id;
      workspace.costs = { today: 0, month: 0, current: true, source: costMeter(profile.provider) };
      workspaces.set(id, workspace);
    }
    return workspace;
  };
  const switchTo = (profile: Profile) => {
    const { accounts, setup } = state;
    if (state.activeProfile) workspaces.set(accountId(state.activeProfile), state);
    state = workspaceFor(profile);
    state.setup = setup;
    state.accounts = accounts;
  };
  const choices = (includeMachines = false) => state.accounts.flatMap(({ profile }) => {
    const account = accountId(profile);
    const workspace = workspaceFor(profile);
    const connection = "mock-" + account;
    const images = [...workspace.catalog.images, { name: "Default image", reference: "" }];
    return [
      ...images.map(({ name, reference }) =>
        ({ name, target: { account, connection, reference }, enabled: synced.has(account + "/" + reference) })),
      ...workspace.machines.filter((m) => includeMachines && m.id && m.state !== "missing").map((m) => ({
        name: "Machine · " + m.name, target: { account, connection, reference: "", machine: m.id }, enabled: false,
      })),
    ];
  });

  const handlers: { [C in CommandName]: (a: CommandArgs<C>) => Promise<unknown> } = {
    get_state: async () => structuredClone(state),

    async set_api_key({ key, profile, confirm }) {
      await wait(350);
      if (providerFor(profile.provider).capabilities.apiKeyAuth && !key.trim()) throw "Enter a credential.";
      if (key.startsWith("sk_live_other") && !confirm) {
        throw OTHER_WORKSPACE + ". Keep your current key or confirm to continue.";
      }
      if (!state.accounts.some((a) => accountId(a.profile) === accountId(profile))) {
        state.accounts.push({ profile, machines: 0, awake: 0, warnings: 0, ready: true });
      }
      switchTo(profile);
      nextSetup();
      emit();
    },

    async select_account({ id }) {
      const account = state.accounts.find((a) => accountId(a.profile) === id);
      if (!account) throw "Unknown account";
      switchTo(account.profile);
      emit();
    },

    async clear_api_key() {
      const old = state.activeProfile;
      state.accounts = state.accounts.filter((a) => !old || accountId(a.profile) !== accountId(old));
      if (state.accounts.length) switchTo(state.accounts[0].profile);
      else { state.setup = "apiKey"; state.account = null; state.activeProfile = null; state.connection = null; }
      emit();
    },

    async template_action({ request }) {
      const catalog = state.catalog;
      switch (request.action) {
        case "saveRecipe": {
          const inherited = catalog.images.find((i) => i.reference === request.source)?.recipe;
          catalog.active = "portable:" + Date.now();
          catalog.images.push({ reference: catalog.active, name: request.name, source: null, savedAt: Date.now() / 1000,
            portable: true, recipe: { tools: request.tools || !!inherited?.tools,
              packages: [...new Set([...(inherited?.packages ?? []), ...(request.packages ?? [])])].sort() } });
          break;
        }
        case "start":
          state.checklist = { steps: steps(false), login: null };
          catalog.draft = { packages: request.packages ?? [], id: "setup", tag: "draft", name: request.name, prepared: true, tools: request.tools,
            lastOpen: Date.now() / 1000, paused: false, cleanup: false, warning: false };
          break;
        case "refresh": break;
        case "cancelLogin": state.checklist.login = null; break;
        case "signIn":
          if (!catalog.draft) throw "No draft";
          catalog.draft.paused = false;
          state.checklist.steps = state.checklist.steps.map((s) => s.id === request.step ? { ...s, done: true, detail: STEP_DONE[s.id] } : s);
          break;
        case "resume":
        case "open": if (catalog.draft) catalog.draft.paused = false; break;
        case "pause": if (catalog.draft) catalog.draft.paused = true; break;
        case "save":
          if (!catalog.draft) throw "No draft";
          catalog.active = "image-" + Date.now();
          catalog.images.push({ reference: catalog.active, name: catalog.draft.name, source: null, savedAt: Date.now() / 1000,
            portable: false, recipe: { tools: catalog.draft.tools, packages: catalog.draft.packages } });
          catalog.draft = null;
          break;
        case "discard": catalog.draft = null; break;
        case "forget":
          catalog.images = catalog.images.filter((i) => i.reference !== request.reference);
          if (catalog.active === request.reference) catalog.active = "";
          break;
        case "select": catalog.active = request.reference; break;
      }
      emit();
    },
    async developer_targets(options) { return choices(options?.includeMachines); },
    async sync_template({ source, targets, credentials }) {
      const workspace = (id: string) => {
        const row = state.accounts.find((a) => accountId(a.profile) === id);
        if (!row) throw "Choose a connected provider.";
        return workspaceFor(row.profile);
      };
      const image = workspace(source.account).catalog.images.find((i) => i.reference === source.reference);
      if (!image?.recipe || (credentials && !synced.has(source.account + "/" + source.reference))) throw "Choose a saved profile.";
      for (const target of targets) {
        const dest = workspace(target.account).catalog;
        const reference = image.portable ? image.reference : "portable:" + source.account + "/" + source.reference;
        dest.images = dest.images.filter((i) => i.reference !== reference);
        dest.images.push({ ...structuredClone(image), portable: true, reference, source: null });
        if (credentials) synced.add(target.account + "/" + reference);
      }
      emit();
      return targets.length;
    },
    async sync_developer({ targets, settings, source }) {
      if (source && !synced.has(source.account + "/" + source.reference)) throw "Choose a saved profile.";
      for (const t of targets) {
        if (t.machine) continue;
        const id = t.account + "/" + t.reference;
        if (settings || source) synced.add(id); else synced.delete(id);
      }
      return targets.length;
    },
    async git_identity() { return ["Sample", "sample@example.invalid"]; },
    async listening_ports() { return [3000, 5173]; },
    async open_preview() {},
    async grow_disk({ id, gib }) { patch(id, { dataDiskGib: gib }); },
    async resize_disk({ id, gb }) {
      const m = find(id);
      if (!m.disk?.resizable) throw "This provider sizes the machine's disk itself.";
      if (gb <= m.disk.sizeGb) throw `Choose more than the current ${m.disk.sizeGb} GB. Disks can't shrink.`;
      if (gb > m.disk.maxGb) throw `A ${m.size} machine's disk goes up to ${m.disk.maxGb} GB.`;
      if (m.state === "working") return patch(id, { disk: { ...m.disk, wantedGb: gb } });
      patch(id, { disk: { ...m.disk, warning: "growing" } });
      await wait(2500);
      const now = state.machines.find((x) => x.id === id)!;
      patch(id, { state: "idle", ...idle(), disk: { ...now.disk!, sizeGb: gb, warning: null, wantedGb: null } });
    },

    async create_machine({ name, size, template, projects, options }) {
      template ||= !!options?.template;
      if (state.machines.some((m) => m.name === name)) throw `a machine called "${name}" already exists`;
      const row = machine({ provider: state.activeProfile?.provider ?? providers[0].id, id: "", name, size, state: "creating", detail: "Creating the machine…", paired: false, disk: null, github: null });
      state.machines = [...state.machines, row];
      emit();
      const progress = ["Creating the machine…", "Installing T3 Code…", "Starting T3 Code…", "Asking T3 Code to add it…"];
      for (const detail of progress) {
        state.machines = state.machines.map((m) => (m.name === name ? { ...m, detail } : m));
        emit();
        await wait(1800);
      }
      const id = `inst_${Math.random().toString(16).slice(2, 6)}`;
      state.machines = state.machines.map((m) =>
        m.name === name
          ? {
              ...m,
              id,
              state: "idle",
              ...idle(),
              ...agents(template),
              github: template,
              fromTemplate: template,
              disk: disk(2.3, template ? (state.template?.diskGb ?? 10) : 10),
            }
          : m,
      );
      emit();
      for (const p of projects ?? []) await handlers.add_project({ id, projectId: p });
    },

    async local_projects() {
      await wait(400);
      if (params.get("projects") === "error") throw "T3 Code is not running";
      return params.get("projects") === "0" ? [] : LOCAL_PROJECTS;
    },

    async add_project({ id, projectId }) {
      const p = LOCAL_PROJECTS.find((x) => x.id === projectId);
      if (!p) throw "no such project";
      const set = (status: string | null) =>
        patch(id, { projects: [...find(id).projects.filter((x) => x.repoKey !== p.repoKey), { id: p.id, title: p.title, repoKey: p.repoKey, status }] });
      set("Waking the machine");
      await wait(900);
      for (const pct of [8, 35, 71, 100]) {
        set(`Receiving objects · ${pct}% · 3.1 MiB/s`);
        await wait(700);
      }
      set("Checking out files");
      await wait(600);
      set(null);
    },

    async wake_machine({ id }) {
      find(id);
      patch(id, WAKING);
      await wait(2600);
      patch(id, { state: "idle", ...idle() });
    },

    async sleep_machine({ id }) {
      if (find(id).state === "working") throw "an agent is working";
      patch(id, { state: "sleeping", detail: "Going to sleep…", countdown: null });
      await wait(1800);
      // A stop ends any keep-awake, as on a real machine.
      patch(id, { state: "asleep", detail: "Asleep", keepAwakeUntil: null, keepAwakeForever: false });
    },

    async keep_awake({ id, minutes }) {
      await wait(600);
      patch(
        id,
        minutes === null
          ? { keepAwakeForever: true, keepAwakeUntil: null, state: "idle", detail: "Awake until you stop it", countdown: null }
          : minutes
            ? keptAwake(Date.now() + minutes * 60_000)
            : { keepAwakeForever: false, keepAwakeUntil: null, ...idle() },
      );
    },

    async resize_machine({ id, size }) {
      const m = find(id);
      // A larger size brings its larger disk; a smaller one never shrinks the disk.
      const sized = m.disk?.resizable ? { disk: { ...m.disk,
        sizeGb: Math.max(m.disk.sizeGb, size === "large" ? 20 : 0),
        maxGb: Math.max(m.disk.sizeGb, size === "large" ? 60 : 30) } } : {};
      if (m.state === "idle") {
        patch(id, { state: "sleeping", detail: `Moving to ${size}…`, countdown: null });
        await wait(1600);
        patch(id, WAKING);
        await wait(2200);
        patch(id, { size, state: "idle", ...idle(), ...sized });
      } else {
        patch(id, { size, sizeSelected: true });
      }
    },

    async turn_on_connect({ id }) {
      if (!(await browserLogin(id, null, "T3 Connect"))) return false;
      patch(id, { connect: true });
      return true;
    },

    async repair_connect({ id }) {
      await wait(2000);
      patch(id, { connectProblem: null });
    },

    async turn_off_connect({ id }) {
      await wait(800);
      patch(id, { connect: false, connectProblem: null });
    },

    async connect_status({ id }) {
      const m = find(id);
      if (m.state !== "idle" && m.state !== "working") throw "Wake the machine to check T3 Connect.";
      await wait(700);
      if (!m.connect) return { on: false, reachable: null, problem: null, waiting: [] };
      const waiting = approved.has(id) ? [] : [{ code: "K7QM-2XFD", client: "iPhone · iOS" }];
      return { on: true, reachable: !m.connectProblem, problem: m.connectProblem, waiting };
    },

    async approve_connect_device({ id }) {
      await wait(500);
      approved.add(id);
    },

    async pair_device({ id }) {
      if (!capabilitiesOf(id).publicUrl) throw "This provider gives machines no public address. Use T3 Connect for other devices.";
      patch(id, WAKING);
      await wait(1500);
      patch(id, { state: "idle", ...idle(), directLink: true });
      const token = Math.random().toString(36).slice(2, 14).toUpperCase();
      const pairingUrl = `https://${id.replace(/[^a-z0-9]/g, "")}slug.agent37.app/pair#token=${token}`;
      return {
        pairingUrl,
        appLink: "t3code://pair?pairingUrl=" + encodeURIComponent(pairingUrl),
        expiresAt: new Date(Date.now() + 15 * 60_000).toISOString(),
        qr: mockQr(pairingUrl),
      };
    },

    async enable_mcp({ id }) {
      if (!capabilitiesOf(id).mcpAccess) throw "This provider gives machines no public address. Use T3 Connect for outside access.";
      patch(id, WAKING);
      await wait(1500);
      const mcpUrl = `https://${id.replace(/[^a-z0-9]/g, "")}mcp.agent37.app/mcp`;
      patch(id, { state: "idle", ...idle(), mcpUrl });
      return mcpUrl;
    },

    async disable_mcp({ id }) {
      await wait(500);
      patch(id, { mcpUrl: null });
    },

    async mcp_sign_in({ id }) {
      if (!find(id).mcpUrl) throw "Turn on outside MCP access first.";
      await wait(500);
      return { code: "K7QM2XFD9RTA", expiresAt: new Date(Date.now() + 15 * 60_000).toISOString() };
    },

    async close_direct_link({ id }) {
      await wait(500);
      patch(id, { directLink: false });
    },

    async sign_in_agent({ id, instanceId }) {
      const agent = find(id).agents.find((a) => a.instanceId === instanceId && a.canSignIn);
      if (!agent) throw "this agent has to be signed in from T3 Code's settings";
      if (!(await browserLogin(id, instanceId, agent.name))) return false;
      patch(id, {
        agents: find(id).agents.map((a) => (a.instanceId === instanceId ? { ...a, signedIn: true } : a)),
        needsSignIn: false,
      });
      return true;
    },

    async sign_in_github({ id }) {
      if (!(await browserLogin(id, "github", "GitHub", "B4D2-77FE"))) return false;
      patch(id, { github: true });
      return true;
    },

    async cancel_login({ id }) {
      if (find(id).login) patch(id, { login: null });
    },

    async open_terminal({ id }) {
      console.info(`[mock] open_terminal ${id}`);
    },

    async open_machine({ id }) {
      const m = find(id);
      if (!m.paired) {
        await wait(1200);
        patch(id, { paired: true, ...idle() });
      }
    },

    async pair_machine({ id }) {
      find(id);
      await wait(1200);
      patch(id, { paired: true });
    },

    async delete_machine({ id, discard }) {
      if (find(id).state === "working" && !discard) {
        await wait(400);
        throw "Work is still running on it (an agent or a build). Wait for it to finish, or delete and discard it.";
      }
      await wait(500);
      state.machines = state.machines.filter((x) => x.id !== id);
      emit();
    },

    async latest_thread({ id }) {
      await wait(150);
      return id === "inst_7f2a" ? "th_1" : null;
    },

    async get_machine_details({ id }): Promise<MachineDetails> {
      const m = find(id);
      await wait(350);
      const extra = seedDetails[id] ?? { awake: 0, month: 0, days: 0 };
      const awake = extra.awake + (m.state === "working" || m.state === "idle" ? 300 : 0);
      const costToday = (awake / 3600) * HOURLY[m.size];
      return {
        id,
        costToday,
        costMonth: m.monthCost ?? extra.month + costToday,
        awakeSecsToday: awake,
        createdAt: Math.floor(Date.now() / 1000) - extra.days * 86400,
      };
    },

    async start_base_env({ edit }) {
      if (state.baseEnv) throw "a base env is already running";
      const run = ++baseRun;
      const fromTemplate = edit && !!state.template;
      state.baseEnv = { ...baseEnvSeed("creating"), fromTemplate };
      emit();
      for (const detail of ["Creating the VM…", fromTemplate ? "Restoring your template…" : "Installing GitHub, Claude Code and Codex…"]) {
        patchBase({ detail });
        await wait(1500);
        if (run !== baseRun) return;
      }
      patchBase({ id: "inst_base", state: "ready", detail: "", steps: steps(fromTemplate) });
    },

    async base_env_step({ step }) {
      if (!state.baseEnv || state.baseEnv.state !== "ready") throw "the base env isn't ready";
      if (state.baseEnv.login) throw "another step is still running";
      const run = ++baseRun;
      const phases = step === "ssh" ? (["starting", "finishing"] as const) : (["starting", "browser", "finishing"] as const);
      for (const phase of phases) {
        const page = step !== "ssh" && phase === "browser" ? STEP_PAGES[step] : { code: null, url: null };
        patchBase({ login: { step, phase, ...page } });
        await wait(phase === "browser" ? 6000 : 900);
        if (run !== baseRun) return false;
      }
      patchBase({
        login: null,
        steps: state.baseEnv!.steps.map((s) => (s.id === step ? { ...s, done: true, detail: STEP_DONE[step] } : s)),
      });
      return true;
    },

    async cancel_base_env_login() {
      baseRun++;
      patchBase({ login: null });
    },

    async save_base_env() {
      if (!state.baseEnv) throw "there is no base env";
      baseRun++;
      patchBase({ state: "saving", login: null, detail: "Taking a snapshot…" });
      await wait(2500);
      patchBase({ detail: "Deleting the VM…" });
      await wait(1000);
      state.template = { ...TEMPLATE, savedAt: Date.now() };
      state.baseEnv = null;
      emit();
    },

    async discard_base_env() {
      baseRun++;
      await wait(800);
      state.baseEnv = null;
      emit();
    },

    async delete_template() {
      await wait(700);
      state.template = null;
      emit();
    },

    async add_mcp({ client }) {
      if (state.mcp[client] === null) throw "not installed";
      await wait(900);
      state.mcp = { ...state.mcp, [client]: true };
      emit();
    },

    async update_settings({ settings }) {
      state.settings = settings;
      if (state.activeProfile) state.costs.source = costMeter(state.activeProfile.provider, settings.hourlyRate);
      emit();
    },

    async open_url({ url }) {
      window.open(url, "_blank", "noopener");
    },

    async setup_action({ action }) {
      state.setupBusy = true;
      emit();
      await wait(1600);
      state.setupBusy = false;
      if (action === "recheck" || action === state.setup) nextSetup();
      emit();
    },

    async quit_app() {
      console.info("[mock] quit_app");
    },
  };

  // The watchdog: a timed keep-awake that ran out falls back to the idle countdown, and an
  // idle machine sleeps when its countdown runs out.
  setInterval(() => {
    const now = Date.now();
    state.machines
      .filter((m) => m.state === "idle" && m.keepAwakeUntil !== null && m.keepAwakeUntil <= now)
      .forEach((m) => patch(m.id, { keepAwakeUntil: null, ...idle() }));
    state.machines
      .filter((m) => m.state === "idle" && !m.keepAwakeUntil && m.countdown && m.countdown.endsAt <= now)
      .forEach((m) => void handlers.sleep_machine({ id: m.id }));
  }, 500);

  // a disk being grown comes back bigger
  if (state.machines.some((m) => m.disk?.warning === "growing")) {
    setTimeout(() => {
      state.machines
        .filter((m) => m.disk?.warning === "growing")
        .forEach((m) => patch(m.id, { state: "idle", ...idle(), disk: disk(m.disk!.usedGb, m.disk!.sizeGb + 5, null, m.disk!.maxGb) }));
    }, 20_000);
  }

  if (state.setup === "starting") {
    setTimeout(() => {
      state.setup = "apiKey";
      emit();
    }, 4000);
  }

  return {
    async call(cmd, args, connection) {
      await wait(120);
      if (connection && connection !== state.connection) throw "The connection changed. Choose the machine or template again.";
      return (handlers[cmd] as (a: typeof args) => Promise<never>)(args);
    },
    async subscribe(cb) {
      listeners.add(cb);
      return () => listeners.delete(cb);
    },
  };
}
