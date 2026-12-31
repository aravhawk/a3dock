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

test("a disk A3Dock sizes takes added space up to its size's maximum, and large machines start with twice the disk", async () => {
  const state = preview("provider=agent37");
  const machine = { ...state.machines[0], state: "idle" as const, size: "large" as const, disk: { usedGb: 4, sizeGb: 20, maxGb: 60, warning: null, resizable: true, wantedGb: null as number | null } };
  const renderDetails = () => render(<MachineDetails state={state} machine={machine} pending={null} deleteError={null}
    pickProject={false} onBack={noop} onAction={noop} onLogin={noop} onCancelLogin={noop}
    onAddProject={noop} onDismissDeleteError={noop} onError={noop} />);
  expect(renderDetails()).toContain("Add disk space");
  expect(renderDetails()).toContain('max="40"');
  expect(renderDetails()).toContain("Up to 60 GB in all for a large machine");
  machine.disk = { ...machine.disk, wantedGb: 35 };
  expect(renderDetails()).toContain("Growing to 35 GB once the machine is idle.");
  machine.disk = { ...machine.disk, sizeGb: 60 };
  expect(renderDetails()).not.toContain("Add disk space");
  machine.disk = { ...machine.disk, sizeGb: 20, resizable: false };
  expect(renderDetails()).not.toContain("Add disk space");

  const html = render(<NewMachine state={state} onBack={noop} onCreate={noop} />);
  expect(html).toContain("2 vCPU · 4 GB · 10 GB disk");
  expect(html).toContain("4 vCPU · 8 GB · 20 GB disk");
  expect(render(<NewMachine state={preview("provider=e2b")} onBack={noop} onCreate={noop} />)).not.toContain("GB disk");

  const { call } = mockBackend(new URLSearchParams("provider=agent37"));
  const first = (await call("get_state", undefined)).machines[0];
  expect([first.size, first.disk?.sizeGb, first.disk?.maxGb]).toEqual(["small", 10, 30]);
  await expect(call("resize_disk", { id: first.id, gb: 10 })).rejects.toContain("can't shrink");
  await expect(call("resize_disk", { id: first.id, gb: 31 })).rejects.toContain("up to 30 GB");
});

test("onboarding and Add provider offer the same ten providers without accepting a credential yet", () => {
  const state = preview("setup=apiKey");
  for (const onBack of [undefined, noop]) {
    const html = render(<ProviderPicker state={state} onBack={onBack} />);
    expect(html.match(/type="radio"/g)).toHaveLength(10);
    expect(html).not.toContain('type="password"');
    expect(html.match(/aria-checked="false"/g)).toHaveLength(10);
    expect(html).not.toMatch(/\s(?:checked|data-checked)(?:\s|=|>)/);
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
    for (const other of providers) {
      expect(html.includes(other.name + " account")).toBe(other.id === p.id);
    }
    expect(html).toContain(p.name + " account");
    expect(html).toContain("Monthly budget left");
    expect(html.includes("Wallet balance")).toBe(!!caps.wallet);
    expect(powerAction(machine)?.cmd).toBe("wake_machine");
    expect(menu.some((a) => "cmd" in a && a.cmd === "open_terminal")).toBeTrue();
    expect(menu.some((a) => "cmd" in a && a.cmd === "resize_machine")).toBeTrue();
    expect(spending).toContain("Sleep during rate limits");
    expect(html.includes(">Templates<")).toBe(!!caps.templateBuilder);
    expect(html).toContain("Sync credentials and keys");
  });
  test("launch only offers the provider's supported environment controls", () => {
    const html = render(<NewMachine state={state} onBack={noop} onCreate={noop} />);
    expect(html).not.toContain("Start from my base env");
    expect(html).toContain("Provider default");
    expect(html).toContain("Web development");
    expect(html).toContain("Use another image");
    expect(html.match(/name="size"/g)).toHaveLength(2);
    expect(html.includes("$0.015/h")).toBe(p.id === "agent37");
    if (!caps.billingAndCost) {
      const estimate = { ...state, settings: { ...state.settings, hourlyRate: 0.21 } };
      expect(render(<NewMachine state={estimate} onBack={noop} onCreate={noop} />)).toContain("≈$0.21/h");
    }
    expect(html).toContain('data-slot="input-control"');
    expect(html).toContain('data-slot="badge"');
    expect(html).toContain('data-slot="button"');
    expect(html.includes("Org Secrets")).toBe(p.id === "instabox");
    expect(html.includes("visible in your workspace")).toBe(p.id === "instabox");
    expect(html.includes("CPU only")).toBe(p.id === "modal");
    expect(html.includes("Web development")).toBe(!!caps.templateBuilder);
    expect(html).not.toContain("Attach host");
    expect(html).toContain("Create machine");
  });
  test("all terminal modes, sign-in steps and synced templates are available", async () => {
    const details = render(<MachineDetails state={state} machine={state.machines[0]} pending={null} deleteError={null}
      pickProject={false} onBack={noop} onAction={noop} onLogin={noop} onCancelLogin={noop}
      onAddProject={noop} onDismissDeleteError={noop} onError={noop} />);
    for (const label of ["Open terminal", "Attach", "Command", "Logs", "Diagnostics", "Auto sleep", "Size and delete"]) {
      expect(details).toContain(label);
    }
    expect(details).toContain('role="tablist"');
    const { call } = mockBackend(new URLSearchParams({ provider: p.id }));
    await call("template_action", { request: { action: "start", name: "Workspace", source: "", tools: true, packages: ["jq"] } });
    const draft = await call("get_state", undefined);
    const view = render(<TemplatesView state={draft} onBack={noop} onSync={noop} />);
    for (const step of ["github", "ssh", "claude", "codex"] as const) {
      const label = draft.checklist.steps.find((s) => s.id === step)?.label;
      expect(label).toBeTruthy();
      expect(view).toContain(label!);
      await call("template_action", { request: { action: "signIn", step } });
    }
    expect((await call("get_state", undefined)).checklist.steps.filter((s) => s.done)).toHaveLength(4);
    await call("template_action", { request: { action: "pause" } });
    expect((await call("get_state", undefined)).catalog.draft?.paused).toBeTrue();
    await call("template_action", { request: { action: "resume" } });
    await call("template_action", { request: { action: "save" } });
    const saved = await call("get_state", undefined);
    expect(saved.catalog.images[0].recipe).toEqual({ tools: true, packages: ["jq"] });
    const templates = render(<TemplatesView state={saved} onBack={noop} onSync={noop} />);
    expect(templates).toContain("Sync template across accounts");
    expect(templates).toContain("Portable template");
    await call("template_action", { request: { action: "saveRecipe", name: "Build", source: saved.catalog.active,
      tools: false, packages: ["git"] } });
    const portable = await call("get_state", undefined);
    expect(portable.catalog.draft).toBeNull();
    expect(portable.catalog.images[1].recipe).toEqual({ tools: true, packages: ["git", "jq"] });
    expect(portable.catalog.images[1].portable).toBeTrue();
    expect(render(<NewMachine state={portable} onCreate={noop} onBack={noop} />)).toContain("Local base image");
  });
});

test("compatible endpoints without native snapshots can save and sync portable templates", () => {
  const state = preview("provider=e2b&accounts=ssh&template=1");
  const provider = providers.find((p) => p.id === "e2b")!;
  state.activeProvider = { ...provider, name: "Minitap Machines",
    capabilities: { ...provider.capabilities, templateBuilder: false } };
  const settings = render(<SettingsView state={state} onShow={noop} onSave={done} onAddMcp={done}
    onBaseEnv={noop} onDeleteTemplate={done} onSignOut={done} onQuit={noop} onBack={noop} />);
  expect(settings).toContain(">Templates<");
  const panel = render(<TemplatesView state={state} onBack={noop} onSync={noop} />);
  expect(panel).toContain("Save portable template");
  expect(panel).toContain("Sync template across accounts");
  expect(panel).not.toContain("Creates a billable setup machine");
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
  const initial = render(<DeveloperView onBack={noop} />);
  // Base UI emits data-unchecked="" for unchecked choices. Check the
  // actual native and ARIA states, including the hidden form controls.
  expect(initial.match(/aria-checked="false"/g)).toHaveLength(6);
  expect(initial).not.toMatch(/\s(?:checked|data-checked)(?:\s|=|>)/);
  expect(initial).not.toContain('aria-checked="true"');
});

for (const origin of providers) test(`${origin.name} can sync one selected profile and recipe to the other nine accounts without switching defaults`, async () => {
  const ids = [origin.id, ...providers.map((p) => p.id).filter((id) => id !== origin.id)];
  const { call } = mockBackend(new URLSearchParams({ provider: ids[0], accounts: ids.slice(1).join(","), template: "1" }));
  const choices = await call("developer_targets", { includeMachines: true });
  const source = choices.find((c) => c.target.reference === "sample")!.target;
  expect(choices.some((c) => c.target.machine)).toBeTrue();
  const targets = choices.filter((c) => !c.target.machine && c.target.account !== source.account).map((c) => c.target);
  expect(targets).toHaveLength(9);
  const settings = { claudeKey: "", codexKey: "", githubToken: "", gitName: "J", gitEmail: "j@example.invalid", publicKey: "", signCommits: true };
  expect(await call("sync_developer", { targets: [source], settings })).toBe(1);
  for (let i = 0; i < 2; i++) {
    expect(await call("sync_template", { source, targets, credentials: true })).toBe(9);
  }
  const enrolled = await call("developer_targets", undefined);
  expect(enrolled.filter((c) => c.enabled)).toHaveLength(10);
  expect(await call("sync_developer", { source, targets, settings: null })).toBe(9);
  for (const t of targets) {
    await call("select_account", { id: t.account });
    const { catalog } = await call("get_state", undefined);
    expect(catalog.active).toBe("");
    expect(catalog.images).toHaveLength(1);
    expect(catalog.images[0].portable).toBeTrue();
    expect(catalog.images[0].source).toBeNull();
    expect(catalog.images[0].reference).not.toBe(source.reference);
    expect(catalog.images[0].recipe).toEqual({ tools: true, packages: ["jq"] });
  }
});

test("delayed machine commands cannot use the account selected after rendering", async () => {
  const backend = mockBackend(new URLSearchParams("provider=boat&accounts=modal&machines=1"));
  const before = await backend.call("get_state", undefined);
  await backend.call("select_account", { id: "modal/default" });
  const after = await backend.call("get_state", undefined);
  expect(before.connection).toBeTruthy();
  expect(before.connection).not.toBe(after.connection);
  await expect(backend.call("create_machine", { name: "stale", size: "small", template: false }, before.connection!))
    .rejects.toContain("connection changed");
  expect((await backend.call("get_state", undefined)).machines).toEqual(after.machines);
});
