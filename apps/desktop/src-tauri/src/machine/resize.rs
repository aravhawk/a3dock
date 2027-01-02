//! Reshape only idle workloads. Host adapters can resize hardware, restore a
//! session or change the guest work profile. Each path requires independent
//! confirmation before the new setting is treated as effective.

use super::{DiskUsage, MachineRuntime, Power, WatchdogPhase, WatchdogStatus, provision};
use crate::cloud::{Resize, Resources, Status, shape};
use anyhow::{Context, Result, bail};
use serde::Serialize;
use serde_json::json;
use std::time::{Duration, Instant};

/// Over this full, an idle machine's disk grows by `DISK_STEP_GB`.
pub const GROW_AT: f64 = 0.80;
/// Over this full while agents work: the user is warned, as it can't grow mid-run.
pub const NEARLY_FULL: f64 = 0.95;
/// Disk growth comes at most this long before the watchdog would drain the machine.
const GROW_LEAD_SECS: u64 = 45;
/// A resize that moves the VM to another host finishes on its own; this is plenty.
const RESIZE_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// A resize the provider refused (the workspace's memory limit, an empty wallet) is asked again this
/// much later, sooner if the user picks a size again or the shape wanted changes.
const REFUSED_RETRY: Duration = Duration::from_secs(30 * 60);

/// A resize that failed: what it asked for, when, and what the user was told.
#[derive(Clone, Debug)]
pub struct Refusal {
    to: Resize,
    /// When it may be asked again.
    retry_at: Instant,
    error: String,
}

/// A resize under way. `disk`: it grows the disk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Resizing {
    pub disk: bool,
}

/// The disk as last read, and the warnings the user was given about it.
#[derive(Debug, Default)]
pub struct DiskState {
    pub usage: Option<DiskUsage>,
    told_nearly_full: bool,
    told_at_max: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum DiskWarning {
    NearlyFull,
    AtMax,
    Growing,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiskView {
    pub used_gb: f64,
    pub size_gb: u32,
    pub max_gb: u32,
    pub warning: Option<DiskWarning>,
    /// A3Dock sizes this disk: the user can add space, up to `max_gb`.
    pub resizable: bool,
    /// The size the user asked for, while the machine waits for an idle moment to grow onto it.
    pub wanted_gb: Option<u32>,
}

/// A disk A3Dock sizes: its use as last read, and the size the user asked for (0: none).
#[derive(Clone, Copy, Debug, Default)]
pub struct HomeDisk {
    pub usage: Option<DiskUsage>,
    pub wanted_gb: u32,
}

/// The shape an idle machine is moved onto, if it differs from `current`: the size the user
/// wants, the disk the user asked for, at least the new size's own disk along with a new size,
/// and a disk grown by a step once over `GROW_AT`, if `grow` (nobody is around) or along with
/// another change (it reboots anyway). Never past the size's `max_disk_gb`, never smaller.
/// `disk`: None where the provider sizes the disk itself.
pub fn plan(wanted: &shape::Size, current: Resources, disk: Option<HomeDisk>, grow: bool) -> Option<Resize> {
    let mut to = Resize::default();
    if (wanted.cpu, wanted.memory_gb) != (current.cpu, current.memory) {
        to.cpu = Some(wanted.cpu);
        to.memory = Some(wanted.memory_gb);
    }
    if let Some(d) = disk {
        let max = wanted.max_disk_gb.max(current.disk);
        let mut target = current.disk.max(d.wanted_gb.min(max));
        if to.cpu.is_some() {
            target = target.max(wanted.disk_gb.min(max));
        }
        let reboots = to.cpu.is_some() || target > current.disk;
        if (grow || reboots) && d.usage.is_some_and(|u| u.fraction() > GROW_AT) {
            target = target.max((current.disk + provision::DISK_STEP_GB).min(max));
        }
        if target > current.disk {
            to.disk = Some(target);
        }
    }
    (to != Resize::default()).then_some(to)
}

/// Nobody is using the machine and it is about to drain: the moment growing its disk (a cold
/// boot) costs nobody anything. No agent work, CPU load, prompt waiting on a person, keep-awake,
/// work due or SSH session, and no use within the idle window but its last `GROW_LEAD_SECS`.
/// The watchdog's idle time counts every use it sees: a person's actions in T3 from any client,
/// and what A3Dock tells it (each action through the proxy, terminal input, preview traffic while
/// someone is around); `since_user_action` is A3Dock's own count of the last.
pub fn unattended(s: &WatchdogStatus, since_user_action: Option<Duration>) -> bool {
    let quiet_for = |secs: u64| secs + GROW_LEAD_SECS >= s.sleep_after_secs;
    s.phase == WatchdogPhase::Active
        && !s.busy
        && !s.cpu_busy
        && !s.agents_unknown
        && s.waiting_threads == 0
        && s.keep_awake_secs == 0
        && !s.keep_awake_forever
        && !s.work_due
        && s.ssh_sessions == Some(0)
        && quiet_for(s.idle_secs)
        && since_user_action.is_none_or(|d| quiet_for(d.as_secs()))
}

/// What the user is told of the disk, which grows up to `max_gb`. `held`: someone uses it (an
/// agent, a person), so it can't grow now.
pub fn warning(
    size_gb: u32,
    max_gb: u32,
    usage: Option<DiskUsage>,
    held: bool,
    resizing: Option<Resizing>,
) -> Option<DiskWarning> {
    if resizing.is_some_and(|r| r.disk) {
        return Some(DiskWarning::Growing);
    }
    let full = usage?.fraction();
    if size_gb >= max_gb && full > GROW_AT {
        Some(DiskWarning::AtMax)
    } else if held && full > NEARLY_FULL {
        Some(DiskWarning::NearlyFull)
    } else {
        None
    }
}

pub(crate) fn idle_for_resize(s: &WatchdogStatus) -> bool {
    s.phase == WatchdogPhase::Active
        && !s.busy
        && !s.cpu_busy
        && !s.agents_unknown
        && s.waiting_threads == 0
        && !s.work_due
        && s.ssh_sessions == Some(0)
}

fn disk_warning(
    size: u32,
    max: u32,
    usage: DiskUsage,
    managed: bool,
    held: bool,
    resizing: Option<Resizing>,
) -> Option<DiskWarning> {
    if managed {
        warning(size, max, Some(usage), held, resizing)
    } else {
        (usage.fraction() > NEARLY_FULL).then_some(DiskWarning::AtMax)
    }
}

impl MachineRuntime {
    pub fn resizing(&self) -> Option<Resizing> {
        *self.resizing.lock().unwrap()
    }

    pub(crate) fn workload(&self) -> bool {
        self.instance().is_some_and(|vm| self.provider().uses_workload(&vm))
    }

    /// Only the disk that actually backs the home directory can be grown, from its usage or
    /// when the user adds space. A separate data volume is opt-in.
    fn manages_disk(&self, r: Resources) -> bool {
        let caps = self.provider().capabilities();
        caps.disk_resize && !caps.online_disk_growth && r.disk > 0
    }

    fn home_disk(&self, r: Resources, usage: DiskUsage) -> (u32, bool) {
        if self.manages_disk(r) {
            (r.disk, true)
        } else {
            (usage.size_bytes.div_ceil(1_000_000_000).min(u64::from(u32::MAX)) as u32, false)
        }
    }

    /// The most the disk of a machine `size_gb` big grows to: its size's maximum, or what it
    /// has already (made large, then made small).
    fn max_disk_gb(&self, size_gb: u32) -> u32 {
        provision::size(&self.record().size).map_or(shape::SMALL.max_disk_gb, |s| s.max_disk_gb).max(size_gb)
    }

    pub fn disk_view(&self) -> Option<DiskView> {
        let usage = self.disk.lock().unwrap().usage?;
        let (size_gb, managed) = self.home_disk(self.instance()?.resources, usage);
        let max_gb = if managed { self.max_disk_gb(size_gb) } else { size_gb };
        let held = self.watchdog_status().is_none_or(|w| !unattended(&w, self.since_user_action()));
        Some(DiskView {
            used_gb: (usage.used_bytes as f64 / 1e8).round() / 10.0,
            size_gb,
            max_gb,
            warning: disk_warning(size_gb, max_gb, usage, managed, held, self.resizing()),
            resizable: managed && !self.workload(),
            wanted_gb: self.record().wanted_disk_gb.filter(|w| managed && *w > size_gb).map(|w| w.min(max_gb)),
        })
    }

    /// New size: an idle machine is moved onto it now, woken first if asleep; a working one, or
    /// one where an agent waits on the user, once it next goes idle (the run loop).
    pub async fn resize(&self, size: &str) -> Result<()> {
        if let Some(reason) = self.budget_warning() {
            bail!("{reason}. Resize blocked.");
        }
        let wanted = provision::size(size)?;
        let record = self.record();
        if !record.size_selected || record.size != size {
            self.update_record(|m| {
                m.size = size.to_owned();
                m.size_selected = true;
            });
        }
        let current = self.instance().map(|i| i.resources);
        if !self.workload() && current.is_some_and(|r| (r.cpu, r.memory) == (wanted.cpu, wanted.memory_gb)) {
            return Ok(());
        }
        self.reshape_soon().await
    }

    /// More disk, `gb` in all, up to the size's maximum: an idle machine is moved onto it now,
    /// woken first if asleep; a working one once it next goes idle (the run loop). It reboots.
    pub async fn resize_disk(&self, gb: u32) -> Result<()> {
        if let Some(reason) = self.budget_warning() {
            bail!("{reason}. Disk growth blocked.");
        }
        let r = self.instance().map(|i| i.resources).unwrap_or_default();
        if !self.manages_disk(r) || self.workload() {
            bail!("{} sizes this machine's disk itself.", self.provider().info().name);
        }
        let max = self.max_disk_gb(r.disk);
        if gb <= r.disk {
            bail!("Choose more than the current {} GB. Disks can't shrink.", r.disk);
        }
        if gb > max {
            bail!("A {} machine's disk goes up to {max} GB.", self.record().size);
        }
        self.update_record(|m| m.wanted_disk_gb = Some(gb));
        self.reshape_soon().await
    }

    /// Applies a new size or disk now if the machine is idle, waking it first if asleep.
    async fn reshape_soon(&self) -> Result<()> {
        // Asked again: maybe the wallet was topped up meanwhile.
        if let Some(r) = self.refused_resize.lock().unwrap().as_mut() {
            r.retry_at = Instant::now();
        }
        match self.settled_power().await {
            Power::Running => {}
            Power::Stopped | Power::Failed => self.ensure_awake("a resize").await?,
            Power::Missing => bail!("the machine no longer exists"),
            _ => bail!("still waking; try again in a moment"),
        }
        let s = self.watchdog_get("/status?fresh").await?;
        self.maintain(&s).await;
        Ok(())
    }

    /// Explicit data-disk growth is separate from the unattended /root
    /// policy. Recheck the live size under the lifecycle lock. Never wake a VM
    /// or request a cold restart to apply it.
    pub async fn grow_disk(&self, gib: u32) -> Result<()> {
        if !self.provider().capabilities().online_disk_growth {
            bail!("This provider does not support online disk growth.");
        }
        let _guard = self.waking.lock().await;
        if self.power() != Power::Running || self.is_stopping() {
            bail!("Wake this machine before growing its disk.");
        }
        if let Some(reason) = self.budget_warning() {
            bail!("{reason}. Disk growth blocked.");
        }
        let to = Resize { disk: Some(gib), ..Default::default() };
        self.provider().resize(&self.id(), &to).await?;
        self.refresh_power().await?;
        self.shared.changed();
        Ok(())
    }

    /// Applies what waits for an idle machine (a new size, the disk the user asked for) or an
    /// unattended one (a bigger disk), and warns, once each time, of a disk filling up.
    pub(super) async fn maintain(&self, s: &WatchdogStatus) {
        let Some(instance) = self.instance().filter(|i| i.status == Status::Running) else { return };
        let mut current = instance.resources;
        let usage = s.disk.or(self.disk.lock().unwrap().usage);
        let grow = unattended(s, self.since_user_action());
        if let Some(usage) = usage {
            let (size, managed) = self.home_disk(current, usage);
            self.warn_disk(size, usage, managed, !grow);
        }
        if !idle_for_resize(s) || self.budget_warning().is_some() {
            return;
        }
        let record = self.record();
        let Ok(wanted) = provision::size(&record.size) else { return };
        let disk = (self.manages_disk(current) && !self.workload())
            .then(|| HomeDisk { usage, wanted_gb: record.wanted_disk_gb.unwrap_or_default() });
        // The user asked for more disk: worth a reboot while idle, as a new size is.
        let asked = disk.is_some_and(|d| d.wanted_gb > current.disk);
        if !record.size_selected {
            // Preserve disk maintenance independently of the user selecting a CPU profile.
            if !(asked || grow && disk.is_some_and(|d| d.usage.is_some())) {
                return;
            }
            current.cpu = wanted.cpu;
            current.memory = wanted.memory_gb;
        } else if self.workload() {
            if s.workload.as_deref() == Some(&format!("{} {}", wanted.cpu, wanted.memory_gb)) {
                return;
            }
            current.cpu = 0;
            current.memory = 0;
        } else if current.cpu == 0 || current.memory == 0 {
            // Missing dimensions are not evidence of a mismatch.
            return;
        }
        let Some(to) = plan(wanted, current, disk, grow) else { return };
        let refused = self.refused_resize.lock().unwrap().clone();
        if refused.as_ref().is_some_and(|r| r.to == to && Instant::now() < r.retry_at) {
            return;
        }
        match self.apply_resize(to, asked).await {
            Ok(true) => *self.refused_resize.lock().unwrap() = None,
            Ok(false) => {}
            Err(e) => {
                tracing::warn!("resizing {}: {e:#}", self.id());
                let error = crate::cloud::plain(&e);
                // Once per reason: the same refusal again is no news.
                if refused.is_none_or(|r| r.error != error) {
                    self.shared.notify(format!("{} could not be resized", self.record().name), error.clone());
                }
                *self.refused_resize.lock().unwrap() =
                    Some(Refusal { to, retry_at: Instant::now() + REFUSED_RETRY, error });
            }
        }
    }

    fn warn_disk(&self, size_gb: u32, usage: DiskUsage, managed: bool, held: bool) {
        let warning = disk_warning(size_gb, self.max_disk_gb(size_gb), usage, managed, held, None);
        let name = self.record().name;
        let mut d = self.disk.lock().unwrap();
        let nearly_full = warning == Some(DiskWarning::NearlyFull);
        if nearly_full && !d.told_nearly_full {
            self.shared.notify(
                format!("{name}'s disk is nearly full"),
                "Over 95% full. The disk will grow when the machine is idle. Writes may fail until then.",
            );
        }
        d.told_nearly_full = nearly_full;
        let at_max = warning == Some(DiskWarning::AtMax);
        if at_max && !d.told_at_max {
            self.shared.notify(
                format!("{name}'s disk is full"),
                format!("The {size_gb} GB filesystem is nearly full. Free space before starting more work."),
            );
        }
        d.told_at_max = at_max;
    }

    /// Resizes the running machine and waits for T3 to answer again. Under the wake lock: no
    /// sleep or wake meanwhile. A "keep awake" is taken again after (the reboot ends it). False:
    /// not the moment after all (it sleeps or is about to). `asked`: the user asked for the disk,
    /// so it grows while idle, without waiting for nobody to be around.
    async fn apply_resize(&self, to: Resize, asked: bool) -> Result<bool> {
        let _guard = self.waking.lock().await;
        if self.power() != Power::Running || self.is_quiet() {
            return Ok(false);
        }
        // A scheduled run, approval, or terminal may have arrived while waiting for the lock.
        let fresh = self.watchdog_get("/status?fresh").await?;
        if !idle_for_resize(&fresh) || self.budget_warning().is_some() {
            return Ok(false);
        }
        if to.disk.is_some() && to.cpu.is_none() && !asked && !unattended(&fresh, self.since_user_action()) {
            return Ok(false);
        }
        let id = self.id();
        tracing::info!("resizing {id} to {to:?}");
        let hold = match (fresh.keep_awake_forever, fresh.keep_awake_secs) {
            (true, _) => Some(None),
            (false, 0) => None,
            (false, secs) => Some(Some(secs.div_ceil(60))),
        };
        let started = Instant::now();
        // Shown resizing from the call on (the provider may take a minute to answer it, the VM booting
        // meanwhile), but its power moves only once the provider accepts it: a refusal changes nothing.
        *self.resizing.lock().unwrap() = Some(Resizing { disk: to.disk.is_some() });
        self.shared.changed();
        let result = async {
            let workload = self.workload();
            if workload {
                crate::cloud::resize_workload(&**self.provider(), &id, &to).await?;
            } else {
                let changed = self.shared.cloud.resize(&id, &to).await;
                self.provider().invalidate(&id);
                changed?;
            }
            self.set_power(Power::Starting);
            if workload {
                let status = self.watchdog_get("/status?fresh").await?;
                let requested = format!("{} {}", to.cpu.unwrap_or_default(), to.memory.unwrap_or_default());
                if status.workload.as_ref() != Some(&requested) {
                    bail!("The guest did not confirm its new work profile.");
                }
            } else {
                self.until_resized(&to, started).await?;
                if !self.provider().boot_hook() {
                    self.provider()
                        .exec_ok(&id, "/root/.a3dock/boot.sh start")
                        .await
                        .context("starting T3 after resizing")?;
                }
                self.provider().prepare(&id).await?;
            }
            self.cache.lock().unwrap().bump_epoch();
            self.wait_ready_or_provision(started).await
        }
        .await;
        *self.resizing.lock().unwrap() = None;
        if result.is_ok() {
            // A restarted session may have another public address.
            if let Err(e) = self.refresh_public_access().await {
                tracing::warn!("restoring {id}'s public address: {e:#}");
            }
            // Read again on the next poll: this one is from before the boot.
            self.disk.lock().unwrap().usage = None;
            self.send_activity(false).await;
            if let Some(minutes) = hold
                && let Err(e) = self.watchdog_post("/keep-awake", json!({ "minutes": minutes })).await
            {
                tracing::warn!("keeping {id} awake again after its resize: {e:#}");
            }
            self.set_power(Power::Running);
            tracing::info!("{id} resized in {:?}", started.elapsed());
        } else {
            let _ = self.refresh_power().await;
        }
        result.map(|()| true)
    }

    /// The VM may be `updating` until the VM runs on its new shape.
    async fn until_resized(&self, to: &Resize, started: Instant) -> Result<()> {
        loop {
            if let Some(i) = self.shared.cloud.instance(&self.id()).await? {
                let r = i.resources;
                let shaped = to.cpu.is_none_or(|c| c == r.cpu)
                    && to.memory.is_none_or(|m| m == r.memory)
                    && to.disk.is_none_or(|d| d <= r.disk);
                *self.instance.lock().unwrap() = Some(i.clone());
                if shaped && i.status == Status::Running {
                    return Ok(());
                }
            } else {
                bail!("the machine no longer exists");
            }
            if started.elapsed() > RESIZE_TIMEOUT {
                bail!("The provider is still resizing the machine");
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn usage(used_gb: u64, size_gb: u64) -> Option<DiskUsage> {
        let gb = 1_000_000_000;
        Some(DiskUsage { used_bytes: used_gb * gb, avail_bytes: (size_gb - used_gb) * gb, size_bytes: size_gb * gb })
    }

    fn shape(cpu: u32, memory: u32, disk: u32) -> Resources {
        Resources { cpu, memory, disk }
    }

    fn home(usage: Option<DiskUsage>) -> Option<HomeDisk> {
        Some(HomeDisk { usage, wanted_gb: 0 })
    }

    fn disk(gb: u32) -> Option<Resize> {
        Some(Resize { disk: Some(gb), ..Default::default() })
    }

    #[test]
    fn grows_the_disk_by_a_step_up_to_the_maximum() {
        let small = &shape::SMALL;
        assert_eq!(plan(small, shape(2, 4, 10), home(usage(7, 10)), true), None, "70% full: fine");
        assert_eq!(plan(small, shape(2, 4, 10), home(usage(9, 10)), true), disk(15));
        assert_eq!(plan(small, shape(2, 4, 10), home(usage(9, 10)), false), None, "someone is around");
        assert_eq!(plan(small, shape(2, 4, 28), home(usage(25, 28)), true), disk(30), "capped");
        assert_eq!(plan(small, shape(2, 4, 30), home(usage(29, 30)), true), None, "at the maximum");
        assert_eq!(plan(small, shape(2, 4, 10), home(None), true), None, "unknown usage");
        assert_eq!(plan(small, shape(2, 4, 10), None, true), None, "the provider sizes the disk");
        let large = &shape::LARGE;
        assert_eq!(plan(large, shape(4, 8, 30), home(usage(25, 30)), true), disk(35), "large grows past 30");
        assert_eq!(plan(large, shape(4, 8, 58), home(usage(50, 58)), true), disk(60), "capped at 60");
        assert_eq!(plan(large, shape(4, 8, 60), home(usage(59, 60)), true), None);
    }

    #[test]
    fn moves_onto_the_wanted_size_with_the_disk_in_one_go() {
        let large = &shape::LARGE;
        let up = Some(Resize { cpu: Some(4), memory: Some(8), disk: Some(20) });
        assert_eq!(plan(large, shape(2, 4, 10), home(usage(1, 10)), false), up, "a large machine's disk");
        assert_eq!(plan(large, shape(2, 4, 10), home(usage(9, 10)), false), up, "it reboots anyway");
        assert_eq!(
            plan(large, shape(2, 4, 20), home(usage(19, 20)), false),
            Some(Resize { cpu: Some(4), memory: Some(8), disk: Some(25) }),
            "and grows a full one by a step"
        );
        assert_eq!(
            plan(large, shape(2, 4, 10), None, false),
            Some(Resize { cpu: Some(4), memory: Some(8), disk: None }),
            "the provider sizes the disk"
        );
        assert_eq!(plan(large, shape(4, 8, 10), home(usage(1, 10)), true), None, "no reboot just for the default");
        let small = &shape::SMALL;
        assert_eq!(
            plan(small, shape(4, 8, 40), home(usage(39, 40)), false),
            Some(Resize { cpu: Some(2), memory: Some(4), disk: None }),
            "never shrinks, nor grows past a small machine's maximum"
        );
    }

    #[test]
    fn grows_onto_the_disk_the_user_asked_for() {
        let (small, large) = (&shape::SMALL, &shape::LARGE);
        let asked = |gb, usage| Some(HomeDisk { usage, wanted_gb: gb });
        assert_eq!(plan(small, shape(2, 4, 10), asked(17, None), false), disk(17), "even with someone around");
        assert_eq!(plan(small, shape(2, 4, 10), asked(12, usage(9, 10)), false), disk(15), "and a full disk's step");
        assert_eq!(plan(small, shape(2, 4, 10), asked(50, None), false), disk(30), "up to the size's maximum");
        assert_eq!(plan(large, shape(4, 8, 20), asked(50, None), false), disk(50));
        assert_eq!(plan(small, shape(2, 4, 17), asked(17, None), false), None, "done");
        assert_eq!(
            plan(large, shape(2, 4, 10), asked(45, None), false),
            Some(Resize { cpu: Some(4), memory: Some(8), disk: Some(45) })
        );
    }

    fn idle(idle_secs: u64) -> serde_json::Value {
        serde_json::json!({
            "phase": "active", "busy": false, "workingThreads": 0, "workingSubagents": 0, "waitingThreads": 0,
            "cpuBusy": false, "agentsUnknown": false, "keepAwakeSecs": 0, "keepAwakeForever": false,
            "idleSecs": idle_secs, "sleepAfterSecs": 180, "manifest": null, "sshSessions": 0,
        })
    }

    fn with(mut v: serde_json::Value, key: &str, value: serde_json::Value) -> WatchdogStatus {
        v[key] = value;
        serde_json::from_value(v).unwrap()
    }

    #[test]
    fn grows_only_right_before_it_would_sleep_with_nobody_around() {
        let st = |v: serde_json::Value| -> WatchdogStatus { serde_json::from_value(v).unwrap() };
        let minutes = |m: u64| Some(Duration::from_secs(m * 60));
        assert!(unattended(&st(idle(150)), None));
        assert!(unattended(&st(idle(150)), minutes(10)));
        assert!(!unattended(&st(idle(60)), None), "used a minute ago");
        assert!(!unattended(&st(idle(150)), Some(Duration::from_secs(30))), "used through A3Dock just now");
        assert!(!unattended(&with(idle(150), "sshSessions", 1.into()), None), "someone is in a shell there");
        assert!(
            !unattended(&with(idle(150), "sshSessions", serde_json::Value::Null), None),
            "an older watchdog can't tell"
        );
        assert!(!unattended(&with(idle(150), "cpuBusy", true.into()), None), "a build runs");
        assert!(!unattended(&with(idle(150), "waitingThreads", 1.into()), None));
        assert!(!unattended(&with(idle(150), "keepAwakeSecs", 600.into()), None));
        assert!(!unattended(&with(idle(150), "keepAwakeForever", true.into()), None));
        assert!(!unattended(&with(idle(150), "workDue", true.into()), None));
        assert!(!unattended(&with(idle(150), "phase", "draining".into()), None));
    }

    #[test]
    fn warns_of_a_full_disk() {
        let growing = Some(Resizing { disk: true });
        assert_eq!(warning(10, 30, usage(9, 10), false, growing), Some(DiskWarning::Growing));
        assert_eq!(warning(10, 30, usage(10, 10), true, None), Some(DiskWarning::NearlyFull), "can't grow mid-run");
        assert_eq!(warning(10, 30, usage(9, 10), true, None), None, "90% while working: grows once idle");
        assert_eq!(warning(10, 30, usage(10, 10), false, None), None, "idle: it grows instead");
        assert_eq!(warning(30, 30, usage(25, 30), false, None), Some(DiskWarning::AtMax));
        assert_eq!(warning(30, 30, usage(29, 30), true, None), Some(DiskWarning::AtMax));
        assert_eq!(warning(30, 30, usage(20, 30), true, None), None);
        assert_eq!(warning(30, 60, usage(25, 30), false, None), None, "a large machine's grows on");
        assert_eq!(warning(60, 60, usage(55, 60), false, None), Some(DiskWarning::AtMax));
        assert_eq!(warning(10, 30, None, true, None), None);
    }
}
