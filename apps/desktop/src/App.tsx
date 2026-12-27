import { useCallback, useEffect, useRef, useState } from "react";
import { call, errorText, useUiState } from "./api";
import type { BaseEnvStepId, LocalProject, McpClient, MachineView, SetupAction, UiState } from "./types";
import { machineKey, type Action, type LoginAction } from "./machine";
import { BaseEnvCard, BaseEnvView, SetupBaseEnvCard } from "./components/BaseEnv";
import { MachineRow } from "./components/MachineRow";
import { NewMachine, type NewMachineChoice } from "./components/NewMachine";
import { supportsUpdates, updates } from "./updates";
import { UpdateIndicator } from "./components/Updates";
import { SettingsView } from "./components/SettingsView";
import { MachineDetails } from "./components/MachineDetails";
import { AccountSwitch, ProviderPicker } from "./components/ProviderPicker";
import { TemplatesView } from "./components/TemplatesView";
import { DeveloperView } from "./components/DeveloperView";
import { SpendingView } from "./components/SpendingView";
import { accountId, APP_NAME, costSource, currentProvider } from "./cloud";
import { SetupView } from "./components/SetupView";
import { Header } from "./components/SubHeader";
import { Costs } from "./components/Costs";
import { Spinner, ToastContext, type ShowToast } from "./components/common";
import { Icon } from "./components/Icons";

/** "machine:<id>" = that machine's details */
type View = "providers" | "connection" | "templates" | "developer" | "spending" | "list" | "new" | "settings" | "baseEnv" | `machine:${string}`;
interface Toast {
  id: number;
  text: string;
  tone: "error" | "info";
}

function useToast() {
  const [toast, setToast] = useState<Toast | null>(null);
  useEffect(() => {
    if (!toast) return;
    const t = setTimeout(() => setToast(null), toast.tone === "error" ? 6000 : 4000);
    return () => clearTimeout(t);
  }, [toast]);
  const show: ShowToast = useCallback((text, tone = "error") => setToast({ id: Date.now(), text, tone }), []);
  return { toast, show, dismiss: () => setToast(null) };
}

export default function App() {
  const { state, loadError, retry } = useUiState();
  useEffect(() => {
    if (!supportsUpdates) return;
    const timer = setTimeout(() => updates.check(true), 5_000);
    return () => clearTimeout(timer);
  }, []);
  const { toast, show, dismiss } = useToast();
  // kept here so "dismiss" holds for as long as the app runs
  const [hideBaseEnvHint, setHideBaseEnvHint] = useState(false);
  const dismissBaseEnvHint = useCallback(() => setHideBaseEnvHint(true), []);

  let body;
  if (loadError) {
    body = (
      <>
        <Header />
        <div className="view">
          <div className="view-body center">
            <p className="lede">Couldn't reach {APP_NAME}. {loadError}</p>
            <button className="btn btn-primary" onClick={retry}>
              Try again
            </button>
          </div>
        </div>
      </>
    );
  } else if (state?.setup === "apiKey") {
    body = <ProviderPicker key={state.activeProfile ? accountId(state.activeProfile) : "first"} state={state} />;
  } else if (!state || state.setup !== "ready") {
    body = <Setup state={state} onError={show} />;
  } else {
    body = <Ready key={state.activeProfile ? accountId(state.activeProfile) : ""} state={state} toast={show} baseEnvHint={!hideBaseEnvHint} onDismissBaseEnvHint={dismissBaseEnvHint} />;
  }

  return (
    <ToastContext.Provider value={show}>
      <div className="app">
        {body}
        {toast ? (
          <div key={toast.id} className={`toast is-${toast.tone}`} role={toast.tone === "error" ? "alert" : "status"} onClick={dismiss}>
            <Icon name={toast.tone === "error" ? "alert" : "check"} size={15} />
            <span>{toast.text}</span>
          </div>
        ) : null}
      </div>
    </ToastContext.Provider>
  );
}

function without<T>(record: Record<string, T>, key: string): Record<string, T> {
  const { [key]: _, ...rest } = record;
  return rest;
}

function Setup({ state, onError }: { state: UiState | null; onError: ShowToast }) {
  const act = (action: SetupAction) => call("setup_action", { action }).catch((e) => onError(errorText(e)));
  return (
    <>
      <Header />
      <SetupView setup={state?.setup ?? "starting"} busy={state?.setupBusy ?? false} onAction={act} />
    </>
  );
}

function Ready({
  state,
  toast,
  baseEnvHint,
  onDismissBaseEnvHint,
}: {
  state: UiState;
  toast: ShowToast;
  baseEnvHint: boolean;
  onDismissBaseEnvHint: () => void;
}) {
  const [view, setView] = useState<View>("list");
  const provider = currentProvider(state);
  const settings = () => setView("settings");
  const [fromSettings, setFromSettings] = useState(false);
  const [fromTemplates, setFromTemplates] = useState(false);
  const navigate = (next: View) => {
    setFromSettings(view === "settings");
    setFromTemplates(false);
    setView(next);
  };
  const returnToParent = () => setView(fromSettings ? "settings" : "list");
  const draft = state.catalog.draft;
  const warnings = state.accounts.filter((a) => a.warnings && a.profile.account && (!state.activeProfile || accountId(a.profile) !== accountId(state.activeProfile)));
  const [pickProject, setPickProject] = useState(false); // details opened to add a project there
  const [pending, setPending] = useState<Record<string, string>>({});
  const [deleteErrors, setDeleteErrors] = useState<Record<string, string>>({});
  const [startingBaseEnv, setStartingBaseEnv] = useState(false);
  const [basePending, setBasePending] = useState<BaseEnvStepId | "save" | "discard" | null>(null);
  const back = useCallback(() => setView("list"), []);
  const detailsError = useCallback((text: string) => toast(`Couldn't load details: ${text}`), [toast]);

  const detailsId = view.startsWith("machine:") ? view.slice("machine:".length) : null;
  const selected = detailsId ? state.machines.find((m) => m.id === detailsId) : undefined;
  const canOpen = (m: MachineView) => !!m.id && m.state !== "creating";

  // the machine went away (deleted) while its details were open
  useEffect(() => {
    if (detailsId && !selected) setView("list");
  }, [detailsId, selected]);

  // Leave the base env view once it is gone (saved, discarded, or it never came up). A new one
  // gets a moment to show up in the state.
  const sawBaseEnv = useRef(false);
  useEffect(() => {
    if (view !== "baseEnv") {
      sawBaseEnv.current = false;
      return;
    }
    if (state.baseEnv) {
      sawBaseEnv.current = true;
      return;
    }
    if (startingBaseEnv) return;
    const t = setTimeout(() => setView("list"), sawBaseEnv.current ? 0 : 1500);
    return () => clearTimeout(t);
  }, [view, state.baseEnv, startingBaseEnv]);

  const openDetails = (m: MachineView, pick = false) => {
    setPickProject(pick);
    setView(`machine:${m.id}`);
  };

  // Not a tracked action: a clone can take minutes, and its progress shows on the machine.
  const addProject = (m: MachineView, p: LocalProject) =>
    call("add_project", { id: m.id, projectId: p.id }).then(
      () => toast(`${p.title} is on ${m.name}`, "info"),
      (e) => toast(`Couldn't add ${p.title} to ${m.name}: ${errorText(e)}`),
    );

  // Not tracked actions either: the browser part can take minutes, and the machine shows it, with Cancel.
  const login = (m: MachineView, l: LoginAction) => {
    const [running, done] =
      l.cmd === "sign_in_agent"
        ? [call("sign_in_agent", { id: m.id, instanceId: l.agent.instanceId }), `${l.agent.name} is signed in on ${m.name}`]
        : l.cmd === "sign_in_github"
          ? [call("sign_in_github", { id: m.id }), `GitHub is signed in on ${m.name}`]
          : [call("turn_on_connect", { id: m.id }), `${m.name} is reachable from your other devices`];
    running.then(
      (finished) => finished && toast(done, "info"),
      (e) => toast(`${m.name}: ${errorText(e)}`),
    );
  };
  const cancelLogin = (m: MachineView) => call("cancel_login", { id: m.id }).catch((e) => toast(`${m.name}: ${errorText(e)}`));

  /** Runs a machine command, showing `busy` on its row meanwhile. */
  const track = (m: MachineView, busy: string, job: () => Promise<void>) => {
    const key = machineKey(m);
    setPending((p) => ({ ...p, [key]: busy }));
    job()
      .catch((e) => toast(`${m.name}: ${errorText(e)}`))
      .finally(() => setPending((p) => without(p, key)));
  };

  const act = (m: MachineView, a: Action) =>
    track(m, a.busy, async () => {
      const key = machineKey(m);
      const acceptHint = () => toast(`Switch to T3 Code to accept "${m.name}"`, "info");
      switch (a.cmd) {
        case "delete_machine":
          setDeleteErrors((d) => without(d, key));
          try {
            await call("delete_machine", { id: m.id, discard: a.discard });
          } catch (e) {
            if (a.discard) throw e;
            setDeleteErrors((d) => ({ ...d, [key]: errorText(e) }));
          }
          return;
        case "keep_awake":
          await call("keep_awake", { id: m.id, minutes: a.minutes });
          return;
        case "resize_machine":
          await call("resize_machine", { id: m.id, size: a.size });
          return;
        case "open_machine":
          await call("open_machine", { id: m.id, thread: a.thread });
          if (!m.paired) acceptHint();
          return;
        default:
          await call(a.cmd, { id: m.id });
          if (a.cmd === "pair_machine") acceptHint();
      }
    });

  const addMcp = (client: McpClient) => call("add_mcp", { client }).catch((e) => toast(errorText(e)));

  const create = (choice: NewMachineChoice) => {
    setView("list");
    call("create_machine", choice).catch((e) => toast(errorText(e)));
  };

  /** Opens the base env view, creating the VM unless there is one already. */
  const openBaseEnv = (edit: boolean) => {
    setView("baseEnv");
    if (state.baseEnv || startingBaseEnv) return;
    setStartingBaseEnv(true);
    call("start_base_env", { edit })
      .catch((e) => toast(`Couldn't start the base env: ${errorText(e)}`))
      .finally(() => setStartingBaseEnv(false));
  };

  const baseStep = (step: BaseEnvStepId) => {
    setBasePending(step);
    call("base_env_step", { step })
      .catch((e) => toast(errorText(e)))
      // a discard may have started meanwhile
      .finally(() => setBasePending((p) => (p === step ? null : p)));
  };

  const endBaseEnv = (how: "save" | "discard") => {
    setBasePending(how);
    call(how === "save" ? "save_base_env" : "discard_base_env", undefined)
      .then(() => how === "save" && toast("Template saved", "info"))
      .catch((e) => toast(`Couldn't ${how} the base env: ${errorText(e)}`))
      .finally(() => setBasePending(null));
  };

  const run = (job: Promise<unknown>) => job.then(() => {}).catch((e) => toast(errorText(e)));

  if (view === "providers" || view === "connection") {
    return <ProviderPicker state={state} onBack={returnToParent} reconnect={view === "connection" && state.activeProfile ? state.activeProfile : undefined} />;
  }
  if (view === "templates") return <TemplatesView state={state} onBack={returnToParent} onSync={() => { setFromTemplates(true); setView("developer"); }} />;
  if (view === "developer") return <DeveloperView onBack={fromTemplates ? () => setView("templates") : returnToParent} />;
  if (view === "spending") return <SpendingView state={state} onBack={returnToParent} />;

  if (selected) {
    return (
      <MachineDetails
        key={selected.id}
        machine={selected}
        state={state}
        pending={pending[machineKey(selected)] ?? null}
        deleteError={deleteErrors[machineKey(selected)] ?? null}
        pickProject={pickProject}
        onAction={(a) => act(selected, a)}
        onLogin={(l) => login(selected, l)}
        onCancelLogin={() => cancelLogin(selected)}
        onAddProject={(p) => addProject(selected, p)}
        onDismissDeleteError={() => setDeleteErrors((d) => without(d, machineKey(selected)))}
        onError={detailsError}
        onBack={back}
      />
    );
  }

  if (view === "baseEnv") {
    return (
      <BaseEnvView
        baseEnv={state.baseEnv}
        pending={basePending}
        onStep={baseStep}
        onCancelLogin={() => run(call("cancel_base_env_login", undefined))}
        onTerminal={() => state.baseEnv && run(call("open_terminal", { id: state.baseEnv.id }))}
        onSave={() => endBaseEnv("save")}
        onDiscard={() => endBaseEnv("discard")}
        onBack={back}
      />
    );
  }

  const baseEnvCard = !provider.capabilities.baseEnv ? null : state.baseEnv ? (
    <BaseEnvCard baseEnv={state.baseEnv} onOpen={() => setView("baseEnv")} />
  ) : startingBaseEnv ? (
    <p className="busy card status-card">
      <Spinner /> Starting your base env…
    </p>
  ) : !state.template && baseEnvHint ? (
    <SetupBaseEnvCard onSetUp={() => openBaseEnv(false)} onDismiss={onDismissBaseEnvHint} />
  ) : null;

  return (
    <>
      {view === "new" ? (
        <NewMachine state={state} onCreate={create} onBack={back} />
      ) : view === "settings" ? (
        <SettingsView
          state={state}
          onSave={(settings) =>
            call("update_settings", { settings }).catch((e) => {
              toast(errorText(e));
              throw e;
            })
          }
          onShow={navigate}
          onAddMcp={addMcp}
          onBaseEnv={openBaseEnv}
          onDeleteTemplate={() => run(call("delete_template", undefined))}
          onSignOut={() => run(call("clear_api_key", undefined))}
          onQuit={() => run(call("quit_app", undefined))}
          onBack={back}
        />
      ) : (
        <>
          <Header>
            <AccountSwitch state={state} onAdd={() => navigate("providers")} onError={toast} />
            <button className="btn btn-icon btn-ghost" onClick={() => setView("settings")} aria-label="Settings">
              <Icon name="settings" />
            </button>
          </Header>
          <div className="view">
            <div className="view-body list-body">
              {supportsUpdates && <UpdateIndicator onOpen={settings} />}
              {warnings.length > 0 && <button className="btn btn-link billing-alert" onClick={settings}>
                <Icon name="alert" size={14} /> Check billing on {warnings.length} other {warnings.length === 1 ? "account" : "accounts"}
              </button>}
              {baseEnvCard}
              {provider.capabilities.templateBuilder && <button className="card line nav-line" onClick={() => navigate("templates")}>
                <span className="line-text">
                  <span className="line-title">{draft ? draft.name : "Templates"}</span>
                  <span className={draft && !draft.paused ? "billing-alert" : "hint"}>{draft ?
                    draft.warning ? "Sleep unconfirmed · Check billing" : draft.cleanup ? "Finish setup VM cleanup" :
                    draft.paused ? "Setup VM paused" : "Setup VM may be billing" :
                    state.catalog.images.find((i) => i.reference === state.catalog.active)?.name ?? "Sign in once and install your tools"}</span>
                </span><Icon name="chevron" size={14} />
              </button>}
              {state.machines.length === 0 ? (
                <div className="empty">
                  <h1 className="title">No machines yet</h1>
                  <p className="lede">
                    {provider.id === "ssh" ? "Attach your Linux host to T3 Code. Your hosting plan stays in effect." :
                      <>Run T3 Code on {provider.name}. {provider.idleCost}</>}
                  </p>
                  <button className="btn btn-primary btn-lg" onClick={() => setView("new")}>
                    <Icon name="plus" /> {provider.id === "ssh" ? "Attach host" : "New machine"}
                  </button>
                </div>
              ) : (
                <section className="section">
                  <div className="list-head">
                    <h2 className="section-title">
                      Machines
                      <span className="count">{state.machines.length}</span>
                    </h2>
                    {provider.id !== "ssh" && <button className="btn btn-sm btn-outline" onClick={() => setView("new")}>
                      <Icon name="plus" size={14} /> New machine
                    </button>}
                  </div>
                  <ul className="list">
                    {state.machines.map((m) => (
                      <MachineRow
                        key={machineKey(m)}
                        provider={provider}
                        machine={m}
                        sizes={state.sizes}
                        pending={pending[machineKey(m)] ?? null}
                        deleteError={deleteErrors[machineKey(m)] ?? null}
                        onAction={(a) => act(m, a)}
                        onLogin={(l) => login(m, l)}
                        onCancelLogin={() => cancelLogin(m)}
                        onDismissDeleteError={() => setDeleteErrors((d) => without(d, machineKey(m)))}
                        onOpen={canOpen(m) ? (pick) => openDetails(m, pick) : undefined}
                      />
                    ))}
                  </ul>
                </section>
              )}
            </div>
          </div>
        </>
      )}
      {view === "list" && (costSource(state)
        ? <Costs costs={state.costs} account={state.account} estimated={costSource(state) === "estimated"} />
        : <button className="btn btn-link cost-link" onClick={() => navigate("spending")}>Set a rate to estimate costs</button>)}
    </>
  );
}
