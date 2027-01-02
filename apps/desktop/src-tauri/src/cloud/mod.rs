//! Account-scoped control plane and authenticated transport. The registry creates one client
//! per account. Polling never opens a port, runs a command, or otherwise wakes a machine.
mod agent;
mod blaxel;
mod boat;
mod checkpoint;
mod daytona;
mod e2b;
pub(crate) mod error;
pub(crate) mod exec;
mod http;
mod instabox;
mod job;
mod modal;
pub mod oauth;
mod profile;
mod registry;
pub mod shape;
mod sprites;
mod ssh;
pub(crate) mod types;
pub(crate) mod upload;
mod vercel;

pub use error::plain;
pub use exec::{ExecResult, bash, shell_quote};
pub use job::Job;
pub use profile::{Profile, Profiles};
pub use registry::{ProviderCapabilities, ProviderId, ProviderInfo, ProviderRegistry, Sizing};
pub use types::{Ack, Instance, PublicPort, Resize, Resized, Resources, Status, StatusReason, UsageRow};

use crate::agent37;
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
/// The guest gateway's keyless-only listener, for providers that give each port its own URL.
/// Both listeners serve public requests the same way (machine/gateway.mjs).
pub const PUBLIC: u16 = 3779;

pub(crate) fn guest_sources() -> impl Iterator<Item = &'static str> {
    agent::GUEST.iter().chain(instabox::GUEST).map(|(_, source)| *source)
}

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
    /// Optional destination-local image for a portable recipe. Never copied between accounts.
    pub base: String,
    pub secrets: Vec<String>,
    pub gpu: String,
    /// Give the sandbox a public address at creation, where that cannot be changed later.
    pub public: bool,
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
            self.base.is_empty()
                || (self.template.starts_with("portable:")
                    && !self.base.starts_with("portable:")
                    && self.base.len() <= 256
                    && !self.base.chars().any(char::is_control)),
            "A base image must be local to the account running the portable template."
        );
        ensure!(
            self.gpu.is_empty() || (caps.gpu && ["T4", "L4", "A10G", "A100", "H100"].contains(&self.gpu.as_str())),
            "Unsupported GPU."
        );
        ensure!(self.secrets.is_empty() || caps.secret_proxy, "This provider has no secret proxy.");
        ensure!(!self.public || caps.public_at_creation, "This provider does not take a public address at creation.");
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
    /// Project display name. A setup machine only uses its reserved tag.
    pub name: Option<&'a str>,
    pub options: LaunchOptions,
    pub resources: Resources,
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

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Wallet {
    pub balance: f64,
    pub auto_top_up: Option<bool>,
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
    async fn restore_access(&self) -> Result<()> {
        Ok(())
    }
    async fn instances(&self) -> Result<Vec<Instance>>;
    /// Only a definitive missing resource may return None. Access errors are never deletion.
    async fn instance(&self, id: &str) -> Result<Option<Instance>>;
    async fn create(&self, request: &Launch<'_>) -> Result<Instance>;
    async fn delete_instance(&self, id: &str) -> Result<()>;
    async fn exec(&self, id: &str, command: &str) -> Result<ExecResult>;
    async fn route(&self, id: &str) -> Result<Edge>;
    // Every registered adapter must implement the lifecycle and a durable
    // launch source. A missing bridge is a compile error, never a hidden action.
    async fn start(&self, id: &str) -> Result<Ack>;
    async fn sleep(&self, id: &str) -> Result<()>;
    async fn snapshot(&self, id: &str, name: &str) -> Result<String>;
    /// Some providers meter storage separately from the launch reference.
    async fn save_image(&self, id: &str, name: &str) -> Result<(String, Option<String>)> {
        Ok((self.snapshot(id, name).await?, None))
    }
    /// Name-addressed forks may initially inherit the source's metadata.
    fn uses_tag_as_id(&self) -> bool {
        false
    }
    fn retain_snapshot_source(&self) -> bool {
        false
    }
    fn detach_only(&self, _id: &str) -> bool {
        false
    }
    /// Small provider-specific integrations installed next to the common
    /// guest services. Only the selected adapter's files reach the machine.
    fn guest_files(&self) -> &'static [(&'static str, &'static str)] {
        &[]
    }
    fn boot_hook(&self) -> bool {
        false
    }
    /// Some account plans and images pin their hardware configuration.
    /// Use the guest limits for those specific machines.
    fn uses_workload(&self, vm: &Instance) -> bool {
        self.info().sizing == Sizing::Workload || self.detach_only(&vm.id)
    }
    fn direct_edge(&self, _id: &str, _port: u16) -> Result<Option<Edge>> {
        Ok(None)
    }
    fn upload_chunk(&self) -> usize {
        24 * 1024
    }
    fn retry_sleep(&self) -> bool {
        true
    }
    fn standby_ready(&self) -> bool {
        false
    }
    fn hourly(&self, _size: &shape::Size) -> Option<f64> {
        None
    }
    fn monthly_per_gb(&self) -> Option<f64> {
        None
    }
    async fn wallet(&self) -> Result<Option<Wallet>> {
        Ok(None)
    }
    async fn keepalive_url(&self, _id: &str) -> Result<String> {
        Ok(String::new())
    }
    /// An HTTPS address that reaches `port` on the machine with no provider credential, for
    /// another device or an outside MCP client: made on the first call, the same one after where
    /// the provider keeps it (`capabilities.public_url`). None: the provider has no such address.
    /// What listens there must authenticate by itself.
    async fn public_url(&self, _id: &str, _port: u16) -> Result<Option<String>> {
        Ok(None)
    }
    /// Takes that address down. One that is already gone is no error.
    async fn close_public_url(&self, _id: &str, _port: u16) -> Result<()> {
        Ok(())
    }

    /// False where the address exists for as long as the machine does: only the guest refuses.
    fn closes_public_url(&self) -> bool {
        true
    }
    /// The guest port a public address points at: the keyless listener, unless the provider
    /// serves only the one port declared for the machine.
    fn ingress_port(&self) -> u16 {
        PUBLIC
    }
    /// The guest port the direct link opens. The ingress reaches all of T3 while it is on.
    fn direct_link_port(&self) -> u16 {
        self.ingress_port()
    }

    async fn exec_read(&self, id: &str, command: &str) -> Result<ExecResult> {
        self.exec(id, command).await
    }
    async fn exec_named(&self, id: &str, command: &str, _name: &str) -> Result<ExecResult> {
        // Non-idempotent providers get exactly one dispatch.
        self.exec(id, command).await
    }
    async fn exec_background(&self, id: &str, script: &str) -> Result<u32> {
        let cmd = format!("setsid bash -c {} </dev/null >/dev/null 2>&1 & echo $!", shell_quote(script));
        exec::ok(self.exec(id, &cmd).await?)?.trim().parse().map_err(|_| anyhow!("No job PID returned."))
    }
    async fn resize(&self, id: &str, to: &Resize) -> Result<Resized> {
        resize_workload(self, id, to).await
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

/// Wait for the provider to finish a stop before submitting a shape change or
/// starting another session. Missing, failed and deleting machines are terminal.
async fn wait_stopped(client: &dyn CloudProvider, id: &str) -> Result<()> {
    for _ in 0..120 {
        let vm = client.instance(id).await?.context("The machine was removed during resize.")?;
        ensure!(vm.id == id, "The provider returned a different machine.");
        match vm.status {
            Status::Stopped | Status::Sleeping => return Ok(()),
            Status::Failed | Status::Deleted | Status::Deleting => {
                bail!("The machine cannot be resized in this state.")
            }
            _ => tokio::time::sleep(Duration::from_secs(1)).await,
        }
    }
    bail!("Still waiting for the provider to confirm the machine stopped.")
}

fn compute_shape(to: &Resize) -> Result<(u32, u32)> {
    ensure!(to.disk.is_none(), "The host manages filesystem capacity.");
    let (cpu, memory) = (to.cpu.context("Missing CPU count.")?, to.memory.context("Missing memory size.")?);
    ensure!(matches!((cpu, memory), (2, 4) | (4, 8)), "Unknown work profile.");
    Ok((cpu, memory))
}

/// Providers with fixed hardware run T3 and its tools under a guest work
/// profile. This changes build concurrency, CPU affinity and Node's heap
/// budget, never the host allocation or invoice.
pub(crate) async fn resize_workload<C: CloudProvider + ?Sized>(client: &C, id: &str, to: &Resize) -> Result<Resized> {
    let (cpu, memory) = compute_shape(to)?;
    let command = format!("/root/.a3dock/boot.sh resize-workload {cpu} {memory}");
    exec::ok(client.exec(id, &command).await?)?;
    Ok(Resized { ack: ack(id, Status::Running), still_updating: false })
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
        if self.uses_tag_as_id() {
            let Some(suffix) = tag.strip_prefix(crate::branding::APP_TAG).and_then(|s| s.strip_prefix('-')) else {
                return false;
            };
            let nonce = suffix.strip_prefix("base-").unwrap_or(suffix);
            return vm.id == tag
                && nonce.len() == 16
                && nonce.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit());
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
        if self.boot_hook() || self.routes.read().unwrap().contains_key(id) {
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
        if let Some(edge) = self.direct_edge(id, port)? {
            return Ok(edge);
        }
        self.gateway(id, port, secret)
    }

    /// Return the observed machine. An allocation receipt may contain only
    /// the ID, before the provider reports the final plan and resources.
    pub async fn wait_ready(&self, created: &Instance) -> Result<Instance> {
        if self.boot_hook() || created.status == Status::Running {
            return Ok(created.clone());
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
                ensure!(vm.id == created.id, "The provider returned a different machine during startup.");
                match vm.status {
                    Status::Running => return Ok(vm),
                    // Standby can be the initial deployed state. The first explicit
                    // exec restores it, while a list or status poll must never do so.
                    Status::Sleeping if self.standby_ready() => return Ok(vm),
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
                    if !self.retry_sleep() && last_error.is_some() {
                        break;
                    }
                    running += 1;
                    if running >= 3 && retries < 2 && self.retry_sleep() {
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

    /// The HTTPS origin under which clients without a provider credential reach `port`.
    pub async fn public_origin(&self, id: &str, port: u16) -> Result<String> {
        let url = self
            .public_url(id, port)
            .await?
            .ok_or_else(|| anyhow!("{} gives machines no public address. Use T3 Connect instead.", self.info().name))?;
        self.reroute(id).await?;
        origin(&url)
    }

    pub async fn withdraw_public_url(&self, id: &str, port: u16) -> Result<()> {
        self.close_public_url(id, port).await?;
        self.reroute(id).await
    }

    /// Opening or closing a public address can change what the private route must send: no
    /// provider credential may travel to an address that no longer checks it.
    async fn reroute(&self, id: &str) -> Result<()> {
        if self.routes.read().unwrap().contains_key(id) {
            self.invalidate(id);
            self.prepare(id).await?;
        }
        Ok(())
    }

    pub async fn exec_ok(&self, id: &str, command: &str) -> Result<String> {
        exec::ok(self.exec(id, command).await?)
    }

    pub async fn exec_named_ok(&self, id: &str, command: &str, name: &str) -> Result<String> {
        exec::ok(self.exec_named(id, command, name).await?)
    }

    pub fn auth_header(&self) -> &'static str {
        if self.boot_hook() { "authorization" } else { "x-a3dock-authorization" }
    }

    /// The guest gateway also serves private terminals on direct-edge machines.
    pub fn gateway(&self, id: &str, port: u16, key: &str) -> Result<Edge> {
        let mut edge = match self.direct_edge(id, GATEWAY)? {
            Some(edge) => edge,
            None => self.routes.read().unwrap().get(id).cloned().context("The machine route is reconnecting.")?,
        };
        edge.portable = true;
        edge.header("x-a3dock-key", key)?.header("x-a3dock-port", &port.to_string())
    }
}

/// The address as an origin: `https://host`, nothing after it.
fn origin(url: &str) -> Result<String> {
    let parsed = url::Url::parse(url).context("the provider's public address is not a URL")?;
    ensure!(
        parsed.scheme() == "https"
            && parsed.host_str().is_some()
            && parsed.username().is_empty()
            && parsed.password().is_none(),
        "the provider's public address is not an https address"
    );
    Ok(parsed.origin().ascii_serialization())
}

#[cfg(test)]
mod origin_tests {
    #[test]
    fn the_public_address_is_an_https_origin() {
        assert_eq!(super::origin("https://abc.agent37.app").unwrap(), "https://abc.agent37.app");
        assert_eq!(super::origin("https://abc.agent37.app/").unwrap(), "https://abc.agent37.app");
        assert!(super::origin("http://abc.agent37.app").is_err());
        assert!(super::origin("https://user:pw@abc.agent37.app").is_err());
        assert!(super::origin("abc.agent37.app").is_err());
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
