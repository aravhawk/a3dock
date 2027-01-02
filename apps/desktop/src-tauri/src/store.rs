//! Persistent app state: machines, settings and this month's spend, one JSON file in the app data
//! dir. The base env and its template are the base env module's (`baseenv.json`).

use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Machine {
    /// Stable logical machine ID. An adapter can replace the underlying sandbox on wake.
    pub id: String,
    pub name: String,
    /// The size the user picked; the VM is moved onto it once idle (`resize.rs`).
    pub size: String,
    /// Older records can contain a placeholder "small" even for machines
    /// whose provider did not offer sizing. Never treat that as a resize.
    #[serde(default)]
    pub size_selected: bool,
    /// Bearer token the proxy uses upstream. Never leaves this computer except to that server.
    pub upstream_token: String,
    pub watchdog_secret: String,
    /// The watchdog's keepalive port's public URL: re-provisioning needs it.
    pub keepalive_url: String,
    /// Loopback port the proxy serves this machine on. Stable, T3 Code stores it.
    pub local_port: u16,
    /// T3 server version installed on the machine.
    pub t3_version: String,
    /// `provision::revision()` of the scripts the machine runs.
    pub provision_revision: String,
    pub environment_id: String,
    /// Bearer tokens the proxy issued to T3 Code when it paired.
    pub client_tokens: Vec<String>,
    /// Bearer tokens the machine's server issued to T3 servers that linked to it through the
    /// proxy. The proxy only recognizes them: a call bearing one may wake the machine.
    pub link_tokens: Vec<LinkToken>,
    pub created_at: i64,
    /// When T3 on the machine next starts work on its own (an automation, a held webhook run, an
    /// agent resuming after a usage limit), as its watchdog last said: ms since epoch.
    #[serde(default)]
    pub next_due_at: Option<i64>,
    /// T3 Connect is on there: other devices reach it with the user's T3 account.
    #[serde(default)]
    pub connect: bool,
    /// The machine's permanent public address for T3, while its direct link is on: other
    /// devices pair with it there. The provider's, made on demand (`CloudProvider::public_url`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_url: Option<String>,
    /// The machine's public MCP address, while outside MCP access is on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp_url: Option<String>,
    /// Made from the user's base env template.
    #[serde(default)]
    pub from_template: bool,
    /// `gh` is signed in there, as last read while it ran.
    #[serde(default)]
    pub github: Option<bool>,
    /// The disk the user asked for, in GB: the machine is moved onto it once idle (`resize.rs`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wanted_disk_gb: Option<u32>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct LinkToken {
    pub token: String,
    /// Unix seconds.
    pub expires_at: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    pub start_at_login: bool,
    pub idle_minutes: u32,
    pub sleep_on_limit: bool,
    pub monthly_limit: Option<f64>,
    pub machine_limits: HashMap<String, f64>,
    pub hourly_rate: Option<f64>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            start_at_login: true,
            idle_minutes: 3,
            sleep_on_limit: true,
            monthly_limit: None,
            machine_limits: HashMap::new(),
            hourly_rate: None,
        }
    }
}

/// One usage row's spend as last looked up: an instance's (a machine's, the base env's), or the
/// template snapshot's. Kept after the instance is gone (its machine deleted) so the totals still
/// count it until its month is over.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Spend {
    /// Id of the machine it belongs to; empty for the base env and the template.
    pub machine: String,
    /// When it was looked up, unix seconds.
    #[serde(default)]
    pub at: i64,
    /// Start of the UTC day of the lookup, in Unix seconds.
    pub day: i64,
    /// Dollars since `day`.
    pub today: f64,
    pub awake_secs_today: u64,
    /// Dollars since the start of `day`'s month.
    pub month: f64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct State {
    pub machines: Vec<Machine>,
    pub settings: Settings,
    /// By usage row id: instance ids, and the template's snapshot id.
    pub spend: HashMap<String, Spend>,
    /// Local ports of deleted machines, never given out again: T3 Code may still list one (it
    /// cannot be told to forget a backend), and would reach a new machine there as the old.
    pub retired_ports: Vec<u16>,
    /// Pending deletions until the provider confirms each resource is gone.
    pub doomed: Vec<Doomed>,
    /// `app::key_id` of the credential last seen to reach the instances above. None: saved
    /// before it was kept, by the key in use since.
    pub key_id: Option<String>,
}

/// An instance to delete: a deleted machine's, or one a create made before it failed or a quit cut
/// it short. Known by its id, or, when the create's answer never came, by the `machine` tag the
/// create gave it.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "camelCase", default)]
pub struct Doomed {
    pub instance: Option<String>,
    pub tag: Option<String>,
}

pub struct Store {
    path: PathBuf,
}

impl Store {
    pub fn new(dir: &Path) -> Self {
        Self {
            path: dir.join("state.json"),
        }
    }

    pub fn load(&self) -> Result<State> {
        match std::fs::read(&self.path) {
            Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(State::default()),
            Err(e) => Err(e.into()),
        }
    }

    /// The file holds bearer tokens.
    pub fn save(&self, state: &State) -> Result<()> {
        write_private(&self.path, &serde_json::to_vec_pretty(state)?)
    }
}

/// Atomic write of a file only its owner can read, never readable by others even briefly.
pub fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    std::fs::create_dir_all(path.parent().expect("path has a parent"))?;
    let tmp = path.with_extension("tmp");
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(&tmp)?.write_all(bytes)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

/// Removes everything in `dir` but `keep`, whatever an interrupted write left behind included.
pub fn sweep(dir: &Path, keep: &HashSet<PathBuf>) {
    let entries = std::fs::read_dir(dir).into_iter().flatten().flatten();
    for path in entries.map(|e| e.path()).filter(|p| !keep.contains(p)) {
        let _ = if path.is_dir() { std::fs::remove_dir_all(&path) } else { std::fs::remove_file(&path) };
    }
}
