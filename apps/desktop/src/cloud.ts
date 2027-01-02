import type { BaseEnvStepId, MachineView, Size, UiState } from "./types";
import catalog from "./providers.json";
import branding from "../src-tauri/tauri.conf.json";

export const APP_NAME = branding.productName;
export type ProviderId = "agent37" | "boat" | "instabox" | "daytona" | "e2b" | "sprites" | "blaxel" | "modal" | "vercel" | "ssh";
type Flag = "autoSleep" | "instantWake" | "snapshotsOrBaseEnv" | "templateBuilder" | "diskResize" |
  "resize" | "onlineDiskGrowth" | "billingAndCost" | "estimatedCost" | "nativeSpendLimit" | "wallet" | "oauthAuth" | "apiKeyAuth" |
  "sshExecTransport" | "previews" | "secretProxy" | "gpu" | "publicUrl" |
  "mcpAccess" | "wakeOnRequest" | "publicAtCreation";

export interface Provider {
  id: ProviderId;
  name: string;
  keyUrl: string;
  billingUrl?: string | null;
  sleep: "Memory" | "Disk";
  sizing: "vm" | "session" | "container" | "workload";
  session: string;
  sessionShort: string;
  idleCost: string;
  wake: string;
  transport: string;
  template?: string | null;
  capabilities: Partial<Record<Flag, boolean>>;
}

export interface Profile {
  provider: ProviderId;
  account: string;
  endpoint: string;
  workspace: string;
}

export interface AccountView {
  profile: Profile;
  machines: number;
  awake: number;
  warnings: number;
  ready: boolean;
}

export interface LaunchOptions {
  template: string;
  base?: string;
  secrets: string[];
  gpu: string;
  /** Give the machine a public address at creation (`publicAtCreation`). */
  public?: boolean;
}

export interface Catalog {
  active: string;
  images: {
    name: string; reference: string; source: string | null; savedAt: number;
    portable: boolean; recipe: { tools: boolean; packages: string[] } | null;
  }[];
  draft: {
    id: string | null; tag: string; name: string; tools: boolean; packages: string[]; paused: boolean;
    prepared: boolean; lastOpen: number; cleanup: boolean; warning: boolean;
  } | null;
}

export type TemplateAction =
  | { action: "open" | "resume" | "pause" | "save" | "discard" | "refresh" | "cancelLogin" }
  | { action: "signIn"; step: BaseEnvStepId }
  | { action: "start" | "saveRecipe"; name: string; source: string; tools: boolean; packages?: string[] }
  | { action: "select" | "forget"; reference: string };

export type TerminalRequest =
  | { kind: "shell" | "diagnostics" }
  | { kind: "attach"; session: string }
  | { kind: "command"; command: string }
  | { kind: "logs"; service: "boot" | "watchdog" | "gateway" | "t3" };

export interface Target { account: string; reference: string; connection: string; machine?: string }
export interface Choice { name: string; enabled: boolean; target: Target }
export interface Developer {
  claudeKey: string;
  codexKey: string;
  githubToken: string;
  gitName: string;
  gitEmail: string;
  publicKey: string;
  signCommits: boolean;
}

export const providers = catalog as Provider[];
const byId = new Map(providers.map((p) => [p.id, p]));
export const providerFor = (id: ProviderId) => byId.get(id)!;
export function currentProvider(state: UiState): Provider {
  return state.activeProvider ?? state.providers.find((p) => p.id === state.activeProfile?.provider) ?? state.providers[0];
}
export const capabilities = (machine: MachineView) => providerFor(machine.provider).capabilities;
export const accountId = (p: Profile) => p.provider + "/" + p.account;
export const isMinitap = (p: Profile) =>
  p.provider === "e2b" && /^https:\/\/api\.machines\.minitap\.ai\/?$/i.test(p.endpoint);
export const isCompatibleHost = (p: Profile) =>
  p.provider === "e2b" && !!p.endpoint && !/^https:\/\/api\.e2b\.app\/?$/i.test(p.endpoint);

export function accountName(p: Profile): string {
  const name = isMinitap(p) ? "Minitap Machines" : isCompatibleHost(p) ? "E2B compatible" : providerFor(p.provider).name;
  return name + (p.account === "default" ? "" : " · " + p.account);
}

export function costSource(state: UiState): "billed" | "estimated" | null {
  return state.costs.source;
}

export function defaultProfile(provider: ProviderId, accounts: AccountView[]): Profile {
  const used = new Set(accounts.filter((a) => a.profile.provider === provider).map((a) => a.profile.account));
  let account = "default";
  for (let n = 2; used.has(account); n++) account = "account-" + n;
  return { provider, account, workspace: "", endpoint: "" };
}

export const workspaceLabel = (id: ProviderId) =>
  id === "ssh" ? "Host alias in ~/.ssh/config" : id === "vercel" ? "Project ID" : id === "blaxel" ? "Workspace" : null;

export function validateProfile(profile: Profile): string | null {
  if (!/^[a-z0-9_-]{1,64}$/.test(profile.account)) return "Use a short account name with lowercase letters, digits, dashes or underscores.";
  if (profile.provider === "ssh" && !/^[a-z0-9][a-z0-9._-]{0,252}$/i.test(profile.workspace)) {
    return "Enter a trusted SSH host alias without a username or options.";
  }
  if (["vercel", "blaxel"].includes(profile.provider) && !/^[a-z0-9_-]{1,64}$/i.test(profile.workspace)) {
    return "Enter your " + workspaceLabel(profile.provider)?.toLowerCase() + ".";
  }
  if (!workspaceLabel(profile.provider) && profile.workspace) return "This provider has no workspace field.";
  if (profile.endpoint) {
    try {
      const url = new URL(profile.endpoint);
      if (url.protocol === "https:" && url.origin + "/" === url.href && profile.provider === "e2b") return null;
    } catch {
      // Give the same actionable hint for an invalid URL and the wrong scheme.
    }
    return "Enter an HTTPS origin without a path or credentials.";
  }
  return null;
}

export const profileHelp: Partial<Record<ProviderId,string>> = {
  modal: "Use the token ID and secret from the same Modal token.",
  ssh: "Use a trusted Linux SSH host with Docker or Podman and root or passwordless sudo. Each machine gets its own container.",
  instabox: "Use a workspace key with machine access. Saving templates also requires image access.",
  sprites: "Use a Sprites 2 token for the organization that owns your machines.",
  e2b: "Use the key issued by the selected E2B-compatible host.",
  vercel: "Use an access token with Sandbox access to the selected project.",
};

export function sizingHint({ sizing, id }: Provider, workload?: boolean): string {
  if (workload == null && (id === "instabox" || id === "e2b")) {
    return "Eligible machines resize while idle. On fixed plans or templates, the profile limits the guest workload.";
  }
  switch (workload ? "workload" : sizing) {
    case "vm": return "Changes VM resources while idle. Disk changes may restart the machine.";
    case "session": return "Resizing saves the filesystem and starts a new session. Running processes end.";
    case "container": return "Applies CPU and memory limits to this container. Host charges continue.";
    case "workload": return "Limits build concurrency, CPU affinity and the Node heap within the host’s available resources.";
  }
}

const sizeSpecs: Partial<Record<ProviderId, [string, string]>> = {
  vercel: ["2 vCPU", "4 vCPU"],
  boat: ["Small", "Default"],
  daytona: ["VM Medium", "VM Large"],
  blaxel: ["4 GB RAM", "8 GB RAM"],
  modal: ["2 vCPU · 4 GB", "4 vCPU · 8 GB"],
};

// Use the same shape description in launch, details and the resize picker.
export function sizeSpec(provider: Provider, size: Size, workload?: boolean) {
  if (workload) return size.id === "small" ? "2 jobs · ≤3 GB heap" : "4 jobs · ≤6 GB heap";
  return sizeSpecs[provider.id]?.[size.id === "small" ? 0 : 1] ?? size.spec;
}
