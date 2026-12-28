//! What Agent37's control plane returns and takes. Timestamps are epoch seconds. Fields the
//! platform may leave out default rather than fail a read.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// A string enum that keeps values it doesn't know as `Other`, so a new status never fails a read.
macro_rules! open_enum {
    ($(#[$meta:meta])* $name:ident { $($variant:ident = $s:literal),* $(,)? }) => {
        $(#[$meta])*
        #[derive(Clone, Debug, PartialEq, Eq, Hash)]
        pub enum $name {
            $($variant,)*
            Other(String),
        }

        impl $name {
            pub fn as_str(&self) -> &str {
                match self {
                    $(Self::$variant => $s,)*
                    Self::Other(s) => s,
                }
            }
        }

        impl From<&str> for $name {
            fn from(s: &str) -> Self {
                match s {
                    $($s => Self::$variant,)*
                    other => Self::Other(other.to_owned()),
                }
            }
        }

        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(self.as_str())
            }
        }

        impl Serialize for $name {
            fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                s.serialize_str(self.as_str())
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
                Ok(Self::from(String::deserialize(d)?.as_str()))
            }
        }
    };
}

open_enum! {
    /// An instance's lifecycle state.
    Status {
        Provisioning = "provisioning",
        Running = "running",
        Stopping = "stopping",
        Stopped = "stopped",
        Starting = "starting",
        Restarting = "restarting",
        Updating = "updating",
        Sleeping = "sleeping",
        Waking = "waking",
        Failed = "failed",
        Deleting = "deleting",
        Deleted = "deleted",
    }
}

impl Status {
    /// On its way to another state: poll again soon.
    pub fn is_transition(&self) -> bool {
        matches!(
            self,
            Self::Provisioning | Self::Stopping | Self::Starting | Self::Restarting | Self::Updating | Self::Waking | Self::Deleting
        )
    }
}

open_enum! {
    /// A workspace template's state: a snapshot reads `saving` until it can start instances.
    TemplateStatus {
        Saving = "saving",
        Ready = "ready",
        Failed = "failed",
    }
}

/// An instance's shape: vCPUs, and memory and disk in GB.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Resources {
    pub cpu: u32,
    pub memory: u32,
    pub disk: u32,
}

/// Why the last lifecycle operation failed, or `memory_not_restored` after a wake that booted
/// fresh. Cleared by the next lifecycle call.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct StatusReason {
    pub code: String,
    pub message: Option<String>,
    /// Raw output, such as the tail of the console log.
    pub detail: Option<String>,
    /// `wake`, `create`, `start`, ...
    pub operation: Option<String>,
    pub at: Option<i64>,
}

/// A port's permanent unauthenticated URL.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublicPort {
    pub port: u16,
    pub url: String,
    #[serde(default)]
    pub domain_urls: Vec<String>,
    #[serde(default)]
    pub prefix: Option<String>,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub created: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Instance {
    /// 10 lowercase letters and digits; also the DNS label of its URLs.
    pub id: String,
    pub status: Status,
    #[serde(default)]
    pub status_reason: Option<StatusReason>,
    /// Only while sleeping or waking. Set as the sleep starts, so it can trail the checkpoint.
    #[serde(default)]
    pub slept_at: Option<i64>,
    #[serde(default)]
    pub resources: Resources,
    #[serde(default)]
    pub created: i64,
    /// With its version pin, if any: `my-base@2`.
    #[serde(default)]
    pub template: String,
    #[serde(default)]
    pub template_revision: Option<u64>,
    /// `vm`, `default` or `performance`.
    #[serde(default, rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub region: String,
    #[serde(default)]
    pub public_ports: Vec<PublicPort>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub metadata: Option<Map<String, Value>>,
    #[serde(default)]
    pub auto_sleep: bool,
    #[serde(default = "yes")]
    pub auto_wake: bool,
    #[serde(default)]
    pub idle_timeout_seconds: Option<u64>,
    /// The wallet went negative and the instance is suspended.
    #[serde(default)]
    pub past_due: bool,
}

fn yes() -> bool {
    true
}

impl Instance {
    /// A string value in its metadata.
    pub fn meta(&self, key: &str) -> Option<&str> {
        self.metadata.as_ref()?.get(key)?.as_str()
    }

    /// Tagged `metadata.app == app` at create: how A3Dock tells its machines from the workspace's others.
    pub fn belongs_to(&self, app: &str) -> bool {
        self.meta("app") == Some(app)
    }

    /// Its last wake booted fresh: running programs are gone, files kept. Treat as a cold boot.
    pub fn memory_lost(&self) -> bool {
        self.status_reason.as_ref().is_some_and(|r| r.code == "memory_not_restored")
    }
}

/// A new instance. `NewInstance::vm` fills in A3Dock's defaults; change the public fields as needed.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct NewInstance {
    pub template: String,
    /// `vm`. None for a VM snapshot template, which carries its type.
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    pub resources: Resources,
    pub region: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Value>,
    pub auto_sleep: bool,
    /// 300 to 259200.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub idle_timeout_seconds: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_wake: Option<bool>,
}

impl NewInstance {
    /// A VM in `us` from `template`, without auto-sleep until set.
    pub fn vm(template: &str, resources: Resources) -> Self {
        Self {
            template: template.to_owned(),
            kind: Some("vm".to_owned()),
            resources,
            region: "us".to_owned(),
            name: None,
            metadata: None,
            auto_sleep: false,
            idle_timeout_seconds: None,
            auto_wake: None,
        }
    }
}

/// Changes to an instance; fields left None stay as they are. `metadata` merges keys, and a key
/// set to null is removed.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct InstancePatch {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_sleep: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub idle_timeout_seconds: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_wake: Option<bool>,
}

/// A new shape; dimensions left None keep their size. Disk only grows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Resize {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cpu: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub memory: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disk: Option<u32>,
}

/// What a lifecycle call (sleep, start, restart, stop, resize) answers.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Ack {
    pub id: String,
    pub status: Status,
    #[serde(default)]
    pub resources: Option<Resources>,
}

/// A resize's answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Resized {
    pub ack: Ack,
    /// Agent37 answered 202: it is moving the instance to another host and finishes on its own.
    /// Poll until the instance reads `running`.
    pub still_updating: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AutoTopUp {
    pub enabled: bool,
    pub threshold_usd: f64,
    pub amount_usd: f64,
}

/// The workspace wallet and limits.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Billing {
    /// Negative while past due.
    pub balance_usd: f64,
    #[serde(default)]
    pub tier: u32,
    /// Memory that may run at once.
    #[serde(default)]
    pub memory_limit_gb: u32,
    /// The same limit counted in the smallest instances (4 GB).
    #[serde(default)]
    pub instance_limit: u32,
    #[serde(default)]
    pub auto_top_up: Option<AutoTopUp>,
    #[serde(default)]
    pub past_due: bool,
}

/// A template: Agent37's (`scope: system`) or the workspace's, such as an instance's snapshot.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Template {
    pub name: String,
    #[serde(default)]
    pub scope: String,
    /// Workspace templates only.
    #[serde(default)]
    pub status: Option<TemplateStatus>,
    /// `filesystem` or `full`, on a snapshot.
    #[serde(default)]
    pub mode: Option<String>,
    #[serde(default)]
    pub revision: Option<u64>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub default_port: Option<u16>,
    /// The boot command replacing the image's. A new snapshot under the same name resets it.
    #[serde(default)]
    pub entrypoint: Option<Vec<String>>,
    #[serde(default)]
    pub created: Option<i64>,
    #[serde(default)]
    pub updated: Option<i64>,
    /// Newest first. Only on a single template's read, not in the list.
    #[serde(default)]
    pub revisions: Vec<Revision>,
}

impl Template {
    pub fn is_ready(&self) -> bool {
        self.status == Some(TemplateStatus::Ready)
    }

    /// Bytes of snapshot storage it is billed for: each distinct snapshot once (a revision that
    /// only changed the entrypoint reuses the one before it).
    pub fn snapshot_bytes(&self) -> u64 {
        let mut seen = std::collections::HashSet::new();
        self.revisions
            .iter()
            .filter(|r| r.snapshot_id.as_ref().is_some_and(|id| seen.insert(id.clone())))
            .filter_map(|r| r.size_bytes)
            .sum()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Revision {
    pub revision: u64,
    #[serde(default)]
    pub image_digest: Option<String>,
    #[serde(default)]
    pub created: Option<i64>,
    /// A snapshot's id, which is also its row in usage.
    #[serde(default)]
    pub snapshot_id: Option<String>,
    /// What its storage is billed on: only what changed against the image.
    #[serde(default)]
    pub size_bytes: Option<u64>,
    #[serde(default)]
    pub mode: Option<String>,
}

/// Changes to a workspace template; None leaves a field as it is.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct TemplatePatch {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub entrypoint: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_port: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// A schedule on an instance. On a sleeping instance a firing wakes it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cron {
    pub id: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub prompt: String,
    pub schedule: String,
    #[serde(default)]
    pub timezone: Option<String>,
    #[serde(default = "yes")]
    pub enabled: bool,
    #[serde(default)]
    pub last_run: Option<i64>,
    #[serde(default)]
    pub next_run: Option<i64>,
    #[serde(default)]
    pub created: Option<i64>,
}

/// A new schedule: a 5-field cron line, in `timezone` (IANA, UTC by default).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct NewCron {
    pub prompt: String,
    pub schedule: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timezone: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

/// A public key that opens every instance in the workspace over SSH.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SshKey {
    pub id: String,
    #[serde(default)]
    pub name: Option<String>,
    /// `SHA256:...`, as `ssh-keygen -lf` prints it.
    pub fingerprint: String,
    #[serde(default, rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub created: Option<i64>,
}

/// Spend by UTC day and by instance, in USD millionths. Compute lags up to 2 h.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Usage {
    #[serde(default)]
    pub from: String,
    #[serde(default)]
    pub to: String,
    #[serde(default)]
    pub total_micros: i64,
    #[serde(default)]
    pub days: Vec<UsageDay>,
    /// One row per instance, deleted ones included, and one per snapshot keyed by its
    /// `snapshot_id`.
    #[serde(default)]
    pub instances: Vec<UsageRow>,
}

impl Usage {
    /// The row of an instance, or of a snapshot by its `snapshot_id`.
    pub fn row(&self, id: &str) -> Option<&UsageRow> {
        self.instances.iter().find(|r| r.id == id)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UsageDay {
    /// `YYYY-MM-DD`, UTC.
    pub date: String,
    pub total_micros: i64,
    pub compute_micros: i64,
    pub cpu_micros: i64,
    pub memory_micros: i64,
    pub disk_micros: i64,
    pub awake_minutes: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UsageRow {
    pub id: String,
    pub total_micros: i64,
    pub compute_micros: i64,
    pub cpu_micros: i64,
    pub memory_micros: i64,
    pub disk_micros: i64,
    pub awake_minutes: i64,
}

/// `{"data": [...]}`, as every list answers.
#[derive(Deserialize)]
pub(crate) struct List<T> {
    pub data: Vec<T>,
}

#[cfg(test)]
mod tests {
    use super::*;

    const CREATED: &str = include_str!("../../tests/fixtures/agent37/create-vm.json");
    const SLEEPING: &str = include_str!("../../tests/fixtures/agent37/instance-sleeping.json");
    const SNAPSHOT: &str = include_str!("../../tests/fixtures/agent37/template-snapshot-ready.json");
    const USAGE: &str = include_str!("../../tests/fixtures/agent37/usage.json");
    const BILLING: &str = include_str!("../../tests/fixtures/agent37/billing.json");

    #[test]
    fn reads_instances_as_agent37_returns_them() {
        let i: Instance = serde_json::from_str(CREATED).unwrap();
        assert_eq!(i.id, "kyjn6miuo1");
        assert_eq!(i.status, Status::Running);
        assert_eq!(i.resources, Resources { cpu: 2, memory: 4, disk: 10 });
        assert_eq!(i.kind, "vm");
        assert!(i.belongs_to("a3dock") && !i.belongs_to("a3dock-dev"));
        assert_eq!(i.meta("machine_id"), Some("spike-a"));
        assert_eq!((i.slept_at, i.status_reason.clone()), (None, None));
        let s: Instance = serde_json::from_str(SLEEPING).unwrap();
        assert_eq!((s.status, s.slept_at, s.idle_timeout_seconds), (Status::Sleeping, Some(1798174687), Some(300)));
    }

    #[test]
    fn keeps_unknown_statuses_and_reads_reasons() {
        let v = serde_json::json!({"id":"a","status":"hibernating","status_reason":{"code":"memory_not_restored","operation":"wake","at":1}});
        let i: Instance = serde_json::from_value(v).unwrap();
        assert_eq!(i.status, Status::Other("hibernating".into()));
        assert!(i.memory_lost());
        assert!(i.auto_wake, "Agent37's default");
        assert_eq!(serde_json::to_value(&i.status).unwrap(), "hibernating");
        assert!(Status::Updating.is_transition() && !Status::Sleeping.is_transition());
    }

    #[test]
    fn reads_templates_usage_and_billing() {
        let t: Template = serde_json::from_str(SNAPSHOT).unwrap();
        assert!(t.is_ready());
        assert_eq!(t.revisions[0].snapshot_id.as_deref(), Some("2j3r46xcsp"));
        assert_eq!(t.snapshot_bytes(), 83513344);
        let u: Usage = serde_json::from_str(USAGE).unwrap();
        assert_eq!(u.total_micros, 26287);
        assert_eq!(u.row("kyjn6miuo1").unwrap().awake_minutes, 34);
        assert_eq!(u.row("2j3r46xcsp").unwrap().total_micros, 3, "snapshot storage is a row of its own");
        assert_eq!(u.days.last().unwrap().awake_minutes, 84);
        let b: Billing = serde_json::from_str(BILLING).unwrap();
        assert_eq!((b.balance_usd, b.instance_limit, b.auto_top_up), (4.973713, 8, None));
    }

    #[test]
    fn reads_acks_ports_keys_and_a_saving_snapshot() {
        let fixture = |name: &str| std::fs::read_to_string(format!("{}/tests/fixtures/agent37/{name}", env!("CARGO_MANIFEST_DIR"))).unwrap();
        let slept: Ack = serde_json::from_str(&fixture("sleep-ack.json")).unwrap();
        assert_eq!((slept.status, slept.resources), (Status::Sleeping, None));
        let resized: Ack = serde_json::from_str(&fixture("resize-disk.json")).unwrap();
        assert_eq!(resized.resources, Some(Resources { cpu: 2, memory: 4, disk: 12 }));
        let port: PublicPort = serde_json::from_str(&fixture("public-port-create.json")).unwrap();
        assert_eq!((port.port, port.label.as_deref(), port.prefix), (3775, Some("A3Dock keepalive"), None));
        let key: SshKey = serde_json::from_str(&fixture("ssh-key-register.json")).unwrap();
        assert_eq!((key.kind.as_str(), key.fingerprint.starts_with("SHA256:")), ("ssh-ed25519", true));
        let saving: Template = serde_json::from_str(&fixture("snapshot-create.json")).unwrap();
        assert_eq!((saving.status, saving.revision, saving.revisions.len()), (Some(TemplateStatus::Saving), Some(1), 0));
        let started: serde_json::Value = serde_json::from_str(&fixture("exec-background.json")).unwrap();
        assert_eq!(started["pid"], 640);
    }

    #[test]
    fn writes_only_what_is_set() {
        let mut new = NewInstance::vm("agent37-ubuntu", Resources { cpu: 2, memory: 4, disk: 10 });
        new.idle_timeout_seconds = Some(300);
        assert_eq!(
            serde_json::to_value(&new).unwrap(),
            serde_json::json!({"template":"agent37-ubuntu","type":"vm","resources":{"cpu":2,"memory":4,"disk":10},
                "region":"us","auto_sleep":false,"idle_timeout_seconds":300})
        );
        let patch = InstancePatch { auto_wake: Some(false), metadata: Some(serde_json::json!({"x": null})), ..Default::default() };
        assert_eq!(serde_json::to_value(&patch).unwrap(), serde_json::json!({"auto_wake":false,"metadata":{"x":null}}));
        assert_eq!(serde_json::to_value(Resize { disk: Some(12), ..Default::default() }).unwrap(), serde_json::json!({"disk":12}));
    }
}
