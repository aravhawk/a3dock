import { describe, expect, test } from "bun:test";
import { renderToStaticMarkup as render } from "react-dom/server";
import { accountId, accountName, costSource, defaultProfile, providers, validateProfile } from "../src/cloud";
import { mockBackend, seed } from "../src/mock";
import { menuActions, powerAction } from "../src/machine";
import { ProviderPicker, ProviderSummary } from "../src/components/ProviderPicker";
import { SettingsView } from "../src/components/SettingsView";
import { SpendingView } from "../src/components/SpendingView";
import { NewMachine } from "../src/components/NewMachine";
import { TemplatesView } from "../src/components/TemplatesView";
import { DeveloperView, readPublicKey } from "../src/components/DeveloperView";
import { MachineDetails } from "../src/components/MachineDetails";

const noop = () => {};
const done = async () => {};
const preview = (query: string) => seed(new URLSearchParams(query));

test("public SSH selection rejects unrelated files, multiple keys and key options", async () => {
  const key = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
  expect(await readPublicKey(new File([key + " local label\n"], "dev.pub"))).toBe(key);
  for (const text of [key + "\n" + key, 'command="demo" ' + key, "invalid", "x".repeat(16_385)]) {
    await expect(readPublicKey(new File([text], "dev.pub"))).rejects.toThrow();
  }
  await expect(readPublicKey(new File([key], "other"))).rejects.toThrow();
});

test("data disk growth requires a running machine with a confirmed billing state", () => {
  const state = preview("provider=instabox");
  const machine = { ...state.machines[0], state: "idle" as const, dataDiskGib: 20 };
  const renderDetails = () => render(<MachineDetails state={state} machine={machine} pending={null} deleteError={null}
    pickProject={false} onBack={noop} onAction={noop} onLogin={noop} onCancelLogin={noop}
    onAddProject={noop} onDismissDeleteError={noop} onError={noop} />);
  expect(renderDetails()).toContain("Grow disk");
  expect(renderDetails()).toContain('min="21"');
  machine.sleepWarning = "Check billing";
  expect(renderDetails()).not.toContain("Grow disk");
  expect(renderDetails()).toContain("Check billing");
});

test("onboarding and Add provider offer the same ten providers without accepting a credential yet", () => {
  const state = preview("setup=apiKey");
  for (const onBack of [undefined, noop]) {
    const html = render(<ProviderPicker state={state} onBack={onBack} />);
    expect(html.match(/type="radio"/g)).toHaveLength(10);
    expect(html).not.toContain('type="password"');
    for (const id of ["agent37", "boat", "instabox", "daytona", "e2b", "sprites", "blaxel", "modal", "vercel", "ssh"]) {
      expect(html).toContain('value="' + id + '"');
    }
  }
});

test("a rejected key opens the existing account, keeping its origin and name locked", () => {
  const state = preview("provider=e2b");
  state.setup = "apiKey";
  state.activeProfile!.endpoint = "https://api.machines.minitap.ai";
  expect(accountName(state.activeProfile!)).toBe("Minitap Machines");
  const html = render(<ProviderPicker state={state} />);
  expect(html).toContain("Edit E2B");
  expect(html.match(/disabled=""/g)?.length).toBeGreaterThanOrEqual(3);
  expect(html).toContain("https://api.machines.minitap.ai");
  expect(html).toContain('type="password"');
  expect(html).not.toContain("account-2");
});

test("account keys cannot collide or route to an HTTP URL, userinfo, path, query or another provider", () => {
  const state = preview("provider=e2b");
  const profile = defaultProfile("e2b", state.accounts);
  expect(accountId(profile)).toEqual("e2b/account-2");
  expect(defaultProfile("agent37", state.accounts).account).toEqual("default");
  expect(validateProfile({ ...profile, endpoint: "https://api.machines.minitap.ai" })).toBeNull();
  for (const endpoint of ["http://host", "https://me@host", "https://host/a", "https://host/?api_key=demo", "https://host/#token"]) {
    expect(validateProfile({ ...profile, endpoint })).not.toBeNull();
  }
  expect(validateProfile({ ...profile, provider: "boat", endpoint: "https://host" })).not.toBeNull();
  for (const account of ["../default", "", "account/one", "Case", "a".repeat(65)]) {
    expect(validateProfile({ ...profile, account })).not.toBeNull();
  }
  for (const workspace of ["user@host", "-V", "host name", ""]) {
    expect(validateProfile({ ...profile, provider: "ssh", workspace })).not.toBeNull();
  }
  expect(validateProfile({ ...profile, provider: "ssh", workspace: "build.example" })).toBeNull();
});

for (const p of providers) describe(p.name, () => {
  const state = preview("provider=" + p.id + "&template=1");
  const caps = p.capabilities;
  test("picker discloses wake, session and storage terms, and the appropriate credential fields", () => {
    const summary = render(<ProviderSummary provider={p} />);
    for (const text of [p.name, p.wake, p.session, p.idleCost]) expect(summary).toContain(text);
    const credentials = render(<ProviderPicker state={state} reconnect={state.activeProfile!} onBack={noop} />);
    expect(credentials.includes('type="password"')).toBe(!!caps.apiKeyAuth);
    expect(credentials.includes("Sign in with InstaBox")).toBe(p.id === "instabox");
    expect(credentials.includes("Token ID")).toBe(p.id === "modal");
    expect(credentials.includes("Check SSH connection")).toBe(p.id === "ssh");
  });
  test("machine actions, budgets and account settings follow capabilities", () => {
    const machine = state.machines[0];
    const menu = menuActions(machine, state.sizes);
    expect(!!powerAction(machine)).toBe(!!caps.autoSleep);
    expect(menu.some((a) => "cmd" in a && a.cmd === "resize_machine")).toBe(!!caps.resize);
    const spending = render(<SpendingView state={state} onBack={noop} />);
    expect(spending.includes("Sleep during rate limits")).toBe(!!caps.autoSleep);
    expect(spending.includes("Estimated hourly rate")).toBe(!caps.billingAndCost);
    expect(costSource(state)).toBe(!caps.billingAndCost ? null : ["sprites", "instabox"].includes(p.id) ? "estimated" : "billed");
    const html = render(<SettingsView state={state} onShow={noop} onSave={done} onAddMcp={done}
      onBaseEnv={noop} onDeleteTemplate={done} onSignOut={done} onQuit={noop} onBack={noop} />);
    expect(html.includes("Agent37 account")).toBe(!!caps.wallet);
    expect(html.includes(">Templates<")).toBe(!!caps.templateBuilder);
    expect(html).toContain("Sync credentials and keys");
  });
  test("launch only offers the provider's supported environment controls", () => {
    const html = render(<NewMachine state={state} onBack={noop} onCreate={noop} />);
    expect(html.includes("Start from my base env")).toBe(p.id === "agent37");
    expect(html.includes("Org Secrets")).toBe(p.id === "instabox");
    expect(html.includes("visible in your workspace")).toBe(p.id === "instabox");
    expect(html.includes("CPU only")).toBe(p.id === "modal");
    expect(html.includes("Web development")).toBe(!!caps.templateBuilder);
    expect(html.includes("Attach host")).toBe(p.id === "ssh");
  });
});

test("changing the active account keeps drafts, images and destination settings separate", async () => {
  const backend = mockBackend(new URLSearchParams("provider=instabox&accounts=boat&template=1"));
  const call = backend.call;
  await call("template_action", { request: { action: "start", name: "Rust tools", source: "", tools: true } });
  await call("template_action", { request: { action: "pause" } });
  const paused = await call("get_state", undefined);
  expect(render(<TemplatesView state={paused} onSync={noop} onBack={noop} />)).toContain("Save template");
  expect(paused.catalog.draft?.paused).toBeTrue();
  await call("template_action", { request: { action: "save" } });
  await call("select_account", { id: "boat/default" });
  expect((await call("get_state", undefined)).catalog.images).toHaveLength(0);
  const targets = await call("developer_targets", undefined);
  expect(targets).toHaveLength(4);
  const selected = targets.filter((row) => row.name === "Rust tools" || row.target.account === "boat/default").map((t) => t.target);
  const settings = { claudeKey: "", codexKey: "", githubToken: "", gitName: "A", gitEmail: "a@example.invalid", publicKey: "", signCommits: true };
  expect(await call("sync_developer", { targets: selected, settings })).toEqual(2);
  expect((await call("developer_targets", undefined)).filter((t) => t.enabled).map((t) => t.target)).toEqual(selected);
  await call("select_account", { id: "instabox/default" });
  expect((await call("get_state", undefined)).catalog.images.map((i) => i.name)).toEqual(["Web development", "Rust tools"]);
  expect(render(<DeveloperView onBack={noop} />)).not.toContain('checked=""');
});
