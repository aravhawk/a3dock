//! A machine against the fake Agent37 (`agent37::fake`), with its T3 server and watchdog played
//! by one local server that the edge pattern points at.

use super::*;
use crate::agent37::fake::{ExecReply, FakeAgent37, FAKE_KEY};
use crate::agent37::{Client, Endpoints, ExecResult, Resources, KEY_HEADER};
use axum::extract::ws::{Message as WsMsg, WebSocketUpgrade};
use axum::extract::Request;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};

/// What the machine's T3 server and watchdog do, and saw.
pub(crate) struct Stand {
    /// `METHOD /path?query`, T3's and the watchdog's alike.
    pub requests: Vec<String>,
    /// Requests that came without the workspace key, which the edge would refuse.
    pub keyless: u32,
    /// The watchdog's status.
    pub status: Value,
    /// T3 doesn't answer: booted without its supervisor.
    pub t3_down: bool,
    /// The watchdog doesn't answer: dead, or crash-looping.
    pub watchdog_down: bool,
    /// The shell's sequence: captures check it against the manifest.
    pub sequence: u64,
    /// Upstream WebSockets open now, and ever.
    pub sockets: i32,
    pub sockets_opened: u32,
    /// Created when the sign-in callback arrives.
    pub called: Option<PathBuf>,
    /// T3 Connect's link state, and what its reachability check says.
    pub connect: Value,
    pub reach: Value,
}

pub(crate) type Stage = Arc<Mutex<Stand>>;

/// A watchdog status in `phase`.
pub(crate) fn status(phase: &str, busy: bool) -> Value {
    json!({
        "phase": phase, "busy": busy, "workingThreads": u32::from(busy), "workingSubagents": 0, "waitingThreads": 0,
        "cpuBusy": false, "agentsUnknown": false, "keepAwakeSecs": 0, "keepAwakeForever": false, "idleSecs": 0,
        "sleepAfterSecs": 180, "manifest": null, "wakeCron": {"state": "unsupported"}, "sshSessions": 0,
    })
}

/// The status with the disk `used` of `size` GB full.
pub(crate) fn with_disk(mut s: Value, used: u64, size: u64) -> Value {
    let gb = 1_000_000_000u64;
    s["disk"] = json!({"usedBytes": used * gb, "availBytes": (size - used) * gb, "sizeBytes": size * gb});
    s
}

pub(crate) async fn serve_stand() -> (String, Stage) {
    let stage = Arc::new(Mutex::new(Stand {
        requests: Vec::new(),
        keyless: 0,
        status: status("active", false),
        t3_down: false,
        watchdog_down: false,
        sequence: 7,
        sockets: 0,
        sockets_opened: 0,
        called: None,
        connect: json!({}),
        reach: json!({}),
    }));
    let (ws_stage, any_stage) = (stage.clone(), stage.clone());
    let app = axum::Router::new()
        .route("/ws", axum::routing::get(move |up: WebSocketUpgrade| socket(ws_stage.clone(), up)))
        .fallback(move |req: Request| answer(any_stage.clone(), req));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });
    (url, stage)
}

/// T3's RPC socket: every request succeeds with `{"providers": []}`.
async fn socket(stage: Stage, up: WebSocketUpgrade) -> Response {
    {
        let mut s = stage.lock().unwrap();
        s.sockets += 1;
        s.sockets_opened += 1;
    }
    up.on_upgrade(move |mut ws| async move {
        while let Some(Ok(msg)) = ws.recv().await {
            if let WsMsg::Text(text) = msg
                && let Ok(v) = serde_json::from_str::<Value>(text.as_str())
                && v["_tag"] == "Request"
            {
                let exit = json!({"_tag": "Exit", "requestId": v["id"], "exit": {"_tag": "Success", "value": {"providers": []}}});
                let _ = ws.send(WsMsg::text(exit.to_string())).await;
            }
        }
        stage.lock().unwrap().sockets -= 1;
    })
}

async fn answer(stage: Stage, req: Request) -> Response {
    let mut s = stage.lock().unwrap();
    let line = format!("{} {}", req.method(), req.uri());
    if req.headers().get(KEY_HEADER).and_then(|v| v.to_str().ok()) != Some(FAKE_KEY) {
        s.keyless += 1;
    }
    s.requests.push(line);
    let json = |v: Value| axum::Json(v).into_response();
    const WATCHDOG: [&str; 6] = ["/status", "/activity", "/keep-awake", "/drain", "/sleep-ack", "/sleep-check"];
    if s.watchdog_down && WATCHDOG.contains(&req.uri().path()) {
        return StatusCode::BAD_GATEWAY.into_response();
    }
    match req.uri().path() {
        "/.well-known/t3/environment" | "/api/auth/session" if s.t3_down => StatusCode::BAD_GATEWAY.into_response(),
        "/.well-known/t3/environment" => json(json!({ "environmentId": "env" })),
        "/api/auth/session" => json(json!({})),
        "/api/orchestration/shell" => json(json!({ "snapshotSequence": s.sequence, "threads": [], "projects": [] })),
        "/api/connect/link-state" => json(s.connect.clone()),
        "/api/connect/reachability" => json(s.reach.clone()),
        "/callback" => {
            if let Some(path) = &s.called {
                let _ = std::fs::write(path, "");
            }
            "signed in".into_response()
        }
        "/activity" | "/keep-awake" => {
            s.status["phase"] = "active".into();
            s.status["manifest"] = Value::Null;
            json(s.status.clone())
        }
        "/sleep-check" if s.status["phase"] != "drained" => {
            (StatusCode::CONFLICT, axum::Json(json!({ "error": "not drained" }))).into_response()
        }
        _ => json(s.status.clone()),
    }
}

/// Remote commands the machine ran, in order.
pub(crate) type Ran = Arc<Mutex<Vec<String>>>;

pub(crate) struct Harness {
    pub fake: FakeAgent37,
    pub machine: Arc<MachineRuntime>,
    pub stage: Stage,
    pub ran: Ran,
    pub dir: PathBuf,
    pub events: mpsc::UnboundedReceiver<Event>,
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Harness {
    pub fn requested(&self, request: &str) -> bool {
        self.stage.lock().unwrap().requests.iter().any(|r| r == request)
    }
    pub fn count(&self, request: &str) -> usize {
        self.stage.lock().unwrap().requests.iter().filter(|r| r.as_str() == request).count()
    }
    pub fn called(&self, call: &str) -> bool {
        let path = format!("/v1/instances/{}/{call}", self.machine.id());
        self.fake.calls().iter().any(|c| c.ends_with(&path))
    }
    pub fn ran(&self, part: &str) -> bool {
        self.ran.lock().unwrap().iter().any(|c| c.contains(part))
    }
    pub fn set_status(&self, s: Value) {
        self.stage.lock().unwrap().status = s;
    }
    pub fn notifications(&mut self) -> Vec<String> {
        let mut titles = Vec::new();
        while let Ok(ev) = self.events.try_recv() {
            if let Event::Notify { title, .. } = ev {
                titles.push(title);
            }
        }
        titles
    }
}

/// Answers what only exists on a VM: provisioning, the tools, staging. The rest runs in the fake's
/// local shell (jobs, uploads to its home).
pub(crate) fn script_vm(fake: &FakeAgent37, stage: &Stage, ran: &Ran) {
    let (stage, ran) = (stage.clone(), ran.clone());
    fake.on_exec(move |_, cmd, _| {
        ran.lock().unwrap().push(cmd.to_owned());
        let done = |stdout: &str| Some(ExecReply::Done(ExecResult { exit_code: Some(0), stdout: stdout.into(), ..Default::default() }));
        if cmd.starts_with("bash /tmp/a3dock-provision-") {
            // provision.sh starts the supervisor, which starts T3.
            stage.lock().unwrap().t3_down = false;
            return done("{\"environmentId\":\"env\",\"upstreamToken\":\"up\"}\n");
        }
        // The machine's own tools.sh; the base env's runs its stub under the fake's home.
        if cmd.contains("a3dock-provision-") || cmd.contains("/root/.a3dock/tools.sh stage-t3") || cmd.contains("/root/.a3dock/tools.sh install") {
            return done("");
        }
        if cmd == "/root/.a3dock/tools.sh status" {
            return done("{\"gh\":{\"installed\":true,\"signedIn\":true,\"account\":\"me\"}}\n");
        }
        None
    });
}

pub(crate) fn client(fake: &FakeAgent37, edge: &str) -> Client {
    let endpoints = Endpoints { api: fake.endpoints().api.clone(), exec: fake.endpoints().exec.clone(), edge: edge.to_owned() };
    Client::with_endpoints(FAKE_KEY, endpoints).unwrap()
}

pub(crate) fn temp_dir(test: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("a3dock-{test}-{}-{}", std::process::id(), random_token_lower()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("machine")).unwrap();
    dir
}

fn random_token_lower() -> String {
    use rand::RngExt;
    (0..8).map(|_| char::from(b"abcdefghijklmnopqrstuvwxyz"[rand::rng().random_range(0..26)])).collect()
}

/// A `t3` CLI that says it is `version`.
pub(crate) fn desktop(dir: &Path, version: &str) -> T3Desktop {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join("t3");
    std::fs::write(&path, format!("#!/bin/sh\necho 't3 v{version}'\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    T3Desktop::at(path)
}

/// A machine on T3 `on` and scripts `revision`, in `state` on Agent37, with T3 Code on `desktop`.
pub(crate) async fn harness(test: &str, state: Status, on: &str, revision: &str, desktop_version: &str) -> Harness {
    let dir = temp_dir(test);
    let fake = FakeAgent37::start().await;
    let instance = fake.add_instance("agent37-ubuntu", Resources { cpu: 2, memory: 4, disk: 10 }, json!({"app": "a3dock-test"}));
    fake.set_status(&instance.id, state);
    let (url, stage) = serve_stand().await;
    let ran = Ran::default();
    script_vm(&fake, &stage, &ran);
    let a37 = client(&fake, &url);
    let (events_tx, events) = mpsc::unbounded_channel();
    let shared = Arc::new(Shared {
        ssh: Some(Ssh::new(a37.clone(), &dir).unwrap()),
        cloud: a37.into(),
        spend: Default::default(),
        app_tag: "a3dock-test".into(),
        t3: desktop(&dir, desktop_version),
        settings: RwLock::new(Settings::default()),
        events: events_tx,
        http: Shared::edge_http().unwrap(),
        costs_stale: Notify::new(),
        power_poll: Notify::new(),
        key_vouched: true.into(),
    });
    let record = Machine {
        id: instance.id.clone(),
        name: "dev".into(),
        size: "small".into(),
        upstream_token: "up".into(),
        watchdog_secret: "secret".into(),
        keepalive_url: "https://keepalive.agent37.app".into(),
        local_port: 0,
        t3_version: on.into(),
        provision_revision: revision.into(),
        environment_id: "env".into(),
        client_tokens: vec!["client".into()],
        link_tokens: Vec::new(),
        created_at: 0,
        next_due_at: None,
        connect: false,
        public_url: None,
        mcp_url: None,
        from_template: false,
        size_selected: true,
        github: None,
        wanted_disk_gb: None,
    };
    let machine = Arc::new(MachineRuntime::new(shared, record, dir.join("machine")));
    machine.observe(fake.instance(&instance.id).as_ref());
    Harness { fake, machine, stage, ran, dir, events }
}

async fn until(what: &str, secs: u64, done: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(secs);
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[test]
fn tunnel_traffic_counts_only_while_someone_is_around() {
    let minutes = |m: u64| Some(Duration::from_secs(m * 60));
    assert!(!attended(None));
    assert!(attended(minutes(119)));
    assert!(!attended(minutes(121)));
}

#[test]
fn tells_a_computer_sleep_from_a_slow_turn() {
    let t = SystemTime::now();
    assert_eq!(resumed(t, t + Duration::from_secs(6)), None);
    assert_eq!(resumed(t, t + Duration::from_secs(30)), None);
    assert_eq!(resumed(t, t + Duration::from_secs(600)), Some(Duration::from_secs(600)));
    assert_eq!(resumed(t + Duration::from_secs(5), t), None, "a clock set back");
}

/// After this computer slept, a machine Agent37 put to sleep meanwhile is seen asleep before
/// anything goes through the edge, which would wake it.
#[tokio::test]
async fn after_this_computer_slept_the_power_is_read_before_the_edge() {
    let h = harness("resume", Status::Running, "1.0", &provision::revision(), "1.0").await;
    h.fake.set_status(&h.machine.id(), Status::Sleeping);
    assert_eq!(h.machine.power(), Power::Running, "stale");
    h.machine.after_resume(Duration::from_secs(3600)).await;
    assert_eq!(h.machine.power(), Power::Stopped);
    assert!(h.stage.lock().unwrap().requests.is_empty(), "nothing went through the edge");
}

#[test]
fn reads_agent37_statuses_as_power() {
    assert_eq!(Power::of(&Status::Running), Power::Running);
    assert_eq!(Power::of(&Status::Sleeping), Power::Stopped);
    assert_eq!(Power::of(&Status::Stopped), Power::Stopped);
    assert_eq!(Power::of(&Status::Updating), Power::Starting);
    assert_eq!(Power::of(&Status::Restarting), Power::Starting);
    assert_eq!(Power::of(&Status::Failed), Power::Failed);
    assert_eq!(Power::of(&Status::Deleting), Power::Missing);
    assert_eq!(Power::of(&Status::Other("hibernating".into())), Power::Unknown);
}

/// A sleeping machine wakes with Agent37's start, then tells its watchdog it was woken, so a
/// drained one doesn't go back to sleep. Everything through the edge carries the key.
#[tokio::test]
async fn wakes_with_start() {
    let h = harness("wake-start", Status::Sleeping, "1.0", &provision::revision(), "1.0").await;
    assert_eq!(h.machine.power(), Power::Stopped);
    h.machine.ensure_awake("a test").await.unwrap();
    assert_eq!(h.machine.power(), Power::Running);
    assert!(h.called("start"));
    assert!(h.requested("POST /activity"));
    assert_eq!(h.stage.lock().unwrap().keyless, 0);
    assert!(!h.ran("a3dock-provision"), "nothing to provision");
}

/// New scripts alone don't hold a wake up: the run loop applies them live. Nor does the
/// watchdog's slow fresh check run when there is nothing to upgrade.
#[tokio::test]
async fn wake_leaves_new_scripts_to_the_run_loop() {
    let h = harness("wake-scripts", Status::Sleeping, "1.0", "older", "1.0").await;
    h.machine.ensure_awake("a test").await.unwrap();
    assert!(!h.ran("a3dock-provision"));
    assert!(!h.requested("GET /status?fresh"));
    assert_eq!(h.machine.record().provision_revision, "older");
}

/// A new T3 version is installed before the machine counts as running, scripts with it.
#[tokio::test]
async fn wake_moves_to_the_desktop_version() {
    let h = harness("wake-version", Status::Sleeping, "1.0", "older", "2.0").await;
    h.machine.ensure_awake("a test").await.unwrap();
    assert!(h.requested("GET /status?fresh"));
    assert!(h.ran("bash /tmp/a3dock-provision-"));
    let record = h.machine.record();
    assert_eq!((record.t3_version.as_str(), record.provision_revision), ("2.0", provision::revision()));
}

/// Restarting T3 would kill what works or waits there: the new version waits for a later wake.
#[tokio::test]
async fn wake_defers_the_upgrade_while_busy() {
    let h = harness("wake-busy", Status::Sleeping, "1.0", "older", "2.0").await;
    h.set_status(status("active", true));
    h.machine.ensure_awake("a test").await.unwrap();
    assert!(!h.ran("a3dock-provision"));
    assert_eq!(h.machine.record().t3_version, "1.0");
}

/// The desktop app's version downloads onto a running machine on another one, beside it.
#[tokio::test]
async fn stages_the_desktop_version_beside_the_running_one() {
    let h = harness("stage", Status::Running, "1.0", "older", "2.0").await;
    h.machine.stage_upgrade().await.unwrap();
    assert!(h.ran("/root/.a3dock/tools.sh stage-t3 2.0"));
    // Nothing to download once the machine runs T3 Code's version.
    let h = harness("stage-same", Status::Running, "2.0", "older", "2.0").await;
    h.machine.stage_upgrade().await.unwrap();
    assert!(!h.ran("stage-t3"));
}

/// A wake that booted fresh (`memory_not_restored`) without T3 coming up, as after Agent37
/// reset the VM's root, provisions again, which starts it.
#[tokio::test]
async fn a_cold_wake_without_t3_provisions_again() {
    let h = harness("cold", Status::Sleeping, "1.0", &provision::revision(), "1.0").await;
    let reason = crate::agent37::StatusReason { code: "memory_not_restored".into(), ..Default::default() };
    h.fake.set_status_reason(&h.machine.id(), Some(reason));
    h.stage.lock().unwrap().t3_down = true;
    h.machine.ensure_awake("a test").await.unwrap();
    assert!(h.ran("bash /tmp/a3dock-provision-"));
    assert_eq!(h.machine.power(), Power::Running);
}

/// Drained: captured, checked with the watchdog, put to sleep with Agent37's sleep, and then
/// left alone: no more polls of the watchdog, whose bytes would keep the VM up.
#[tokio::test]
async fn a_drained_machine_sleeps_and_polling_stops() {
    let h = harness("drained", Status::Running, "1.0", &provision::revision(), "1.0").await;
    let mut drained = status("drained", false);
    drained["manifest"] = json!({"sequence": 7, "threads": {}});
    h.set_status(drained);
    let run = tokio::spawn(h.machine.clone().run());
    until("asleep", 10, || h.machine.power() == Power::Stopped).await;
    assert!(h.requested("POST /sleep-check"));
    assert!(h.called("sleep"));
    assert!(h.machine.fresh_capture().is_some(), "the capture holds: drained at its sequence");
    let polls = h.count("GET /status");
    tokio::time::sleep(WATCHDOG_POLL + Duration::from_secs(1)).await;
    assert_eq!(h.count("GET /status"), polls, "not polled while asleep");
    assert!(!h.requested("POST /activity"), "nothing woke it");
    run.abort();
}

/// Agent37's own sleep of a drained VM, its sleep call failing, came 411 s after the capture
/// once: the capture still holds then; 9 minutes on, another drain could have come between.
#[tokio::test]
async fn the_capture_holds_through_agent37s_own_sleep() {
    let h = harness("capture-window", Status::Running, "1.0", &provision::revision(), "1.0").await;
    let mut drained = status("drained", false);
    drained["manifest"] = json!({"sequence": 7, "threads": {}});
    h.set_status(drained);
    let run = tokio::spawn(h.machine.clone().run());
    until("asleep", 10, || h.machine.power() == Power::Stopped).await;
    run.abort();
    let confirmed_ago = |secs: i64| {
        let slept = h.machine.slept_at().unwrap().timestamp_millis();
        h.machine.cache.lock().unwrap().capture.as_mut().unwrap().at = slept - secs * 1000;
        h.machine.fresh_capture().is_some()
    };
    assert!(confirmed_ago(411));
    assert!(!confirmed_ago(9 * 60));
}

/// This computer's clock runs 2 minutes fast: the capture (dated here) and the sleep (dated by
/// Agent37) are compared on one clock, so the capture still holds.
#[tokio::test]
async fn a_fast_laptop_clock_keeps_the_capture() {
    let h = harness("clock-skew", Status::Running, "1.0", &provision::revision(), "1.0").await;
    h.fake.set_clock_skew(-120);
    let mut drained = status("drained", false);
    drained["manifest"] = json!({"sequence": 7, "threads": {}});
    h.set_status(drained);
    let run = tokio::spawn(h.machine.clone().run());
    until("asleep", 10, || h.machine.power() == Power::Stopped).await;
    let offset = h.machine.shared.cloud.clock_offset().num_seconds();
    assert!((-122..=-118).contains(&offset), "{offset}");
    assert!(h.machine.fresh_capture().is_some(), "the capture holds");
    run.abort();
}

/// The watchdog calls the sleep off on its last check (someone used it): no sleep, and polling
/// goes on.
#[tokio::test]
async fn a_sleep_the_watchdog_calls_off_does_not_happen() {
    let h = harness("called-off", Status::Running, "1.0", &provision::revision(), "1.0").await;
    h.set_status(status("drained", false));
    h.machine.on_watchdog_status(serde_json::from_value(status("drained", false)).unwrap()).await;
    assert!(h.machine.is_quiet());
    h.set_status(status("active", false));
    assert!(!h.machine.sleep_drained().await.unwrap());
    assert!(!h.called("sleep"));
    assert!(!h.machine.is_quiet(), "polled again");
    assert_eq!(h.machine.power(), Power::Running);
}

/// T3 Code's socket through the proxy: its upstream closes as the machine goes to sleep (its
/// pings would keep the VM up), and once asleep a request wakes the machine with Agent37's
/// start before anything goes upstream again.
#[tokio::test]
async fn upstream_sockets_close_as_the_machine_sleeps() {
    let mut h = harness("sockets", Status::Running, "1.0", &provision::revision(), "1.0").await;
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    h.machine.update_record(|r| r.local_port = port);
    h.machine.prime().await.unwrap();
    let proxy = tokio::spawn(crate::proxy::serve(h.machine.clone()));
    let open = || async {
        let mut req = tokio_tungstenite::tungstenite::client::IntoClientRequest::into_client_request(format!("ws://localhost:{port}/ws")).unwrap();
        req.headers_mut().insert("authorization", "Bearer client".parse().unwrap());
        for _ in 0..50 {
            if let Ok((ws, _)) = tokio_tungstenite::connect_async(req.clone()).await {
                return ws;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("the proxy didn't take the socket");
    };
    let _client = open().await;
    until("the upstream socket", 5, || h.stage.lock().unwrap().sockets == 1).await;

    h.set_status(status("drained", false));
    assert!(h.machine.sleep_drained().await.unwrap());
    assert_eq!(h.machine.power(), Power::Stopped);
    until("the upstream closed", 5, || h.stage.lock().unwrap().sockets == 0).await;

    // A request on a new socket wakes it: start, then a new upstream.
    let mut client = open().await;
    let request = json!({"_tag": "Request", "id": "1", "tag": "server.getConfig", "payload": {}, "headers": []});
    futures_util::SinkExt::send(&mut client, tokio_tungstenite::tungstenite::Message::text(request.to_string())).await.unwrap();
    until("woken by start", 10, || h.called("start")).await;
    until("a new upstream", 10, || h.stage.lock().unwrap().sockets_opened == 2).await;
    assert_eq!(h.stage.lock().unwrap().keyless, 0);
    let _ = h.notifications();
    proxy.abort();
}

/// T3 Code's socket to the machine's proxy on `port`.
async fn open_client(port: u16) -> tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>> {
    let mut req = tokio_tungstenite::tungstenite::client::IntoClientRequest::into_client_request(format!("ws://localhost:{port}/ws")).unwrap();
    req.headers_mut().insert("authorization", "Bearer client".parse().unwrap());
    for _ in 0..50 {
        if let Ok((ws, _)) = tokio_tungstenite::connect_async(req.clone()).await {
            return ws;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("the proxy didn't take the socket");
}

/// The next text frame from the proxy, as JSON.
async fn next_frame(
    ws: &mut tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>,
) -> Value {
    loop {
        let msg = tokio::time::timeout(Duration::from_secs(5), futures_util::StreamExt::next(ws)).await.expect("a frame");
        match msg.expect("the socket is open").expect("a frame") {
            tokio_tungstenite::tungstenite::Message::Text(t) => return serde_json::from_str(t.as_str()).unwrap(),
            tokio_tungstenite::tungstenite::Message::Close(c) => panic!("the proxy closed the socket: {c:?}"),
            _ => {}
        }
    }
}

/// Agent37's sleep call fails on a drained machine: it is left to Agent37's own sleep. Nothing
/// goes through the edge until the next try, minutes later (any byte restarts Agent37's idle
/// timer), and T3 Code's socket stays parked on the drain instead of reconnecting upstream. A
/// request that needs the machine calls the sleep off and goes live again.
#[tokio::test]
async fn a_failing_sleep_call_leaves_the_edge_alone() {
    let mut h = harness("sleep-fails", Status::Running, "1.0", &provision::revision(), "1.0").await;
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    h.machine.update_record(|r| r.local_port = port);
    h.machine.prime().await.unwrap();
    let proxy = tokio::spawn(crate::proxy::serve(h.machine.clone()));
    let mut client = open_client(port).await;
    until("the upstream socket", 5, || h.stage.lock().unwrap().sockets == 1).await;

    let refused = json!({"error": {"code": "invalid_request", "message": "fake sleep failure"}});
    h.fake.fail(reqwest::Method::POST, "/sleep", 400, refused, 100);
    let mut drained = status("drained", false);
    drained["manifest"] = json!({"sequence": 7, "threads": {}});
    h.set_status(drained);
    let run = tokio::spawn(h.machine.clone().run());
    until("the sleep call", 10, || h.called("sleep")).await;
    until("up again", 10, || h.machine.power() == Power::Running && !*h.machine.sleeping.lock().unwrap()).await;
    until("the upstream closed", 5, || h.stage.lock().unwrap().sockets == 0).await;
    let seen = h.stage.lock().unwrap().requests.len();
    tokio::time::sleep(WATCHDOG_POLL + Duration::from_secs(2)).await;
    let after: Vec<String> = h.stage.lock().unwrap().requests[seen..].to_vec();
    assert!(after.is_empty(), "nothing through the edge after the failed sleep: {after:?}");
    assert_eq!(h.count("POST /sleep-check"), 1);
    assert_eq!(h.stage.lock().unwrap().sockets_opened, 1, "no new upstream");
    assert!(h.machine.is_quiet());

    // Still open, answered by the proxy.
    let text = |v: Value| tokio_tungstenite::tungstenite::Message::text(v.to_string());
    futures_util::SinkExt::send(&mut client, text(json!({"_tag": "Ping"}))).await.unwrap();
    assert_eq!(next_frame(&mut client).await["_tag"], "Pong");

    // Someone needs it: the sleep is called off and the socket goes live again.
    let request = json!({"_tag": "Request", "id": "1", "tag": "server.getConfig", "payload": {}, "headers": []});
    futures_util::SinkExt::send(&mut client, text(request)).await.unwrap();
    until("the sleep called off", 10, || h.requested("POST /activity")).await;
    until("a new upstream", 10, || h.stage.lock().unwrap().sockets_opened == 2).await;
    assert!(!h.machine.is_quiet());
    assert_eq!(h.machine.power(), Power::Running);
    assert!(!h.called("start"), "it never slept");
    let _ = h.notifications();
    run.abort();
    proxy.abort();
}

/// Agent37 resizes only an awake VM: an asleep machine is woken first, then resized, and runs
/// on its new shape once T3 answers.
#[tokio::test]
async fn resizing_wakes_a_sleeping_machine_first() {
    let h = harness("resize-asleep", Status::Sleeping, "1.0", &provision::revision(), "1.0").await;
    h.machine.resize("large").await.unwrap();
    let calls = h.fake.calls();
    let at = |call: &str| calls.iter().position(|c| c.ends_with(call)).unwrap_or_else(|| panic!("no {call}"));
    let id = h.machine.id();
    assert!(at(&format!("{id}/start")) < at(&format!("{id}/resize")));
    let resources = h.fake.instance(&id).unwrap().resources;
    assert_eq!((resources.cpu, resources.memory, resources.disk), (4, 8, 20), "with a large machine's disk");
    assert_eq!(h.machine.record().size, "large");
    assert_eq!(h.machine.power(), Power::Running);
    assert!(h.machine.resizing().is_none());
}

#[tokio::test]
async fn old_placeholder_sizes_do_not_trigger_a_resize_after_upgrade() {
    let h = harness("resize-upgrade", Status::Running, "1.0", &provision::revision(), "1.0").await;
    h.machine.update_record(|m| {
        m.size_selected = false;
        m.size = "large".into();
    });
    h.machine.maintain(&serde_json::from_value(status("active", false)).unwrap()).await;
    assert!(!h.called("resize"));
    h.machine.resize("large").await.unwrap();
    assert!(h.machine.record().size_selected);
    assert_eq!(h.fake.instance(&h.machine.id()).unwrap().resources.cpu, 4);
}

/// A working machine, or one where an agent waits on the user, is resized once it next goes
/// idle, never mid-turn.
#[tokio::test]
async fn a_resize_waits_for_an_idle_machine() {
    let h = harness("resize-busy", Status::Running, "1.0", &provision::revision(), "1.0").await;
    h.set_status(status("active", true));
    h.machine.resize("large").await.unwrap();
    assert!(!h.called("resize"));
    assert_eq!(h.machine.record().size, "large");
    let mut waiting = status("active", false);
    waiting["waitingThreads"] = 1.into();
    h.machine.maintain(&serde_json::from_value(waiting).unwrap()).await;
    assert!(!h.called("resize"), "an approval waits there");
    h.machine.maintain(&serde_json::from_value(status("active", false)).unwrap()).await;
    assert!(!h.called("resize"), "the fresh status under the wake lock still reports work");
    h.set_status(status("active", false));
    h.machine.maintain(&serde_json::from_value(status("active", false)).unwrap()).await;
    assert!(h.called("resize"));
    assert_eq!(h.fake.instance(&h.machine.id()).unwrap().resources.cpu, 4);
}

/// The user adds disk space: a working machine is moved onto it once idle, even with someone
/// around, and never past its size's maximum or below its disk now.
#[tokio::test]
async fn added_disk_space_waits_for_an_idle_machine() {
    let h = harness("resize-disk", Status::Running, "1.0", &provision::revision(), "1.0").await;
    let id = h.machine.id();
    let shrink = h.machine.resize_disk(10).await.unwrap_err().to_string();
    assert_eq!(shrink, "Choose more than the current 10 GB. Disks can't shrink.");
    let past = h.machine.resize_disk(31).await.unwrap_err().to_string();
    assert_eq!(past, "A small machine's disk goes up to 30 GB.");
    assert!(h.machine.record().wanted_disk_gb.is_none());

    h.set_status(status("active", true));
    h.machine.resize_disk(22).await.unwrap();
    assert!(!h.called("resize"), "not mid-turn");
    assert_eq!(h.machine.record().wanted_disk_gb, Some(22));
    h.machine.disk.lock().unwrap().usage = serde_json::from_value::<WatchdogStatus>(with_disk(status("active", true), 3, 10)).unwrap().disk;
    let view = h.machine.disk_view().unwrap();
    assert_eq!((view.size_gb, view.max_gb, view.resizable, view.wanted_gb), (10, 30, true, Some(22)));

    // Idle, though someone was just around: it grows anyway, as the user asked.
    h.set_status(status("active", false));
    h.machine.maintain(&serde_json::from_value(status("active", false)).unwrap()).await;
    assert_eq!(h.fake.instance(&id).unwrap().resources.disk, 22);
    assert_eq!(h.machine.power(), Power::Running);
    assert!(h.machine.disk_view().is_none_or(|v| v.wanted_gb.is_none()));

    // Large: twice the cap.
    h.machine.resize("large").await.unwrap();
    assert_eq!(h.fake.instance(&id).unwrap().resources.disk, 22, "already more than a large machine's 20 GB");
    h.machine.resize_disk(60).await.unwrap();
    assert_eq!(h.fake.instance(&id).unwrap().resources.disk, 60);
}

/// Agent37 refuses the resize (the workspace's memory limit): the machine stays as it is, the
/// user is told once, and the polls that follow don't ask again for a while. Picking the size
/// again does.
#[tokio::test]
async fn a_refused_resize_is_told_once_and_backs_off() {
    let mut h = harness("resize-refused", Status::Running, "1.0", &provision::revision(), "1.0").await;
    let refused = json!({"error": {"code": "instance_limit_reached", "message": "The workspace is at its memory limit."}});
    h.fake.fail(reqwest::Method::POST, "/resize", 409, refused, 100);
    let mut power = h.machine.subscribe_power();
    power.mark_unchanged();
    h.machine.resize("large").await.unwrap();
    let idle = || -> WatchdogStatus { serde_json::from_value(status("active", false)).unwrap() };
    for _ in 0..5 {
        h.machine.maintain(&idle()).await;
    }
    let resizes = |h: &Harness| h.fake.calls().iter().filter(|c| c.ends_with("/resize")).count();
    assert_eq!(resizes(&h), 1, "asked once");
    assert_eq!(h.notifications(), ["dev could not be resized"]);
    assert!(!power.has_changed().unwrap(), "never shown waking");
    assert_eq!(h.machine.power(), Power::Running);
    assert!(h.machine.resizing().is_none());
    // Picked again: asked again, but the same refusal isn't news.
    h.machine.resize("large").await.unwrap();
    assert_eq!(resizes(&h), 2);
    assert!(h.notifications().is_empty());
}

#[tokio::test]
async fn every_guest_gets_a_desktop_wake_even_if_a_host_alarm_never_fires() {
    let h = harness("desktop-alarm", Status::Sleeping, "1.0", &provision::revision(), "1.0").await;
    let due = h.machine.slept_at().unwrap() + chrono::Duration::hours(1);
    h.machine.update_record(|r| r.next_due_at = Some(due.timestamp_millis()));
    assert!(!h.machine.wake_due(due - DUE_LEAD - chrono::Duration::seconds(1)));
    assert!(h.machine.wake_due(due - DUE_LEAD));
    *h.machine.wake_cron_scheduled.lock().unwrap() = true;
    assert!(!h.machine.wake_due(due - DUE_LEAD));
    assert!(h.machine.wake_due(due));
}

/// A status of a machine nobody has used for `secs`.
fn idle_for(secs: u64) -> Value {
    let mut s = status("active", false);
    s["idleSecs"] = secs.into();
    s
}

/// Over 80% full: grown by 5 GB once nobody is around, right before it would sleep; never while
/// agents work or a person uses it. Over 95% while it's in use, and full at 30 GB, the user is
/// told once each.
#[tokio::test]
async fn the_disk_grows_while_idle_and_warns_once() {
    let mut h = harness("disk", Status::Running, "1.0", &provision::revision(), "1.0").await;
    let st = |v: Value| -> WatchdogStatus { serde_json::from_value(v).unwrap() };
    let id = h.machine.id();
    h.machine.maintain(&st(with_disk(status("active", true), 9, 10))).await;
    assert!(!h.called("resize"), "not while an agent works");
    h.machine.maintain(&st(with_disk(status("active", true), 10, 10))).await;
    h.machine.maintain(&st(with_disk(status("active", true), 10, 10))).await;
    assert_eq!(h.notifications(), ["dev's disk is nearly full"], "told once");

    // Nobody works there, but someone was just around: a cold boot would cut what they run.
    h.machine.maintain(&st(with_disk(status("active", false), 9, 10))).await;
    assert!(!h.called("resize"), "not right after someone used it");
    let mut in_ssh = idle_for(150);
    in_ssh["sshSessions"] = 1.into();
    h.machine.maintain(&st(with_disk(in_ssh, 9, 10))).await;
    assert!(!h.called("resize"), "not with a shell open there");
    h.machine.note_user_action();
    h.machine.maintain(&st(with_disk(idle_for(150), 9, 10))).await;
    assert!(!h.called("resize"), "not right after an action through A3Dock");
    *h.machine.last_user_action.lock().unwrap() = None;

    h.machine.maintain(&st(with_disk(idle_for(150), 9, 10))).await;
    assert!(!h.called("resize"), "the fresh status reports a recent action");
    h.set_status(with_disk(idle_for(150), 9, 10));
    h.machine.maintain(&st(with_disk(idle_for(150), 9, 10))).await;
    assert_eq!(h.fake.instance(&id).unwrap().resources.disk, 15);
    assert_eq!(h.machine.power(), Power::Running);

    // At the most a machine gets: no more growth, and the user is told once.
    let resized = h.machine.shared.cloud.resize(&id, &crate::agent37::Resize { disk: Some(30), ..Default::default() }).await;
    resized.unwrap();
    h.machine.refresh_power().await.unwrap();
    h.machine.refresh_power().await.unwrap();
    let calls = h.fake.calls().len();
    h.machine.maintain(&st(with_disk(idle_for(150), 26, 30))).await;
    h.machine.maintain(&st(with_disk(idle_for(150), 27, 30))).await;
    assert_eq!(h.fake.calls().len(), calls, "nothing to grow");
    assert_eq!(h.notifications(), ["dev's disk is full"]);
    h.machine.disk.lock().unwrap().usage = st(with_disk(status("active", false), 27, 30)).disk;
    let view = h.machine.disk_view().unwrap();
    assert_eq!((view.size_gb, view.max_gb, view.warning), (30, 30, Some(resize::DiskWarning::AtMax)));
}

/// The keepalive port gone on Agent37 (its pings fail): made again, the watchdog provisioned with
/// its new URL.
#[tokio::test]
async fn a_lost_keepalive_port_is_made_again() {
    let h = harness("keepalive", Status::Running, "1.0", &provision::revision(), "1.0").await;
    h.machine.repair_keepalive().await.unwrap();
    let url = h.machine.record().keepalive_url;
    let ports = h.fake.instance(&h.machine.id()).unwrap().public_ports;
    assert_eq!(ports.iter().find(|p| p.port == provision::KEEPALIVE_PORT).map(|p| p.url.clone()), Some(url));
    assert!(h.ran("bash /tmp/a3dock-provision-"));
    // Still there: nothing to do.
    let runs = h.ran.lock().unwrap().len();
    h.machine.repair_keepalive().await.unwrap();
    assert_eq!(h.ran.lock().unwrap().len(), runs);
}

/// The first repair's provisioning fails (a 503, a timeout): the watchdog still has the old URL,
/// so the next repair provisions again, and only then is the new URL recorded.
#[tokio::test]
async fn a_keepalive_repair_that_failed_is_made_again() {
    let h = harness("keepalive-retry", Status::Running, "1.0", &provision::revision(), "1.0").await;
    let fail_once = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let flag = fail_once.clone();
    h.fake.on_exec(move |_, cmd, _| {
        (cmd.starts_with("bash /tmp/a3dock-provision-") && flag.swap(false, std::sync::atomic::Ordering::SeqCst))
            .then(|| ExecReply::Refused(503, json!({"error": "exec_unavailable", "message": "fake: try again"})))
    });
    let old = h.machine.record().keepalive_url;
    assert!(h.machine.repair_keepalive().await.is_err());
    assert_eq!(h.machine.record().keepalive_url, old, "the watchdog still pings the old URL");
    assert!(!h.ran("bash /tmp/a3dock-provision-"));
    h.machine.repair_keepalive().await.unwrap();
    assert!(h.ran("bash /tmp/a3dock-provision-"), "provisioned on the second try");
    let ports = h.fake.instance(&h.machine.id()).unwrap().public_ports;
    let url = ports.iter().find(|p| p.port == provision::KEEPALIVE_PORT).map(|p| p.url.clone());
    assert_eq!(Some(h.machine.record().keepalive_url), url);
}

#[test]
fn a_watchdog_outage_reports_the_correct_provider_and_idle_policy() {
    for provider in crate::cloud::ProviderRegistry::all() {
        let message = watchdog_warning(provider, 17);
        assert!(message.contains(&provider.name), "{message}");
        assert_eq!(message.contains("17 min"), provider.capabilities.auto_sleep, "{message}");
        assert_eq!(message.contains("no automatic pause"), !provider.capabilities.auto_sleep, "{message}");
    }
}

/// The watchdog dies (a crash loop after an upgrade): after a few minutes of failed polls it is
/// provisioned again, once. Still dead, the user is told once, its stale countdown is no longer
/// shown, and the machine is put to sleep through Agent37 once nothing runs in T3 and nobody
/// used it. T3 Code's socket stays open on what it was shown, rather than reconnecting (and
/// waking the machine again).
#[tokio::test]
async fn a_dead_watchdog_is_reinstalled_then_the_app_sleeps_the_machine() {
    let mut h = harness("dead-watchdog", Status::Running, "1.0", &provision::revision(), "1.0").await;
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    h.machine.update_record(|r| r.local_port = port);
    h.machine.prime().await.unwrap();
    let proxy = tokio::spawn(crate::proxy::serve(h.machine.clone()));
    let mut client = open_client(port).await;
    until("the upstream socket", 5, || h.stage.lock().unwrap().sockets == 1).await;
    h.machine.on_watchdog_status(serde_json::from_value(status("active", false)).unwrap()).await;
    h.stage.lock().unwrap().watchdog_down = true;
    let run = tokio::spawn(h.machine.clone().run());
    until("its status called stale", 10, || h.machine.watchdog_unanswered()).await;
    until("provisioned again", 20, || h.ran("bash /tmp/a3dock-provision-")).await;
    assert!(!h.machine.unwatched(), "it gets its chance first");
    until("given up on", 20, || h.machine.unwatched()).await;
    assert_eq!(h.notifications(), ["dev's watchdog isn't answering"]);
    until("asleep", 20, || h.machine.power() == Power::Stopped).await;
    assert!(h.called("sleep"));
    assert!(h.requested("GET /api/orchestration/shell"), "T3 was asked what runs first");
    assert_eq!(h.ran.lock().unwrap().iter().filter(|c| c.starts_with("bash /tmp/a3dock-provision-")).count(), 1);
    assert!(h.notifications().is_empty(), "told once");
    until("the upstream closed", 5, || h.stage.lock().unwrap().sockets == 0).await;
    let ping = tokio_tungstenite::tungstenite::Message::text(json!({"_tag": "Ping"}).to_string());
    futures_util::SinkExt::send(&mut client, ping).await.unwrap();
    assert_eq!(next_frame(&mut client).await["_tag"], "Pong", "still open");
    assert!(!h.called("start"), "nothing woke it");
    run.abort();
    proxy.abort();
}

/// A watchdog that comes back once provisioned again: nobody is told, and polling goes on.
#[tokio::test]
async fn a_watchdog_provisioning_brings_back_is_followed_again() {
    let mut h = harness("watchdog-back", Status::Running, "1.0", &provision::revision(), "1.0").await;
    h.stage.lock().unwrap().watchdog_down = true;
    let stage = h.stage.clone();
    h.fake.on_exec(move |_, cmd, _| {
        if cmd.starts_with("bash /tmp/a3dock-provision-") {
            stage.lock().unwrap().watchdog_down = false;
        }
        None
    });
    let run = tokio::spawn(h.machine.clone().run());
    until("provisioned again", 20, || h.ran("bash /tmp/a3dock-provision-")).await;
    until("answering again", 15, || !h.machine.watchdog_unanswered() && h.machine.watchdog_status().is_some()).await;
    assert!(!h.machine.unwatched());
    assert!(h.notifications().is_empty());
    assert_eq!(h.machine.power(), Power::Running);
    run.abort();
}

/// A `tools.sh` whose `login` prints what the real one does for `what`.
fn fake_tools(dir: &Path, login: &str) -> String {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join("tools.sh");
    std::fs::write(&path, format!("#!/bin/sh\n[ \"$1\" = login ] || exit 1\n{login}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path.display().to_string()
}

/// Runs `tools.sh login` jobs with `tools` in place of the VM's.
fn script_logins(h: &Harness, tools: String) {
    h.fake.on_exec(move |_, cmd, background| {
        (background && cmd.contains("/root/.a3dock/tools.sh login")).then(|| ExecReply::Run(cmd.replace("/root/.a3dock/tools.sh", &tools)))
    });
}

/// GitHub's device sign-in: its page opens, its code shows beside it, gh is signed in after.
#[tokio::test]
async fn signs_github_in_with_a_device_code() {
    let h = harness("github", Status::Running, "1.0", &provision::revision(), "1.0").await;
    let tools = fake_tools(
        &h.dir,
        "echo 'A3DOCK_URL https://github.com/login/device?t=signs-github'; echo 'A3DOCK_CODE ABCD-1234'; sleep 1; echo A3DOCK_DONE",
    );
    script_logins(&h, tools);
    let m = h.machine.clone();
    let seen = tokio::spawn(async move {
        loop {
            if let Some(code) = m.login_view().and_then(|l| l.code) {
                return code;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    });
    h.machine.sign_in_github().await.unwrap();
    assert_eq!(seen.await.unwrap(), "ABCD-1234");
    assert!(crate::app::OPENED.lock().unwrap().iter().any(|u| u.contains("signs-github")));
    assert!(h.ran("/root/.a3dock/tools.sh install gh"));
    assert_eq!(h.machine.record().github, Some(true));
    assert!(h.machine.login_view().is_none());
}

/// A browser sign-in's redirect to localhost reaches the CLI on the machine through the relay.
#[tokio::test]
async fn relays_a_browser_sign_ins_callback() {
    let h = harness("relay", Status::Running, "1.0", &provision::revision(), "1.0").await;
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let called = h.fake.home().join("called");
    h.stage.lock().unwrap().called = Some(called.clone());
    let url = format!("https://claude.example/oauth?t=relays&redirect_uri=http%3A%2F%2Flocalhost%3A{port}%2Fcallback");
    let tools = fake_tools(
        &h.dir,
        &format!(
            "echo 'A3DOCK_URL {url}'; echo 'A3DOCK_CALLBACK {port}'; echo 'A3DOCK_RELAY 3776'; \
             until [ -e {c} ]; do sleep 0.1; done; echo A3DOCK_DONE",
            c = called.display()
        ),
    );
    script_logins(&h, tools);
    let m = h.machine.clone();
    let signing_in = tokio::spawn(async move { m.sign_in(signin::Agent::Claude).await });
    until("the page", 10, || crate::app::OPENED.lock().unwrap().iter().any(|u| u.contains("t=relays"))).await;
    let answer = reqwest::get(format!("http://127.0.0.1:{port}/callback?code=x")).await.unwrap();
    assert_eq!(answer.text().await.unwrap(), "signed in");
    signing_in.await.unwrap().unwrap();
    assert!(h.requested("GET /callback?code=x"));
}

/// The callback relay takes only requests addressed to this computer by name: a web page
/// reaching it through DNS rebinding names its own host.
#[tokio::test]
async fn the_callback_relay_refuses_other_hosts() {
    let h = harness("relay-host", Status::Running, "1.0", &provision::revision(), "1.0").await;
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let _relay = relay::CallbackRelay::start(&h.machine, port, provision::RELAY_PORT).await.unwrap();
    let http = reqwest::Client::new();
    let url = format!("http://127.0.0.1:{port}/callback?code=planted");
    let refused = http.get(&url).header("host", format!("evil.example:{port}")).send().await.unwrap();
    assert_eq!(refused.status(), StatusCode::FORBIDDEN);
    assert!(!h.requested("GET /callback?code=planted"), "never relayed");
    let relayed = http.get(&url).header("host", format!("localhost:{port}")).send().await.unwrap();
    assert_eq!(relayed.text().await.unwrap(), "signed in");
}

/// Cancelled, the sign-in's job on the machine is stopped, and its files removed.
#[tokio::test]
async fn a_cancelled_sign_in_stops_its_job() {
    let h = harness("cancel", Status::Running, "1.0", &provision::revision(), "1.0").await;
    let tools = fake_tools(&h.dir, "echo 'A3DOCK_URL https://github.com/login/device?t=cancel'; echo 'A3DOCK_CODE WXYZ-9876'; sleep 300");
    script_logins(&h, tools);
    let m = h.machine.clone();
    let signing_in = tokio::spawn(async move { m.sign_in_github().await });
    until("the page", 10, || h.machine.login_view().is_some_and(|l| l.step == login::LoginStep::Browser)).await;
    h.machine.cancel_login();
    let e = signing_in.await.unwrap().unwrap_err();
    assert!(e.is::<login::Cancelled>());
    assert!(h.ran("ps -o pid= --ppid"), "its tree was stopped");
    assert!(h.ran("/proc/sys/kernel/random/boot_id"), "only in the boot it started in");
    assert!(h.ran("rm -f $HOME/.a3dock/jobs/"), "its files went");
    assert!(h.ran("jobs/gh.raw"), "the CLI's output too");
}

/// What `t3 auth pairing create --json --base-url <origin>` prints on the machine.
fn script_pairing(h: &Harness) {
    h.fake.on_exec(|_, cmd, _| {
        let origin = cmd.strip_prefix("HOME=/root /root/.local/bin/t3 auth pairing create ")?.rsplit(' ').next()?.to_owned();
        let stdout = json!({"credential": "TOKEN", "expiresAt": "2030-01-01T00:00:00.000Z", "pairUrl": format!("{origin}/pair#token=TOKEN")});
        Some(ExecReply::Done(ExecResult { exit_code: Some(0), stdout: stdout.to_string(), ..Default::default() }))
    });
}

/// Another device pairs at the machine's own public address: made once, kept on the record,
/// each pairing a new one-time code; turning it off takes the address down.
#[tokio::test]
async fn the_direct_link_pairs_another_device_at_a_public_address() {
    let h = harness("direct", Status::Running, "1.0", &provision::revision(), "1.0").await;
    script_pairing(&h);
    let id = h.machine.id();
    let first = h.machine.pair_device().await.unwrap();
    let ports = h.fake.instance(&id).unwrap().public_ports;
    let t3: Vec<_> = ports.iter().filter(|p| p.port == provision::T3_PORT).collect();
    assert_eq!(t3.len(), 1);
    assert_eq!(h.machine.record().public_url.as_deref(), Some(t3[0].url.as_str()));
    assert_eq!(first.pairing_url, format!("{}/pair#token=TOKEN", t3[0].url));
    assert!(first.app_link.starts_with("t3code://pair?pairingUrl=https%3A%2F%2F"));
    assert_eq!(first.qr.modules.len(), first.qr.size * first.qr.size);

    let again = h.machine.pair_device().await.unwrap();
    assert_eq!(again.pairing_url, first.pairing_url, "the same address");
    assert_eq!(h.fake.instance(&id).unwrap().public_ports.iter().filter(|p| p.port == provision::T3_PORT).count(), 1);

    h.machine.close_direct_link().await.unwrap();
    assert!(h.fake.instance(&id).unwrap().public_ports.iter().all(|p| p.port != provision::T3_PORT));
    assert_eq!(h.machine.record().public_url, None);
    h.machine.close_direct_link().await.unwrap();
}

/// The machine's answers while outside MCP access is on: T3's metadata through the gateway
/// (the issuer the gateway was just told, unless `stuck` on another), and a sign-in code.
/// Returns the access files written and the commands run for them.
fn script_mcp(h: &Harness, stuck: Option<&'static str>) -> Ran {
    let ran = Ran::default();
    let seen = ran.clone();
    let told = std::sync::Mutex::new(Value::Null);
    h.fake.on_exec(move |_, cmd, _| {
        let out = if cmd.starts_with("curl -sf") && cmd.contains("/.well-known/oauth-authorization-server") {
            json!({"issuer": stuck.map_or_else(|| told.lock().unwrap()["origin"].clone(), Value::from)}).to_string()
        } else if cmd.contains("t3 auth pairing create") {
            seen.lock().unwrap().push(cmd.to_owned());
            json!({"credential": "SIGNIN", "expiresAt": "2030-01-01T00:00:00.000Z"}).to_string()
        } else if cmd.contains("public-access.json") || cmd.contains("mkdir -p /root/.a3dock") {
            // The upload and removal of the access file: this fake has no /root.
            let sent = cmd.split("printf %s ").nth(1).and_then(|rest| rest.split(' ').next());
            if let Some(sent) = sent.filter(|_| cmd.contains("public-access.json")) {
                use base64::Engine;
                let file = base64::engine::general_purpose::STANDARD.decode(sent).unwrap();
                let file = String::from_utf8(file).unwrap();
                *told.lock().unwrap() = serde_json::from_str(&file).unwrap();
                seen.lock().unwrap().push(file);
            } else {
                seen.lock().unwrap().push(cmd.to_owned());
            }
            String::new()
        } else {
            return None;
        };
        Some(ExecReply::Done(ExecResult { exit_code: Some(0), stdout: out, ..Default::default() }))
    });
    ran
}

#[tokio::test]
async fn outside_mcp_access_publishes_the_gateway_and_takes_it_down_again() {
    let h = harness("mcp", Status::Running, "1.0", &provision::revision(), "1.0").await;
    let ran = script_mcp(&h, None);
    let id = h.machine.id();
    let url = h.machine.enable_mcp().await.unwrap();
    let ports = h.fake.instance(&id).unwrap().public_ports;
    assert_eq!(ports.len(), 1);
    assert_eq!(ports[0].port, crate::cloud::PUBLIC, "never T3's own port");
    assert_eq!(url, format!("{}/mcp", ports[0].url));
    assert_eq!(h.machine.record().mcp_url.as_deref(), Some(url.as_str()));
    let told = json!({"instance": id, "origin": ports[0].url, "full": false}).to_string();
    assert!(ran.lock().unwrap().contains(&told), "{:?}", ran.lock().unwrap());

    let code = h.machine.mcp_sign_in().await.unwrap();
    assert_eq!(code.code, "SIGNIN");
    let made = ran.lock().unwrap().iter().find(|c| c.contains("pairing create")).unwrap().clone();
    assert!(made.contains("--scope orchestration:operate") && !made.contains("access:"), "{made}");

    h.machine.disable_mcp().await.unwrap();
    assert!(h.fake.instance(&id).unwrap().public_ports.is_empty());
    assert_eq!(h.machine.record().mcp_url, None);
    assert!(ran.lock().unwrap().iter().any(|c| c.starts_with("rm -f /root/.a3dock/public-access.json")));
    assert!(h.machine.mcp_sign_in().await.is_err());
}

/// A gateway that doesn't answer with the public address leaves nothing published.
#[tokio::test]
async fn outside_mcp_access_stays_off_when_the_address_does_not_work() {
    let h = harness("mcp-bad", Status::Running, "1.0", &provision::revision(), "1.0").await;
    script_mcp(&h, Some("http://10.0.0.1:3773"));
    assert!(h.machine.enable_mcp().await.is_err());
    assert_eq!(h.machine.record().mcp_url, None);
}

/// Removed in the provider's dashboard, the address is made again on the next pairing.
#[tokio::test]
async fn a_direct_link_removed_elsewhere_is_made_again() {
    let h = harness("direct-gone", Status::Running, "1.0", &provision::revision(), "1.0").await;
    script_pairing(&h);
    let id = h.machine.id();
    h.machine.pair_device().await.unwrap();
    let old = h.machine.record().public_url.unwrap();
    h.machine.shared.cloud.agent37().unwrap().delete_public_port(&id, provision::T3_PORT).await.unwrap();
    let pairing = h.machine.pair_device().await.unwrap();
    let new = h.machine.record().public_url.unwrap();
    assert_ne!(new, old);
    assert!(pairing.pairing_url.starts_with(&new));
}

/// A sign-in page the browser didn't show stays on the sign-in, to open again.
#[tokio::test]
async fn a_sign_in_keeps_its_page() {
    let h = harness("login-url", Status::Running, "1.0", &provision::revision(), "1.0").await;
    let tools = fake_tools(
        &h.dir,
        "echo 'A3DOCK_URL https://github.com/login/device?t=keeps-page'; echo 'A3DOCK_CODE WXYZ-9876'; sleep 1; echo A3DOCK_DONE",
    );
    script_logins(&h, tools);
    let m = h.machine.clone();
    let seen = tokio::spawn(async move {
        loop {
            if let Some(url) = m.login_view().and_then(|l| l.url) {
                return url;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    });
    h.machine.sign_in_github().await.unwrap();
    assert_eq!(seen.await.unwrap(), "https://github.com/login/device?t=keeps-page");
}

fn connect_on(h: &Harness, reach: Value) {
    let mut s = h.stage.lock().unwrap();
    s.connect = json!({"linked": true, "managedTunnelActive": true});
    s.reach = reach;
}

fn script_t3_restart(h: &Harness, after: Value) {
    let (stage, ran) = (h.stage.clone(), h.ran.clone());
    h.fake.on_exec(move |_, cmd, _| {
        (cmd == "/root/.a3dock/boot.sh restart-t3").then(|| {
            ran.lock().unwrap().push(cmd.to_owned());
            stage.lock().unwrap().reach = after.clone();
            ExecReply::Done(ExecResult { exit_code: Some(0), ..Default::default() })
        })
    });
}

/// T3 Connect's tunnel didn't come back with the machine: T3 is restarted, which brings it back.
#[tokio::test]
async fn a_t3_connect_tunnel_down_after_a_wake_is_repaired() {
    let h = harness("connect-repair", Status::Running, "1.0", &provision::revision(), "1.0").await;
    connect_on(&h, json!({"status": "unreachable", "cause": "connector_not_running", "reason": "The tunnel is offline"}));
    script_t3_restart(&h, json!({"status": "reachable"}));
    h.machine.refresh_connect().await;
    assert!(h.ran("/root/.a3dock/boot.sh restart-t3"));
    assert!(h.machine.record().connect);
    assert_eq!(h.machine.connect_problem(), None);
}

/// Not while an agent works: the restart would stop it. The problem shows instead.
#[tokio::test]
async fn a_t3_connect_repair_waits_for_the_agent() {
    let h = harness("connect-busy", Status::Running, "1.0", &provision::revision(), "1.0").await;
    connect_on(&h, json!({"status": "unreachable", "cause": "connector_not_running", "reason": "The tunnel is offline"}));
    h.set_status(status("active", true));
    h.machine.refresh_connect().await;
    assert!(!h.ran("restart-t3"));
    assert_eq!(h.machine.connect_problem().as_deref(), Some("The tunnel is offline"));
}

/// What a restart can't fix (DNS) is shown, with no restart; a device waiting for approval is
/// listed with its code.
#[tokio::test]
async fn t3_connect_status_shows_what_is_wrong_and_who_waits() {
    let h = harness("connect-status", Status::Running, "1.0", &provision::revision(), "1.0").await;
    connect_on(&h, json!({"status": "unreachable", "cause": "dns_failed", "reason": "The address does not resolve"}));
    h.fake.on_exec(|_, cmd, _| {
        (cmd == "HOME=/root /root/.local/bin/t3 auth connect-device list --json").then(|| {
            let stdout = json!({"waiting": [{"verificationCode": "K7QM-2XFD", "client": {"os": "iOS"}}], "trusted": []});
            ExecReply::Done(ExecResult { exit_code: Some(0), stdout: stdout.to_string(), ..Default::default() })
        })
    });
    h.machine.refresh_connect().await;
    assert!(!h.ran("restart-t3"));
    h.machine.refresh_power().await.unwrap();
    let status = h.machine.connect_status().await.unwrap();
    assert!(status.on);
    assert_eq!(status.reachable, Some(false));
    assert_eq!(status.problem.as_deref(), Some("The address does not resolve"));
    assert_eq!(status.waiting.len(), 1);
    assert_eq!(status.waiting[0].code, "K7QM-2XFD");

    // Turned off on the machine: read as off, nothing to show.
    h.stage.lock().unwrap().connect = json!({"linked": false});
    assert_eq!(h.machine.connect_status().await.unwrap(), connect::ConnectStatus::default());
    assert!(!h.machine.record().connect);
}
