//! Account-scoped control plane and authenticated transport. The registry creates one client
//! per account. Polling never opens a port, runs a command, or otherwise wakes a machine.
mod agent;
mod blaxel;
mod boat;
mod daytona;
mod e2b;
mod http;
mod instabox;
mod modal;
pub mod oauth;
mod profile;
mod registry;
mod sprites;
mod ssh;
mod vercel;

pub use crate::agent37::{Ack, ExecResult, Instance, Resize, Resized, Resources, Status, UsageRow};
pub use profile::{Profile, Profiles};
pub use registry::{ProviderCapabilities, ProviderId, ProviderInfo, ProviderRegistry};

use crate::agent37::{self, shell_quote};
use anyhow::{Context, Result, anyhow, bail, ensure};
use async_trait::async_trait;
use chrono::NaiveDate;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{Arc, RwLock},
    time::Duration,
};

pub const GATEWAY: u16 = 3777;

pub fn resource_dir(dir: std::path::PathBuf) {
    let _ = modal::RESOURCES.set(dir);
}

/// A missing row in an account-wide bill means no charge. A 404 from a
/// machine-specific meter means the old charge is no longer queryable.
#[derive(Default)]
pub struct Usage {
    rows: HashMap<String, Option<UsageRow>>,
}

impl Usage {
    pub fn row(&self, id: &str) -> Option<&UsageRow> {
        self.rows.get(id)?.as_ref()
    }
    pub fn unavailable(&self, id: &str) -> bool {
        matches!(self.rows.get(id), Some(None))
    }
}

impl FromIterator<UsageRow> for Usage {
    fn from_iter<T: IntoIterator<Item = UsageRow>>(iter: T) -> Self {
        Self { rows: iter.into_iter().map(|row| (row.id.clone(), Some(row))).collect() }
    }
}

/// A template reference and the names of secret proxies, never secret values or agent logins.
#[derive(Clone, Default, Debug, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct LaunchOptions {
    pub template: String,
    pub secrets: Vec<String>,
    pub gpu: String,
}

impl LaunchOptions {
    pub fn validate(&self, id: ProviderId) -> Result<()> {
        let caps = id.capabilities();
        ensure!(
            self.template.is_empty() || id.info().template.is_some(),
            "This provider cannot launch from a custom template ID."
        );
        ensure!(self.template.len() <= 256 && !self.template.chars().any(char::is_control), "Invalid template.");
        ensure!(
            self.gpu.is_empty() || (caps.gpu && ["T4", "L4", "A10G", "A100", "H100"].contains(&self.gpu.as_str())),
            "Unsupported GPU."
        );
        ensure!(self.secrets.is_empty() || caps.secret_proxy, "This provider has no secret proxy.");
        for name in &self.secrets {
            ensure!(
                !name.is_empty() && name.len() <= 128 && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'),
                "Enter secret names only. Do not paste values."
            );
        }
        Ok(())
    }
}

pub struct Launch<'a> {
    pub app: &'a str,
    pub tag: &'a str,
    pub size: &'a str,
    pub options: &'a LaunchOptions,
    pub vm: &'a agent37::NewInstance,
}

impl Launch<'_> {
    fn labels(&self) -> Value {
        json!({"app":self.app,"machine":self.tag})
    }
    fn template<'a>(&'a self, default: &'a str) -> &'a str {
        if self.options.template.is_empty() { default } else { &self.options.template }
    }
}

pub fn machine(id: &str, status: Status, labels: &Value) -> Result<Instance> {
    http::segment(id)?;
    Ok(serde_json::from_value(json!({"id":id,"status":status,"metadata":labels.as_object()}))?)
}

fn ack(id: &str, status: Status) -> Ack {
    Ack { id: id.to_owned(), status, resources: None }
}

/// Access to a private port. No Debug or serialization: headers can contain short-lived tokens.
#[derive(Clone)]
pub struct Edge {
    pub url: String,
    pub headers: HeaderMap,
    pub portable: bool,
}

impl Edge {
    pub fn new(url: &str) -> Self {
        Self { url: url.trim_end_matches('/').into(), headers: HeaderMap::new(), portable: true }
    }

    pub fn header(mut self, name: &'static str, value: &str) -> Result<Self> {
        let mut value = HeaderValue::from_str(value).context("invalid provider header")?;
        value.set_sensitive(true);
        self.headers.insert(HeaderName::from_bytes(name.as_bytes())?, value);
        Ok(self)
    }

    pub fn auth_header(&self) -> &'static str {
        if self.portable { "x-a3dock-authorization" } else { "authorization" }
    }
}

#[async_trait]
pub trait CloudProvider: Send + Sync {
    fn id(&self) -> ProviderId;
    /// A compatible host may expose only part of its parent's API.
    fn info(&self) -> &'static ProviderInfo {
        self.id().info()
    }
    /// Validate the credential without creating anything, running a job or opening a port.
    async fn validate(&self) -> Result<()> {
        self.instances().await.map(drop)
    }
    async fn instances(&self) -> Result<Vec<Instance>>;
    /// Only a definitive missing resource may return None. Access errors are never deletion.
    async fn instance(&self, id: &str) -> Result<Option<Instance>>;
    async fn create(&self, request: &Launch<'_>) -> Result<Instance>;
    async fn delete_instance(&self, id: &str) -> Result<()>;
    async fn exec(&self, id: &str, command: &str) -> Result<ExecResult>;
    async fn route(&self, id: &str) -> Result<Edge>;
    async fn start(&self, _id: &str) -> Result<Ack> {
        bail!("{} cannot resume a stopped session.", self.id().info().name)
    }
    async fn sleep(&self, _id: &str) -> Result<()> {
        bail!("{} does not support sleep.", self.id().info().name)
    }
    /// Save an isolated setup machine as a reusable launch reference, only once
    /// the provider has confirmed the image. No project machine is passed here.
    async fn snapshot(&self, _id: &str, _name: &str) -> Result<String> {
        bail!("{} does not offer a sandbox image builder.", self.id().info().name)
    }
    async fn resize(&self, _id: &str, _to: &Resize) -> Result<Resized> {
        bail!("{} does not support resizing.", self.id().info().name)
    }
    async fn usage(&self, _from: NaiveDate, _to: NaiveDate, _ids: &[String]) -> Result<Usage> {
        bail!("{} does not expose machine costs.", self.id().info().name)
    }
    async fn set_limit(&self, _id: &str, _dollars: Option<f64>) -> Result<()> {
        bail!("{} has no provider-enforced spend limit.", self.id().info().name)
    }
    fn agent37(&self) -> Option<&agent37::Client> {
        None
    }
    fn clock_offset(&self) -> chrono::TimeDelta {
        chrono::TimeDelta::zero()
    }
}

/// Dynamic dispatch happens on control-plane calls. Proxy requests reuse authenticated routes.
#[derive(Clone)]
pub struct Provider {
    client: Arc<dyn CloudProvider>,
    routes: Arc<RwLock<HashMap<String, Edge>>>,
    obtaining: Arc<tokio::sync::Mutex<()>>,
}

impl std::ops::Deref for Provider {
    type Target = dyn CloudProvider;
    fn deref(&self) -> &Self::Target {
        &*self.client
    }
}

impl Provider {
    pub fn new(client: impl CloudProvider + 'static) -> Self {
        Self { client: Arc::new(client), routes: Default::default(), obtaining: Default::default() }
    }

    pub fn capabilities(&self) -> &'static ProviderCapabilities {
        &self.info().capabilities
    }

    pub async fn instances_of(&self, app: &str) -> Result<Vec<Instance>> {
        Ok(self.instances().await?.into_iter().filter(|i| i.belongs_to(app)).collect())
    }

    /// Some forks inherit labels from their parent and get new labels only after
    /// allocation. Only accept the exact random name we durably reserved.
    pub fn matches_launch(&self, vm: &Instance, app: &str, tag: &str) -> bool {
        if matches!(self.id(), ProviderId::Blaxel | ProviderId::Sprites | ProviderId::Vercel) {
            let Some(suffix) = tag.strip_prefix(crate::branding::APP_TAG).and_then(|s| s.strip_prefix('-')) else {
                return false;
            };
            let nonce = suffix.strip_prefix("base-").unwrap_or(suffix);
            return vm.id == tag && nonce.len() == 16 && nonce.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit());
        }
        vm.belongs_to(app) && vm.meta("machine") == Some(tag)
    }

    pub fn now(&self) -> chrono::DateTime<chrono::Utc> {
        chrono::Utc::now() + self.clock_offset()
    }

    pub fn invalidate(&self, id: &str) {
        self.routes.write().unwrap().remove(id);
    }

    pub async fn prepare(&self, id: &str) -> Result<()> {
        if self.agent37().is_some() || self.routes.read().unwrap().contains_key(id) {
            return Ok(());
        }
        let _guard = self.obtaining.lock().await;
        if !self.routes.read().unwrap().contains_key(id) {
            let edge = self.route(id).await.context("opening the private machine route")?;
            self.routes.write().unwrap().insert(id.to_owned(), edge);
        }
        Ok(())
    }

    pub fn edge(&self, id: &str, port: u16, secret: &str) -> Result<Edge> {
        if let Some(agent) = self.agent37() {
            return agent::edge(agent, id, port);
        }
        let edge = self.routes.read().unwrap().get(id).cloned().context("The machine route is reconnecting.")?;
        edge.header("x-a3dock-key", secret)?.header("x-a3dock-port", &port.to_string())
    }

    pub async fn wait_ready(&self, created: &Instance) -> Result<()> {
        if self.agent37().is_some() || created.status == Status::Running {
            return Ok(());
        }
        tokio::time::timeout(Duration::from_secs(300), async {
            let started = tokio::time::Instant::now();
            loop {
                // The creation receipt can precede visibility in the read API.
                let vm = match self.instance(&created.id).await? {
                    Some(vm) => vm,
                    None if started.elapsed() < Duration::from_secs(15) => {
                        tokio::time::sleep(Duration::from_secs(1)).await;
                        continue;
                    }
                    None => bail!("Machine disappeared during startup."),
                };
                match vm.status {
                    Status::Running => return Ok(()),
                    // Standby can be the initial deployed state. The first explicit
                    // exec restores it, while a list or status poll must never do so.
                    Status::Sleeping if self.id() == ProviderId::Blaxel => return Ok(()),
                    Status::Failed | Status::Deleted | Status::Deleting | Status::Stopped | Status::Sleeping => {
                        bail!("Machine entered {} during startup. Check the image and provider quota.", vm.status)
                    }
                    _ => tokio::time::sleep(Duration::from_secs(2)).await,
                }
            }
        })
        .await
        .context("The provider did not finish booting within five minutes.")?
    }

    /// Setup machines have no background reaper. Keep a failed cleanup in the
    /// catalog until a read independently confirms that the VM is gone.
    pub async fn delete_and_confirm(&self, id: &str, current: &Instance) -> Result<()> {
        ensure!(current.id == id, "The provider returned a different machine.");
        if current.status == Status::Deleted {
            return Ok(());
        }
        if current.status != Status::Deleting {
            self.delete_instance(id).await?;
        }
        for attempt in 0..16 {
            if attempt > 0 {
                tokio::time::sleep(Duration::from_millis(if cfg!(test) { 5 } else { 2000 })).await;
            }
            match self.instance(id).await? {
                None => return Ok(()),
                Some(vm) if vm.id == id && vm.status == Status::Deleted => return Ok(()),
                _ => {}
            }
        }
        bail!(
            "Deletion is unconfirmed. The setup machine may still be billing. Check the provider dashboard and retry cleanup."
        )
    }

    /// A transport success can hide an ignored suspend. Only an independent observation
    /// of a durable paused/stopped state counts. Never retry into a transition or force-stop.
    pub async fn verified_sleep(&self, id: &str) -> Result<Instance> {
        ensure!(self.capabilities().auto_sleep, "This provider cannot pause a machine.");
        let mut last_error = self.sleep(id).await.err();
        let mut retries = 0;
        let mut running = 0;
        for attempt in 0..16 {
            if attempt != 0 {
                tokio::time::sleep(Duration::from_millis(if cfg!(test) { 5 } else { 2000 })).await;
            }
            let vm = match self.instance(id).await {
                Ok(Some(vm)) if vm.id == id => vm,
                Ok(Some(_)) => bail!("The provider returned a different machine during sleep."),
                Ok(None) => bail!("Machine disappeared during sleep."),
                Err(e) => {
                    last_error = Some(e);
                    running = 0;
                    continue;
                }
            };
            match vm.status {
                Status::Sleeping | Status::Stopped => {
                    self.invalidate(id);
                    return Ok(vm);
                }
                Status::Running => {
                    if self.id() == ProviderId::Agent37 && last_error.is_some() {
                        break;
                    }
                    running += 1;
                    if running >= 3 && retries < 2 && self.id() != ProviderId::Agent37 {
                        retries += 1;
                        running = 0;
                        last_error = self.sleep(id).await.err();
                    }
                }
                Status::Deleted | Status::Deleting | Status::Failed => break,
                _ => running = 0,
            }
        }
        Err(last_error.unwrap_or_else(|| anyhow!("{} has not confirmed sleep.", self.id().info().name)))
    }

    pub async fn exec_ok(&self, id: &str, command: &str) -> Result<String> {
        agent37::exec::ok(self.exec(id, command).await?)
    }

    pub(crate) async fn exec_read(&self, id: &str, command: &str) -> Result<ExecResult> {
        match self.agent37() {
            Some(a) => a.exec_read(id, command).await,
            None => self.exec(id, command).await,
        }
    }

    pub(crate) async fn exec_named(&self, id: &str, command: &str, name: &str) -> Result<ExecResult> {
        match self.agent37() {
            Some(a) => a.exec_named(id, command, name).await,
            // No deduplication guarantee: issue the mutation exactly once.
            None => self.exec(id, command).await,
        }
    }

    pub async fn exec_named_ok(&self, id: &str, command: &str, name: &str) -> Result<String> {
        agent37::exec::ok(self.exec_named(id, command, name).await?)
    }

    pub async fn exec_background(&self, id: &str, script: &str) -> Result<u32> {
        if let Some(a) = self.agent37() {
            return a.exec_background(id, script).await;
        }
        let cmd = format!("setsid bash -c {} </dev/null >/dev/null 2>&1 & echo $!", shell_quote(script));
        self.exec_ok(id, &cmd).await?.trim().parse().map_err(|_| anyhow!("No job PID returned."))
    }
}

#[cfg(test)]
mod tests;

/// Local client headers must never compete with transport credentials or choose a guest port.
pub fn forward_header(name: &str) -> bool {
    !matches!(
        name,
        "x-agent37-key"
            | "x-daytona-preview-token"
            | "x-blaxel-authorization"
            | "x-blaxel-workspace"
            | "e2b-traffic-access-token"
            | "authorization"
            | "proxy-authorization"
    ) && !name.starts_with("x-a3dock-")
}
