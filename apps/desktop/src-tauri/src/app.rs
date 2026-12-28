//! The app's model: machines, settings, setup checks, costs and the reaper. UI-agnostic; the tray
//! and the dev CLI both drive it.

use crate::agent37::{self, pricing, Client, KeyCheck};
use crate::baseenv::{self, BaseEnv, EnvState, Forwarder, JsonFile, Persist, TemplateRecord};
use crate::keychain::KeyStore;
use crate::cloud::{LaunchOptions, Profile, Provider, ProviderId};
use crate::machine::resize::DiskView;
use crate::machine::{provision, signin, Event, MachineRuntime, Power, Shared, WatchdogPhase};
use crate::proxy;
use crate::ssh::Ssh;
use crate::store::{Doomed, Settings, Spend, State, Store};
use crate::t3desktop::T3Desktop;
use anyhow::{anyhow, bail, Context, Result};
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::{mpsc, Notify};
use tokio::task::JoinHandle;

const FIRST_PORT: u16 = 47731;
/// Machines ever created here: deleted ones keep their port.
const PORTS: u16 = 1000;
/// How often a delete Agent37 hasn't confirmed is tried again.
const REAP_RETRY: Duration = Duration::from_secs(60);
/// Pending this long since this launch first tried it: the user is told, and it is tried on.
const REAP_WARN: Duration = Duration::from_secs(15 * 60);
/// Every machine's power is read from one list of instances: this often while one is changing
/// (waking, going to sleep, being made or resized), this often otherwise, and sooner after a
/// failed list.
const POLL_FAST: Duration = Duration::from_secs(5);
const POLL_SLOW: Duration = Duration::from_secs(45);
const POLL_RETRY: Duration = Duration::from_secs(10);
/// Asked to poll now: not more often than this.
const POLL_MIN: Duration = Duration::from_secs(1);
/// Costs are looked up this often, and whenever a machine starts or stops.
const COSTS_EVERY: Duration = Duration::from_secs(300);
/// Opening the panel looks them up again once older than this.
const COSTS_FRESH: Duration = Duration::from_secs(30);
/// `metadata.app` of this app's instances.
pub use crate::branding::APP_TAG;
/// The base env module's state, in the app data dir.
pub const BASE_ENV_FILE: &str = "baseenv.json";

/// Why the app cannot run yet, in the order the user has to fix it.
#[derive(Clone, Copy, Debug, Default, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub enum Setup {
    /// The first check is still running.
    #[default]
    Starting,
    Ready,
    /// No working Agent37 API key yet.
    ApiKey,
    InstallT3,
}

/// The stored key, unless Agent37 refuses it (an unreachable Agent37 doesn't count: the key was
/// good when saved), then T3 Code's desktop app.
pub async fn check_setup(keys: &KeyStore) -> (Setup, Option<Client>, Option<T3Desktop>) {
    let key = match keys.key() {
        Ok(Some(key)) => key,
        Ok(None) => return (Setup::ApiKey, None, None),
        Err(e) => {
            tracing::warn!("{e:#}");
            return (Setup::ApiKey, None, None);
        }
    };
    let Ok(a37) = Client::new(&key) else { return (Setup::ApiKey, None, None) };
    match a37.check_key().await {
        KeyCheck::Rejected(why) => {
            tracing::warn!("the saved Agent37 key was refused: {why}");
            return (Setup::ApiKey, None, None);
        }
        KeyCheck::Unreachable(why) => tracing::warn!("checking the Agent37 key: {why}"),
        KeyCheck::Valid(_) => {}
    }
    let Some(t3) = T3Desktop::locate() else { return (Setup::InstallT3, Some(a37), None) };
    (Setup::Ready, Some(a37), Some(t3))
}

/// How `set_api_key` refuses a key none of the tracked machines is in: the UI offers to use
/// it anyway (`confirm`) on an error that starts so.
pub use crate::branding::OTHER_WORKSPACE;
/// At most this many tracked instances are looked up with a new key.
const KEY_CHECKS: usize = 10;

/// Identifies an Agent37 key in the state file without holding it: the truncated SHA-256.
pub fn key_id(key: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(format!("a3dock agent37 key\0{}", key.trim()));
    digest[..8].iter().map(|b| format!("{b:02x}")).collect()
}

/// The instances the state tracks, machines first: what a new key must reach.
pub fn tracked_instances(state: &State) -> Vec<String> {
    let machines = state.machines.iter().map(|m| m.id.clone());
    machines.chain(state.doomed.iter().filter_map(|d| d.instance.clone())).collect()
}

/// Checks a pasted key with Agent37, then keeps it: the client for it. With machines tracked
/// (`tracked`: instance ids), the key must reach one of them, unless `confirm`: a key for
/// another workspace would show every machine deleted and leave its VMs billing unseen.
/// `may_change` runs last before the key is kept: whatever refuses a key change now.
pub async fn set_api_key(
    keys: &KeyStore,
    key: &str,
    tracked: &[String],
    confirm: bool,
    may_change: impl FnOnce() -> Result<()>,
) -> Result<Client> {
    let key = key.trim();
    if key.is_empty() {
        bail!("paste your Agent37 API key");
    }
    let a37 = Client::new(key)?;
    check_new_key(&a37, tracked, confirm).await?;
    may_change()?;
    keys.save(key)?;
    Ok(a37)
}

/// `set_api_key`'s checks of a key: Agent37 takes it, and it reaches a tracked instance.
pub async fn check_new_key(a37: &Client, tracked: &[String], confirm: bool) -> Result<()> {
    match a37.check_key().await {
        KeyCheck::Valid(_) => {}
        KeyCheck::Rejected(why) | KeyCheck::Unreachable(why) => bail!("{why}"),
    }
    if !confirm && !tracked.is_empty() {
        let mut reached = false;
        for id in tracked.iter().take(KEY_CHECKS) {
            if a37.instance(id).await.context("checking the key's workspace")?.is_some() {
                reached = true;
                break;
            }
        }
        if !reached {
            bail!(
                "{OTHER_WORKSPACE}. Keep your current key to go on using them, or use this one anyway: \
                 they stay listed, and come back with a key for their workspace."
            );
        }
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, Serialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum MachineState {
    Working,
    Idle,
    Sleeping,
    Asleep,
    Waking,
    Creating,
    Missing,
    Unknown,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct MachineView {
    pub provider: ProviderId,
    pub sleep_warning: Option<String>,
    pub budget_warning: Option<String>,
    pub month_cost: Option<f64>,
    pub data_disk_gib: Option<u32>,
    pub id: String,
    pub name: String,
    pub size: String,
    pub state: MachineState,
    pub detail: String,
    /// Why the last wake failed, in plain words, until one succeeds or T3 answers anyway; not while it wakes again.
    pub wake_error: Option<String>,
    /// Set while `detail` counts down, so the UI can tick it between updates.
    pub countdown: Option<Countdown>,
    pub paired: bool,
    /// Its agents whose sign-in is known.
    pub agents: Vec<AgentLogin>,
    /// No agent there is signed in: it needs one of those A3Dock can sign in.
    pub needs_sign_in: bool,
    /// The browser sign-in A3Dock runs there.
    pub login: Option<crate::machine::login::LoginView>,
    /// Empty while unknown.
    pub t3_version: String,
    /// Its T3 projects as last seen, and those being added (with their progress).
    pub projects: Vec<crate::machine::projects::MachineProject>,
    /// When a "keep awake" runs out (unix ms); none when off or until stopped.
    pub keep_awake_until: Option<u64>,
    pub keep_awake_forever: bool,
    /// An agent there waits on the user: a resize waits until it next goes idle.
    pub waiting: bool,
    /// T3 Connect is on: other devices reach it with the user's T3 account.
    pub connect: bool,
    pub disk: Option<DiskView>,
    /// gh is signed in there; none while unknown.
    pub github: Option<bool>,
    pub from_template: bool,
}

/// `detail` as `template` with `{left}` filled in: the time left until `ends_at` (unix ms).
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Countdown {
    pub template: &'static str,
    pub ends_at: u64,
}

/// Deadlines under 2 s apart are the same: each status a machine reports puts its own at a
/// slightly different time.
impl PartialEq for Countdown {
    fn eq(&self, other: &Self) -> bool {
        self.template == other.template && self.ends_at.abs_diff(other.ends_at) < 2000
    }
}

impl Countdown {
    fn new(template: &'static str, secs: u64, from: SystemTime) -> Self {
        Self { template, ends_at: unix_ms_after(from, secs) }
    }

    fn text(&self, secs: u64) -> String {
        self.template.replace("{left}", &human_secs(secs))
    }
}

/// Saturates: `secs` comes from the machine and may be anything.
fn unix_ms_after(from: SystemTime, secs: u64) -> u64 {
    let from_ms = from.duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64;
    from_ms.saturating_add(secs.saturating_mul(1000))
}

#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MachineUsage {
    pub today: f64,
    pub month: f64,
    pub awake_secs_today: u64,
}

#[derive(Clone, Debug, Default, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Costs {
    /// The UI can distinguish an unavailable meter from a real, settled zero.
    pub source: Option<CostSource>,
    pub current: bool,
    pub today: f64,
    pub month: f64,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub enum CostSource {
    Billed,
    Estimated,
}

/// A machine being created: it holds its name and local port until it exists.
struct Creating {
    name: String,
    step: String,
    port: u16,
    /// Its create's tag (`metadata.machine`, the idempotency key).
    tag: String,
    /// Its instance, once Agent37 answered.
    instance: Option<String>,
}

impl Creating {
    /// What the reaper deletes if it never finishes: its instance, or whatever carries its tag
    /// (the create's answer may have been lost).
    fn doomed(&self) -> Doomed {
        Doomed { instance: self.instance.clone(), tag: Some(self.tag.clone()) }
    }
}

/// An instance with this app's tag that it doesn't track: not a machine, not being made or
/// deleted, not the base env. A create whose answer was lost and whose key Agent37 didn't honour,
/// a create that finished after the reaper gave up looking, or another computer's A3Dock on the
/// same workspace. It bills its disk until someone deletes it; A3Dock never does on its own.
#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Untracked {
    pub id: String,
    pub name: Option<String>,
    pub status: String,
    /// Unix seconds.
    pub created: i64,
}

/// What the reaper knows this launch of one it deletes.
struct Reaping {
    since: Instant,
    /// The user was told it stays pending.
    told: bool,
    /// Its delete ran (for a tag: it was looked for once): only then does Agent37 not having it
    /// confirm it gone.
    deleted: bool,
}

struct Running {
    machine: Arc<MachineRuntime>,
    tasks: Vec<JoinHandle<()>>,
}

pub struct App {
    pub templates: crate::templates::Templates,
    pub shared: Arc<Shared>,
    store: Store,
    saving: Mutex<()>,
    pub(crate) data_dir: PathBuf,
    pub(crate) profile: Profile,
    machines: RwLock<Vec<Running>>,
    creating: Mutex<Vec<Creating>>,
    /// When costs were last looked up.
    costs_at: Mutex<Option<Instant>>,
    /// By usage row id, gone instances included: `Spend`.
    spend: Arc<Mutex<HashMap<String, Spend>>>,
    observed: Mutex<HashMap<String, Instant>>,
    retired_ports: Mutex<Vec<u16>>,
    /// What the reaper deletes until Agent37 confirms it gone. Saved, so a quit picks up next launch.
    doomed: Mutex<Vec<Doomed>>,
    /// The setup VM and the user's template, kept in `baseenv.json`: the one record of the
    /// template machines are made from.
    base_env: Option<BaseEnv>,
    pub(crate) credential_id: String,
    ports: Arc<Mutex<HashSet<u16>>>,
    /// Wakes the reaper for something just given up.
    reaper: Notify,
    /// `key_id` of the key last seen to reach the tracked instances: saved with the state.
    key_id: Mutex<Option<String>>,
    /// This app's instances it doesn't track, as last listed, and those the user was told of.
    untracked: Mutex<Vec<Untracked>>,
    untracked_told: Mutex<HashSet<String>>,
    /// The background loops: stopped when the key is forgotten.
    tasks: Mutex<Vec<JoinHandle<()>>>,
}

/// How the base env reaches its VM, and its options. `App::new` takes this app's SSH and A3Dock's
/// names; tests and the live check bring their own. `options.app` is always the app's tag.
pub struct BaseEnvSetup {
    pub forwarder: Arc<dyn Forwarder>,
    pub options: baseenv::Options,
}

pub struct Workspace {
    pub profile: Profile,
    pub credential_id: String,
    pub ports: Arc<Mutex<HashSet<u16>>>,
}

impl App {
    /// `app_tag`: `metadata.app` of this app's instances, `APP_TAG` but in tests.
    pub fn new(
        a37: Client,
        t3: T3Desktop,
        data_dir: PathBuf,
        events: mpsc::UnboundedSender<Event>,
        app_tag: &str,
    ) -> Result<Arc<Self>> {
        Self::with_base_env(a37, t3, data_dir, events, app_tag, None)
    }

    /// `App::new` with the base env's SSH and options given (`None`: the app's own). The caller
    /// runs `base_env().resume_on_launch()` once, and `refresh` while the user looks at it.
    pub fn with_base_env(
        a37: Client,
        t3: T3Desktop,
        data_dir: PathBuf,
        events: mpsc::UnboundedSender<Event>,
        app_tag: &str,
        base_env: Option<BaseEnvSetup>,
    ) -> Result<Arc<Self>> {
        let identity = key_id(a37.key());
        let workspace = Workspace { profile: Profile::legacy(), credential_id: identity, ports: Default::default() };
        Self::with_provider(a37.into(), workspace, t3, data_dir, events, app_tag, base_env)
    }

    pub fn with_provider(
        cloud: Provider,
        workspace: Workspace,
        t3: T3Desktop,
        data_dir: PathBuf,
        events: mpsc::UnboundedSender<Event>,
        app_tag: &str,
        base_env: Option<BaseEnvSetup>,
    ) -> Result<Arc<Self>> {
        let Workspace { profile, credential_id, ports } = workspace;
        if profile.provider != cloud.id() {
            bail!("This connection belongs to another provider.");
        }
        let store = Store::new(&data_dir);
        let state = store.load().context("reading machine state")?;
        // A machine saved meanwhile owns its instance.
        let doomed: Vec<Doomed> = state
            .doomed
            .into_iter()
            .filter(|d| !state.machines.iter().any(|m| d.instance.as_ref() == Some(&m.id)))
            .collect();
        // A key that wrote this state, or one for a state with nothing to lose, reaches what it
        // tracks. Another key must first be seen to reach one of its instances.
        let current_key = credential_id.clone();
        let vouched = state.key_id.as_ref().is_none_or(|k| *k == current_key) || (state.machines.is_empty() && doomed.is_empty());
        let key_id = if vouched { Some(current_key) } else { state.key_id.clone() };
        let (ssh, base_env) = if let Some(a37) = cloud.agent37() {
            let ssh = Ssh::new(a37.clone(), &data_dir)?.with_account(&profile.account);
            let BaseEnvSetup { forwarder, mut options } =
                base_env.unwrap_or_else(|| BaseEnvSetup { forwarder: Arc::new(ssh.clone()), options: baseenv::Options::default() });
            options.app = app_tag.to_owned();
            let changed = events.clone();
            let base_env = BaseEnv::with_options(
                a37.clone(),
                forwarder,
                Arc::new(JsonFile(data_dir.join(BASE_ENV_FILE))),
                move || {
                    let _ = changed.send(Event::Changed);
                },
                open_web_page,
                options,
            )
            .context("reading the base env state")?;
            (Some(ssh), Some(base_env))
        } else {
            (None, None)
        };
        let spend = Arc::new(Mutex::new(state.spend));
        let shared = Arc::new(Shared {
            spend: spend.clone(),
            cloud,
            ssh,
            app_tag: app_tag.to_owned(),
            t3: t3.with_token_file(data_dir.join("t3-token")),
            settings: RwLock::new(state.settings.clone()),
            events,
            http: Shared::edge_http()?,
            costs_stale: Notify::new(),
            power_poll: Notify::new(),
            key_vouched: vouched.into(),
        });
        let app = Arc::new(Self {
            profile,
            templates: crate::templates::Templates::load(&data_dir)?,
            shared,
            store,
            saving: Mutex::new(()),
            data_dir,
            machines: RwLock::new(Vec::new()),
            creating: Mutex::new(Vec::new()),
            costs_at: Mutex::new(None),
            spend,
            observed: Default::default(),
            retired_ports: Mutex::new(state.retired_ports),
            doomed: Mutex::new(doomed),
            base_env,
            credential_id,
            ports,
            reaper: Notify::new(),
            key_id: Mutex::new(key_id),
            untracked: Mutex::new(Vec::new()),
            untracked_told: Mutex::new(HashSet::new()),
            tasks: Mutex::new(Vec::new()),
        });
        for record in state.machines {
            app.spawn(app.runtime(record));
        }
        let loops = [
            tokio::spawn(app.clone().reap()),
            tokio::spawn(app.clone().follow_power()),
            tokio::spawn(app.clone().follow_costs()),
        ];
        app.tasks.lock().unwrap().extend(loops);
        Ok(app)
    }

    /// The key reaches this app's instances (it listed or made one): from now on Agent37 not
    /// having one means it is gone.
    fn vouch_for_key(&self) {
        if self.shared.key_vouched.swap(true, std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        tracing::info!("the credential reaches this account's machines");
        *self.key_id.lock().unwrap() = Some(self.credential_id.clone());
        self.shared.persist();
    }

    /// Stops every loop and proxy of this app: the key it runs with was forgotten. Machines keep
    /// existing on Agent37; a new App takes them up again. So does the base env, whose sign-in
    /// ends here (`check_key_change` refuses while one runs).
    pub fn shutdown(&self) {
        self.templates.disconnect();
        if let Some(env) = &self.base_env {
            env.cancel_login();
        }
        self.tasks.lock().unwrap().drain(..).for_each(|t| t.abort());
        for r in self.machines.write().unwrap().drain(..) {
            r.tasks.iter().for_each(JoinHandle::abort);
        }
    }

    /// Follows every machine's power with one list of instances a poll.
    async fn follow_power(self: Arc<Self>) {
        loop {
            let wait = match self.poll_power().await {
                Ok(()) => self.poll_interval(),
                Err(e) => {
                    tracing::warn!("listing instances: {e:#}");
                    POLL_RETRY
                }
            };
            tokio::select! {
                _ = self.shared.power_poll.notified() => tokio::time::sleep(POLL_MIN).await,
                _ = tokio::time::sleep(wait) => {}
            }
        }
    }

    /// Fast while any machine is changing state, or about to.
    fn poll_interval(&self) -> Duration {
        let changing = !self.creating.lock().unwrap().is_empty()
            || self.machines().iter().any(|m| {
                (m.power().in_transition() && !m.not_in_workspace())
                    || m.is_waking()
                    || m.is_quiet()
                    || m.resizing().is_some()
                    || m.watchdog_status().is_some_and(|w| w.phase != WatchdogPhase::Active)
            });
        if changing { POLL_FAST } else { POLL_SLOW }
    }

    async fn poll_power(&self) -> Result<()> {
        // Missing is final: nothing left to ask about it.
        let machines: Vec<_> = self.machines().into_iter().filter(|m| m.power() != Power::Missing).collect();
        let provider = &self.shared.cloud;
        // Listed with no machines too: it also finds what this app doesn't track.
        let listed = provider.instances_of(&self.shared.app_tag).await?;
        if !self.shared.key_vouched() {
            let doomed: HashSet<String> = self.doomed.lock().unwrap().iter().filter_map(|d| d.instance.clone()).collect();
            if listed.iter().any(|i| machines.iter().any(|m| m.id() == i.id) || doomed.contains(&i.id)) {
                self.vouch_for_key();
            }
        }
        self.note_untracked(&listed);
        for m in machines {
            match listed.iter().find(|i| i.id == m.id()) {
                Some(instance) => {
                    m.observe(Some(instance));
                }
                // Gone, if Agent37 says so of it: a list leaving it out is not enough.
                None => match provider.instance(&m.id()).await {
                    Ok(instance) => {
                        m.observe(instance.as_ref());
                    }
                    Err(e) => tracing::warn!("reading {} on {}: {e:#}", m.id(), provider.id().info().name),
                },
            }
        }
        Ok(())
    }

    /// This app's instances it doesn't track, as last listed.
    pub fn untracked(&self) -> Vec<Untracked> {
        self.untracked.lock().unwrap().clone()
    }

    /// Finds what carries this app's tag on Agent37 but is none of its own: not a machine, not
    /// being made (by its instance or its create's tag), not on the reaper's list, not the base
    /// env. Logged and kept for `untracked`; the user is told once of each. Never deleted here:
    /// it may be another computer's.
    fn note_untracked(&self, listed: &[agent37::Instance]) {
        // Read in the order an instance moves between them (see `save`), each after the list:
        // one that moved meanwhile is in a later one.
        let (creating_ids, creating_tags): (HashSet<String>, HashSet<String>) = {
            let creating = self.creating.lock().unwrap();
            (creating.iter().filter_map(|c| c.instance.clone()).collect(), creating.iter().map(|c| c.tag.clone()).collect())
        };
        let machines: HashSet<String> = self.machines().iter().map(|m| m.id()).collect();
        let (doomed_ids, doomed_tags): (HashSet<String>, HashSet<String>) = {
            let doomed = self.doomed.lock().unwrap();
            (doomed.iter().filter_map(|d| d.instance.clone()).collect(), doomed.iter().filter_map(|d| d.tag.clone()).collect())
        };
        let base_env = self.base_env.as_ref().and_then(BaseEnv::instance_id);
        let templates = self.templates.view();
        let untracked: Vec<Untracked> = listed
            .iter()
            .filter(|i| {
                let tag = i.meta("machine").unwrap_or_default();
                !templates.owns(&i.id, tag)
                    && !machines.contains(&i.id)
                    && !creating_ids.contains(&i.id)
                    && !doomed_ids.contains(&i.id)
                    && !creating_tags.contains(tag)
                    && !doomed_tags.contains(tag)
                    && base_env.as_ref() != Some(&i.id)
                    && i.meta("role") != Some("baseenv")
                    && !matches!(i.status, agent37::Status::Deleting | agent37::Status::Deleted)
            })
            .map(|i| Untracked {
                id: i.id.clone(),
                name: i.name.clone(),
                status: i.status.to_string(),
                created: i.created,
            })
            .collect();
        let new: Vec<Untracked> = {
            let mut told = self.untracked_told.lock().unwrap();
            untracked.iter().filter(|u| told.insert(u.id.clone())).cloned().collect()
        };
        for u in &new {
            let name = u.name.as_deref().unwrap_or(&u.id);
            let provider = &self.provider().info().name;
            let product = crate::branding::NAME;
            tracing::warn!("{name} ({}, {}) carries {product}'s tag on {provider} but isn't tracked here", u.id, u.status);
            self.shared.notify(
                format!("A VM {product} isn't tracking"),
                format!("{name} ({}) may be billing on {provider}. Check whether another computer uses it before removing it in the provider dashboard.", u.id),
            );
        }
        let changed = {
            let mut kept = self.untracked.lock().unwrap();
            let changed = *kept != untracked;
            *kept = untracked;
            changed
        };
        if changed {
            self.shared.changed();
        }
    }

    /// Looks costs up on a timer and whenever a machine starts or stops.
    async fn follow_costs(self: Arc<Self>) {
        loop {
            self.refresh_costs().await;
            let settings = self.settings();
            let interval =
                if settings.limited() || settings.hourly_rate.is_some() { Duration::from_secs(60) } else { COSTS_EVERY };
            tokio::select! {
                _ = self.shared.costs_stale.notified() => {}
                _ = tokio::time::sleep(interval) => {}
            }
        }
    }

    /// Someone looks at the costs: looked up again unless just done.
    pub fn want_fresh_costs(&self) {
        if self.costs_at.lock().unwrap().is_none_or(|t| t.elapsed() >= COSTS_FRESH) {
            self.shared.costs_stale.notify_one();
        }
    }

    /// Deletes what was given up until Agent37 confirms each gone: an instance left behind bills
    /// its disk without limit, and Agent37 can be unreachable for a while. Done only once Agent37
    /// has no such instance after a delete ran, never on a delete's answer alone.
    async fn reap(self: Arc<Self>) {
        let mut reaping: HashMap<String, Reaping> = HashMap::new();
        loop {
            if self.reap_pass(&mut reaping).await {
                tokio::select! {
                    _ = self.reaper.notified() => {}
                    _ = tokio::time::sleep(REAP_RETRY) => {}
                }
            } else {
                self.reaper.notified().await;
            }
        }
    }

    /// Works each doomed instance; a create's tag becomes the instances that carry it. Returns
    /// whether any is left.
    async fn reap_pass(&self, reaping: &mut HashMap<String, Reaping>) -> bool {
        self.find_tagged(reaping).await;
        let doomed = self.doomed.lock().unwrap().clone();
        let provider = &self.shared.cloud;
        let mut confirmed = false;
        for d in doomed {
            let Some(id) = &d.instance else { continue };
            // Under a key not yet seen to reach this app's instances, a 404 may be another
            // workspace's answer: deleted again on every pass, never taken for gone.
            let gone = async {
                match provider.instance(id).await {
                    Ok(_) if provider.id() == ProviderId::Ssh => true,
                    Ok(None) => self.shared.key_vouched(),
                    Ok(Some(vm)) if vm.status == crate::cloud::Status::Deleted => true,
                    Ok(Some(_)) => {
                        self.vouch_for_key();
                        false
                    }
                    Err(_) => false,
                }
            };
            if self.reap_one(reaping, id, gone, provider.delete_instance(id)).await {
                confirmed = true;
                self.doomed.lock().unwrap().retain(|x| x.instance.as_ref() != Some(id));
            }
        }
        if confirmed {
            self.shared.persist();
        }
        !self.doomed.lock().unwrap().is_empty()
    }

    /// A create whose answer never came (a quit, a lost answer) may still have made an instance:
    /// found by its tag. One not found on two lists made none.
    async fn find_tagged(&self, reaping: &mut HashMap<String, Reaping>) {
        let tags: Vec<String> = self.doomed.lock().unwrap().iter().filter(|d| d.instance.is_none()).filter_map(|d| d.tag.clone()).collect();
        if tags.is_empty() {
            return;
        }
        let listed = match self.shared.cloud.instances().await {
            Ok(listed) => listed,
            Err(e) => return tracing::warn!("listing instances to find unfinished creates: {e:#}"),
        };
        let mut doomed = self.doomed.lock().unwrap();
        for tag in tags {
            let made: Vec<String> = listed
                .iter()
                .filter(|i| self.shared.cloud.matches_launch(i, &self.shared.app_tag, &tag))
                .map(|i| i.id.clone())
                .collect();
            let key = format!("tag:{tag}");
            // Not looked for under a key that may be another workspace's.
            let looked = reaping.get(&key).is_some_and(|p| p.deleted) && self.shared.key_vouched();
            if made.is_empty() && !looked {
                reaping.insert(key, Reaping { since: Instant::now(), told: false, deleted: true });
                continue;
            }
            reaping.remove(&key);
            doomed.retain(|d| !(d.instance.is_none() && d.tag.as_ref() == Some(&tag)));
            for id in made {
                if !doomed.iter().any(|d| d.instance.as_ref() == Some(&id)) {
                    doomed.push(Doomed { instance: Some(id), tag: Some(tag.clone()) });
                }
            }
        }
        drop(doomed);
        self.shared.persist();
    }

    /// Deletes `id` unless Agent37 confirms it `gone`, which counts only after a delete ran.
    /// Unconfirmed (as when Agent37's answer failed), it is deleted again. Tells the user once of
    /// one pending past `REAP_WARN`. Returns whether it is confirmed gone.
    async fn reap_one(
        &self,
        reaping: &mut HashMap<String, Reaping>,
        id: &str,
        gone: impl Future<Output = bool>,
        delete: impl Future<Output = Result<()>>,
    ) -> bool {
        let p = reaping.entry(id.to_owned()).or_insert(Reaping { since: Instant::now(), told: false, deleted: false });
        if p.deleted && gone.await {
            reaping.remove(id);
            return true;
        }
        if let Err(e) = delete.await {
            tracing::warn!("deleting instance {id}: {e:#}");
        }
        p.deleted = true;
        if !p.told && p.since.elapsed() >= REAP_WARN {
            p.told = true;
            let provider = &self.provider().info().name;
            self.shared.notify(
                format!("{provider} hasn't confirmed a delete"),
                format!(
                    "The VM {id} may still be billing on {provider}. Retrying automatically. Check the provider dashboard."
                ),
            );
        }
        false
    }

    fn machine_dir(&self, id: &str) -> PathBuf {
        self.data_dir.join("machines").join(id)
    }

    fn runtime(&self, record: crate::store::Machine) -> Arc<MachineRuntime> {
        let dir = self.machine_dir(&record.id);
        Arc::new(MachineRuntime::new(self.shared.clone(), record, dir))
    }

    /// Starts the machine's proxy and background loop.
    fn spawn(&self, machine: Arc<MachineRuntime>) {
        let proxy_machine = machine.clone();
        let proxy = tokio::spawn(async move {
            let port = proxy_machine.record().local_port;
            if let Err(e) = proxy::serve(proxy_machine.clone()).await {
                tracing::error!("proxy on port {port} failed: {e:#}");
                proxy_machine.shared.notify(
                    crate::branding::NAME,
                    format!("{} cannot listen on port {port}: {e}", proxy_machine.record().name),
                );
            }
        });
        let runner = tokio::spawn(machine.clone().run());
        self.machines.write().unwrap().push(Running { machine, tasks: vec![proxy, runner] });
    }

    pub fn machines(&self) -> Vec<Arc<MachineRuntime>> {
        self.machines.read().unwrap().iter().map(|r| r.machine.clone()).collect()
    }

    /// By id, or by name ignoring case.
    pub fn machine(&self, machine: &str) -> Result<Arc<MachineRuntime>> {
        self.machines()
            .into_iter()
            .find(|m| m.id() == machine || m.record().name.eq_ignore_ascii_case(machine))
            .ok_or_else(|| anyhow!("no machine {machine}"))
    }

    pub fn settings(&self) -> Settings {
        self.shared.settings.read().unwrap().clone()
    }

    /// Most updates are queued on the event loop. Allocation also checkpoints
    /// synchronously, so serialize the whole snapshot, including reading it.
    pub fn save(&self) {
        if let Err(e) = self.save_state() {
            tracing::error!("saving state: {e:#}");
        }
    }

    fn save_state(&self) -> Result<()> {
        let _guard = self.saving.lock().unwrap();
        // One lock at a time: a guard in a field initializer would live until the end of the `let`.
        let spend = self.spend.lock().unwrap().clone();
        let retired_ports = self.retired_ports.lock().unwrap().clone();
        // In this order: an instance moves from `creating` to a machine or `doomed`, and from a
        // machine to `doomed`, each added before it leaves, so a racing save sees it in one or
        // both, never neither. `App::new` gives "both" to the machine. A create still running is
        // saved as doomed: deleted at the next launch if the app quit before it finished.
        let creating: Vec<Doomed> = self.creating.lock().unwrap().iter().map(Creating::doomed).collect();
        let machines = self.machines().iter().map(|m| m.record()).collect();
        let doomed = self.doomed.lock().unwrap().iter().cloned().chain(creating).collect();
        let key_id = self.key_id.lock().unwrap().clone();
        let state = State { machines, settings: self.settings(), spend, retired_ports, doomed, key_id };
        self.store.save(&state)
    }

    pub async fn update_settings(&self, settings: Settings) -> Result<()> {
        let caps = self.provider().capabilities();
        settings.validate(caps)?;
        let old = self.settings();
        if caps.native_spend_limit {
            // Record each acknowledged change. If the next machine rejects the update,
            // the panel and a subsequent retry must see what the provider actually saved.
            for m in self.machines() {
                let id = m.id();
                let limit = settings.machine_limits.get(&id);
                if limit == old.machine_limits.get(&id) {
                    continue;
                }
                self.provider()
                    .set_limit(&id, limit.copied())
                    .await
                    .with_context(|| format!("Saving the limit on {}. Earlier changes still apply.", m.record().name))?;
                {
                    let mut current = self.shared.settings.write().unwrap();
                    if let Some(limit) = limit {
                        current.machine_limits.insert(id, *limit);
                    } else {
                        current.machine_limits.remove(&id);
                    }
                }
                self.shared.persist();
                self.shared.changed();
            }
        }
        if old.hourly_rate != settings.hourly_rate {
            self.observed.lock().unwrap().clear();
            *self.costs_at.lock().unwrap() = None;
        }
        *self.shared.settings.write().unwrap() = settings;
        self.shared.persist();
        self.shared.changed();
        self.shared.costs_stale.notify_one();
        Ok(())
    }

    /// Claims the name and a local port for a new machine, so concurrent creates never share
    /// either.
    fn reserve(&self, name: &str, tag: &str) -> Result<u16> {
        let mut creating = self.creating.lock().unwrap();
        let records: Vec<_> = self.machines().iter().map(|m| m.record()).collect();
        if self.provider().id() == ProviderId::Ssh && (!records.is_empty() || !creating.is_empty()) {
            bail!("A custom SSH account manages one existing host. Add another SSH profile for a second host.");
        }
        let names = records.iter().map(|m| &m.name).chain(creating.iter().map(|c| &c.name));
        if names.into_iter().any(|n| n.eq_ignore_ascii_case(name)) {
            bail!("a machine called {name} already exists");
        }
        let retired = self.retired_ports.lock().unwrap();
        let used: Vec<u16> = records
            .iter()
            .map(|m| m.local_port)
            .chain(creating.iter().map(|c| c.port))
            .chain(retired.iter().copied())
            .collect();
        let mut ports = self.ports.lock().unwrap();
        let port = (FIRST_PORT..FIRST_PORT + PORTS)
            .find(|p| !ports.contains(p) && !used.contains(p) && std::net::TcpListener::bind(("127.0.0.1", *p)).is_ok())
            .ok_or_else(|| anyhow!("no free local port"))?;
        ports.insert(port);
        creating.push(Creating { name: name.to_owned(), step: "Preparing".into(), port, tag: tag.to_owned(), instance: None });
        Ok(port)
    }

    /// Saved at once: a quit or crash from here on leaves the instance billed. Its costs count
    /// from now, whatever becomes of it.
    fn set_creating_instance(&self, name: &str, instance: &str) {
        if let Some(c) = self.creating.lock().unwrap().iter_mut().find(|c| c.name == name) {
            c.instance = Some(instance.to_owned());
        }
        self.track_spend(instance, instance);
        self.save();
    }

    fn set_creating_step(&self, name: &str, step: &str) {
        if let Some(c) = self.creating.lock().unwrap().iter_mut().find(|c| c.name == name) {
            c.step = step.to_owned();
        }
        self.shared.changed();
    }

    /// Creates a machine, from the user's template if `template`, then adds this computer's T3
    /// projects `projects` (ids) to it.
    pub async fn create_machine(
        self: &Arc<Self>,
        name: &str,
        size: &str,
        template: bool,
        projects: Vec<String>,
    ) -> Result<Arc<MachineRuntime>> {
        self.launch(name, size, template, projects, LaunchOptions::default()).await
    }

    pub async fn launch(
        self: &Arc<Self>,
        name: &str,
        size: &str,
        template: bool,
        projects: Vec<String>,
        mut options: LaunchOptions,
    ) -> Result<Arc<MachineRuntime>> {
        if template && self.provider().capabilities().template_builder && options.template.is_empty() {
            options.template = self.templates.view().active;
            if options.template.is_empty() {
                bail!("Save a template first, or use the default image.");
            }
        }
        options.validate(self.provider().id())?;
        if let Some(reason) = self.shared.budget_warning(None) {
            bail!("{reason}. Adjust the cap or wait for the next UTC month.");
        }
        if !valid_name(name) {
            bail!("machine names are 1-32 lowercase letters, digits or dashes, starting with a letter or digit");
        }
        provision::size(size)?;
        let template = match template && self.provider().capabilities().base_env {
            true => Some(self.template().ok_or_else(|| anyhow!("there is no base env template yet; set one up, or start from plain Ubuntu"))?),
            false => None,
        };
        let reference = template.as_ref().map_or(options.template.as_str(), |t| t.snapshot_id.as_str());
        let developer = self.developer_settings(reference)?;
        let tag = format!("{}-{}", APP_TAG, random_tag());
        let port = self.reserve(name, &tag)?;
        self.shared.changed();
        let result = async {
            let version = self.shared.t3.version().await?;
            // If a provider allocates a VM but the response is lost, the next
            // launch must already know the tag to look up. A queued write can
            // lose the race with the outgoing request.
            self.save_state().context("Saving the machine reservation before allocation")?;
            let new = provision::NewMachine {
                name,
                size,
                template: template.as_ref(),
                t3_version: &version,
                local_port: port,
                app_tag: &self.shared.app_tag,
                machine_tag: &tag,
            };
            let record = provision::create(
                &self.shared.cloud,
                &new,
                &options,
                |instance| self.set_creating_instance(name, &instance.id),
                |step| self.set_creating_step(name, step),
            )
            .await?;
            let machine = self.runtime(record);
            if let Some(settings) = developer {
                self.set_creating_step(name, "Applying developer settings");
                settings.apply(&machine).await?;
            }
            // Before pairing: T3 Code's onboarding needs the descriptor and session right away.
            // On failure the machine's loop primes it again.
            if let Err(e) = machine.prime().await {
                tracing::warn!("priming {}: {e:#}", machine.id());
            }
            self.spawn(machine.clone());
            // Made with this key: it reaches this app's instances.
            self.vouch_for_key();
            self.shared.power_poll.notify_one();
            Ok::<_, anyhow::Error>(machine)
        }
        .await;
        // A failed create's instance goes to the reaper, with `creating` still locked: see `save`.
        let failed = {
            let mut creating = self.creating.lock().unwrap();
            let c = creating.iter().position(|c| c.name == name).map(|i| creating.remove(i));
            match c.filter(|_| result.is_err()) {
                Some(c) => {
                    self.doomed.lock().unwrap().push(c.doomed());
                    true
                }
                None => false,
            }
        };
        self.save();
        self.shared.changed();
        self.shared.costs_stale.notify_one();
        if failed {
            self.ports.lock().unwrap().remove(&port);
            self.reaper.notify_one();
        }
        let machine = result?;
        let (app, m) = (self.clone(), machine.clone());
        tokio::spawn(async move {
            for id in projects {
                if let Err(e) = app.add_project(&m, &id).await {
                    tracing::warn!("adding project {id} to {}: {e:#}", m.id());
                    app.shared.notify(format!("A project didn't reach {}", m.record().name), agent37::plain(&e));
                }
            }
        });
        // The machine exists either way; its row still offers "Add to T3 Code".
        if let Err(e) = self.pair(&machine) {
            self.shared.notify(format!("Couldn't open T3 Code for {name}"), format!("{e:#}; use Add to T3 Code"));
        }
        Ok(machine)
    }

    /// This computer's T3 projects that can go to a machine: those with a git remote.
    pub async fn local_projects(&self) -> Result<Vec<crate::projects::Project>> {
        self.shared.t3.projects().await
    }

    /// Adds this computer's T3 project `project` (its id, path or title) to the machine as T3
    /// Code's "Add to another machine" does: cloned from its remote, with its env files. Resolves
    /// once cloned.
    pub async fn add_project(&self, machine: &MachineRuntime, project: &str) -> Result<crate::projects::Project> {
        let project = self
            .local_projects()
            .await?
            .into_iter()
            .find(|p| p.id == project || p.path == project || p.title.eq_ignore_ascii_case(project))
            .ok_or_else(|| anyhow!("no project {project} with a git remote"))?;
        let (files, mut failed) = self.shared.t3.files_to_copy(&project).await?;
        failed.extend(machine.add_project(&project, files).await?);
        if !failed.is_empty() {
            self.shared.notify(
                format!("Some of {}'s files didn't reach {}", project.title, machine.record().name),
                failed.join("\n"),
            );
        }
        Ok(project)
    }

    /// Opens T3 Code's own "add backend" confirmation for this machine.
    pub fn pair(&self, machine: &MachineRuntime) -> Result<()> {
        let code = machine.auth.new_pairing_code();
        let pairing_url = format!("http://localhost:{}/pair#token={code}", machine.record().local_port);
        open_url(&format!("t3code://pair?pairingUrl={}", urlencoding::encode(&pairing_url)))
    }

    /// Refuses while work runs on the machine, unless `discard`. T3 Code offers no way to remove
    /// a backend from outside, so a paired machine ends with T3 Code in front and a note on what
    /// to remove there.
    pub async fn delete_machine(&self, machine: &MachineRuntime, discard: bool) -> Result<()> {
        if !discard {
            machine.check_idle_before_delete().await?;
        }
        let record = {
            // Held until retired: a later wake then sees Missing.
            let _waking = machine.waking.lock().await;
            machine.retire();
            machine.cancel_login();
            machine.record()
        };
        let id = record.id.as_str();
        // The reaper deletes it on Agent37, saved with the state below, until Agent37 confirms
        // it gone. Its usage stays counted: Agent37 keeps a deleted instance's rows.
        self.provider().invalidate(id);
        self.shared.settings.write().unwrap().machine_limits.remove(id);
        if self.provider().id() == ProviderId::Ssh {
            self.provider().delete_instance(id).await?;
        } else {
            self.doomed.lock().unwrap().push(Doomed { instance: Some(record.id.clone()), tag: None });
        }
        let running = {
            let mut machines = self.machines.write().unwrap();
            let idx = machines.iter().position(|r| r.machine.id() == id);
            idx.map(|i| machines.remove(i))
        };
        if let Some(r) = running {
            r.tasks.iter().for_each(JoinHandle::abort);
        }
        self.retired_ports.lock().unwrap().push(record.local_port);
        // Saved before the slow part: a quit meanwhile must not bring back a machine with no dir.
        self.shared.persist();
        self.shared.changed();
        self.reaper.notify_one();
        let _ = std::fs::remove_dir_all(machine.dir());
        if let Err(e) = self.shared.t3.unlink(&record.environment_id).await {
            tracing::warn!("unlinking {id} from T3 Code: {e:#}");
        }
        if !record.client_tokens.is_empty() {
            self.shared.notify(
                format!("Remove {} from T3 Code", record.name),
                "T3 Code still lists it. Remove it there under Settings → Environments.",
            );
            let _ = self.shared.t3.activate();
        }
        Ok(())
    }

    pub fn views(&self) -> Vec<MachineView> {
        let mut views: Vec<MachineView> = self.machines().iter().map(|m| view(m)).collect();
        for c in self.creating.lock().unwrap().iter() {
            views.push(MachineView {
                provider: self.provider().id(),
                sleep_warning: None,
                budget_warning: None,
                month_cost: None,
                data_disk_gib: None,
                id: String::new(),
                name: c.name.clone(),
                size: String::new(),
                state: MachineState::Creating,
                detail: c.step.clone(),
                wake_error: None,
                countdown: None,
                paired: false,
                agents: Vec::new(),
                needs_sign_in: false,
                login: None,
                t3_version: String::new(),
                projects: Vec::new(),
                keep_awake_until: None,
                keep_awake_forever: false,
                waiting: false,
                connect: false,
                disk: None,
                github: None,
                from_template: false,
            });
        }
        views
    }

    /// Totals count every usage row of this app this month: deleted machines', the base env's
    /// and the template's included.
    pub fn costs(&self) -> Costs {
        let (day, month) = periods(chrono::Utc::now());
        let caps = self.provider().capabilities();
        let source = if caps.billing_and_cost && !caps.estimated_cost {
            Some(CostSource::Billed)
        } else if caps.estimated_cost || self.settings().hourly_rate.is_some() {
            Some(CostSource::Estimated)
        } else {
            None
        };
        let mut costs = Costs {
            current: source.is_some() && self.costs_at.lock().unwrap().is_some_and(|t| t.elapsed() <= COSTS_EVERY * 2),
            source,
            ..Default::default()
        };
        for spend in self.spend.lock().unwrap().values() {
            let u = usage(spend, day, month);
            costs.today += u.today;
            costs.month += u.month;
        }
        costs
    }

    fn usage(&self, machine: &MachineRuntime) -> MachineUsage {
        let (day, month) = periods(chrono::Utc::now());
        let id = machine.id();
        let mut total = MachineUsage::default();
        for spend in self.spend.lock().unwrap().values().filter(|s| s.machine == id) {
            let u = usage(spend, day, month);
            total.today += u.today;
            total.month += u.month;
            total.awake_secs_today += u.awake_secs_today;
        }
        total
    }

    /// Counts usage row `id` (an instance, a snapshot) in the totals from the next lookup on,
    /// under `machine` (empty: none, such as the base env and the template).
    pub fn track_spend(&self, id: &str, machine: &str) {
        let (day, _) = periods(chrono::Utc::now());
        let blank = Spend { machine: machine.to_owned(), at: 0, day, today: 0.0, awake_secs_today: 0, month: 0.0 };
        self.spend.lock().unwrap().entry(id.to_owned()).or_insert(blank);
    }

    /// Looks up this month's and today's usage (Agent37 bills by UTC day, settling within 2 h). A
    /// failed lookup keeps the last known figures, never a fake zero.
    pub async fn refresh_costs(&self) {
        let now = chrono::Utc::now();
        let today = now.date_naive();
        let first = chrono::Datelike::with_day(&today, 1).unwrap_or(today);
        let provider = &self.shared.cloud;
        if !provider.capabilities().billing_and_cost {
            if let Some(hourly) = self.settings().hourly_rate {
                let mut machines: Vec<_> =
                    self.machines().into_iter().map(|m| (m.id(), m.power() == Power::Running)).collect();
                if let Some(draft) = self.templates.view().draft
                    && let Some(id) = draft.id
                {
                    // Never count an offline or unreachable setup VM as running.
                    let running =
                        matches!(provider.instance(&id).await, Ok(Some(vm)) if vm.status == crate::cloud::Status::Running);
                    machines.push((id, running));
                }
                {
                    let mut observed = self.observed.lock().unwrap();
                    let mut spend = self.spend.lock().unwrap();
                    let live: HashSet<_> = machines.iter().map(|(id, _)| id.clone()).collect();
                    observed.retain(|id, _| live.contains(id));
                    spend.retain(|id, s| live.contains(id) || s.day >= periods(now).1);
                    for (id, running) in machines {
                        let seconds = observed.remove(&id).map_or(0, |t| t.elapsed().as_secs() as i64);
                        if running {
                            observed.insert(id.clone(), Instant::now());
                        }
                        let row = spend.entry(id.clone()).or_insert_with(|| Spend {
                            machine: id,
                            at: 0,
                            day: 0,
                            today: 0.0,
                            month: 0.0,
                            awake_secs_today: 0,
                        });
                        crate::budget::accrue(row, hourly, seconds, now);
                    }
                }
                *self.costs_at.lock().unwrap() = Some(Instant::now());
                self.shared.persist();
                self.shared.changed();
            }
            return;
        }
        let mut ids: HashSet<_> = self.spend.lock().unwrap().keys().cloned().collect();
        ids.extend(self.machines().iter().map(|m| m.id()));
        ids.extend(self.templates.view().billable_ids().map(str::to_owned));
        let ids: Vec<_> = ids.into_iter().collect();
        let (day_rows, month_rows) =
            match tokio::try_join!(provider.usage(today, today, &ids), provider.usage(first, today, &ids)) {
                Ok(rows) => rows,
                Err(e) => return tracing::warn!("reading usage: {e:#}"),
            };
        // What is this app's: its machines, what it deleted, the base env VM and the template's
        // snapshot (its storage, a row by its snapshot id). A replaced template's and a deleted
        // base env's rows stay in `spend` while they bill this month.
        let base_env: Vec<String> = self
            .base_env
            .as_ref()
            .and_then(BaseEnv::instance_id)
            .into_iter()
            .chain(self.template().map(|t| t.snapshot_id))
            .chain(self.templates.view().billable_ids().map(str::to_owned))
            .filter(|id| !id.is_empty())
            .collect();
        let mut ours: HashMap<String, String> =
            self.spend.lock().unwrap().iter().map(|(id, s)| (id.clone(), s.machine.clone())).collect();
        ours.extend(self.machines().iter().map(|m| (m.id(), m.id())));
        ours.extend(self.doomed.lock().unwrap().iter().filter_map(|d| d.instance.clone()).map(|id| (id.clone(), id)));
        ours.extend(base_env.iter().map(|id| (id.clone(), String::new())));
        // What still bills: kept at zero until its first rows. The rest goes once it has none
        // this month (a deleted machine's last month).
        let mut live: HashSet<String> = self.machines().iter().map(|m| m.id()).collect();
        live.extend(self.doomed.lock().unwrap().iter().filter_map(|d| d.instance.clone()));
        live.extend(base_env);
        let (day, month) = periods(now);
        let mut spend = self.spend.lock().unwrap();
        for (id, machine) in ours {
            if day_rows.unavailable(&id) || month_rows.unavailable(&id) {
                // Retain the last confirmed charge until the UTC month rolls over.
                continue;
            }
            let (d, m) = (day_rows.row(&id), month_rows.row(&id));
            if d.is_none() && m.is_none() && !(spend.contains_key(&id) && live.contains(&id)) {
                spend.remove(&id);
                continue;
            }
            let row = Spend {
                machine,
                at: now.timestamp(),
                day,
                today: d.map_or(0.0, |r| pricing::usd(r.total_micros)),
                awake_secs_today: d.map_or(0, |r| r.awake_minutes.max(0) as u64 * 60),
                month: m.map_or(0.0, |r| pricing::usd(r.total_micros)),
            };
            spend.insert(id, row);
        }
        spend.retain(|_, s| s.day >= month);
        drop(spend);
        *self.costs_at.lock().unwrap() = Some(Instant::now());
        self.shared.persist();
        self.shared.changed();
    }

    pub fn provider(&self) -> &Provider {
        &self.shared.cloud
    }

    pub fn ssh(&self) -> Option<&Ssh> {
        self.shared.ssh.as_ref()
    }

    /// The setup VM and the template: the base env commands go to it.
    pub fn base_env(&self) -> Option<&BaseEnv> {
        self.base_env.as_ref()
    }

    /// The template `create_machine` makes machines from, as the base env saved it.
    pub fn has_template(&self) -> bool {
        self.template().is_some() || !self.templates.view().active.is_empty()
    }

    pub fn template(&self) -> Option<TemplateRecord> {
        self.base_env.as_ref().and_then(BaseEnv::template_record)
    }

    /// Refuses to give up this app's key while the base env runs something that writes its state
    /// when it ends (a setup, a save, a sign-in): it would finish after the next app on the new
    /// key loaded that state, and write over it.
    pub fn check_key_change(&self) -> Result<()> {
        if self.templates.busy() || self.templates.view().draft.is_some() {
            bail!("Finish or discard the open template before changing accounts.");
        }
        if !self.creating.lock().unwrap().is_empty() {
            bail!("A machine is being created. Wait for it to finish first.");
        }
        let Some(env) = self.base_env.as_ref().and_then(|e| e.view().0) else { return Ok(()) };
        if env.login.is_some() {
            bail!("a sign-in is open on your base env; finish or cancel it first");
        }
        match env.state {
            EnvState::Creating => bail!("your base env is still being set up; wait for it, or discard it first"),
            EnvState::Saving => bail!("your template is being saved; wait for it to finish"),
            EnvState::Ready | EnvState::Failed => Ok(()),
        }
    }

    /// A shell on a machine (by id or name) or the base env (by id), in the system terminal.
    pub async fn open_terminal(&self, id: &str) -> Result<()> {
        if let Some(ssh) = self.ssh() {
            let (instance, title) = self.terminal_target(id)?;
            return ssh.open_terminal(&instance, &title);
        }
        self.machine(id)?.open_console().await
    }

    /// The instance `open_terminal` reaches for `id`, and its window's title.
    fn terminal_target(&self, id: &str) -> Result<(String, String)> {
        match self.machine(id) {
            Ok(m) => Ok((m.id(), format!("{} · {}", crate::branding::NAME, m.record().name))),
            Err(_) if self.base_env.as_ref().and_then(BaseEnv::instance_id).as_deref() == Some(id) => {
                Ok((id.to_owned(), format!("{} · base env", crate::branding::NAME)))
            }
            Err(e) => Err(e),
        }
    }
}

/// After a new key was saved, with no app running: when the key's workspace has none of what
/// `baseenv.json` names (its template, its VM, templates still to delete), that file is another
/// workspace's. It is moved aside, so the new key's base env starts empty instead of acting on
/// names its workspace doesn't have; nothing is deleted. Kept when any of them is found, and
/// when Agent37 can't say. Returns the template it named, for telling the user it still bills
/// in the other workspace.
pub async fn set_aside_other_workspaces_base_env(data_dir: &Path, a37: &Client) -> Result<Option<TemplateRecord>> {
    let file = JsonFile(data_dir.join(BASE_ENV_FILE));
    let saved = file.load()?;
    let templates = saved.template.iter().map(|t| t.name.clone()).chain(saved.stale_templates.iter().cloned());
    let mut checked = false;
    for name in templates.collect::<Vec<_>>() {
        if a37.template(&name).await.context("checking the key's workspace")?.is_some() {
            return Ok(None);
        }
        checked = true;
    }
    if let Some(id) = saved.base_env.as_ref().and_then(|r| r.instance_id.as_deref()) {
        if a37.instance(id).await.context("checking the key's workspace")?.is_some() {
            return Ok(None);
        }
        checked = true;
    }
    if !checked {
        return Ok(None);
    }
    let aside = data_dir.join(format!("baseenv.other-workspace-{}.json", chrono::Utc::now().timestamp_millis()));
    std::fs::rename(&file.0, &aside).with_context(|| format!("moving {} aside", file.0.display()))?;
    tracing::warn!("the new key's workspace has none of the base env's records: moved them to {}", aside.display());
    Ok(saved.template)
}

/// "at 14:30" today, "Tue 14:30" on another day.
fn local_time(t: chrono::DateTime<chrono::Utc>) -> String {
    let t = t.with_timezone(&chrono::Local);
    if t.date_naive() == chrono::Local::now().date_naive() {
        t.format("at %H:%M").to_string()
    } else {
        t.format("%a %H:%M").to_string()
    }
}

/// Starts of `now`'s UTC day and month, unix seconds: Agent37's usage periods.
pub(crate) fn periods(now: chrono::DateTime<chrono::Utc>) -> (i64, i64) {
    use chrono::{Datelike, TimeZone, Utc};
    let start = |day| {
        Utc.with_ymd_and_hms(now.year(), now.month(), day, 0, 0, 0).single().map(|t| t.timestamp()).unwrap_or_default()
    };
    (start(now.day()), start(1))
}

/// What `spend` counts toward the periods starting at `day` and `month`: nothing for a period
/// that began after its lookup.
fn usage(spend: &Spend, day: i64, month: i64) -> MachineUsage {
    let today = spend.day >= day;
    MachineUsage {
        today: if today { spend.today } else { 0.0 },
        month: if spend.day >= month { spend.month } else { 0.0 },
        awake_secs_today: if today { spend.awake_secs_today } else { 0 },
    }
}

/// A create's tag: unique across launches and computers.
pub(crate) fn random_tag() -> String {
    use rand::RngExt;
    let mut rng = rand::rng();
    (0..16).map(|_| char::from(b"abcdefghijklmnopqrstuvwxyz0123456789"[rng.random_range(0..36)])).collect()
}

/// What the details view (and agents) show about one machine, beyond its MachineView.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MachineDetails {
    pub id: String,
    pub cost_today: f64,
    pub cost_month: f64,
    pub awake_secs_today: u64,
    pub created_at: i64,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AgentLogin {
    /// T3's provider instance id: what sign_in_agent takes.
    pub instance_id: String,
    pub name: String,
    pub signed_in: bool,
    /// A3Dock can sign it in there.
    pub can_sign_in: bool,
}

impl App {
    /// Never wakes the machine.
    pub fn details(&self, machine: &str) -> Result<MachineDetails> {
        let machine = self.machine(machine)?;
        let usage = self.usage(&machine);
        Ok(MachineDetails {
            id: machine.id(),
            cost_today: usage.today,
            cost_month: usage.month,
            awake_secs_today: usage.awake_secs_today,
            created_at: machine.record().created_at,
        })
    }

    /// Brings T3 Code forward on `thread`, or just to the front; an unpaired machine gets the
    /// "add backend" dialog instead.
    pub fn open_in_t3(&self, machine: &MachineRuntime, thread: Option<&str>) -> Result<()> {
        let record = machine.record();
        if record.client_tokens.is_empty() {
            return self.pair(machine);
        }
        match thread {
            Some(thread) => self.shared.t3.open_thread(&record.environment_id, thread),
            None => self.shared.t3.activate(),
        }
    }
}

fn view(m: &MachineRuntime) -> MachineView {
    let r = m.record();
    let provider = &m.provider().info().name;
    let agents = m.cache.lock().unwrap().agents();
    let watchdog = m.watchdog_status();
    let mut countdown = None;
    let mut count_down = |template, secs, from| {
        let c = Countdown::new(template, secs, from);
        let text = c.text(secs);
        countdown = Some(c);
        text
    };
    use MachineState::*;
    let (state, detail) = match (m.power(), &watchdog) {
        (Power::Missing, _) => (Missing, format!("Deleted on {provider}")),
        _ if m.resizing().is_some_and(|r| r.disk) => (Waking, "Growing its disk · back in a few seconds".to_owned()),
        _ if m.resizing().is_some() => (Waking, "Resizing · back in a few seconds".to_owned()),
        // Its last status, a countdown maybe, is stale: none shown.
        (Power::Running, _) if m.watchdog_unanswered() => (Idle, "Watchdog not answering".to_owned()),
        (Power::Running, Some(w)) if w.agents_unknown => (
            Working,
            if m.provider().capabilities().auto_sleep {
                "T3 not answering · stays up 30m max"
            } else {
                "T3 not answering · running"
            }
            .to_owned(),
        ),
        (Power::Running, Some(w)) if w.cpu_busy => (Working, "Working · busy CPU".to_owned()),
        (Power::Running, Some(w)) if w.busy => (Working, working_line(w.working_threads, w.working_subagents)),
        (Power::Running, Some(w)) if w.phase == WatchdogPhase::Active && w.keep_awake_forever => {
            (Idle, "Awake until you stop it".to_owned())
        }
        (Power::Running, Some(w)) if w.phase == WatchdogPhase::Active && w.keep_awake_secs > 0 => {
            (Idle, count_down("Kept awake · {left} left", w.keep_awake_secs, w.received))
        }
        (Power::Running, Some(w)) if w.phase == WatchdogPhase::Active && w.work_due => {
            let due = w.next_due_at.and_then(chrono::DateTime::from_timestamp_millis);
            (Idle, due.map_or("Idle · scheduled work due".to_owned(), |t| format!("Idle · scheduled work {}", local_time(t))))
        }
        (Power::Running, Some(_)) if !m.provider().capabilities().auto_sleep => (Idle, "Running · no auto-sleep".to_owned()),
        (Power::Running, Some(w)) if w.phase == WatchdogPhase::Active => {
            let target = w.idle_target_secs.unwrap_or(w.sleep_after_secs);
            let left = target.saturating_sub(w.idle_secs);
            let template = if target < w.sleep_after_secs {
                "Rate limited · sleeps in {left}"
            } else if w.waiting_threads > 0 {
                "Waiting on you · sleeps in {left}"
            } else {
                "Idle · sleeps in {left}"
            };
            (Idle, count_down(template, left, w.received))
        }
        (Power::Running, Some(_)) | (Power::Stopping, _) => (Sleeping, "Going to sleep".to_owned()),
        (Power::Running, None) => (Idle, "Running".to_owned()),
        (Power::Starting, _) => (Waking, "Waking up".to_owned()),
        (Power::Stopped, _) => match m.scheduled_wake() {
            Some(due) => (Asleep, format!("Asleep · wakes {} for scheduled work", local_time(due))),
            None => (Asleep, "Asleep".to_owned()),
        },
        (Power::Failed, _) => {
            let why = m.instance().and_then(|i| i.status_reason).and_then(|r| r.message);
            (Unknown, why.map_or(format!("Failed on {provider} · Wake to retry"), |w| format!("Failed on {provider}: {w}")))
        }
        (Power::Unknown, _) if m.not_in_workspace() => (Unknown, format!("Not in this key's {provider} workspace")),
        (Power::Unknown, _) => (Unknown, "Checking".to_owned()),
    };
    let running_watchdog = watchdog.as_ref().filter(|_| m.power() == Power::Running && !m.watchdog_unanswered());
    MachineView {
        provider: m.provider().id(),
        sleep_warning: m.sleep_warning(),
        budget_warning: m.budget_warning().map(str::to_owned),
        month_cost: m.month_cost(),
        data_disk_gib: if m.provider().capabilities().online_disk_growth {
            m.instance().map(|vm| vm.resources.disk).filter(|n| *n > 0)
        } else {
            None
        },
        id: r.id.clone(),
        name: r.name.clone(),
        size: r.size.clone(),
        state,
        detail,
        // Waking again, the last failure is no news; gone, it is beside the point.
        wake_error: m.wake_error().filter(|_| !m.is_waking() && m.power() != Power::Missing),
        countdown,
        paired: !r.client_tokens.is_empty(),
        agents: agents
            .iter()
            .filter(|a| matches!(a.status.as_str(), "authenticated" | "unauthenticated"))
            .map(|a| AgentLogin {
                instance_id: a.instance_id.clone(),
                name: a.name.clone(),
                signed_in: a.status == "authenticated",
                can_sign_in: signin::Agent::from_instance(&a.instance_id).is_some(),
            })
            .collect(),
        needs_sign_in: signin::needs_sign_in(&agents),
        login: m.login_view(),
        t3_version: r.t3_version.clone(),
        projects: m.projects(),
        keep_awake_until: running_watchdog
            .filter(|w| w.keep_awake_secs > 0)
            .map(|w| unix_ms_after(w.received, w.keep_awake_secs)),
        keep_awake_forever: running_watchdog.is_some_and(|w| w.keep_awake_forever),
        waiting: running_watchdog.is_some_and(|w| w.waiting_threads > 0),
        connect: r.connect,
        disk: m.disk_view(),
        github: r.github,
        from_template: r.from_template,
    }
}

/// The UI's rule: `^[a-z0-9][a-z0-9-]{0,31}$`.
fn valid_name(name: &str) -> bool {
    let ok = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit();
    name.len() <= 32 && name.starts_with(ok) && name.chars().all(|c| ok(c) || c == '-')
}

/// "Working · 2 threads · 3 subagents".
fn working_line(threads: u32, subagents: u32) -> String {
    let count = |n: u32, one: &str| match n {
        0 => None,
        1 => Some(format!("1 {one}")),
        n => Some(format!("{n} {one}s")),
    };
    std::iter::once("Working".to_owned())
        .chain(count(threads, "thread"))
        .chain(count(subagents, "subagent"))
        .collect::<Vec<_>>()
        .join(" · ")
}

/// "42s", "4m", "1h 5m"; minutes round up. The UI's `timeLeft` matches it.
fn human_secs(s: u64) -> String {
    let m = s.div_ceil(60);
    match (s, m) {
        (0..60, _) => format!("{s}s"),
        (_, 0..60) => format!("{m}m"),
        _ => format!("{}h {}m", m / 60, m % 60),
    }
}

/// Opens an `https:` page in the default browser; nothing else (the UI's links, a sign-in's page).
pub fn open_web_page(url: &str) -> Result<()> {
    let parsed = url::Url::parse(url).map_err(|_| anyhow!("not a web address: {url}"))?;
    if parsed.scheme() != "https" || parsed.host_str().is_none() {
        bail!("Only HTTPS pages can be opened.");
    }
    // For headless runs (the live end-to-end check): nobody is at this browser.
    if std::env::var_os("A3DOCK_NO_BROWSER").is_some() {
        return Ok(());
    }
    open_url(parsed.as_str())
}

/// Tests open nothing: what they would have opened is kept here.
#[cfg(test)]
pub static OPENED: Mutex<Vec<String>> = Mutex::new(Vec::new());

#[cfg(test)]
pub fn open_url(url: &str) -> Result<()> {
    OPENED.lock().unwrap().push(url.to_owned());
    Ok(())
}

/// On Linux through GLib, as `gio open` does: `xdg-open` outside GNOME and KDE takes a scheme
/// with a digit in it, like `t3code:`, for a file name.
#[cfg(all(target_os = "linux", not(test)))]
pub fn open_url(url: &str) -> Result<()> {
    use gtk::gio;
    // The link may hold a pairing code or a sign-in's state: not in the error.
    gio::AppInfo::launch_default_for_uri(url, None::<&gio::AppLaunchContext>).map_err(|e| anyhow!("could not open the link: {e}"))
}

#[cfg(all(not(target_os = "linux"), not(test)))]
pub fn open_url(url: &str) -> Result<()> {
    let status = if cfg!(target_os = "macos") {
        std::process::Command::new("open").arg(url).status()
    } else {
        // No shell: `cmd /C start` would run anything after a `&` in the URL.
        std::process::Command::new("rundll32").args(["url.dll,FileProtocolHandler", url]).status()
    }?;
    if !status.success() {
        bail!("could not open the link");
    }
    Ok(())
}

#[cfg(test)]
mod tests;
