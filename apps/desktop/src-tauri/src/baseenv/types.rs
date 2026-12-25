//! What the base env manager keeps across launches, and what it shows the UI
//! (`src/types.ts`: `BaseEnvView`, `TemplateView`).

use crate::agent37::pricing;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// The user's saved template.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TemplateRecord {
    /// The Agent37 template name: what a new machine is created from.
    pub name: String,
    /// Also the template's row in `Usage`.
    pub snapshot_id: String,
    /// The disk of the VM it was saved from: a machine made from it needs at least this.
    pub disk_gb: u32,
    pub saved_at_ms: u64,
    /// What Agent37 bills storage on.
    pub size_bytes: u64,
}

/// The base env VM, from just before it is created until it is deleted.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct BaseEnvRecord {
    /// None until the create call answered.
    pub instance_id: Option<String>,
    /// The create's idempotency key, also in the VM's metadata: finds a VM whose create answer
    /// was lost.
    pub key: String,
    /// When the create was asked for.
    pub created_at_ms: u64,
    /// The template it was made from, when editing.
    pub from_template: Option<String>,
    /// The tools are installed.
    pub installed: bool,
    /// A save in progress: the new template's name, and the VM's disk.
    pub saving: Option<String>,
    pub saving_disk_gb: u32,
    /// Saved as the template: only the VM is left to delete.
    pub saved: bool,
    /// A sign-in job running there, to stop if the app quits mid-way.
    pub login_job: Option<LoginJob>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LoginJob {
    pub id: String,
    pub pid: u32,
}

/// Everything the manager persists.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Persisted {
    pub template: Option<TemplateRecord>,
    pub base_env: Option<BaseEnvRecord>,
    /// Templates that were replaced or half-made and still have to be deleted.
    pub stale_templates: Vec<String>,
}

/// Where the manager keeps `Persisted`. Calls are short and synchronous.
pub trait Persist: Send + Sync + 'static {
    /// The default when nothing was saved yet.
    fn load(&self) -> Result<Persisted>;
    fn save(&self, state: &Persisted) -> Result<()>;
}

/// `Persist` in a JSON file of its own.
pub struct JsonFile(pub PathBuf);

impl Persist for JsonFile {
    fn load(&self) -> Result<Persisted> {
        match std::fs::read(&self.0) {
            Ok(bytes) => serde_json::from_slice(&bytes).with_context(|| format!("reading {}", self.0.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Persisted::default()),
            Err(e) => Err(e).with_context(|| format!("reading {}", self.0.display())),
        }
    }

    fn save(&self, state: &Persisted) -> Result<()> {
        crate::store::write_private(&self.0, &serde_json::to_vec_pretty(state)?)
            .with_context(|| format!("writing {}", self.0.display()))
    }
}

/// A checklist step, as the UI names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StepId {
    Github,
    Ssh,
    Claude,
    Codex,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum EnvState {
    #[default]
    Creating,
    Ready,
    Saving,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct BaseEnvStep {
    pub id: StepId,
    pub label: &'static str,
    /// None while unknown (checking).
    pub done: Option<bool>,
    pub detail: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum LoginPhase {
    Starting,
    Browser,
    /// Signed in: no longer cancellable.
    Finishing,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct BaseEnvLogin {
    pub step: StepId,
    pub phase: LoginPhase,
    pub code: Option<String>,
    pub url: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BaseEnvView {
    /// "" while creating.
    pub id: String,
    pub state: EnvState,
    pub detail: String,
    pub from_template: bool,
    pub size: &'static str,
    pub steps: Vec<BaseEnvStep>,
    pub login: Option<BaseEnvLogin>,
    pub hourly: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TemplateView {
    pub saved_at: u64,
    pub size_gb: f64,
    pub monthly: f64,
    pub disk_gb: u32,
}

impl From<&TemplateRecord> for TemplateView {
    fn from(t: &TemplateRecord) -> Self {
        Self {
            saved_at: t.saved_at_ms,
            size_gb: t.size_bytes as f64 / 1e9,
            monthly: pricing::snapshot_monthly(t.size_bytes),
            disk_gb: t.disk_gb,
        }
    }
}

/// `tools.sh status`.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub(crate) struct Status {
    gh: Gh,
    ssh: SshStatus,
    claude: Agent,
    codex: Agent,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Gh {
    signed_in: bool,
    account: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct SshStatus {
    key: bool,
    public_key: Option<String>,
    on_git_hub: Option<bool>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Agent {
    signed_in: bool,
    account: Option<String>,
    method: Option<String>,
}

impl Status {
    /// The last JSON line `tools.sh status` printed.
    pub(crate) fn parse(stdout: &str) -> Result<Self> {
        let line = stdout.lines().rev().find(|l| l.trim_start().starts_with('{'));
        serde_json::from_str(line.context("the status check printed nothing")?).context("reading the status check")
    }

    pub(crate) fn github(&self) -> bool {
        self.gh.signed_in
    }
}

/// The checklist, `done: null` before the first status.
pub(crate) fn steps(status: Option<&Status>) -> Vec<BaseEnvStep> {
    let step = |id, label, state: Option<(bool, Option<String>)>| {
        let (done, detail) = match state {
            Some((done, detail)) => (Some(done), detail.filter(|_| done)),
            None => (None, None),
        };
        BaseEnvStep { id, label, done, detail }
    };
    vec![
        step(StepId::Github, "GitHub", status.map(|s| (s.gh.signed_in, s.gh.account.clone()))),
        step(
            StepId::Ssh,
            "SSH key for GitHub",
            status.map(|s| {
                // Never null once checked: the UI disables a step that is.
                let done = s.ssh.key && s.ssh.on_git_hub == Some(true);
                (done, s.ssh.public_key.as_deref().and_then(crate::ssh::fingerprint))
            }),
        ),
        step(
            StepId::Claude,
            "Claude Code",
            status.map(|s| (s.claude.signed_in, s.claude.account.clone().or_else(|| s.claude.method.clone()))),
        ),
        step(StepId::Codex, "Codex", status.map(|s| (s.codex.signed_in, s.codex.method.clone()))),
    ]
}
