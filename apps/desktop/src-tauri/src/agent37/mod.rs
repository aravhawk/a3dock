//! Agent37's REST API: the control plane (`api.agent37.com`, Bearer key), the exec plane
//! (`sandbox.agent37.app`, `X-Agent37-Key`) and instance URLs on the edge. The key lives only in
//! `Client`: it never goes into errors, logs or `Debug`. See docs/agent37-client.md.

mod edge;
mod error;
pub(crate) mod exec;
mod job;
pub mod pricing;
mod types;
mod upload;

#[cfg(any(test, feature = "test-util"))]
pub mod fake;

pub use edge::{instance_host, instance_id_from_host, KEY_HEADER};
pub use error::{is_code, is_network, is_not_found, plain, refusal, status, Agent37Error};
pub use exec::{bash, shell_quote, ExecResult};
pub use job::Job;
pub use types::*;

use anyhow::{Context, Result};
use reqwest::{Method, StatusCode};
use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;

/// Where the three planes live. Tests point them at `fake::FakeAgent37`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Endpoints {
    /// Control plane base, through `/v1`.
    pub api: String,
    /// Exec plane base, through `/v1`.
    pub exec: String,
    /// An instance port's URL, with `{id}` and `{port}` in it.
    pub edge: String,
}

impl Default for Endpoints {
    fn default() -> Self {
        Self {
            api: "https://api.agent37.com/v1".into(),
            exec: "https://sandbox.agent37.app/v1".into(),
            edge: "https://{id}-{port}.agent37.app".into(),
        }
    }
}

/// How long a call may take, first byte included. Calls that may wake a sleeping instance wait
/// out Agent37's own 3-minute wake limit.
const API_TIMEOUT: Duration = Duration::from_secs(30);
const WAKE_TIMEOUT: Duration = Duration::from_secs(240);
const CREATE_TIMEOUT: Duration = Duration::from_secs(300);
/// The first sleep after a boot writes the first memory checkpoint: 15 s seen.
const SLEEP_TIMEOUT: Duration = Duration::from_secs(120);
/// Agent37 kills a sync exec at 900 s; it may wake the instance first.
pub(crate) const EXEC_TIMEOUT: Duration = Duration::from_secs(900 + 240);
/// Tries per call, the first included.
const ATTEMPTS: u32 = 4;
/// A start or sleep, retries included, gives up after this: callers hold a machine's wake lock
/// meanwhile, so every request to it waits too.
const LIFECYCLE_DEADLINE: Duration = Duration::from_secs(if cfg!(test) { 2 } else { 5 * 60 });

/// Agent37's two API hosts, with the workspace key. Cheap to clone; one per key.
#[derive(Clone)]
pub struct Client {
    http: reqwest::Client,
    key: Arc<str>,
    endpoints: Arc<Endpoints>,
    /// Agent37's clock minus this computer's, in ms, from its last `Date` header; `i64::MIN`
    /// until one came.
    clock_offset_ms: Arc<std::sync::atomic::AtomicI64>,
}

impl std::fmt::Debug for Client {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Client").field("endpoints", &self.endpoints).finish_non_exhaustive()
    }
}

/// The result of checking a key at setup.
#[derive(Clone, Debug, PartialEq)]
pub enum KeyCheck {
    Valid(Billing),
    /// Agent37 refused it: why, in plain words.
    Rejected(String),
    /// No answer to go by: why, in plain words. The key may be fine.
    Unreachable(String),
}

/// One HTTP call: what is sent, and whether it may be sent again after a lost answer.
pub(crate) struct Call {
    method: Method,
    exec_plane: bool,
    path: String,
    body: Option<Value>,
    timeout: Duration,
    /// Safe to repeat when the answer was lost on the way (GET, DELETE, PATCH, lifecycle actions,
    /// exec with a `name`, create with an `Idempotency-Key`).
    idempotent: bool,
    idempotency_key: Option<String>,
    /// For all its tries together.
    deadline: Option<Duration>,
}

impl Call {
    pub(crate) fn new(method: Method, path: impl Into<String>) -> Self {
        let idempotent = method != Method::POST;
        Self {
            method,
            exec_plane: false,
            path: path.into(),
            body: None,
            timeout: API_TIMEOUT,
            idempotent,
            idempotency_key: None,
            deadline: None,
        }
    }

    pub(crate) fn exec(path: impl Into<String>, body: Value) -> Self {
        Self { exec_plane: true, body: Some(body), timeout: EXEC_TIMEOUT, ..Self::new(Method::POST, path) }
    }

    pub(crate) fn body(mut self, body: impl serde::Serialize) -> Self {
        self.body = Some(serde_json::to_value(body).unwrap_or(Value::Null));
        self
    }

    pub(crate) fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub(crate) fn idempotent(mut self) -> Self {
        self.idempotent = true;
        self
    }

    /// `GET /v1/instances/abc`: what errors name. Never a body.
    fn op(&self) -> String {
        format!("{} /v1{}", self.method, self.path)
    }
}

impl Client {
    /// A client for Agent37 itself.
    pub fn new(key: &str) -> Result<Self> {
        Self::with_endpoints(key, Endpoints::default())
    }

    pub fn with_endpoints(key: &str, endpoints: Endpoints) -> Result<Self> {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(15))
            // A long exec sends nothing until it ends: without keepalive a quiet connection is
            // reset after about 108 s.
            .tcp_keepalive(Duration::from_secs(15))
            // A redirect keeps custom headers, the key among them, even to another host: none
            // is followed. Agent37's APIs answer in place; an instance's own redirect is its own.
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(format!("{}/{}", crate::branding::NAME, env!("CARGO_PKG_VERSION")))
            .build()
            .context("setting up the Agent37 client")?;
        Ok(Self {
            http,
            key: key.trim().into(),
            endpoints: Arc::new(endpoints),
            clock_offset_ms: Arc::new(i64::MIN.into()),
        })
    }

    /// How far Agent37's clock runs ahead of this computer's (behind if negative), as its last
    /// answer's `Date` said; zero until one came. To the second: what `Date` carries.
    pub fn clock_offset(&self) -> chrono::TimeDelta {
        match self.clock_offset_ms.load(std::sync::atomic::Ordering::Relaxed) {
            i64::MIN => chrono::TimeDelta::zero(),
            ms => chrono::TimeDelta::milliseconds(ms),
        }
    }

    /// Now, by Agent37's clock.
    pub fn agent37_now(&self) -> chrono::DateTime<chrono::Utc> {
        chrono::Utc::now() + self.clock_offset()
    }

    fn note_date(&self, headers: &reqwest::header::HeaderMap) {
        let Some(date) = headers.get(reqwest::header::DATE).and_then(|v| v.to_str().ok()) else { return };
        let Ok(at) = chrono::DateTime::parse_from_rfc2822(date) else { return };
        // `Date` is truncated to the second: its middle is the better guess.
        let offset = at.timestamp_millis() + 500 - chrono::Utc::now().timestamp_millis();
        self.clock_offset_ms.store(offset, std::sync::atomic::Ordering::Relaxed);
    }

    /// The workspace key, for what must carry it elsewhere (the SSH tunnel). Never log it.
    pub fn key(&self) -> &str {
        &self.key
    }

    pub fn endpoints(&self) -> &Endpoints {
        &self.endpoints
    }

    /// Sends `call`, retrying what Agent37 refused as transient, and lost answers when the call
    /// may run twice. Fails with `Agent37Error` on any other status. Cancellation-safe.
    pub(crate) async fn send(&self, call: &Call) -> Result<(StatusCode, bytes::Bytes)> {
        match call.deadline {
            Some(limit) => tokio::time::timeout(limit, self.send_tries(call))
                .await
                .map_err(|_| anyhow::anyhow!("Agent37 didn't answer {} within {} s", call.op(), limit.as_secs()))?,
            None => self.send_tries(call).await,
        }
    }

    async fn send_tries(&self, call: &Call) -> Result<(StatusCode, bytes::Bytes)> {
        let mut attempt = 0;
        loop {
            attempt += 1;
            let (e, again, wait) = match self.send_once(call).await {
                Ok(answer) => return Ok(answer),
                Err(Failure::Refused(e, retry_after)) => {
                    let again = e.transient() || (call.idempotent && e.gateway_failure());
                    (anyhow::Error::from(e), again, retry_after)
                }
                // A request that never connected never ran.
                Err(Failure::Transport(e)) => {
                    let again = call.idempotent || e.is_connect();
                    (anyhow::Error::from(e), again, None)
                }
            };
            if !again || attempt >= ATTEMPTS {
                return Err(e);
            }
            let wait = wait.unwrap_or_else(|| backoff(attempt));
            tracing::debug!("{} failed, retrying in {wait:?}: {e:#}", call.op());
            tokio::time::sleep(wait).await;
        }
    }

    async fn send_once(&self, call: &Call) -> std::result::Result<(StatusCode, bytes::Bytes), Failure> {
        let base = if call.exec_plane { &self.endpoints.exec } else { &self.endpoints.api };
        let mut req = self.http.request(call.method.clone(), format!("{base}{}", call.path)).timeout(call.timeout);
        req = if call.exec_plane {
            req.header(KEY_HEADER, &*self.key)
        } else {
            req.bearer_auth(&*self.key)
        };
        if let Some(key) = &call.idempotency_key {
            req = req.header("Idempotency-Key", key);
        }
        if let Some(body) = &call.body {
            req = req.json(body);
        }
        let resp = req.send().await.map_err(Failure::Transport)?;
        self.note_date(resp.headers());
        let status = resp.status();
        let retry_after = resp
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok()?.parse::<u64>().ok())
            .map(|s| Duration::from_secs(s.min(30)));
        let body = resp.bytes().await.map_err(Failure::Transport)?;
        if status.is_success() {
            return Ok((status, body));
        }
        Err(Failure::Refused(Agent37Error::from_body(call.op(), status.as_u16(), &body), retry_after))
    }

    pub(crate) async fn json<T: DeserializeOwned>(&self, call: Call) -> Result<T> {
        let (_, body) = self.send(&call).await?;
        serde_json::from_slice(&body).with_context(|| format!("reading Agent37's answer to {}", call.op()))
    }

    /// `json`, None when Agent37 has no such thing.
    async fn found<T: DeserializeOwned>(&self, call: Call) -> Result<Option<T>> {
        match self.json(call).await {
            Ok(v) => Ok(Some(v)),
            Err(e) if is_not_found(&e) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Sends a delete; one already gone counts as done.
    async fn delete(&self, path: String) -> Result<()> {
        match self.send(&Call::new(Method::DELETE, path)).await {
            Ok(_) => Ok(()),
            Err(e) if is_not_found(&e) => Ok(()),
            Err(e) => Err(e),
        }
    }

    // Billing.

    pub async fn billing(&self) -> Result<Billing> {
        self.json(Call::new(Method::GET, "/billing")).await
    }

    /// Checks a key someone pasted in setup, by reading the wallet with it.
    pub async fn check_key(&self) -> KeyCheck {
        match self.billing().await {
            Ok(billing) => KeyCheck::Valid(billing),
            Err(e) if refusal(&e).is_some_and(|r| matches!(r.status, 401 | 403)) => KeyCheck::Rejected(plain(&e)),
            Err(e) => KeyCheck::Unreachable(plain(&e)),
        }
    }

    pub async fn usage(&self, from: chrono::NaiveDate, to: chrono::NaiveDate) -> Result<Usage> {
        let path = format!("/usage?from={}&to={}", from.format("%Y-%m-%d"), to.format("%Y-%m-%d"));
        self.json(Call::new(Method::GET, path)).await
    }

    // Instances.

    /// Creates an instance. The same `idempotency_key` with the same body within 24 h returns the
    /// instance it made, so a create retried after a lost answer never makes a second one.
    pub async fn create_instance(&self, new: &NewInstance, idempotency_key: &str) -> Result<Instance> {
        let mut call = Call::new(Method::POST, "/instances").body(new).timeout(CREATE_TIMEOUT).idempotent();
        call.idempotency_key = Some(idempotency_key.to_owned());
        self.json(call).await
    }

    /// None once Agent37 has no such instance (deleted).
    pub async fn instance(&self, id: &str) -> Result<Option<Instance>> {
        self.found(Call::new(Method::GET, format!("/instances/{}", seg(id)))).await
    }

    /// Every instance in the workspace, newest first. Agent37 returns them all in one page.
    pub async fn instances(&self) -> Result<Vec<Instance>> {
        let list: List<Instance> = self.json(Call::new(Method::GET, "/instances")).await?;
        Ok(list.data)
    }

    /// The instances tagged `metadata.app == app`; the workspace may hold others.
    pub async fn instances_of(&self, app: &str) -> Result<Vec<Instance>> {
        Ok(self.instances().await?.into_iter().filter(|i| i.belongs_to(app)).collect())
    }

    pub async fn patch_instance(&self, id: &str, patch: &InstancePatch) -> Result<Instance> {
        self.json(Call::new(Method::PATCH, format!("/instances/{}", seg(id))).body(patch)).await
    }

    async fn lifecycle(&self, id: &str, action: &str, timeout: Duration) -> Result<Ack> {
        let mut call = Call::new(Method::POST, format!("/instances/{}/{action}", seg(id))).timeout(timeout).idempotent();
        call.deadline = Some(LIFECYCLE_DEADLINE);
        self.json(call).await
    }

    /// Checkpoints memory and sleeps. Sleeping one already asleep answers the same.
    pub async fn sleep(&self, id: &str) -> Result<Ack> {
        self.lifecycle(id, "sleep", SLEEP_TIMEOUT).await
    }

    /// Wakes a sleeping instance (about 1 s) or boots a stopped one.
    pub async fn start(&self, id: &str) -> Result<Ack> {
        self.lifecycle(id, "start", WAKE_TIMEOUT).await
    }

    /// A cold boot: running programs stop, files stay.
    pub async fn restart(&self, id: &str) -> Result<Ack> {
        self.lifecycle(id, "restart", WAKE_TIMEOUT).await
    }

    /// Halts it until `start`; bills disk only.
    pub async fn stop(&self, id: &str) -> Result<Ack> {
        self.lifecycle(id, "stop", WAKE_TIMEOUT).await
    }

    /// A cold boot onto a new shape. The instance must be awake (`400` while sleeping).
    pub async fn resize(&self, id: &str, to: &Resize) -> Result<Resized> {
        let call = Call::new(Method::POST, format!("/instances/{}/resize", seg(id))).body(to).timeout(WAKE_TIMEOUT).idempotent();
        let (status, body) = self.send(&call).await?;
        let ack = serde_json::from_slice(&body).with_context(|| format!("reading Agent37's answer to {}", call.op()))?;
        Ok(Resized { ack, still_updating: status == StatusCode::ACCEPTED })
    }

    /// Deletes it with its disk. One already gone counts as deleted.
    pub async fn delete_instance(&self, id: &str) -> Result<()> {
        self.delete(format!("/instances/{}", seg(id))).await
    }

    // Templates.

    /// Saves the instance's files (`filesystem` mode) as template `name`, or as a new revision of
    /// it; reads `saving` until ready. A new revision resets `entrypoint` and `default_port`.
    pub async fn snapshot(&self, id: &str, name: &str, description: Option<&str>) -> Result<Template> {
        let body = json!({"name": name, "mode": "filesystem", "description": description});
        let call = Call::new(Method::POST, format!("/instances/{}/snapshot", seg(id))).body(body).timeout(SLEEP_TIMEOUT);
        self.json(call).await
    }

    /// With its revisions. None when there is no such template.
    pub async fn template(&self, name: &str) -> Result<Option<Template>> {
        self.found(Call::new(Method::GET, format!("/templates/{}", seg(name)))).await
    }

    /// The workspace's own templates, without revisions.
    pub async fn templates(&self) -> Result<Vec<Template>> {
        let list: List<Template> = self.json(Call::new(Method::GET, "/templates")).await?;
        Ok(list.data.into_iter().filter(|t| t.scope == "workspace").collect())
    }

    pub async fn patch_template(&self, name: &str, patch: &TemplatePatch) -> Result<Template> {
        self.json(Call::new(Method::PATCH, format!("/templates/{}", seg(name))).body(patch)).await
    }

    /// Deletes it and every revision; instances made from it keep running. Gone counts as done.
    pub async fn delete_template(&self, name: &str) -> Result<()> {
        self.delete(format!("/templates/{}", seg(name))).await
    }

    // Public ports.

    /// Gives `port` a permanent URL anyone can reach with no key.
    pub async fn create_public_port(&self, id: &str, port: u16, label: Option<&str>) -> Result<PublicPort> {
        let body = json!({"port": port, "label": label});
        self.json(Call::new(Method::POST, format!("/instances/{}/public-ports", seg(id))).body(body)).await
    }

    pub async fn public_ports(&self, id: &str) -> Result<Vec<PublicPort>> {
        let list: List<PublicPort> = self.json(Call::new(Method::GET, format!("/instances/{}/public-ports", seg(id)))).await?;
        Ok(list.data)
    }

    pub async fn delete_public_port(&self, id: &str, port: u16) -> Result<()> {
        self.delete(format!("/instances/{}/public-ports/{port}", seg(id))).await
    }

    // Crons.

    /// Refused (`400 invalid_request`) on `agent37-ubuntu` itself; instances made from a
    /// workspace snapshot take them.
    pub async fn create_cron(&self, id: &str, cron: &NewCron) -> Result<Cron> {
        self.json(Call::new(Method::POST, format!("/instances/{}/crons", seg(id))).body(cron)).await
    }

    pub async fn crons(&self, id: &str) -> Result<Vec<Cron>> {
        let list: List<Cron> = self.json(Call::new(Method::GET, format!("/instances/{}/crons", seg(id)))).await?;
        Ok(list.data)
    }

    pub async fn delete_cron(&self, id: &str, cron_id: &str) -> Result<()> {
        self.delete(format!("/instances/{}/crons/{}", seg(id), seg(cron_id))).await
    }

    // SSH keys.

    pub async fn ssh_keys(&self) -> Result<Vec<SshKey>> {
        let list: List<SshKey> = self.json(Call::new(Method::GET, "/ssh-keys")).await?;
        Ok(list.data)
    }

    /// Registers an OpenSSH public key line. One already registered fails `ssh_key_exists`.
    pub async fn add_ssh_key(&self, public_key: &str, name: &str) -> Result<SshKey> {
        let body = json!({"public_key": public_key.trim(), "name": name});
        self.json(Call::new(Method::POST, "/ssh-keys").body(body)).await
    }

    pub async fn ssh_key_by_fingerprint(&self, fingerprint: &str) -> Result<Option<SshKey>> {
        Ok(self.ssh_keys().await?.into_iter().find(|k| k.fingerprint == fingerprint))
    }

    pub async fn delete_ssh_key(&self, key_id: &str) -> Result<()> {
        self.delete(format!("/ssh-keys/{}", seg(key_id))).await
    }
}

enum Failure {
    Refused(Agent37Error, Option<Duration>),
    Transport(reqwest::Error),
}

/// 0.5 s, 1 s, 2 s, ... with a little jitter, at most 8 s.
fn backoff(attempt: u32) -> Duration {
    let base = 500u64.saturating_mul(1 << attempt.saturating_sub(1).min(4)).min(8000);
    Duration::from_millis(base + rand::random::<u64>() % (base / 4 + 1))
}

/// One path segment: ids and names are plain, but nothing reaches a URL unescaped.
fn seg(s: &str) -> std::borrow::Cow<'_, str> {
    urlencoding::encode(s)
}

#[cfg(test)]
mod tests;
