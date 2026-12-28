//! Shared machine observations. Adapters translate their wire format at the boundary.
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
            Self::Provisioning
                | Self::Stopping
                | Self::Starting
                | Self::Restarting
                | Self::Updating
                | Self::Waking
                | Self::Deleting
        )
    }
}

pub(crate) use open_enum;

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
    /// Stable identifier within the connected account.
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
    /// The provider accepted a change and is still applying it.
    /// Poll until the instance reads `running`.
    pub still_updating: bool,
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
