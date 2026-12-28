//! An in-process fake of Agent37 for tests: the control plane, the exec plane and their errors,
//! on a loopback port. Instances change status as Agent37's do (create → running, sleep →
//! sleeping, start → running, resize → updating for one read, then running; exec wakes a
//! sleeper). Exec runs commands in a local `sh` with `$HOME` set to a temp folder of the fake's
//! own (`home()`), so jobs and uploads work end to end; `on_exec` scripts answers instead.
//! `fail` injects refusals. Only in test builds and with the `test-util` feature.

use super::{
    Billing, Client, Cron, Endpoints, ExecResult, Instance, PublicPort, Resources, Revision, SshKey, Status,
    StatusReason, Template, TemplateStatus, Usage,
};
use axum::extract::{Path, Query, Request, State};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path as FsPath, PathBuf};
use std::sync::{Arc, Mutex};

/// The key the fake takes; any other is refused as Agent37 does.
pub const FAKE_KEY: &str = "sk_test_fake_agent37";

/// A scripted answer to an exec.
#[derive(Clone, Debug)]
pub enum ExecReply {
    /// A sync exec's result.
    Done(ExecResult),
    /// A background exec's pid.
    Started(u32),
    /// A refusal with this status and JSON body.
    Refused(u16, Value),
    /// Runs this command in the local shell instead, as the call asked (sync or background):
    /// for commands naming paths that exist only on a VM.
    Run(String),
}

type ExecHandler = Arc<dyn Fn(&str, &str, bool) -> Option<ExecReply> + Send + Sync>;

struct Failure {
    method: Method,
    path_contains: String,
    status: u16,
    body: Value,
    times: u32,
    /// The call is carried out first, and only its answer lost on the way.
    after: bool,
    /// No answer at all: the connection stays open, silent.
    stall: bool,
}

struct Fake {
    instances: BTreeMap<String, Instance>,
    idempotency: HashMap<String, String>,
    exec_names: HashMap<String, Value>,
    templates: BTreeMap<String, Template>,
    /// Reads of a template that still show it `saving`.
    saving_reads: HashMap<String, u32>,
    ssh_keys: Vec<SshKey>,
    crons: HashMap<String, Vec<Cron>>,
    billing: Billing,
    usage: Usage,
    resize_moves: bool,
    /// Seconds Agent37's clock is ahead of this computer's: in `Date` and `slept_at`.
    skew: i64,
    calls: Vec<String>,
    failures: Vec<Failure>,
    exec_handlers: Vec<ExecHandler>,
    home: PathBuf,
}

type Shared = Arc<Mutex<Fake>>;

/// A running fake. Dropping it stops the server and deletes its home folder.
pub struct FakeAgent37 {
    endpoints: Endpoints,
    state: Shared,
    home: PathBuf,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for FakeAgent37 {
    fn drop(&mut self) {
        self.task.abort();
        let _ = std::fs::remove_dir_all(&self.home);
    }
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

fn random(len: usize, alphabet: &[u8]) -> String {
    use rand::RngExt;
    let mut rng = rand::rng();
    (0..len).map(|_| char::from(alphabet[rng.random_range(0..alphabet.len())])).collect()
}

fn new_id() -> String {
    random(10, b"abcdefghijklmnopqrstuvwxyz0123456789")
}

/// The control plane's envelope.
fn refuse(status: u16, code: &str, message: &str) -> Response {
    let status = StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    (status, Json(json!({"error": {"code": code, "message": message}}))).into_response()
}

/// The edge's and exec's envelope, before the instance.
fn refuse_flat(status: u16, code: &str, message: &str) -> Response {
    let status = StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    (status, Json(json!({"error": code, "message": message}))).into_response()
}

fn not_found(what: &str) -> Response {
    refuse(404, "not_found", &format!("{what} not found."))
}

fn ok(status: StatusCode, v: impl serde::Serialize) -> Response {
    (status, Json(serde_json::to_value(v).unwrap_or(Value::Null))).into_response()
}

impl FakeAgent37 {
    pub async fn start() -> Self {
        let home = std::env::temp_dir().join(format!("a3dock-fake-agent37-{}", random(10, b"abcdefghijklmnopqrstuvwxyz")));
        std::fs::create_dir_all(&home).expect("fake home");
        let state = Arc::new(Mutex::new(Fake {
            instances: BTreeMap::new(),
            idempotency: HashMap::new(),
            exec_names: HashMap::new(),
            templates: BTreeMap::new(),
            saving_reads: HashMap::new(),
            ssh_keys: Vec::new(),
            crons: HashMap::new(),
            billing: Billing {
                balance_usd: 5.0,
                tier: 0,
                memory_limit_gb: 32,
                instance_limit: 8,
                auto_top_up: None,
                past_due: false,
            },
            usage: Usage::default(),
            resize_moves: false,
            skew: 0,
            calls: Vec::new(),
            failures: Vec::new(),
            exec_handlers: Vec::new(),
            home: home.clone(),
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("fake listener");
        let addr = listener.local_addr().expect("fake address");
        let app = router(state.clone());
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let endpoints = Endpoints {
            api: format!("http://{addr}/v1"),
            exec: format!("http://{addr}/exec/v1"),
            edge: format!("http://{addr}/edge/{{id}}/{{port}}"),
        };
        Self { endpoints, state, home, task }
    }

    /// A client of this fake, with its key.
    pub fn client(&self) -> Client {
        Client::with_endpoints(FAKE_KEY, self.endpoints.clone()).expect("fake client")
    }

    pub fn endpoints(&self) -> &Endpoints {
        &self.endpoints
    }

    /// `$HOME` (and the working folder) of commands exec runs here.
    pub fn home(&self) -> &FsPath {
        &self.home
    }

    fn with<T>(&self, f: impl FnOnce(&mut Fake) -> T) -> T {
        f(&mut self.state.lock().unwrap())
    }

    /// Every call so far, as `POST /v1/instances/abc/sleep` (exec as `POST /exec/v1/...`).
    pub fn calls(&self) -> Vec<String> {
        self.with(|s| s.calls.clone())
    }

    pub fn instance(&self, id: &str) -> Option<Instance> {
        self.with(|s| s.instances.get(id).cloned())
    }

    pub fn instances(&self) -> Vec<Instance> {
        self.with(|s| s.instances.values().cloned().collect())
    }

    /// Adds a running instance, as if created earlier; returns it.
    pub fn add_instance(&self, template: &str, resources: Resources, metadata: Value) -> Instance {
        let instance = new_instance(template, resources, None, metadata.as_object().cloned(), false, 900);
        self.with(|s| s.instances.insert(instance.id.clone(), instance.clone()));
        instance
    }

    pub fn set_status(&self, id: &str, status: Status) {
        self.with(|s| {
            if let Some(i) = s.instances.get_mut(id) {
                i.slept_at = (status == Status::Sleeping).then(|| now() + s.skew);
                i.status = status;
            }
        });
    }

    pub fn set_status_reason(&self, id: &str, reason: Option<StatusReason>) {
        self.with(|s| s.instances.get_mut(id).map(|i| i.status_reason = reason));
    }

    pub fn set_billing(&self, billing: Billing) {
        self.with(|s| s.billing = billing);
    }

    pub fn set_usage(&self, usage: Usage) {
        self.with(|s| s.usage = usage);
    }

    /// Agent37's clock runs `secs` ahead of this computer's (behind if negative): its `Date`
    /// headers and sleep times say so.
    pub fn set_clock_skew(&self, secs: i64) {
        self.with(|s| s.skew = secs);
    }

    /// Resizes answer `202` with the instance still `updating`, as a move to another host does.
    pub fn set_resize_moves(&self, moves: bool) {
        self.with(|s| s.resize_moves = moves);
    }

    pub fn template(&self, name: &str) -> Option<Template> {
        self.with(|s| s.templates.get(name).cloned())
    }

    pub fn ssh_keys(&self) -> Vec<SshKey> {
        self.with(|s| s.ssh_keys.clone())
    }

    /// Answers the next `times` calls of `method` whose path contains `path_contains` with
    /// `status` and `body`, before anything else (auth included).
    pub fn fail(&self, method: Method, path_contains: &str, status: u16, body: Value, times: u32) {
        self.with(|s| {
            s.failures.push(Failure { method, path_contains: path_contains.to_owned(), status, body, times, after: false, stall: false });
        });
    }

    /// Never answers the next `times` calls of `method` whose path contains `path_contains`, as
    /// a control plane that takes connections and hangs.
    pub fn stall(&self, method: Method, path_contains: &str, times: u32) {
        self.with(|s| {
            let path_contains = path_contains.to_owned();
            s.failures.push(Failure { method, path_contains, status: 504, body: Value::Null, times, after: false, stall: true });
        });
    }

    /// Carries out the next `times` calls of `method` whose path contains `path_contains`, then
    /// loses their answers: the caller gets the edge's 504 instead, as when a gateway timed out.
    pub fn lose_answers(&self, method: Method, path_contains: &str, times: u32) {
        // As a gateway sends it: no error code of Agent37's own.
        let body = json!({"message": "fake: the answer was lost"});
        self.with(|s| {
            s.failures.push(Failure { method, path_contains: path_contains.to_owned(), status: 504, body, times, after: true, stall: false });
        });
    }

    /// `fail` once with the control plane's envelope and this code.
    pub fn fail_next(&self, method: Method, path_contains: &str, status: u16, code: &str) {
        self.fail(method, path_contains, status, json!({"error": {"code": code, "message": format!("fake {code}")}}), 1);
    }

    /// Answers execs with `f(instance, command, background)` where it returns one; the rest run
    /// in the local shell. Later handlers are asked first.
    pub fn on_exec(&self, f: impl Fn(&str, &str, bool) -> Option<ExecReply> + Send + Sync + 'static) {
        self.with(|s| s.exec_handlers.insert(0, Arc::new(f)));
    }
}

fn new_instance(
    template: &str,
    resources: Resources,
    name: Option<String>,
    metadata: Option<serde_json::Map<String, Value>>,
    auto_sleep: bool,
    idle: u64,
) -> Instance {
    Instance {
        id: new_id(),
        status: Status::Running,
        status_reason: None,
        slept_at: None,
        resources,
        created: now(),
        template: template.to_owned(),
        template_revision: None,
        kind: "vm".to_owned(),
        region: "us".to_owned(),
        public_ports: Vec::new(),
        name,
        metadata,
        auto_sleep,
        auto_wake: true,
        idle_timeout_seconds: Some(idle),
        past_due: false,
    }
}

fn router(state: Shared) -> Router {
    Router::new()
        .route("/v1/billing", get(billing))
        .route("/v1/usage", get(usage))
        .route("/v1/instances", get(list_instances).post(create_instance))
        .route("/v1/instances/{id}", get(get_instance).patch(patch_instance).delete(delete_instance))
        .route("/v1/instances/{id}/public-ports", get(list_ports).post(create_port))
        .route("/v1/instances/{id}/public-ports/{port}", delete(delete_port))
        .route("/v1/instances/{id}/crons", get(list_crons).post(create_cron))
        .route("/v1/instances/{id}/crons/{cron}", delete(delete_cron))
        .route("/v1/instances/{id}/{action}", post(lifecycle))
        .route("/v1/templates", get(list_templates))
        .route("/v1/templates/{name}", get(get_template).patch(patch_template).delete(delete_template))
        .route("/v1/ssh-keys", get(list_keys).post(add_key))
        .route("/v1/ssh-keys/{id}", delete(delete_key))
        .route("/exec/v1/instances/{id}/exec", post(exec))
        .layer(middleware::from_fn_with_state(state.clone(), gate))
        .with_state(state)
}

/// Logs the call, answers an injected failure, and checks the key as each plane does.
async fn gate(State(state): State<Shared>, req: Request, next: Next) -> Response {
    let path = req.uri().path().to_owned();
    let exec_plane = path.starts_with("/exec/");
    let mut lost = None;
    let mut stalled = false;
    {
        let mut s = state.lock().unwrap();
        s.calls.push(format!("{} {path}", req.method()));
        let method = req.method().clone();
        if let Some(f) = s.failures.iter_mut().find(|f| f.times > 0 && f.method == method && path.contains(&f.path_contains)) {
            f.times -= 1;
            let status = StatusCode::from_u16(f.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
            if f.stall {
                stalled = true;
            } else if !f.after {
                return (status, Json(f.body.clone())).into_response();
            }
            lost = Some((status, f.body.clone()));
        }
    }
    if stalled {
        return std::future::pending().await;
    }
    let skew = state.lock().unwrap().skew;
    let mut res = gate_lost_or_checked(lost, exec_plane, req, next).await;
    let date = (chrono::Utc::now() + chrono::TimeDelta::seconds(skew)).format("%a, %d %b %Y %H:%M:%S GMT").to_string();
    if let Ok(v) = axum::http::HeaderValue::from_str(&date) {
        res.headers_mut().insert(axum::http::header::DATE, v);
    }
    res
}

async fn gate_lost_or_checked(lost: Option<(StatusCode, Value)>, exec_plane: bool, req: Request, next: Next) -> Response {
    if let Some((status, body)) = lost {
        let _ = Box::pin(gate_checked(exec_plane, req, next)).await;
        return (status, Json(body)).into_response();
    }
    gate_checked(exec_plane, req, next).await
}

/// The key check of each plane, then the call.
async fn gate_checked(exec_plane: bool, req: Request, next: Next) -> Response {
    let headers = req.headers();
    if exec_plane {
        if headers.get("x-agent37-key").and_then(|v| v.to_str().ok()) != Some(FAKE_KEY) {
            return refuse_flat(401, "invalid_api_key", "Call it with an X-Agent37-Key: sk_live_... header.");
        }
    } else if headers.get("authorization").and_then(|v| v.to_str().ok()) != Some(&format!("Bearer {FAKE_KEY}")) {
        return refuse(401, "invalid_api_key", "Invalid API key.");
    }
    next.run(req).await
}

async fn billing(State(state): State<Shared>) -> Response {
    ok(StatusCode::OK, state.lock().unwrap().billing.clone())
}

async fn usage(State(state): State<Shared>, Query(q): Query<HashMap<String, String>>) -> Response {
    let mut usage = state.lock().unwrap().usage.clone();
    usage.from = q.get("from").cloned().unwrap_or_default();
    usage.to = q.get("to").cloned().unwrap_or_default();
    ok(StatusCode::OK, usage)
}

async fn list_instances(State(state): State<Shared>) -> Response {
    let s = state.lock().unwrap();
    let mut all: Vec<&Instance> = s.instances.values().collect();
    all.sort_by_key(|i| std::cmp::Reverse(i.created));
    ok(StatusCode::OK, json!({"data": all}))
}

async fn create_instance(State(state): State<Shared>, headers: HeaderMap, Json(body): Json<Value>) -> Response {
    let mut s = state.lock().unwrap();
    let key = headers.get("idempotency-key").and_then(|v| v.to_str().ok()).map(str::to_owned);
    if let Some(existing) = key.as_ref().and_then(|k| s.idempotency.get(k)).and_then(|id| s.instances.get(id)) {
        return ok(StatusCode::OK, existing);
    }
    let template = body["template"].as_str().unwrap_or("agent37-base").to_owned();
    let from_snapshot = s.templates.get(&template);
    if !template.starts_with("agent37-") && !from_snapshot.is_some_and(Template::is_ready) {
        return refuse(400, "invalid_request", &format!("Template {template} not found or not ready."));
    }
    // Read only the three expected quantities. Avoid cloning and deserializing
    // an arbitrary JSON subtree under the state lock.
    let quantity = |field: &str| u32::try_from(body["resources"][field].as_u64()?).ok().filter(|n| *n > 0);
    let (Some(cpu), Some(memory), Some(disk)) = (quantity("cpu"), quantity("memory"), quantity("disk")) else {
        return refuse(400, "invalid_request", "resources must have positive integer cpu, memory and disk.");
    };
    let resources = Resources { cpu, memory, disk };
    let daily = super::pricing::compute_hourly(resources.cpu, resources.memory) * 24.0;
    if s.billing.balance_usd < daily {
        return refuse(402, "insufficient_balance", "Not enough balance.");
    }
    let running: u32 = s.instances.values().filter(|i| i.status == Status::Running).map(|i| i.resources.memory).sum();
    if resources.memory > s.billing.memory_limit_gb.saturating_sub(running) {
        return refuse(409, "instance_limit_reached", "The workspace is at its memory limit.");
    }
    let mut instance = new_instance(
        &template,
        resources,
        body["name"].as_str().map(str::to_owned),
        body["metadata"].as_object().cloned(),
        body["auto_sleep"].as_bool().unwrap_or(false),
        body["idle_timeout_seconds"].as_u64().unwrap_or(900),
    );
    instance.auto_wake = body["auto_wake"].as_bool().unwrap_or(true);
    instance.template_revision = s.templates.get(&template).and_then(|t| t.revision);
    if let Some(k) = key {
        s.idempotency.insert(k, instance.id.clone());
    }
    s.instances.insert(instance.id.clone(), instance.clone());
    ok(StatusCode::CREATED, instance)
}

async fn get_instance(State(state): State<Shared>, Path(id): Path<String>) -> Response {
    let mut s = state.lock().unwrap();
    let moves = s.resize_moves;
    let Some(i) = s.instances.get_mut(&id) else { return not_found("Instance") };
    let shown = i.clone();
    // A resize reads `updating` once.
    if i.status == Status::Updating && !moves {
        i.status = Status::Running;
    }
    ok(StatusCode::OK, shown)
}

async fn patch_instance(State(state): State<Shared>, Path(id): Path<String>, Json(body): Json<Value>) -> Response {
    let mut s = state.lock().unwrap();
    let Some(i) = s.instances.get_mut(&id) else { return not_found("Instance") };
    if let Some(t) = body.get("idle_timeout_seconds").and_then(Value::as_u64) {
        if !(300..=259_200).contains(&t) {
            return refuse(400, "invalid_request", "idle_timeout_seconds must be an integer between 300 and 259200.");
        }
        i.idle_timeout_seconds = Some(t);
    }
    if let Some(v) = body.get("auto_sleep").and_then(Value::as_bool) {
        i.auto_sleep = v;
    }
    if let Some(v) = body.get("auto_wake").and_then(Value::as_bool) {
        i.auto_wake = v;
    }
    if let Some(v) = body.get("name").and_then(Value::as_str) {
        i.name = Some(v.to_owned());
    }
    match body.get("metadata") {
        Some(Value::Null) => i.metadata = None,
        Some(Value::Object(changes)) => {
            let meta = i.metadata.get_or_insert_with(Default::default);
            for (k, v) in changes {
                if v.is_null() {
                    meta.remove(k);
                } else {
                    meta.insert(k.clone(), v.clone());
                }
            }
        }
        _ => {}
    }
    ok(StatusCode::OK, i.clone())
}

async fn delete_instance(State(state): State<Shared>, Path(id): Path<String>) -> Response {
    let mut s = state.lock().unwrap();
    if s.instances.remove(&id).is_none() {
        return not_found("Instance");
    }
    s.crons.remove(&id);
    ok(StatusCode::OK, json!({"id": id, "deleted": true}))
}

async fn lifecycle(State(state): State<Shared>, Path((id, action)): Path<(String, String)>, body: Option<Json<Value>>) -> Response {
    let body = body.map(|Json(v)| v).unwrap_or(Value::Null);
    let mut s = state.lock().unwrap();
    let moves = s.resize_moves;
    let skew = s.skew;
    let Some(i) = s.instances.get_mut(&id) else { return not_found("Instance") };
    let ack = |i: &Instance| json!({"id": i.id, "status": i.status, "resources": i.resources});
    match action.as_str() {
        "sleep" => {
            if i.status != Status::Sleeping {
                i.status = Status::Sleeping;
                i.slept_at = Some(now() + skew);
            }
            ok(StatusCode::OK, json!({"id": i.id, "status": "sleeping"}))
        }
        "start" | "restart" => {
            i.status = Status::Running;
            i.slept_at = None;
            ok(StatusCode::OK, json!({"id": i.id, "status": "running"}))
        }
        "stop" => {
            i.status = Status::Stopped;
            ok(StatusCode::OK, json!({"id": i.id, "status": "stopped"}))
        }
        "resize" => {
            if i.status == Status::Sleeping {
                return refuse(400, "invalid_request", "The instance is sleeping. Wake it first.");
            }
            let disk = body["disk"].as_u64().map_or(i.resources.disk, |d| d as u32);
            if disk < i.resources.disk {
                return refuse(400, "invalid_request", "Disk cannot shrink. Keep it at least the current disk size.");
            }
            i.resources = Resources {
                cpu: body["cpu"].as_u64().map_or(i.resources.cpu, |c| c as u32),
                memory: body["memory"].as_u64().map_or(i.resources.memory, |m| m as u32),
                disk,
            };
            i.status = Status::Updating;
            if moves {
                ok(StatusCode::ACCEPTED, ack(i))
            } else {
                ok(StatusCode::OK, json!({"id": i.id, "status": "running", "resources": i.resources}))
            }
        }
        "snapshot" => {
            let Some(name) = body["name"].as_str().map(str::to_owned) else {
                return refuse(400, "invalid_request", "name is required.");
            };
            let template = snapshot(&mut s, &name, body["description"].as_str());
            ok(StatusCode::CREATED, template)
        }
        _ => not_found("Path"),
    }
}

/// Saves a new revision of `name`, `saving` for one read.
fn snapshot(s: &mut Fake, name: &str, description: Option<&str>) -> Template {
    let t = s.templates.entry(name.to_owned()).or_insert_with(|| Template {
        name: name.to_owned(),
        scope: "workspace".to_owned(),
        status: None,
        mode: Some("filesystem".to_owned()),
        revision: Some(0),
        description: None,
        default_port: None,
        entrypoint: None,
        created: Some(now()),
        updated: None,
        revisions: Vec::new(),
    });
    let revision = t.revision.unwrap_or(0) + 1;
    t.revision = Some(revision);
    t.status = Some(TemplateStatus::Saving);
    t.description = description.map(str::to_owned).or(t.description.take());
    t.entrypoint = None;
    t.default_port = None;
    t.updated = Some(now());
    t.revisions.insert(
        0,
        Revision {
            revision,
            image_digest: Some("sha256:fake".to_owned()),
            created: Some(now()),
            snapshot_id: Some(new_id()),
            size_bytes: Some(83_513_344),
            mode: Some("filesystem".to_owned()),
        },
    );
    let shown = Template { revisions: Vec::new(), ..t.clone() };
    s.saving_reads.insert(name.to_owned(), 1);
    shown
}

async fn list_templates(State(state): State<Shared>) -> Response {
    let s = state.lock().unwrap();
    let system = json!({"name": "agent37-ubuntu", "scope": "system", "agents": [], "revision": null, "default_port": null, "entrypoint": null});
    let mut data = vec![system];
    data.extend(s.templates.values().map(|t| serde_json::to_value(Template { revisions: Vec::new(), ..t.clone() }).unwrap_or_default()));
    ok(StatusCode::OK, json!({"data": data}))
}

async fn get_template(State(state): State<Shared>, Path(name): Path<String>) -> Response {
    let mut s = state.lock().unwrap();
    let saving = s.saving_reads.get(&name).copied().unwrap_or(0);
    let Some(t) = s.templates.get_mut(&name) else { return not_found("Template") };
    let shown = t.clone();
    if saving <= 1 {
        t.status = Some(TemplateStatus::Ready);
    }
    if saving > 0 {
        s.saving_reads.insert(name, saving - 1);
    }
    ok(StatusCode::OK, shown)
}

async fn patch_template(State(state): State<Shared>, Path(name): Path<String>, Json(body): Json<Value>) -> Response {
    let mut s = state.lock().unwrap();
    let Some(t) = s.templates.get_mut(&name) else { return not_found("Template") };
    if let Some(port) = body.get("default_port").and_then(Value::as_u64) {
        t.default_port = Some(port as u16);
    }
    if let Some(description) = body.get("description").and_then(Value::as_str) {
        t.description = Some(description.to_owned());
    }
    if let Some(entrypoint) = body.get("entrypoint") {
        t.entrypoint = serde_json::from_value(entrypoint.clone()).ok();
        // A new revision that reuses the last one's snapshot.
        let revision = t.revision.unwrap_or(0) + 1;
        let last = t.revisions.first().cloned();
        t.revision = Some(revision);
        if let Some(last) = last {
            t.revisions.insert(0, Revision { revision, created: Some(now()), ..last });
        }
    }
    t.updated = Some(now());
    let shown = Template { revisions: Vec::new(), ..t.clone() };
    ok(StatusCode::OK, shown)
}

async fn delete_template(State(state): State<Shared>, Path(name): Path<String>) -> Response {
    let mut s = state.lock().unwrap();
    if s.templates.remove(&name).is_none() {
        return not_found("Template");
    }
    ok(StatusCode::OK, json!({"name": name, "deleted": true}))
}

async fn list_ports(State(state): State<Shared>, Path(id): Path<String>) -> Response {
    let s = state.lock().unwrap();
    let Some(i) = s.instances.get(&id) else { return not_found("Instance") };
    ok(StatusCode::OK, json!({"data": i.public_ports}))
}

async fn create_port(State(state): State<Shared>, Path(id): Path<String>, Json(body): Json<Value>) -> Response {
    let mut s = state.lock().unwrap();
    let Some(i) = s.instances.get_mut(&id) else { return not_found("Instance") };
    let Some(port) = body["port"].as_u64().and_then(|p| u16::try_from(p).ok()) else {
        return refuse(400, "invalid_request", "port is required.");
    };
    if i.public_ports.iter().any(|p| p.port == port) {
        return refuse(409, "public_port_exists", "That port already has a public URL.");
    }
    let entry = PublicPort {
        port,
        url: format!("https://{}.agent37.app", random(20, b"abcdefghijklmnopqrstuvwxyz0123456789")),
        domain_urls: Vec::new(),
        prefix: None,
        label: body["label"].as_str().map(str::to_owned),
        created: Some(now()),
    };
    i.public_ports.push(entry.clone());
    ok(StatusCode::CREATED, entry)
}

async fn delete_port(State(state): State<Shared>, Path((id, port)): Path<(String, u16)>) -> Response {
    let mut s = state.lock().unwrap();
    let Some(i) = s.instances.get_mut(&id) else { return not_found("Instance") };
    let before = i.public_ports.len();
    i.public_ports.retain(|p| p.port != port);
    if i.public_ports.len() == before {
        return not_found("Public port");
    }
    ok(StatusCode::OK, json!({"port": port, "deleted": true}))
}

async fn list_crons(State(state): State<Shared>, Path(id): Path<String>) -> Response {
    let s = state.lock().unwrap();
    if !s.instances.contains_key(&id) {
        return not_found("Instance");
    }
    ok(StatusCode::OK, json!({"data": s.crons.get(&id).cloned().unwrap_or_default()}))
}

async fn create_cron(State(state): State<Shared>, Path(id): Path<String>, Json(body): Json<Value>) -> Response {
    let mut s = state.lock().unwrap();
    let Some(i) = s.instances.get(&id) else { return not_found("Instance") };
    if i.template == "agent37-ubuntu" {
        return refuse(400, "invalid_request", "agent37-ubuntu does not run an agent, so it has nothing to schedule a message to.");
    }
    let (Some(prompt), Some(schedule)) = (body["prompt"].as_str(), body["schedule"].as_str()) else {
        return refuse(400, "invalid_request", "prompt and schedule are required.");
    };
    let cron = Cron {
        id: random(12, b"0123456789abcdef"),
        name: body["name"].as_str().map(str::to_owned),
        prompt: prompt.to_owned(),
        schedule: schedule.to_owned(),
        timezone: Some(body["timezone"].as_str().unwrap_or("UTC").to_owned()),
        enabled: body["enabled"].as_bool().unwrap_or(true),
        last_run: None,
        next_run: None,
        created: Some(now()),
    };
    s.crons.entry(id).or_default().push(cron.clone());
    ok(StatusCode::CREATED, cron)
}

async fn delete_cron(State(state): State<Shared>, Path((id, cron)): Path<(String, String)>) -> Response {
    let mut s = state.lock().unwrap();
    let crons = s.crons.entry(id).or_default();
    let before = crons.len();
    crons.retain(|c| c.id != cron);
    if crons.len() == before {
        return not_found("Cron");
    }
    ok(StatusCode::OK, json!({"id": cron, "deleted": true}))
}

async fn list_keys(State(state): State<Shared>) -> Response {
    let s = state.lock().unwrap();
    let newest_first: Vec<&SshKey> = s.ssh_keys.iter().rev().collect();
    ok(StatusCode::OK, json!({"data": newest_first}))
}

async fn add_key(State(state): State<Shared>, Json(body): Json<Value>) -> Response {
    let line = body["public_key"].as_str().unwrap_or_default();
    let Some(fingerprint) = crate::ssh::fingerprint(line) else {
        return refuse(400, "invalid_request", "public_key is not an OpenSSH public key.");
    };
    let mut s = state.lock().unwrap();
    if s.ssh_keys.iter().any(|k| k.fingerprint == fingerprint) {
        return refuse(409, "ssh_key_exists", "This key is already registered.");
    }
    if s.ssh_keys.len() >= 20 {
        return refuse(400, "invalid_request", "A workspace holds at most 20 keys.");
    }
    let key = SshKey {
        id: random(24, b"0123456789abcdef"),
        name: body["name"].as_str().map(str::to_owned),
        fingerprint,
        kind: line.split_whitespace().next().unwrap_or_default().to_owned(),
        created: Some(now()),
    };
    s.ssh_keys.push(key.clone());
    ok(StatusCode::CREATED, key)
}

async fn delete_key(State(state): State<Shared>, Path(id): Path<String>) -> Response {
    let mut s = state.lock().unwrap();
    let before = s.ssh_keys.len();
    s.ssh_keys.retain(|k| k.id != id);
    if s.ssh_keys.len() == before {
        return not_found("SSH key");
    }
    ok(StatusCode::OK, json!({"id": id, "deleted": true}))
}

async fn exec(State(state): State<Shared>, Path(id): Path<String>, Json(body): Json<Value>) -> Response {
    let command = body["command"].as_str().unwrap_or_default().to_owned();
    let background = body["background"].as_bool().unwrap_or(false);
    let name = body["name"].as_str().map(|n| format!("{id}/{n}"));
    let (handlers, home) = {
        let mut s = state.lock().unwrap();
        let Some(i) = s.instances.get_mut(&id) else { return refuse_flat(404, "not_found", "No such instance.") };
        match i.status {
            Status::Running => {}
            // Exec wakes a sleeper.
            Status::Sleeping => {
                i.status = Status::Running;
                i.slept_at = None;
            }
            _ => return refuse_flat(502, "container_unavailable", "The instance is not running."),
        }
        if let Some(done) = name.as_ref().and_then(|n| s.exec_names.get(n)) {
            return ok(StatusCode::OK, done.clone());
        }
        (s.exec_handlers.clone(), s.home.clone())
    };
    let scripted = handlers.iter().find_map(|h| h(&id, &command, background));
    let answer = match scripted {
        Some(ExecReply::Refused(status, body)) => {
            return (StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR), Json(body)).into_response();
        }
        Some(ExecReply::Done(r)) => serde_json::to_value(r).unwrap_or_default(),
        Some(ExecReply::Started(pid)) => json!({"pid": pid}),
        Some(ExecReply::Run(instead)) if background => match run_background(&home, &instead) {
            Ok(pid) => json!({"pid": pid}),
            Err(e) => return refuse(500, "internal_error", &e.to_string()),
        },
        Some(ExecReply::Run(instead)) => run(&home, &instead).await,
        None if background => match run_background(&home, &command) {
            Ok(pid) => json!({"pid": pid}),
            Err(e) => return refuse(500, "internal_error", &e.to_string()),
        },
        None => run(&home, &command).await,
    };
    if let Some(name) = name {
        state.lock().unwrap().exec_names.insert(name, answer.clone());
    }
    ok(StatusCode::OK, answer)
}

fn shell(home: &FsPath, command: &str) -> tokio::process::Command {
    let mut cmd = tokio::process::Command::new("sh");
    cmd.arg("-c").arg(command).env("HOME", home).current_dir(home).stdin(std::process::Stdio::null());
    cmd
}

async fn run(home: &FsPath, command: &str) -> Value {
    match shell(home, command).output().await {
        Ok(out) => json!({
            "exit_code": out.status.code(),
            "stdout": String::from_utf8_lossy(&out.stdout),
            "stderr": String::from_utf8_lossy(&out.stderr),
            "truncated": false,
        }),
        Err(e) => json!({"exit_code": 127, "stdout": "", "stderr": e.to_string(), "truncated": false}),
    }
}

/// Starts `command` as its own process group, as Agent37's session leader, and reaps it.
fn run_background(home: &FsPath, command: &str) -> std::io::Result<u32> {
    let mut cmd = shell(home, command);
    cmd.stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    #[cfg(unix)]
    cmd.process_group(0);
    let mut child = cmd.spawn()?;
    let pid = child.id().unwrap_or_default();
    tokio::spawn(async move {
        let _ = child.wait().await;
    });
    Ok(pid)
}
