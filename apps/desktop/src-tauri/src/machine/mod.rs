//! One remote machine at runtime: its power state on Agent37, its watchdog, waking it on demand,
//! capturing its final state as it drains, and putting it to sleep once drained.

mod capture;
mod connect;
mod link;
pub mod login;
mod handoff;
pub mod projects;
pub mod provision;
mod relay;
pub mod resize;
pub mod signin;
mod work;

use crate::cloud::{Instance, Provider, Status};
use crate::proxy::auth::Auth;
use crate::proxy::cache::{self, Cache};
use crate::proxy::classify;
use crate::proxy::threads;
use crate::proxy::upstream;
use crate::ssh::Ssh;
use crate::store::{Machine, Settings};
use crate::t3desktop::T3Desktop;
use anyhow::{anyhow, bail, Context, Result};
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant, SystemTime};
use tokio::sync::{mpsc, watch, Notify};

const WATCHDOG_POLL: Duration = Duration::from_secs(5);
/// A running machine on older scripts takes this app's in place, retried this often; one on
/// another T3 version than the desktop app's downloads that ahead of its next wake as often.
const UPGRADE_RETRY: Duration = Duration::from_secs(10 * 60);
const HEARTBEAT_EVERY: Duration = Duration::from_secs(20);
/// Preview tunnel traffic counts as use only this long after a person's last other action: a
/// page left open (hot reload, polling) would otherwise keep the machine up all night.
const TUNNEL_ATTENDED: Duration = Duration::from_secs(2 * 60 * 60);
const READY_TIMEOUT: Duration = Duration::from_secs(180);
/// T3 answers about 10 s after a cold boot, started by the entrypoint's hook. Not by this, the
/// hook is gone (Agent37's `update` resets the VM's root): provisioning starts it again.
const BOOT_READY: Duration = Duration::from_secs(if cfg!(test) { 2 } else { 60 });
const SETTLE_TIMEOUT: Duration = Duration::from_secs(120);
/// After a failed wake, requests fail fast instead of each retrying the start.
const WAKE_COOLDOWN: Duration = Duration::from_secs(30);
/// The watchdog's limit too.
pub const MAX_KEEP_AWAKE_MINUTES: u32 = 24 * 60;
/// A machine woken for work due is up this much ahead of it.
const DUE_LEAD: chrono::TimeDelta = chrono::TimeDelta::minutes(2);
const DUE_WAKE_RETRY: Duration = Duration::from_secs(5 * 60);
/// A running machine's link is checked this often: links can be turned on, fail or near expiry
/// while it stays up.
const LINK_CHECK: Duration = Duration::from_secs(10 * 60);
/// A drained machine that this app could not put to sleep is tried again this often. Each try
/// asks the watchdog first, through the edge, which restarts Agent37's idle timer: further apart
/// than Agent37's own sleep of a drained VM (300 s idle, then up to 2 minutes more: 367 s and
/// 411 s seen), so the retries can't keep it up. That sleep is the fallback.
const SLEEP_RETRY: Duration = Duration::from_secs(10 * 60);
/// A run loop turn this much later than the last, by the wall clock: this computer slept.
const RESUME_GAP: Duration = Duration::from_secs(60);
/// The watchdog not answering this long: its last status is no longer shown.
const WATCHDOG_STALE: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 30 });
/// Not answering this long while Agent37 lists the machine running: dead or crash-looping. It is
/// provisioned again (live), once; still not answering this long after, the user is told and
/// this app looks after the machine's sleep itself.
const WATCHDOG_DEAD: Duration = Duration::from_secs(if cfg!(test) { 2 } else { 3 * 60 });
/// Without a watchdog: how often this app asks it again, and checks whether the machine can
/// sleep. Further apart than Agent37's idle window, so these requests can't keep it up.
const UNWATCHED_POLL: Duration = Duration::from_secs(if cfg!(test) { 2 } else { 10 * 60 });
/// Drained this long, the sleep call failed, and still up: Agent37's own sleep didn't come
/// either. The user is told once.
const OVERDUE_SLEEP: Duration = Duration::from_secs(9 * 60);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Power {
    Unknown,
    Starting,
    Running,
    /// Going to sleep: this app's sleep call runs.
    Stopping,
    /// Asleep on Agent37 (sleeping, or stopped): bills its disk only.
    Stopped,
    /// Agent37 reports its last operation failed; a start may bring it back.
    Failed,
    /// The instance is gone on Agent37, or the machine was deleted here. Final.
    Missing,
}

fn watchdog_warning(provider: &crate::cloud::ProviderInfo, idle_minutes: u32) -> String {
    let name = &provider.name;
    if !provider.capabilities.auto_sleep {
        return format!("The watchdog still isn't responding after reinstall. {name} has no automatic pause. Check the machine and its charges.");
    }
    format!(
        "The watchdog still isn't responding after reinstall. {} will check for idle T3 sessions after {idle_minutes} min of inactivity. \
         {name} may pause the machine during a run while this computer sleeps.",
        crate::branding::NAME
    )
}

impl Power {
    pub fn of(status: &Status) -> Self {
        match status {
            Status::Running => Power::Running,
            Status::Sleeping | Status::Stopped => Power::Stopped,
            Status::Stopping => Power::Stopping,
            Status::Provisioning | Status::Starting | Status::Waking | Status::Restarting | Status::Updating => {
                Power::Starting
            }
            Status::Failed => Power::Failed,
            Status::Deleting | Status::Deleted => Power::Missing,
            Status::Other(_) => Power::Unknown,
        }
    }

    /// On its way somewhere: worth asking Agent37 again soon.
    pub fn in_transition(self) -> bool {
        matches!(self, Power::Starting | Power::Stopping | Power::Unknown)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Manifest {
    pub sequence: u64,
    pub threads: HashMap<String, u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum WatchdogPhase {
    Active,
    /// The manifest is published: this app captures it and acks.
    Draining,
    /// Its keepalive pings stopped: this app puts it to sleep, or Agent37 does 5 minutes later.
    Drained,
}

/// The watchdog's wake cron, which wakes the VM for work due with nobody around.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct WakeCron {
    /// `none`, `scheduled`, `unsupported` (a VM made from plain Ubuntu) or `failed`.
    pub state: String,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Keepalive {
    /// Pings that failed in a row: while active, Agent37 may sleep the VM under a running agent.
    pub failures: u32,
}

/// `/root`, the billed disk.
#[derive(Clone, Copy, Debug, Default, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DiskUsage {
    pub used_bytes: u64,
    pub avail_bytes: u64,
    pub size_bytes: u64,
}

impl DiskUsage {
    /// As `df` counts it: of what a user may fill.
    pub fn fraction(&self) -> f64 {
        let usable = self.used_bytes + self.avail_bytes;
        if usable == 0 { 0.0 } else { self.used_bytes as f64 / usable as f64 }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WatchdogStatus {
    pub phase: WatchdogPhase,
    pub busy: bool,
    /// Agent runs in flight.
    pub working_threads: u32,
    pub working_subagents: u32,
    /// Agent runs waiting on the user (an approval, a question): not busy, but a T3 restart
    /// would expire what they wait on.
    #[serde(default)]
    pub waiting_threads: u32,
    /// Busy only because of CPU use (a build or job outside an agent turn).
    pub cpu_busy: bool,
    /// T3 is not answering, so the watchdog keeps it up (at most 30 min) in case an agent works.
    pub agents_unknown: bool,
    /// Seconds left of a "keep awake"; 0 when off or until stopped.
    pub keep_awake_secs: u64,
    /// Kept awake until someone stops it: no auto sleep at all.
    pub keep_awake_forever: bool,
    pub idle_secs: u64,
    pub sleep_after_secs: u64,
    #[serde(default)]
    pub idle_target_secs: Option<u64>,
    #[serde(default)]
    pub sleep_on_limit: Option<bool>,
    #[serde(default)]
    pub budget_hold: bool,
    #[serde(default)]
    pub rate_limited_until: Option<i64>,
    /// When T3 next starts work on its own, ms since epoch.
    #[serde(default)]
    pub next_due_at: Option<i64>,
    /// That is soon: the machine waits for it instead of sleeping.
    #[serde(default)]
    pub work_due: bool,
    pub manifest: Option<Manifest>,
    /// When it drained, ms since epoch.
    #[serde(default)]
    pub drained_at: Option<i64>,
    #[serde(default)]
    pub keepalive: Keepalive,
    #[serde(default)]
    pub wake_cron: WakeCron,
    /// Older watchdogs don't say.
    #[serde(default)]
    pub disk: Option<DiskUsage>,
    /// SSH sessions open on the VM; older watchdogs don't say.
    #[serde(default)]
    pub ssh_sessions: Option<u32>,
    /// When this app got the status: what its second counts are relative to.
    #[serde(skip, default = "SystemTime::now")]
    pub received: SystemTime,
}

/// The watchdog said no (409): "an agent is working", "not drained".
#[derive(Debug)]
pub struct Refused(pub String);

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Refused {}

#[derive(Clone, Debug)]
pub enum Event {
    /// Something visible changed.
    Changed,
    /// A machine record changed and must be saved.
    Persist,
    Notify { title: String, body: String },
}

/// How the watchdog answers, while it doesn't.
#[derive(Clone, Debug, Default)]
struct WatchdogHealth {
    /// The first failed poll of the current run of them; none while it answers.
    failing_since: Option<Instant>,
    /// Provisioned again for this run of failures, at this time.
    repaired_at: Option<Instant>,
    /// It didn't answer after that either: this app looks after the machine's sleep.
    given_up: bool,
    /// Without it: the last poll and check.
    last_unwatched: Option<Instant>,
}

/// What every machine shares: Agent37, the desktop app, settings and the app's event channel.
pub struct Shared {
    pub cloud: Provider,
    pub spend: Arc<Mutex<HashMap<String, crate::store::Spend>>>,
    pub ssh: Option<Ssh>,
    /// `metadata.app` of this app's instances: "a3dock", another in tests.
    pub app_tag: String,
    pub t3: T3Desktop,
    pub settings: RwLock<Settings>,
    pub events: mpsc::UnboundedSender<Event>,
    /// For T3 and the watchdog through Agent37's edge: no overall timeout (a relayed stream may
    /// run for hours) and no redirects (a machine's own go to T3 Code as they are).
    pub http: reqwest::Client,
    /// A machine started or stopped: costs moved.
    pub costs_stale: Notify,
    /// A machine is changing state: Agent37 is asked about all of them soon.
    pub power_poll: Notify,
    /// This key is known to reach this app's instances: it made or listed one of them, or wrote
    /// the state. Until then a key for another workspace is possible, where every instance
    /// answers 404: none is taken for gone from that alone.
    pub key_vouched: std::sync::atomic::AtomicBool,
}

impl Shared {
    pub fn budget_warning(&self, id: Option<&str>) -> Option<&'static str> {
        let settings = self.settings.read().unwrap();
        if !settings.limited() {
            return None;
        }
        settings.budget_warning(&self.spend.lock().unwrap(), id, chrono::Utc::now())
    }

    pub fn key_vouched(&self) -> bool {
        self.key_vouched.load(std::sync::atomic::Ordering::SeqCst)
    }

    pub fn changed(&self) {
        let _ = self.events.send(Event::Changed);
    }
    /// Queue a routine update for the event loop.
    pub fn persist(&self) {
        let _ = self.events.send(Event::Persist);
    }
    pub fn notify(&self, title: impl Into<String>, body: impl Into<String>) {
        let _ = self.events.send(Event::Notify { title: title.into(), body: body.into() });
    }

    /// The client for machines' T3 and watchdogs.
    pub fn edge_http() -> Result<reqwest::Client> {
        Ok(reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(15))
            .tcp_keepalive(Duration::from_secs(15))
            .redirect(reqwest::redirect::Policy::none())
            .build()?)
    }
}

/// Since the watchdog drained the machine: this app no longer polls it, as any byte through the
/// edge keeps the VM awake, and puts it to sleep.
#[derive(Clone, Debug)]
struct Quiet {
    since: Instant,
    /// When to try the sleep call again.
    next_try: Instant,
    /// Why the last sleep call failed, in plain words.
    failure: Option<String>,
}

pub struct MachineRuntime {
    pub shared: Arc<Shared>,
    record: RwLock<Machine>,
    dir: PathBuf,
    pub cache: Mutex<Cache>,
    pub auth: Auth,
    power: watch::Sender<Power>,
    /// When Agent37 put it to sleep, while it sleeps.
    slept_at: Mutex<Option<chrono::DateTime<chrono::Utc>>>,
    /// Agent37 has no such instance, under a key not yet known to reach this app's instances:
    /// maybe another workspace's key, so not taken for deleted.
    not_in_workspace: std::sync::atomic::AtomicBool,
    /// As Agent37 last listed it.
    instance: Mutex<Option<Instance>>,
    watchdog: Mutex<Option<WatchdogStatus>>,
    watchdog_health: Mutex<WatchdogHealth>,
    /// The user was told its watchdog stopped answering: once per launch.
    watchdog_dead_told: Mutex<bool>,
    /// This app put it to sleep without its watchdog (no capture), with T3 Code's sockets live
    /// through the drop: their view of the machine holds while it sleeps.
    slept_unwatched: Mutex<bool>,
    /// The watchdog last said its wake cron is in place: Agent37 wakes the VM for work due, this
    /// app needn't.
    wake_cron_scheduled: Mutex<bool>,
    /// One wake at a time; sleeps, resizes and deletes take it too.
    pub(crate) waking: tokio::sync::Mutex<()>,
    /// Held through a wake's attempt proper, not by the others taking `waking`. A lock, so a
    /// wake dropped mid-way lets go of it too.
    attempt: tokio::sync::Mutex<()>,
    /// One capture at a time: "sleep now" and the background poll can see the same drain.
    capturing: tokio::sync::Mutex<()>,
    /// One send of the queued messages at a time: each is sent and, if refused, reported once.
    flushing: tokio::sync::Mutex<()>,
    last_heartbeat: Mutex<Option<Instant>>,
    /// A person's last use, preview tunnel traffic aside.
    last_user_action: Mutex<Option<Instant>>,
    /// While this app's sleep call runs: Agent37 may still list it running.
    sleeping: Mutex<bool>,
    sleep_warning: Mutex<Option<String>>,
    quiet: Mutex<Option<Quiet>>,
    /// The last failed wake: why, in plain words, and when.
    wake_failure: Mutex<Option<(String, Instant)>>,
    /// A resize or disk growth reboots the VM.
    resizing: Mutex<Option<resize::Resizing>>,
    disk: Mutex<resize::DiskState>,
    /// The last resize Agent37 refused: not asked again for a while.
    refused_resize: Mutex<Option<resize::Refusal>>,
    /// Its T3 projects as last read, and those A3Dock is adding.
    projects: Mutex<Vec<projects::MachineProject>>,
    adding: Mutex<Vec<projects::MachineProject>>,
    /// The browser sign-in A3Dock runs there.
    login: Mutex<Option<login::Login>>,
}

impl MachineRuntime {
    pub fn new(shared: Arc<Shared>, record: Machine, dir: PathBuf) -> Self {
        let cache = Cache::load(&cache::cache_path(&dir));
        let shell = cache.capture.as_ref().map(|c| c.shell.clone());
        let this = Self {
            shared,
            record: RwLock::new(record),
            dir,
            cache: Mutex::new(cache),
            auth: Auth::default(),
            power: watch::channel(Power::Unknown).0,
            slept_at: Mutex::new(None),
            not_in_workspace: std::sync::atomic::AtomicBool::new(false),
            instance: Mutex::new(None),
            watchdog: Mutex::new(None),
            watchdog_health: Mutex::new(WatchdogHealth::default()),
            watchdog_dead_told: Mutex::new(false),
            slept_unwatched: Mutex::new(false),
            wake_cron_scheduled: Mutex::new(false),
            waking: tokio::sync::Mutex::new(()),
            attempt: tokio::sync::Mutex::new(()),
            capturing: tokio::sync::Mutex::new(()),
            flushing: tokio::sync::Mutex::new(()),
            last_heartbeat: Mutex::new(None),
            last_user_action: Mutex::new(None),
            sleeping: Mutex::new(false),
            sleep_warning: Mutex::new(None),
            quiet: Mutex::new(None),
            wake_failure: Mutex::new(None),
            resizing: Mutex::new(None),
            disk: Mutex::new(resize::DiskState::default()),
            refused_resize: Mutex::new(None),
            projects: Mutex::new(Vec::new()),
            adding: Mutex::new(Vec::new()),
            login: Mutex::new(None),
        };
        if let Some(shell) = shell {
            this.set_projects_from(&shell);
        }
        this
    }

    pub fn record(&self) -> Machine {
        self.record.read().unwrap().clone()
    }

    pub fn update_record(&self, f: impl FnOnce(&mut Machine)) {
        f(&mut self.record.write().unwrap());
        self.shared.persist();
        self.shared.changed();
    }

    pub fn id(&self) -> String {
        self.record.read().unwrap().id.clone()
    }

    /// Where this machine's cache, chats and assets are kept on this computer.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn power(&self) -> Power {
        *self.power.borrow()
    }

    pub fn subscribe_power(&self) -> watch::Receiver<Power> {
        self.power.subscribe()
    }

    /// The instance as Agent37 last listed it.
    pub fn instance(&self) -> Option<Instance> {
        self.instance.lock().unwrap().clone()
    }

    /// Deleted by this app: nothing may wake it or write to its dir again. Taken under the cache
    /// lock, so no `save_cache` that missed it is still writing.
    pub fn retire(&self) {
        let _cache = self.cache.lock().unwrap();
        self.set_power(Power::Missing);
    }

    /// Missing is final: an Agent37 answer or a wake still in flight from before must not revive
    /// a deleted machine.
    fn set_power(&self, p: Power) {
        let changed = self.power.send_if_modified(|cur| {
            if *cur == Power::Missing || *cur == p {
                return false;
            }
            *cur = p;
            true
        });
        if changed {
            if p != Power::Running {
                *self.watchdog.lock().unwrap() = None;
                // Counted again once it runs: a wake restarts the watchdog too.
                *self.watchdog_health.lock().unwrap() = WatchdogHealth::default();
            }
            if matches!(p, Power::Stopped | Power::Missing) {
                self.provider().invalidate(&self.id());
                *self.sleep_warning.lock().unwrap() = None;
                *self.quiet.lock().unwrap() = None;
            }
            if matches!(p, Power::Running | Power::Stopped) {
                self.shared.costs_stale.notify_one();
            }
            if p.in_transition() {
                self.shared.power_poll.notify_one();
            }
            self.shared.changed();
        }
    }

    pub fn watchdog_status(&self) -> Option<WatchdogStatus> {
        self.watchdog.lock().unwrap().clone()
    }

    /// The watchdog hasn't answered for a while: its last status (a countdown) is stale.
    pub fn watchdog_unanswered(&self) -> bool {
        self.watchdog_health.lock().unwrap().failing_since.is_some_and(|t| t.elapsed() >= WATCHDOG_STALE)
    }

    /// The watchdog is dead even after provisioning it again: this app looks after the sleep.
    pub fn unwatched(&self) -> bool {
        self.watchdog_health.lock().unwrap().given_up
    }

    /// Put to sleep by this app without its watchdog, T3 Code's sockets live through the drop.
    pub fn slept_unwatched(&self) -> bool {
        *self.slept_unwatched.lock().unwrap()
    }

    /// Why the last wake failed, until one succeeds or T3 answers anyway.
    pub fn wake_error(&self) -> Option<String> {
        self.wake_failure.lock().unwrap().as_ref().map(|(e, _)| e.clone())
    }

    /// A wake attempt runs, and publishes its own outcome.
    pub fn is_waking(&self) -> bool {
        self.attempt.try_lock().is_err()
    }

    /// The machine is about to sleep or asleep: user actions must wait for it and wake it again.
    pub fn is_stopping(&self) -> bool {
        matches!(self.power(), Power::Stopping | Power::Stopped) || *self.sleeping.lock().unwrap()
    }

    /// Drained, so this app leaves it alone until it sleeps.
    pub fn is_quiet(&self) -> bool {
        self.quiet.lock().unwrap().is_some()
    }

    /// In use again after a drain: this app polls the watchdog again, and T3 Code's sockets
    /// parked on the drain go live (they follow the power, so they are nudged on it).
    fn end_quiet(&self) {
        if self.quiet.lock().unwrap().take().is_some() {
            self.power.send_modify(|_| {});
        }
    }

    pub fn save_cache(&self) {
        // Serialized and written under the lock: one writer at a time for the file.
        let result = {
            let cache = self.cache.lock().unwrap();
            if self.power() == Power::Missing {
                return;
            }
            cache.to_bytes().and_then(|b| crate::store::write_private(&cache::cache_path(&self.dir), &b))
        };
        if let Err(e) = result {
            tracing::warn!("saving cache for {}: {e:#}", self.id());
        }
    }

    /// Asks Agent37 about this machine alone. Only a 404 tells it gone.
    pub async fn refresh_power(&self) -> Result<Power> {
        let instance = self.shared.cloud.instance(&self.id()).await?;
        Ok(self.observe(instance.as_ref()))
    }

    /// What Agent37 said of the instance; `None`: gone.
    pub fn observe(&self, instance: Option<&Instance>) -> Power {
        use std::sync::atomic::Ordering;
        let Some(i) = instance else {
            if !self.shared.key_vouched() {
                // Another workspace's key, maybe: not gone for that.
                if !self.not_in_workspace.swap(true, Ordering::SeqCst) {
                    tracing::warn!("{} isn't in this key's {} workspace", self.id(), self.provider().id().info().name);
                    self.shared.changed();
                }
                return self.power();
            }
            self.set_power(Power::Missing);
            return self.power();
        };
        if self.not_in_workspace.swap(false, Ordering::SeqCst) {
            self.shared.changed();
        }
        let mut p = Power::of(&i.status);
        {
            // Agent37 leaves `slept_at` out for a moment after a sleep: then it slept about now,
            // or when first seen asleep.
            let mut slept_at = self.slept_at.lock().unwrap();
            *slept_at = match i.slept_at.and_then(|t| chrono::DateTime::from_timestamp(t, 0)) {
                Some(t) => Some(t),
                None if p == Power::Stopped => slept_at.or_else(|| Some(self.shared.cloud.now())),
                None => None,
            };
        }
        *self.instance.lock().unwrap() = Some(i.clone());
        if p == Power::Running && *self.sleeping.lock().unwrap() {
            // Listed before this app's sleep call took.
            p = Power::Stopping;
        } else if matches!(p, Power::Running | Power::Starting) && (self.is_waking() || self.resizing().is_some()) {
            // Those wait for T3 to answer, and publish Running once it does.
            return p;
        }
        self.set_power(p);
        p
    }

    /// Agent37 has no such instance under a key that may be another workspace's.
    pub fn not_in_workspace(&self) -> bool {
        self.not_in_workspace.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// When Agent37 put it to sleep, while it sleeps.
    pub fn slept_at(&self) -> Option<chrono::DateTime<chrono::Utc>> {
        *self.slept_at.lock().unwrap()
    }

    /// Waits out transitional states, so callers see Running, Stopped, Failed or Missing. A wake
    /// publishes its own outcome; the polls resolve the rest.
    pub async fn settled_power(&self) -> Power {
        let mut rx = self.subscribe_power();
        let settled = |p: &Power| matches!(p, Power::Running | Power::Stopped | Power::Failed | Power::Missing);
        let _ = tokio::time::timeout(SETTLE_TIMEOUT, rx.wait_for(settled)).await;
        self.power()
    }

    pub fn provider(&self) -> &Provider {
        &self.shared.cloud
    }

    pub fn budget_warning(&self) -> Option<&'static str> {
        self.shared.budget_warning(Some(&self.id()))
    }

    pub fn month_cost(&self) -> Option<f64> {
        if !self.provider().capabilities().billing_and_cost && self.shared.settings.read().unwrap().hourly_rate.is_none() {
            return None;
        }
        let id = self.id();
        let (_, month) = crate::app::periods(chrono::Utc::now());
        self.shared.spend.lock().unwrap().get(&id).filter(|r| r.at > 0 && r.day >= month).map(|r| r.month)
    }

    pub fn upstream_url(&self) -> String {
        // The gateway presents loopback as the origin to the guest.
        if let Some(a) = self.provider().agent37() {
            a.edge_url(&self.id(), provision::T3_PORT)
        } else {
            format!("http://127.0.0.1:{}", provision::T3_PORT)
        }
    }

    pub fn upstream_token(&self) -> String {
        self.record.read().unwrap().upstream_token.clone()
    }

    pub fn upstream(&self) -> Result<upstream::Endpoint> {
        Ok(upstream::Endpoint { edge: self.route(provision::T3_PORT)?, token: self.upstream_token() })
    }

    pub(crate) fn route(&self, port: u16) -> Result<crate::cloud::Edge> {
        let record = self.record.read().unwrap();
        self.provider().edge(&record.id, port, &record.watchdog_secret)
    }

    pub(crate) fn edge(&self, method: Method, port: u16, path: &str) -> Result<reqwest::RequestBuilder> {
        let edge = self.route(port)?;
        Ok(self.shared.http.request(method, format!("{}{path}", edge.url)).headers(edge.headers))
    }

    pub(crate) fn auth_header(&self) -> &'static str {
        if self.provider().agent37().is_some() { "authorization" } else { "x-a3dock-authorization" }
    }

    pub(crate) fn t3(&self, method: Method, path: &str) -> Result<reqwest::RequestBuilder> {
        Ok(self
            .edge(method, provision::T3_PORT, path)?
            .header(self.auth_header(), format!("Bearer {}", self.upstream_token())))
    }

    /// The machine's own descriptor, never an edge error page. Cached for while it sleeps.
    pub async fn fetch_descriptor(&self) -> Option<Value> {
        let req = self.edge(Method::GET, provision::T3_PORT, "/.well-known/t3/environment").ok()?;
        let res = req.timeout(Duration::from_secs(5)).send().await.ok()?;
        if !res.status().is_success() {
            return None;
        }
        let v: Value = res.json().await.ok()?;
        if v["environmentId"].as_str() != Some(&self.record().environment_id) {
            return None;
        }
        self.cache.lock().unwrap().descriptor = Some(v.clone());
        Some(v)
    }

    /// Brings the machine up if needed and returns once its T3 server answers and will stay up.
    /// Concurrent callers share one wake, failed or not. Tried even right after a failed one:
    /// someone asked. `why`: what needs it, logged when it wakes, as every wake must be
    /// explainable.
    pub async fn ensure_awake(&self, why: &str) -> Result<()> {
        self.wake(why, false).await
    }

    /// `ensure_awake` for what T3 Code sends on its own: right after a failed wake each of its
    /// requests fails fast instead of starting the VM again.
    pub async fn wake_for_request(&self, why: &str) -> Result<()> {
        self.wake(why, true).await
    }

    async fn wake(&self, why: &str, cooldown: bool) -> Result<()> {
        if self.power() != Power::Running
            && let Some(reason) = self.budget_warning()
        {
            bail!("{reason}. Change the cap or wait for the next UTC month.");
        }
        let asked = Instant::now();
        let _guard = self.waking.lock().await;
        // Checked under the lock: a delete holding it retires the machine.
        if self.power() == Power::Missing {
            bail!("the machine no longer exists");
        }
        // A wake that failed while this caller waited for it is this caller's too.
        if let Some((e, at)) = self.wake_failure.lock().unwrap().clone()
            && (at >= asked || cooldown && at.elapsed() < WAKE_COOLDOWN)
        {
            return Err(anyhow!(e));
        }
        // After a failed wake the whole wake runs again, even if T3 answers by now: it finishes
        // what that one left undone.
        if self.wake_error().is_none()
            && self.power() == Power::Running
            && !self.is_stopping()
            && self.fetch_descriptor().await.is_some()
        {
            if self.is_quiet()
                || self.watchdog_status().is_some_and(|w| matches!(w.phase, WatchdogPhase::Draining | WatchdogPhase::Drained))
            {
                // Someone needs it after all: call the sleep off, even if the watchdog missed it.
                self.send_activity(false).await;
                self.end_quiet();
            }
            // A message accepted while another caller's wake was finishing.
            self.flush_deferred_commands().await;
            return Ok(());
        }
        let result = {
            let _attempt = self.attempt.lock().await;
            tracing::info!("waking {} for {why}", self.id());
            // The UI drops the last failure now, even if power is already Starting.
            self.shared.changed();
            self.wake_locked().await
        };
        let was_failing = self.wake_failure.lock().unwrap().is_some();
        match &result {
            Ok(()) => *self.wake_failure.lock().unwrap() = None,
            Err(e) => {
                tracing::warn!("waking {}: {e:#}", self.id());
                let msg = crate::agent37::plain(e);
                if !was_failing {
                    self.shared.notify(format!("{} could not wake", self.record().name), msg.clone());
                }
                *self.wake_failure.lock().unwrap() = Some((msg, Instant::now()));
                // Power lands where Agent37 has it, Running too: `recover` finishes the wake if
                // T3 answers later.
                let _ = self.refresh_power().await;
            }
        }
        // Past the attempt lock: the UI no longer sees it waking.
        self.shared.changed();
        result
    }

    async fn wake_locked(&self) -> Result<()> {
        let id = self.id();
        let started = Instant::now();
        let fresh = self.fresh_capture().is_some();
        self.set_power(Power::Starting);
        let mut resumed = false;
        let mut desktop_version = None;
        // Known asleep: straight to the start, which answers the same for one that runs.
        let mut known = self.instance().map(|i| Power::of(&i.status)).filter(|p| matches!(p, Power::Stopped | Power::Failed));
        loop {
            let power = match known.take() {
                Some(p) => p,
                None => self.refresh_power().await?,
            };
            match power {
                Power::Running => break,
                Power::Stopped | Power::Failed => {
                    if let Some(reason) = self.budget_warning() {
                        bail!("{reason}. Wake blocked.");
                    }
                    tracing::info!("starting {id}");
                    self.set_power(Power::Starting);
                    // Read while it wakes, and on every wake: T3 Code updates itself while this
                    // app runs.
                    let t3 = self.shared.t3.clone();
                    desktop_version = Some(tokio::spawn(async move { t3.version().await }));
                    // Agent37 may still be writing the checkpoint right after a sleep: its
                    // `try_again` is retried by the client.
                    let ack = self.provider().start(&id).await.context("waking the machine")?;
                    if self.provider().agent37().is_none() {
                        let vm = crate::cloud::machine(&id, ack.status.clone(), &Value::Null)?;
                        self.provider().wait_ready(&vm).await?;
                        // Idempotent on RAM resume. A disk-only restore needs the supervisor back.
                        self.provider()
                            .exec_ok(&id, "/root/.a3dock/boot.sh start")
                            .await
                            .context("starting T3 after resume")?;
                    }
                    if let Some(i) = self.instance.lock().unwrap().as_mut() {
                        i.status = ack.status;
                        i.slept_at = None;
                    }
                    resumed = true;
                    break;
                }
                Power::Missing => bail!("the machine no longer exists"),
                _ if self.not_in_workspace() => {
                    self.set_power(Power::Unknown);
                    bail!("the machine isn't in the current workspace")
                }
                _ => {}
            }
            if started.elapsed() > READY_TIMEOUT {
                bail!("the machine is stuck between states on the provider");
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        self.provider().prepare(&id).await?;
        self.end_quiet();
        *self.slept_unwatched.lock().unwrap() = false;
        // From here on the machine runs: whatever it slept with is history. A sleep the proxy
        // did not see may have outdated the recorded reads too.
        if !fresh {
            self.cache.lock().unwrap().bump_epoch();
        }
        self.drop_capture();
        self.set_power(Power::Starting);
        if self.fetch_descriptor().await.is_none() {
            self.wait_ready_or_provision(started).await?;
        }
        if let Some(desktop_version) = desktop_version
            && let Err(e) = self.upgrade_on_resume(desktop_version).await
        {
            tracing::warn!("upgrading {id}: {e:#}");
            // Provisioning may have restarted T3 on the new version before it failed.
            self.fetch_descriptor().await;
        }
        // With the activity that keeps it up meanwhile.
        tokio::join!(self.on_ready(), self.send_activity(resumed));
        if !self.is_stopping() {
            self.set_power(Power::Running);
        }
        tracing::info!("{id} awake after {:?}", started.elapsed());
        Ok(())
    }

    /// T3 answers within `BOOT_READY` of a boot. If not, the boot hook did not start it:
    /// provisioning live starts the supervisor again, T3 neither installed nor restarted.
    async fn wait_ready_or_provision(&self, started: Instant) -> Result<()> {
        if self.wait_ready_within(BOOT_READY).await.is_ok() {
            return Ok(());
        }
        tracing::warn!("T3 on {} did not come up on its own: provisioning it again", self.id());
        self.provision(None).await?;
        self.wait_ready(started).await
    }

    /// A woken machine moves to the desktop app's T3 version before T3 Code reconnects to it,
    /// which takes a restart of T3: quick when the run loop downloaded it while the machine ran
    /// (`stage_upgrade`), a download inside the wake otherwise. New scripts alone don't hold the
    /// wake up: the run loop applies them live.
    async fn upgrade_on_resume(&self, desktop_version: tokio::task::JoinHandle<Result<String>>) -> Result<()> {
        let version = desktop_version.await.context("reading T3 Code's version")??;
        if version == self.record().t3_version {
            return Ok(());
        }
        // `memory_not_restored`: the wake booted fresh, T3 restarted.
        self.refresh_power().await?;
        let cold = self.instance().is_some_and(|i| i.memory_lost());
        // T3 serves now and may have started work on its own, or an agent waits on the user;
        // restarting it would kill that. After a cold boot there is nothing to kill.
        if !cold && self.watchdog_get("/status?fresh").await.is_ok_and(|s| s.busy || s.waiting_threads > 0) {
            tracing::info!("{} is busy: T3 upgrade deferred to the next wake", self.id());
            return Ok(());
        }
        self.upgrade(Some(version)).await
    }

    /// Downloads the desktop app's T3 version onto the running machine for its next wake. T3 is
    /// neither switched nor restarted.
    async fn stage_upgrade(&self) -> Result<()> {
        let version = self.shared.t3.version().await?;
        if version != self.record().t3_version {
            provision::stage(&self.shared.cloud, &self.id(), &version).await?;
        }
        Ok(())
    }

    /// T3 answers after a wake, its descriptor just read: sends what waited for it and refreshes
    /// the session, both at once. Before Running is published: T3 Code reconnects then, and must
    /// find the messages accepted while asleep ahead of anything it sends next. True once none
    /// wait; T3 Code's sockets send any left before they connect.
    async fn on_ready(&self) -> bool {
        let refresh_session = async {
            if let Err(e) = self.refresh_session().await {
                tracing::warn!("refreshing {}'s session: {e:#}", self.id());
            }
        };
        tokio::join!(self.flush_deferred_commands(), refresh_session).0
    }

    /// A failed wake came up after all: made ready once T3 answers, as a wake would. Not while
    /// a wake runs, which does that itself.
    async fn recover(&self) {
        let Ok(_guard) = self.waking.try_lock() else {
            return;
        };
        if self.wake_error().is_none() || self.power() != Power::Running || self.fetch_descriptor().await.is_none() {
            return;
        }
        // Still failed while messages wait, or if it went to sleep meanwhile.
        if self.on_ready().await && self.power() == Power::Running {
            *self.wake_failure.lock().unwrap() = None;
            self.shared.changed();
        }
    }

    /// Fills what the proxy must answer before the machine can sleep: descriptor and session.
    pub async fn prime(&self) -> Result<()> {
        self.fetch_descriptor().await.ok_or_else(|| anyhow!("T3 on the machine did not answer"))?;
        self.refresh_session().await
    }

    async fn refresh_session(&self) -> Result<()> {
        let session = self
            .t3(Method::GET, "/api/auth/session")?
            .timeout(Duration::from_secs(10))
            .send()
            .await?
            .error_for_status()?
            .json::<Map<String, Value>>()
            .await
            .context("T3 on the machine sent a malformed auth session")?;
        self.cache.lock().unwrap().auth_session = Some(session);
        self.save_cache();
        Ok(())
    }

    async fn wait_ready(&self, started: Instant) -> Result<()> {
        self.wait_ready_within(READY_TIMEOUT.saturating_sub(started.elapsed())).await
    }

    async fn wait_ready_within(&self, limit: Duration) -> Result<()> {
        let deadline = Instant::now() + limit;
        while self.fetch_descriptor().await.is_none() {
            if Instant::now() >= deadline {
                bail!("T3 on the machine did not answer");
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        Ok(())
    }

    /// Keeps the machine on the desktop app's T3 version and on this app's scripts.
    pub async fn upgrade_if_needed(&self) -> Result<()> {
        let desktop = self.shared.t3.version().await?;
        self.upgrade(Some(desktop)).await
    }

    /// Runs `provision.sh` there. No T3 version: live, T3 neither installed nor restarted.
    async fn provision(&self, t3_version: Option<&str>) -> Result<provision::Provisioned> {
        let keepalive_url = self.record().keepalive_url;
        self.provision_with(t3_version, &keepalive_url).await
    }

    /// `provision` with the watchdog given `keepalive_url`.
    async fn provision_with(&self, t3_version: Option<&str>, keepalive_url: &str) -> Result<provision::Provisioned> {
        let r = self.record();
        let setup = provision::Setup {
            instance: &r.id,
            name: &r.name,
            t3_version,
            watchdog_secret: &r.watchdog_secret,
            keepalive_url,
            mint_upstream_token: false,
        };
        provision::run(&self.shared.cloud, &setup).await
    }

    /// No T3 version: this app's scripts only, T3 neither installed nor restarted, so nobody using
    /// it loses anything; a new T3 version waits for the next wake.
    async fn upgrade(&self, t3_version: Option<String>) -> Result<()> {
        let revision = provision::revision();
        let record = self.record();
        let new_server = t3_version.as_ref().is_some_and(|v| *v != record.t3_version);
        if !new_server && revision == record.provision_revision {
            return Ok(());
        }
        tracing::info!(
            "upgrading {} (T3 {}, scripts {revision})",
            self.id(),
            t3_version.as_deref().unwrap_or("left as it runs")
        );
        self.provision(t3_version.as_deref()).await?;
        let live = t3_version.is_none();
        self.update_record(|m| {
            if let Some(v) = t3_version {
                m.t3_version = v;
            }
            m.provision_revision = revision;
        });
        // T3 ran on untouched: nothing it served changed.
        if live {
            return Ok(());
        }
        {
            let mut cache = self.cache.lock().unwrap();
            cache.bump_epoch();
            if new_server {
                // Recorded streams and stored chats are in the old server's encoding.
                cache.streams.clear();
            }
        }
        if new_server {
            threads::sweep(&self.dir, &HashSet::new());
            self.save_cache();
        }
        self.wait_ready(Instant::now()).await
    }

    /// Sends the messages accepted while it slept. False: some are still queued, left until
    /// delivered; the run loop retries a failed send.
    pub(crate) async fn flush_deferred_commands(&self) -> bool {
        let _guard = self.flushing.lock().await;
        let commands = self.cache.lock().unwrap().deferred_commands.clone();
        if commands.is_empty() {
            return true;
        }
        let requests = commands
            .iter()
            .map(|c| ("orchestration.dispatchCommand".to_owned(), c.clone()))
            .collect();
        let Ok(upstream) = self.upstream() else { return false };
        match upstream::call_many(&upstream, requests).await {
            Ok(results) => {
                self.cache.lock().unwrap().deferred_commands.retain(|c| !commands.contains(c));
                // T3 Code was told they were accepted: a refused message is said here or nowhere.
                for (command, result) in commands.iter().zip(results) {
                    if let Err(e) = result
                        && command["type"] == "message.dispatch"
                    {
                        tracing::warn!("message to {} refused: {e}", self.id());
                        self.shared.notify(format!("{}: a message was not sent", self.record().name), e);
                    }
                }
            }
            // Resent on the next try; the server dedupes them by commandId.
            Err(e) => {
                tracing::warn!("sending deferred commands: {e:#}");
                return false;
            }
        }
        self.save_cache();
        // More may have been accepted meanwhile.
        self.cache.lock().unwrap().deferred_commands.is_empty()
    }

    /// Someone used the machine.
    pub fn user_action(self: &Arc<Self>) {
        self.note_user_action();
        self.used();
    }

    /// Since a person's last use through A3Dock, preview tunnel traffic aside.
    pub(crate) fn since_user_action(&self) -> Option<Duration> {
        self.last_user_action.lock().unwrap().map(|t| t.elapsed())
    }

    /// Someone is around, for the preview tunnel's traffic. Alone for use a sleeping machine takes
    /// up only as it wakes (a message accepted meanwhile): until then its recorded answers still hold.
    pub fn note_user_action(&self) {
        *self.last_user_action.lock().unwrap() = Some(Instant::now());
    }

    /// Input through the preview tunnel: use while the person is around, never on its own.
    pub fn tunnel_input(self: &Arc<Self>) {
        if attended(self.last_user_action.lock().unwrap().map(|t| t.elapsed())) {
            self.used();
        }
    }

    /// What the preview tunnel sends the page (server-sent events, hot reload): keeps the machine
    /// awake while the person is around, but changes nothing its recorded answers hold.
    pub fn tunnel_output(self: &Arc<Self>) {
        if attended(self.last_user_action.lock().unwrap().map(|t| t.elapsed())) {
            self.stay_awake();
        }
    }

    /// It stays awake, and recorded answers may be outdated.
    fn used(self: &Arc<Self>) {
        self.cache.lock().unwrap().bump_epoch();
        self.stay_awake();
    }

    /// A heartbeat to the watchdog, at most one per `HEARTBEAT_EVERY`. A drained one goes active
    /// again on it, and this app polls it again.
    fn stay_awake(self: &Arc<Self>) {
        if self.power() != Power::Running {
            return;
        }
        {
            let mut last = self.last_heartbeat.lock().unwrap();
            if last.is_some_and(|t| t.elapsed() < HEARTBEAT_EVERY) && !self.is_quiet() {
                return;
            }
            *last = Some(Instant::now());
        }
        let this = self.clone();
        tokio::spawn(async move { this.send_activity(false).await });
    }

    /// `resumed`: this app just woke it. Without it a woken drained watchdog lets the VM sleep
    /// again.
    async fn send_activity(&self, resumed: bool) {
        *self.last_heartbeat.lock().unwrap() = Some(Instant::now());
        if let Ok(s) = self.watchdog_post("/activity", json!({ "resumed": resumed })).await {
            self.note_status(s);
        }
    }

    /// Keeps a status without acting on its phase: one an action answered with.
    fn note_status(&self, s: WatchdogStatus) {
        if s.phase == WatchdogPhase::Active {
            self.end_quiet();
        }
        *self.watchdog.lock().unwrap() = Some(s);
        self.shared.changed();
    }

    async fn watchdog_get(&self, path: &str) -> Result<WatchdogStatus> {
        self.watchdog_request(Method::GET, path, None).await
    }

    async fn watchdog_post(&self, path: &str, body: Value) -> Result<WatchdogStatus> {
        self.watchdog_request(Method::POST, path, Some(body)).await
    }

    async fn watchdog_request(&self, method: Method, path: &str, body: Option<Value>) -> Result<WatchdogStatus> {
        let secret = self.record.read().unwrap().watchdog_secret.clone();
        // These routes reply after the watchdog's own T3 check, which allows itself 10 s.
        let refreshes = matches!(path, "/status?fresh" | "/drain" | "/sleep-ack" | "/sleep-check");
        let timeout = Duration::from_secs(if refreshes { 15 } else { 6 });
        let mut req = self
            .edge(method, provision::WATCHDOG_PORT, path)?
            .header(self.auth_header(), format!("Bearer {secret}"))
            .timeout(timeout);
        if let Some(body) = body {
            req = req.json(&body);
        }
        let res = req.send().await?;
        let status = res.status();
        if status.as_u16() == 409 {
            let value: Value = res.json().await.unwrap_or_default();
            return Err(Refused(value["error"].as_str().unwrap_or("not now").to_owned()).into());
        }
        if !status.is_success() {
            bail!("watchdog {path}: HTTP {status}");
        }
        Ok(res.json().await?)
    }

    /// "Sleep now": asks the watchdog to drain; the run loop puts it to sleep once drained.
    /// Refused while an agent works.
    pub async fn sleep_now(&self) -> Result<()> {
        if !self.provider().capabilities().auto_sleep {
            bail!("This provider cannot pause a machine.");
        }
        if !self.awake_now().await? {
            return Ok(());
        }
        if self.unwatched() {
            // No watchdog to drain it: asked for, so put to sleep as it is.
            return self.sleep_unwatched().await;
        }
        let s = self.watchdog_post("/drain", json!({})).await?;
        // Any use now calls the sleep off: the next user action must reach the watchdog.
        *self.last_heartbeat.lock().unwrap() = None;
        self.on_watchdog_status(s).await;
        Ok(())
    }

    /// Keeps the machine up for `minutes` whether or not anyone uses it (`None`: until stopped);
    /// `Some(0)` ends it. The watchdog enforces it, so it holds with the laptop closed too. Wakes a
    /// sleeping machine to start.
    pub async fn keep_awake(&self, minutes: Option<u32>) -> Result<()> {
        if !self.provider().capabilities().auto_sleep {
            bail!("This provider does not auto-sleep.");
        }
        if minutes.is_some_and(|m| m > MAX_KEEP_AWAKE_MINUTES) {
            bail!("keep awake takes at most {MAX_KEEP_AWAKE_MINUTES} minutes, or until stopped");
        }
        // A sleep ends any hold, so a machine that isn't running has none to end.
        if minutes == Some(0) && !self.awake_now().await? {
            return Ok(());
        }
        self.ensure_awake("keep awake").await?;
        let s = self.watchdog_post("/keep-awake", json!({ "minutes": minutes })).await?;
        self.on_watchdog_status(s).await;
        Ok(())
    }

    /// For actions on a running machine: true when it runs, false when it sleeps (or is gone).
    async fn awake_now(&self) -> Result<bool> {
        match self.settled_power().await {
            Power::Running => Ok(true),
            Power::Stopped | Power::Failed | Power::Missing => Ok(false),
            _ => bail!("still waking; try again in a moment"),
        }
    }

    /// Waits for a sleep just asked for: true once the machine sleeps, false if it was used
    /// meanwhile and stays up.
    pub async fn slept(&self, within: Duration) -> bool {
        let deadline = Instant::now() + within;
        while Instant::now() < deadline {
            match self.power() {
                Power::Stopped => return true,
                Power::Missing => return false,
                Power::Running
                    if !self.is_quiet() && self.watchdog_status().is_none_or(|w| w.phase == WatchdogPhase::Active) =>
                {
                    return false
                }
                _ => {}
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        false
    }

    async fn on_watchdog_status(&self, s: WatchdogStatus) {
        if s.busy {
            self.cache.lock().unwrap().bump_epoch();
        }
        if s.phase == WatchdogPhase::Active {
            // Back in use after a drain: an earlier capture no longer describes the machine.
            self.drop_capture();
            self.end_quiet();
        }
        if self.record.read().unwrap().next_due_at != s.next_due_at {
            self.update_record(|r| r.next_due_at = s.next_due_at);
        }
        *self.wake_cron_scheduled.lock().unwrap() = s.wake_cron.state == "scheduled";
        if let Some(disk) = s.disk {
            self.disk.lock().unwrap().usage = Some(disk);
        }
        let manifest = s.manifest.clone();
        let phase = s.phase;
        *self.watchdog.lock().unwrap() = Some(s);
        self.shared.changed();
        let Some(m) = manifest.filter(|_| phase != WatchdogPhase::Active) else {
            if phase == WatchdogPhase::Drained {
                // Unreadable, T3's database had no manifest: it still sleeps, its capture
                // unconfirmed.
                self.begin_quiet();
            }
            return;
        };
        let captured = {
            // Whoever waited here finds the capture done, and must not redo it: it may be
            // confirmed by now.
            let _capturing = self.capturing.lock().await;
            if self.captured_sequence() == Some(m.sequence) {
                true
            } else {
                self.drop_capture();
                match self.capture(&m).await {
                    Ok(()) => true,
                    Err(e) => {
                        tracing::warn!("capture failed for {}: {e:#}", self.id());
                        false
                    }
                }
            }
        };
        match phase {
            WatchdogPhase::Draining if captured => {
                match self.watchdog_post("/sleep-ack", json!({ "sequence": m.sequence })).await {
                    // Accepted: the watchdog drains at this sequence on its next tick, or goes
                    // active on any new event, which a later poll sees.
                    Ok(s) if s.manifest.as_ref().is_some_and(|r| r.sequence == m.sequence) => {
                        self.confirm_capture(m.sequence);
                        self.note_status(s);
                    }
                    Ok(s) => Box::pin(self.on_watchdog_status(s)).await,
                    Err(_) => {}
                }
            }
            WatchdogPhase::Drained => {
                // Drained at the captured sequence: nothing happened since, acked or not.
                if captured {
                    self.confirm_capture(m.sequence);
                }
                self.begin_quiet();
            }
            _ => {}
        }
    }

    /// Stops polling the watchdog until the machine sleeps (or someone uses it), and has the run
    /// loop put it to sleep now.
    fn begin_quiet(&self) {
        let now = Instant::now();
        self.quiet.lock().unwrap().get_or_insert(Quiet { since: now, next_try: now, failure: None });
        self.shared.power_poll.notify_one();
    }

    /// The watchdog drained the machine: puts it to sleep now rather than in Agent37's 5 idle
    /// minutes, once the watchdog agrees on a last check. Under the wake lock: a wake asked
    /// meanwhile waits for it, then starts the VM again. False: not put to sleep, the watchdog
    /// went active again (polling resumes).
    async fn sleep_drained(&self) -> Result<bool> {
        let _guard = self.waking.lock().await;
        if self.power() != Power::Running {
            return Ok(false);
        }
        match self.watchdog_post("/sleep-check", json!({})).await {
            Ok(s) => *self.watchdog.lock().unwrap() = Some(s),
            Err(e) if e.is::<Refused>() => {
                tracing::info!("{} is in use again: no sleep ({e})", self.id());
                self.end_quiet();
                return Ok(false);
            }
            Err(e) => return Err(e.context("checking with the watchdog before sleeping")),
        }
        let id = self.id();
        tracing::info!("putting {id} to sleep");
        self.pause_and_confirm().await?;
        Ok(true)
    }

    pub fn sleep_warning(&self) -> Option<String> {
        self.sleep_warning.lock().unwrap().clone()
    }

    async fn pause_and_confirm(&self) -> Result<()> {
        *self.sleeping.lock().unwrap() = true;
        self.set_power(Power::Stopping);
        let result = self.provider().verified_sleep(&self.id()).await;
        *self.sleeping.lock().unwrap() = false;
        match result {
            Ok(vm) => {
                self.observe(Some(&vm));
                Ok(())
            }
            Err(error) => {
                if matches!(self.refresh_power().await, Ok(Power::Stopped | Power::Missing)) {
                    return Ok(());
                }
                let warning = "Sleep unconfirmed. This machine may still be billing.".to_owned();
                let first = self.sleep_warning.lock().unwrap().replace(warning.clone()).is_none();
                if first {
                    self.shared.notify(self.record().name, warning.clone());
                }
                self.shared.changed();
                Err(error.context(warning))
            }
        }
    }

    /// Puts the machine to sleep without its watchdog: no capture, so T3 Code's sockets keep what
    /// they were shown, and anything new that needs the machine wakes it.
    async fn sleep_unwatched(&self) -> Result<()> {
        let _guard = self.waking.lock().await;
        if self.power() != Power::Running {
            return Ok(());
        }
        let id = self.id();
        tracing::info!("putting {id} to sleep without its watchdog");
        *self.slept_unwatched.lock().unwrap() = true;
        let result = self.pause_and_confirm().await;
        if result.is_err() {
            *self.slept_unwatched.lock().unwrap() = false;
        }
        result
    }

    /// T3 lists no agent run in flight and no background work: what the watchdog checks, read
    /// through the edge. Coarser: a run waiting on a person counts as running here.
    async fn t3_idle(&self) -> Result<bool> {
        const LIVE: [&str; 5] = ["queued", "preparing", "starting", "running", "waiting"];
        let shell = self.shell_snapshot().await?;
        let Some(threads) = shell["threads"].as_array() else { bail!("T3's shell lists no threads") };
        Ok(threads.iter().all(|t| {
            t["activeRunId"].is_null()
                && t["activityRunStatus"].is_null()
                && !LIVE.contains(&t["status"].as_str().unwrap_or_default())
                && t["pendingBackgroundTasks"].as_array().is_none_or(|a| a.is_empty())
        }))
    }

    /// A poll of the watchdog failed while Agent37 lists the machine running. After
    /// `WATCHDOG_DEAD` it is provisioned again, live (the scripts and the watchdog's config
    /// written anew, the watchdog restarted under the supervisor; T3 untouched); still dead
    /// `WATCHDOG_DEAD` after that, the user is told once and this app looks after the sleep.
    async fn on_watchdog_failure(&self) {
        let running_on_agent37 = self.instance().is_some_and(|i| i.status == Status::Running);
        let (since, repaired_at, given_up) = {
            let mut h = self.watchdog_health.lock().unwrap();
            let since = *h.failing_since.get_or_insert_with(Instant::now);
            (since, h.repaired_at, h.given_up)
        };
        // Its last status, a countdown maybe, is stale from here on.
        self.shared.changed();
        if !running_on_agent37 || given_up {
            return;
        }
        match repaired_at {
            None if since.elapsed() >= WATCHDOG_DEAD => {
                self.watchdog_health.lock().unwrap().repaired_at = Some(Instant::now());
                tracing::warn!("the watchdog on {} hasn't answered for {:?}: provisioning it again", self.id(), since.elapsed());
                if let Err(e) = self.provision(None).await {
                    tracing::warn!("provisioning {} again: {e:#}", self.id());
                }
            }
            Some(at) if at.elapsed() >= WATCHDOG_DEAD => {
                tracing::warn!("the watchdog on {} still doesn't answer after reinstall", self.id());
                {
                    let mut h = self.watchdog_health.lock().unwrap();
                    h.given_up = true;
                    h.last_unwatched = None;
                }
                if !std::mem::replace(&mut *self.watchdog_dead_told.lock().unwrap(), true) {
                    let message = watchdog_warning(self.provider().info(), self.shared.settings.read().unwrap().idle_minutes);
                    self.shared.notify(format!("{}'s watchdog isn't answering", self.record().name), message);
                }
                self.shared.changed();
            }
            _ => {}
        }
    }

    /// The watchdog answered: whatever was wrong is over.
    fn on_watchdog_answer(&self) {
        let was = std::mem::take(&mut *self.watchdog_health.lock().unwrap());
        if was.failing_since.is_some() {
            if was.given_up || was.repaired_at.is_some() {
                tracing::info!("the watchdog on {} answers again", self.id());
            }
            self.shared.changed();
        }
    }

    /// Without its watchdog, every `UNWATCHED_POLL`: asks it again, and puts the machine to sleep
    /// once nothing runs in T3 and nobody used it through A3Dock for the idle window. False: not
    /// due yet.
    async fn unwatched_tick(&self) -> bool {
        {
            let mut h = self.watchdog_health.lock().unwrap();
            if h.last_unwatched.is_some_and(|t| t.elapsed() < UNWATCHED_POLL) {
                return false;
            }
            h.last_unwatched = Some(Instant::now());
        }
        // Agent37 may have put it to sleep meanwhile: a request through the edge would wake it.
        if !matches!(self.refresh_power().await, Ok(Power::Running)) {
            return true;
        }
        if let Ok(s) = self.watchdog_get("/status").await {
            self.on_watchdog_answer();
            self.on_watchdog_status(s).await;
            return true;
        }
        if !self.provider().capabilities().auto_sleep {
            return true;
        }
        let idle = u64::from(self.shared.settings.read().unwrap().idle_minutes) * 60;
        let unused = self.since_user_action().is_none_or(|d| d.as_secs() >= idle);
        if !unused {
            return true;
        }
        match self.t3_idle().await {
            Ok(true) => {
                if let Err(e) = self.sleep_unwatched().await {
                    tracing::warn!("{e:#}");
                }
            }
            Ok(false) => tracing::info!("{} has no watchdog, and T3 lists work running: it stays up", self.id()),
            Err(e) => tracing::warn!("reading T3's shell on {}: {e:#}", self.id()),
        }
        true
    }

    /// This computer woke from sleep: the power known here may be stale (Agent37 may have put the
    /// machine to sleep meanwhile), and a request through the edge would wake it. Read again
    /// first, and the shared list polled soon.
    async fn after_resume(&self, gap: Duration) {
        tracing::info!("this computer slept for about {}s: reading {} again", gap.as_secs(), self.id());
        self.shared.power_poll.notify_one();
        if let Err(e) = self.refresh_power().await {
            tracing::warn!("reading {} on {}: {e:#}", self.id(), self.provider().id().info().name);
        }
    }

    /// Background loop: follows the machine's watchdog while it runs, and acts on what it says.
    pub async fn run(self: Arc<Self>) {
        let unprimed = {
            let c = self.cache.lock().unwrap();
            c.descriptor.is_none() || c.auth_session.is_none()
        };
        if unprimed {
            // Without these T3 Code cannot even connect while the machine sleeps.
            let primed = async {
                self.ensure_awake("its first connection details").await?;
                self.prime().await
            };
            if let Err(e) = primed.await {
                tracing::warn!("priming {}: {e:#}", self.id());
            }
        }
        let mut last_due_wake: Option<Instant> = None;
        let mut last_link_check: Option<Instant> = None;
        let mut last_upgrade: Option<Instant> = None;
        let mut last_stage: Option<Instant> = None;
        // Told the user it won't go to sleep: once per drain.
        let mut overdue_told = false;
        let mut watchdog_failures = 0u32;
        let mut was_busy = false;
        let mut was_running = false;
        // By the wall clock: the monotonic one stands still while macOS sleeps.
        let mut last_turn = SystemTime::now();
        loop {
            let now = SystemTime::now();
            if let Some(gap) = resumed(last_turn, now) {
                self.after_resume(gap).await;
            }
            last_turn = now;
            if watchdog_failures >= 2 {
                // Expiring preview credentials and local tunnels are renewed here,
                // never by replaying a user's request or a provider mutation.
                self.provider().invalidate(&self.id());
                // Maybe asleep by now: Agent37 sleeps a VM its watchdog stopped pinging for.
                watchdog_failures = 0;
                if let Err(e) = self.refresh_power().await {
                    tracing::warn!("reading {} on {}: {e:#}", self.id(), self.provider().id().info().name);
                }
            }
            // Rechecked under the wake lock.
            if self.wake_error().is_some() {
                self.recover().await;
            }
            if self.power() == Power::Missing {
                return;
            }
            // The watchdog's wake cron wakes it for work due, with this app or without; this app
            // does it only where the cron can't be had.
            let cron = *self.wake_cron_scheduled.lock().unwrap();
            let due = !cron && self.scheduled_wake().is_some_and(|due| chrono::Utc::now() >= due - DUE_LEAD);
            if due && last_due_wake.is_none_or(|t| t.elapsed() >= DUE_WAKE_RETRY) {
                last_due_wake = Some(Instant::now());
                if let Err(e) = self.ensure_awake("work due").await {
                    tracing::warn!("waking {} for work due: {e:#}", self.id());
                }
            } else if self.has_queued_wake() && last_due_wake.is_none_or(|t| t.elapsed() >= DUE_WAKE_RETRY) {
                // Paced like work due: Agent37 may refuse for long (the wallet), and this runs with
                // T3 Code closed too. As a request, it also waits out the cooldown.
                last_due_wake = Some(Instant::now());
                let _ = self.wake_for_request("a message sent while asleep").await;
            }
            // Not while a resize call runs: the VM may be booting under it.
            let running = self.power() == Power::Running && self.resizing().is_none();
            let came_up = running && !was_running;
            was_running = running;
            if running
                && !self.is_quiet()
                && let Err(e) = self.provider().prepare(&self.id()).await
            {
                tracing::warn!("opening the route to {}: {e:#}", self.id());
                tokio::time::sleep(WATCHDOG_POLL).await;
                continue;
            }
            if running {
                // Not while drained: any byte through the edge would keep it up. Back from a
                // sleep call that failed, it didn't come up either.
                if !self.is_quiet() && (came_up || last_link_check.is_none_or(|t| t.elapsed() >= LINK_CHECK)) {
                    last_link_check = Some(Instant::now());
                    let this = self.clone();
                    tokio::spawn(async move {
                        if let Err(e) = this.ensure_linked().await {
                            tracing::warn!("linking {} into T3 Code: {e:#}", this.id());
                        }
                        if came_up {
                            this.refresh_projects().await;
                            this.refresh_connect().await;
                            this.refresh_github().await;
                        }
                    });
                }
                // Retries a send that failed during the wake.
                self.flush_deferred_commands().await;
                if self.unwatched() {
                    self.unwatched_tick().await;
                } else if !self.is_quiet() {
                    overdue_told = false;
                    match self.watchdog_get("/status").await {
                        Ok(s) => {
                            watchdog_failures = 0;
                            self.on_watchdog_answer();
                            if was_busy && !s.busy {
                                // The turn's last edits may have landed after the last busy poll.
                                self.cache.lock().unwrap().bump_epoch();
                                let this = self.clone();
                                tokio::spawn(async move { this.refresh_projects().await });
                            }
                            was_busy = s.busy;
                            self.after_status(s, &mut last_upgrade, &mut last_stage).await;
                        }
                        Err(_) => {
                            watchdog_failures += 1;
                            self.on_watchdog_failure().await;
                        }
                    }
                }
                // Drained, by this poll or before: asleep within seconds, not Agent37's minutes.
                let quiet = self.quiet.lock().unwrap().clone();
                if quiet.as_ref().is_some_and(|q| Instant::now() >= q.next_try) {
                    self.try_sleep().await;
                }
                if let Some(q) = self.quiet.lock().unwrap().clone()
                    && let Some(why) = q.failure
                    && q.since.elapsed() >= OVERDUE_SLEEP
                    && !std::mem::replace(&mut overdue_told, true)
                {
                    self.shared.notify(
                        format!("{} won't go to sleep", self.record().name),
                        format!("{why} Retrying every few minutes. Billing may continue until the provider confirms sleep."),
                    );
                }
            }
            tokio::time::sleep(WATCHDOG_POLL).await;
        }
    }

    /// Acts on a polled status: its phase, then what waits for an idle machine (new scripts, a
    /// new size, a bigger disk) and T3's next version.
    async fn after_status(self: &Arc<Self>, s: WatchdogStatus, last_upgrade: &mut Option<Instant>, last_stage: &mut Option<Instant>) {
        // New scripts alone reach a machine only here: a wake upgrades only for a new T3
        // version. Scripts only: T3 runs on under whatever works there. Not while T3 can't be
        // checked: a restarted watchdog takes that for T3 starting, not maybe mid-turn.
        let active = s.phase == WatchdogPhase::Active;
        let upgrade = active && !s.agents_unknown && self.record().provision_revision != provision::revision();
        let keepalive_failing = active && s.keepalive.failures > 2;
        let status = s.clone();
        let settings = self.shared.settings.read().unwrap().clone();
        let budget = self.budget_warning().is_some();
        let idle = u64::from(settings.idle_minutes) * 60;
        if self.provider().capabilities().auto_sleep
            && !upgrade
            && (s.sleep_after_secs != idle
                || s.sleep_on_limit.unwrap_or(true) != settings.sleep_on_limit
                || s.budget_hold != budget)
        {
            let policy = json!({"sleepAfterSecs":idle,"sleepOnLimit":settings.sleep_on_limit,"budgetHold":budget});
            if let Err(e) = self.watchdog_post("/policy", policy).await {
                tracing::warn!("applying idle policy to {}: {e:#}", self.id());
            }
        }
        self.on_watchdog_status(s).await;
        if active && budget && self.provider().capabilities().auto_sleep && !status.busy && !status.agents_unknown {
            if let Err(e) = self.sleep_now().await {
                tracing::warn!("requesting sleep at spend limit: {e:#}");
            }
            return;
        }
        if self.is_quiet() {
            return;
        }
        if keepalive_failing && last_upgrade.is_none_or(|t| t.elapsed() >= UPGRADE_RETRY) {
            *last_upgrade = Some(Instant::now());
            if let Err(e) = self.repair_keepalive().await {
                tracing::warn!("repairing {}'s keepalive: {e:#}", self.id());
            }
        }
        self.maintain(&status).await;
        if upgrade && last_upgrade.is_none_or(|t| t.elapsed() >= UPGRADE_RETRY) {
            *last_upgrade = Some(Instant::now());
            // Not kept awake: that counts as use, so an upgrade failing every retry would never
            // let it sleep.
            if let Err(e) = self.upgrade(None).await {
                tracing::warn!("upgrading {}: {e:#}", self.id());
            }
        }
        if active && last_stage.is_none_or(|t| t.elapsed() >= UPGRADE_RETRY) {
            *last_stage = Some(Instant::now());
            // Spawned: a download outlasts a drain's 45 s grace for the ack.
            let this = self.clone();
            tokio::spawn(async move {
                if let Err(e) = this.stage_upgrade().await {
                    tracing::warn!("downloading T3 Code onto {}: {e:#}", this.id());
                }
            });
        }
    }

    /// The watchdog's keepalive pings fail: Agent37 may sleep the VM under a running agent. A
    /// keepalive port deleted on Agent37 is made again, and the watchdog given its new URL. The
    /// record holds the URL the watchdog has: it takes the new one only once provisioning gave
    /// it to the watchdog, so a failed try is noticed and made again on the next.
    async fn repair_keepalive(&self) -> Result<()> {
        if self.provider().agent37().is_none() {
            return Ok(());
        }
        let url = provision::keepalive_url(&self.shared.cloud, &self.id()).await?;
        if url == self.record().keepalive_url {
            return Ok(());
        }
        tracing::warn!("{}'s keepalive URL changed (its port was gone): giving the watchdog the new one", self.id());
        self.provision_with(None, &url).await?;
        self.update_record(|r| r.keepalive_url = url);
        Ok(())
    }

    /// Puts the drained machine to sleep; on failure leaves it to Agent37's own sleep, touching
    /// nothing through the edge, and tries again after `SLEEP_RETRY`.
    async fn try_sleep(&self) {
        if let Err(e) = self.sleep_drained().await {
            tracing::warn!("{e:#}");
            if let Some(quiet) = self.quiet.lock().unwrap().as_mut() {
                quiet.next_try = Instant::now() + SLEEP_RETRY;
                quiet.failure = Some(crate::agent37::plain(&e));
            }
        }
    }

    /// When work T3 starts on its own (an automation, ...) comes due on a sleeping machine, which
    /// wakes for it as an always-on server would run it. Only work due after it went to sleep:
    /// what came due while it ran had its chance.
    pub fn scheduled_wake(&self) -> Option<chrono::DateTime<chrono::Utc>> {
        let due = chrono::DateTime::from_timestamp_millis(self.record.read().unwrap().next_due_at?)?;
        let slept_at = self.slept_at()?;
        (self.power() == Power::Stopped && due > slept_at).then_some(due)
    }

    /// A message T3 Code was told is sent, still queued on a sleeping machine: its wake failed or
    /// never ran. One that runs but T3 doesn't answer on is recover()'s, not another whole wake
    /// every cooldown.
    fn has_queued_wake(&self) -> bool {
        self.power() == Power::Stopped
            && self.cache.lock().unwrap().deferred_commands.iter().any(|c| {
                c["type"].as_str().is_some_and(|k| classify::WAKING_COMMANDS.contains(&k))
            })
    }
}

/// How long this computer slept between two run loop turns, if it did.
fn resumed(last: SystemTime, now: SystemTime) -> Option<Duration> {
    now.duration_since(last).ok().filter(|gap| *gap > WATCHDOG_POLL + RESUME_GAP)
}

/// `since`: time since the person's last other action, if any.
fn attended(since: Option<Duration>) -> bool {
    since.is_some_and(|d| d < TUNNEL_ATTENDED)
}

#[cfg(test)]
pub(crate) mod tests;
