//! Live end-to-end run of the app's own code against the real Agent37. Costs about a cent.
//!
//!   T337_AGENT37_KEY=sk_live_... cargo run --example live_e2e
//!
//! Drives `App` as the tray does: creates a small machine (`t337-dev-p3-*`, metadata
//! `app: t337-dev`), checks T3 through the proxy on localhost over HTTP and a WebSocket, lets it
//! drain and sleep with a T3 Code socket open, wakes it with a request through the proxy (T3
//! keeps its pid), follows a GitHub sign-in to its device code, resizes it, fills its disk past
//! 80% so it grows 10 → 15 GB, then deletes it and checks nothing of this run is left. Deletes
//! only what it made, even when a step fails. T3 Code's desktop app isn't needed: a stand-in
//! `t3` says its version; pairing is simulated with the proxy's own pairing code.
//!
//!   T337_AGENT37_KEY=sk_live_... cargo run --example live_e2e -- --fixes
//!
//! Checks review fixes instead, on one small machine (`t337-dev-fix-*`): its keepalive port
//! deleted on Agent37 is made again and the watchdog given the new URL (M3); then its sleep call
//! fails (a local stand-in for Agent37's API refuses `POST .../sleep`, everything else goes
//! through): nothing more goes through the edge, T3 Code's socket stays open on the proxy, and
//! Agent37's own auto-sleep puts it to sleep (M1). About half a cent.

use anyhow::{bail, ensure, Context, Result};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::{Duration, Instant};
use t337_lib::agent37::Client;
use t337_lib::app::App;
use t337_lib::keychain::KEY_ENV;
use t337_lib::machine::{Event, Power};
use t337_lib::t3desktop::T3Desktop;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message;

const TAG: &str = "t337-dev";
const PREFIX: &str = "t337-dev-fix-";
/// The T3 version the machine gets, as T3 Code's desktop app would say.
const T3_VERSION: &str = "0.1.17";

fn step(name: &str, started: Instant) {
    println!("  ok  {name:<58} {:>7.2} s", started.elapsed().as_secs_f64());
}

fn random(n: usize) -> String {
    use rand::Rng;
    let mut rng = rand::thread_rng();
    (0..n).map(|_| char::from(b"abcdefghijklmnopqrstuvwxyz0123456789"[rng.gen_range(0..36)])).collect()
}

fn main() -> Result<()> {
    // Sign-in pages aren't opened: nobody is at this browser.
    // SAFETY: before any thread starts.
    unsafe { std::env::set_var("T337_NO_BROWSER", "1") };
    tracing_subscriber::fmt().with_env_filter(std::env::var("RUST_LOG").unwrap_or_else(|_| "warn,t337_lib=info".into())).init();
    tokio::runtime::Runtime::new()?.block_on(run_all())
}

async fn run_all() -> Result<()> {
    let key = std::env::var(KEY_ENV).context("set T337_AGENT37_KEY")?;
    let a37 = Client::new(&key)?;
    let fixes = std::env::args().any(|a| a == "--fixes");
    let idempotency = std::env::args().any(|a| a == "--idempotency");
    let before = a37.billing().await?.balance_usd;
    println!("balance before: ${before:.6}");
    let data = std::env::temp_dir().join(format!("t337-live-e2e-{}", random(6)));
    std::fs::create_dir_all(&data)?;
    let mut made: Option<String> = None;
    let result = if idempotency {
        check_idempotency(&a37, &mut made).await
    } else if fixes {
        run_fixes(&a37, &key, &data, &mut made).await
    } else {
        run(&a37, &data, &mut made).await
    };
    if let Err(e) = &result {
        println!("FAILED: {e:#}");
    }
    cleanup(&a37, made.as_deref()).await;
    let _ = std::fs::remove_dir_all(&data);
    let after = a37.billing().await?.balance_usd;
    println!("balance after:  ${after:.6} (spent ${:.6}; compute settles within 2 h)", before - after);
    result
}

/// A `t3` that says it is T3 Code `T3_VERSION`.
fn stand_in_t3(dir: &std::path::Path) -> Result<T3Desktop> {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join("t3");
    std::fs::write(&path, format!("#!/bin/sh\n[ \"$1\" = --version ] && echo 't3 v{T3_VERSION}' && exit 0\nexit 1\n"))?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))?;
    Ok(T3Desktop::at(path))
}

async fn wait_for(what: &str, limit: Duration, mut done: impl AsyncFnMut() -> bool) -> Result<()> {
    let started = Instant::now();
    while !done().await {
        if started.elapsed() > limit {
            bail!("timed out after {limit:?} waiting for {what}");
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    Ok(())
}

async fn run(a37: &Client, data: &std::path::Path, made: &mut Option<String>) -> Result<()> {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let app = App::new(a37.clone(), stand_in_t3(data)?, data.to_owned(), tx, TAG)?;
    let saver = app.clone();
    tokio::spawn(async move {
        while let Some(ev) = rx.recv().await {
            match ev {
                Event::Persist => saver.save(),
                Event::Notify { title, body } => println!("      notification: {title}: {body}"),
                Event::Changed => {}
            }
        }
    });
    let result = steps(&app, a37, made).await;
    app.shutdown();
    result
}

async fn steps(app: &Arc<App>, a37: &Client, made: &mut Option<String>) -> Result<()> {
    let name = format!("{PREFIX}{}", random(6));

    // Create.
    let t = Instant::now();
    let creating = tokio::spawn({
        let (app, name) = (app.clone(), name.clone());
        async move { app.create_machine(&name, "small", false, Vec::new()).await }
    });
    // Its id as soon as Agent37 has it, for cleanup even if the create fails later.
    wait_for("the VM", Duration::from_secs(60), async || {
        let listed = a37.instances_of(TAG).await.unwrap_or_default();
        *made = listed.iter().find(|i| i.name.as_deref().is_some_and(|n| n.ends_with(&name))).map(|i| i.id.clone());
        made.is_some() || creating.is_finished()
    })
    .await?;
    let m = creating.await??;
    let id = m.id();
    *made = Some(id.clone());
    // Named for this test run on the dashboard.
    a37.patch_instance(&id, &t337_lib::agent37::InstancePatch { name: Some(name.clone()), ..Default::default() }).await?;
    step(&format!("create {id}: VM, keepalive port, provision, T3 answers"), t);
    let instance = a37.instance(&id).await?.context("gone")?;
    ensure!(instance.auto_sleep && instance.idle_timeout_seconds == Some(300), "auto sleep not set");
    ensure!((instance.resources.cpu, instance.resources.memory, instance.resources.disk) == (2, 4, 10), "shape {:?}", instance.resources);
    ensure!(instance.public_ports.iter().any(|p| p.port == 3775), "no keepalive port");

    // T3 through the proxy on localhost: pair as T3 Code does, then HTTP and a WebSocket.
    let t = Instant::now();
    let port = m.record().local_port;
    let base = format!("http://localhost:{port}");
    let http = reqwest::Client::new();
    let descriptor: Value = http.get(format!("{base}/.well-known/t3/environment")).send().await?.json().await?;
    ensure!(descriptor["environmentId"] == m.record().environment_id, "descriptor {descriptor}");
    let code = m.auth.new_pairing_code();
    let paired: Value = http.post(format!("{base}/oauth/token")).form(&[("subject_token", code.as_str())]).send().await?.json().await?;
    let token = paired["access_token"].as_str().context("no access token")?.to_owned();
    let shell = http.get(format!("{base}/api/orchestration/shell")).bearer_auth(&token).header("x-t3-orchestration-protocol", "2").send().await?;
    ensure!(shell.status().is_success(), "shell: {}", shell.status());
    let shell: Value = shell.json().await?;
    ensure!(shell["snapshotSequence"].is_u64(), "shell {shell}");
    step("T3 through the proxy: descriptor, pairing, shell over HTTP", t);
    let t = Instant::now();
    let mut ws = open_socket(port, &token).await?;
    let config = rpc(&mut ws, "1", "server.getConfig").await?;
    ensure!(config["exit"]["_tag"] == "Success", "getConfig {config}");
    step("a WebSocket through the proxy: server.getConfig", t);
    let pid = t3_pid(a37, &id).await?;
    println!("      T3 runs as pid {pid}");

    // Drain, sleep, and stay asleep with T3 Code's socket open.
    let t = Instant::now();
    m.sleep_now().await?;
    wait_for("asleep", Duration::from_secs(180), async || m.power() == Power::Stopped).await?;
    let slept = a37.instance(&id).await?.context("gone")?;
    ensure!(slept.status == t337_lib::agent37::Status::Sleeping, "Agent37 says {}", slept.status);
    step("Sleep now: drain, capture, ack, sleep-check, sleep API", t);
    let capture = m.cache.lock().unwrap().capture.as_ref().map(|c| (c.sequence, c.confirmed, c.at));
    println!("      slept_at {:?}, capture (sequence, confirmed, at ms) {capture:?}, now {}", m.slept_at().map(|t| t.timestamp_millis()), chrono::Utc::now().timestamp_millis());
    ensure!(m.fresh_capture().is_some(), "the capture should stand in for the sleeping machine");
    let t = Instant::now();
    let served = http.get(format!("{base}/api/orchestration/shell")).bearer_auth(&token).header("x-t3-orchestration-protocol", "2").send().await?;
    ensure!(served.status().is_success(), "shell while asleep: {}", served.status());
    ensure!(a37.instance(&id).await?.context("gone")?.status == t337_lib::agent37::Status::Sleeping, "the shell woke it");
    step("asleep: the shell is served from the capture, no wake", t);
    let t = Instant::now();
    tokio::time::sleep(Duration::from_secs(40)).await;
    let still = a37.instance(&id).await?.context("gone")?;
    ensure!(still.status == t337_lib::agent37::Status::Sleeping, "woke by itself: {}", still.status);
    step("still asleep 40 s on, with T3 Code's socket open", t);
    drop(ws);

    // A request through the proxy wakes it; T3 kept its pid.
    let t = Instant::now();
    let woke = http.post(format!("{base}/api/t337-e2e-wake")).bearer_auth(&token).body("{}").send().await?;
    let wake_secs = t.elapsed().as_secs_f64();
    println!("      the request answered {} after the wake", woke.status());
    ensure!(m.power() == Power::Running, "power {:?}", m.power());
    step(&format!("a request through the proxy woke it ({wake_secs:.2} s)"), t);
    let after = t3_pid(a37, &id).await?;
    ensure!(after == pid, "T3 restarted: pid {pid} -> {after}");
    println!("      T3 kept pid {after}");
    let mut ws = open_socket(port, &token).await?;
    let config = rpc(&mut ws, "2", "server.getConfig").await?;
    ensure!(config["exit"]["_tag"] == "Success", "getConfig after the wake {config}");
    drop(ws);

    // A GitHub sign-in up to its device code, then cancelled.
    let t = Instant::now();
    let signing_in = tokio::spawn({
        let m = m.clone();
        async move { m.sign_in_github().await }
    });
    let mut code = None;
    wait_for("GitHub's device code", Duration::from_secs(60), async || {
        code = m.login_view().and_then(|l| l.code);
        code.is_some() || signing_in.is_finished()
    })
    .await?;
    m.cancel_login();
    let ended = signing_in.await?;
    let code = code.context("no device code")?;
    ensure!(code.len() == 9 && code.as_bytes()[4] == b'-', "code {code:?}");
    println!("      device code shown: {}…, then {}", &code[..2], ended.err().map_or("signed in?".into(), |e| format!("{e}")));
    step("GitHub sign-in: tools.sh login gh as a job, its device code", t);
    let left = a37.exec_ok(&id, "pgrep -f '[g]h auth login' || true").await?;
    ensure!(left.trim().is_empty(), "gh's login still runs after the cancel: {left}");

    // Resize small -> large: T3 back on the new shape.
    let t = Instant::now();
    m.resize("large").await?;
    if m.instance().is_some_and(|i| i.resources.cpu != 4) {
        // Busy (a build's CPU counts): resized once it goes idle.
        println!("      deferred: busy {:?}", m.watchdog_status().map(|w| (w.busy, w.cpu_busy, w.working_threads)));
    }
    wait_for("the resize", Duration::from_secs(300), async || {
        a37.instance(&id).await.ok().flatten().is_some_and(|i| (i.resources.cpu, i.resources.memory) == (4, 8))
            && m.power() == Power::Running
            && m.resizing().is_none()
    })
    .await?;
    ensure!(m.power() == Power::Running && m.fetch_descriptor().await.is_some(), "T3 not back");
    step("resize small -> large, T3 answering again", t);

    // Fill /root past 80% while idle: the disk grows 10 -> 15 GB.
    let t = Instant::now();
    let fill = "/root/t337-e2e-fill";
    let df = a37.exec_ok(&id, "df -B1 --output=used,avail /root | tail -1").await?;
    let nums: Vec<u64> = df.split_whitespace().filter_map(|n| n.parse().ok()).collect();
    ensure!(nums.len() == 2, "df said {df}");
    let target = (nums[0] + nums[1]) * 86 / 100;
    let size = target.saturating_sub(nums[0]);
    a37.exec_ok(&id, &format!("fallocate -l {size} {fill}")).await?;
    println!("      filled {:.1} GB, to 86%", size as f64 / 1e9);
    wait_for("the disk grown", Duration::from_secs(240), async || {
        a37.instance(&id).await.ok().flatten().is_some_and(|i| i.resources.disk == 15) && m.power() == Power::Running && m.resizing().is_none()
    })
    .await?;
    let df = a37.exec_ok(&id, "df -h --output=size /root | tail -1").await?;
    step(&format!("disk grew 10 -> 15 GB while idle (df: {})", df.trim()), t);
    a37.exec_ok(&id, &format!("rm -f {fill}")).await?;

    // Delete: gone on Agent37, confirmed. Refused while its CPU is busy (the resize's boot): the
    // app's own rule; tried again, then discarded.
    let t = Instant::now();
    let mut refused = 0;
    while let Err(e) = app.delete_machine(&m, false).await {
        refused += 1;
        if refused == 1 {
            println!("      delete refused ({e}); status {:?}", m.watchdog_status().map(|w| (w.busy, w.cpu_busy, w.working_threads)));
        }
        if refused >= 12 {
            app.delete_machine(&m, true).await?;
            println!("      deleted with discard");
            break;
        }
        tokio::time::sleep(Duration::from_secs(10)).await;
    }
    wait_for("the VM deleted", Duration::from_secs(120), async || matches!(a37.instance(&id).await, Ok(None))).await?;
    step("delete: the reaper deleted it, Agent37 confirms", t);
    *made = None;
    Ok(())
}

/// `--idempotency`: the same create sent twice with one `Idempotency-Key` makes one VM, as t337
/// relies on when it retries a create whose answer was lost.
async fn check_idempotency(a37: &Client, made: &mut Option<String>) -> Result<()> {
    let t = Instant::now();
    let name = format!("{PREFIX}{}", random(6));
    let key = format!("{PREFIX}key-{}", random(12));
    let mut new = t337_lib::agent37::NewInstance::vm("agent37-ubuntu", t337_lib::agent37::Resources { cpu: 2, memory: 4, disk: 10 });
    new.name = Some(name.clone());
    new.metadata = Some(json!({"app": TAG, "machine": key}));
    new.auto_sleep = true;
    new.idle_timeout_seconds = Some(300);
    let first = a37.create_instance(&new, &key).await?;
    *made = Some(first.id.clone());
    let second = a37.create_instance(&new, &key).await?;
    let tagged: Vec<String> = a37.instances_of(TAG).await?.into_iter().filter(|i| i.meta("machine") == Some(key.as_str())).map(|i| i.id).collect();
    println!("      first {}, second {}, tagged {tagged:?}", first.id, second.id);
    if second.id != first.id {
        let _ = a37.delete_instance(&second.id).await;
    }
    ensure!(second.id == first.id && tagged == [first.id.clone()], "a second VM for the same key");
    step("the same create twice with one Idempotency-Key: one VM", t);
    Ok(())
}

/// A stand-in for Agent37's control plane on loopback: passes every call through to the real
/// one, but refuses `POST .../sleep` (a code-less 503, as a gateway sends) while `fail_sleep`,
/// and `POST .../resize` as Agent37 does at the workspace's memory limit while `fail_resize`.
struct Interposer {
    api: String,
    fail_sleep: Arc<std::sync::atomic::AtomicBool>,
    refused: Arc<std::sync::atomic::AtomicU32>,
    fail_resize: Arc<std::sync::atomic::AtomicBool>,
    resizes_refused: Arc<std::sync::atomic::AtomicU32>,
}

async fn interpose() -> Result<Interposer> {
    use axum::body::Body;
    use axum::extract::Request;
    use axum::response::{IntoResponse, Response};
    use std::sync::atomic::Ordering;
    let fail_sleep = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let refused = Arc::new(std::sync::atomic::AtomicU32::new(0));
    let fail_resize = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let resizes_refused = Arc::new(std::sync::atomic::AtomicU32::new(0));
    let upstream = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build()?;
    let (fail, count) = (fail_sleep.clone(), refused.clone());
    let (fail_r, count_r) = (fail_resize.clone(), resizes_refused.clone());
    let app = axum::Router::new().fallback(move |req: Request| {
        let (upstream, fail, count, fail_r, count_r) = (upstream.clone(), fail.clone(), count.clone(), fail_r.clone(), count_r.clone());
        async move {
            let (parts, body) = req.into_parts();
            let target = parts.uri.path_and_query().map_or("/", |p| p.as_str()).to_owned();
            if parts.method == reqwest::Method::POST && target.ends_with("/sleep") && fail.load(Ordering::SeqCst) {
                count.fetch_add(1, Ordering::SeqCst);
                return (axum::http::StatusCode::SERVICE_UNAVAILABLE, "upstream unavailable").into_response();
            }
            if parts.method == reqwest::Method::POST && target.ends_with("/resize") && fail_r.load(Ordering::SeqCst) {
                count_r.fetch_add(1, Ordering::SeqCst);
                let body = json!({"error": {"code": "instance_limit_reached", "message": "The workspace is at its memory limit."}});
                return (axum::http::StatusCode::CONFLICT, axum::Json(body)).into_response();
            }
            let Ok(body) = axum::body::to_bytes(body, 64 << 20).await else { return axum::http::StatusCode::BAD_REQUEST.into_response() };
            let mut rb = upstream.request(parts.method.clone(), format!("https://api.agent37.com{target}")).body(body);
            for (k, v) in &parts.headers {
                if !matches!(k.as_str(), "host" | "content-length" | "connection") {
                    rb = rb.header(k, v);
                }
            }
            let res = match rb.send().await {
                Ok(r) => r,
                Err(_) => return axum::http::StatusCode::BAD_GATEWAY.into_response(),
            };
            let mut out = Response::builder().status(res.status());
            for (k, v) in res.headers() {
                if matches!(k.as_str(), "content-type" | "date" | "retry-after") {
                    out = out.header(k, v);
                }
            }
            let bytes = res.bytes().await.unwrap_or_default();
            out.body(Body::from(bytes)).unwrap_or_else(|_| axum::http::StatusCode::BAD_GATEWAY.into_response())
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let api = format!("http://127.0.0.1:{}/v1", listener.local_addr()?.port());
    tokio::spawn(async move { axum::serve(listener, app).await });
    Ok(Interposer { api, fail_sleep, refused, fail_resize, resizes_refused })
}

/// The review fixes' live checks: M3 (keepalive repair), then M1 (a failing sleep call).
async fn run_fixes(a37: &Client, key: &str, data: &std::path::Path, made: &mut Option<String>) -> Result<()> {
    use std::sync::atomic::Ordering;
    let interposer = interpose().await?;
    let endpoints = t337_lib::agent37::Endpoints { api: interposer.api.clone(), ..Default::default() };
    let app_a37 = Client::with_endpoints(key, endpoints)?;
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let app = App::new(app_a37, stand_in_t3(data)?, data.to_owned(), tx, TAG)?;
    let saver = app.clone();
    let notices = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let seen = notices.clone();
    tokio::spawn(async move {
        while let Some(ev) = rx.recv().await {
            match ev {
                Event::Persist => saver.save(),
                Event::Notify { title, body } => {
                    println!("      notification: {title}: {body}");
                    seen.lock().unwrap().push(title);
                }
                Event::Changed => {}
            }
        }
    });
    let result = async {
        let name = format!("{PREFIX}{}", random(6));
        let t = Instant::now();
        let m = app.create_machine(&name, "small", false, Vec::new()).await?;
        let id = m.id();
        *made = Some(id.clone());
        a37.patch_instance(&id, &t337_lib::agent37::InstancePatch { name: Some(name.clone()), ..Default::default() }).await?;
        step(&format!("create {id}"), t);

        // M3: the keepalive port deleted on Agent37 while the machine must stay up.
        let t = Instant::now();
        m.keep_awake(Some(20)).await?;
        let old_url = m.record().keepalive_url;
        a37.delete_public_port(&id, 3775).await?;
        println!("      keepalive port deleted; the watchdog's pings fail from the next one");
        wait_for("the keepalive repaired", Duration::from_secs(420), async || {
            let ports = a37.public_ports(&id).await.unwrap_or_default();
            let url = ports.iter().find(|p| p.port == 3775).map(|p| p.url.clone());
            url.is_some_and(|u| u == m.record().keepalive_url)
                && m.watchdog_status().is_some_and(|w| w.keepalive.failures == 0)
        })
        .await?;
        let new_url = m.record().keepalive_url;
        println!("      URL {} (was {}): the watchdog pings it again", if new_url == old_url { "unchanged" } else { "new" }, if new_url == old_url { "the same" } else { "another" });
        step("M3: keepalive port made again, watchdog pings OK", t);

        // M4: Agent37 refuses the resize (the stand-in answers 409 instance_limit_reached).
        let t = Instant::now();
        interposer.fail_resize.store(true, Ordering::SeqCst);
        let starting = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let watcher = tokio::spawn({
            let (mut power, starting) = (m.subscribe_power(), starting.clone());
            async move {
                while power.changed().await.is_ok() {
                    if *power.borrow_and_update() == Power::Starting {
                        starting.store(true, Ordering::SeqCst);
                    }
                }
            }
        });
        m.resize("large").await?;
        wait_for("the resize refused", Duration::from_secs(180), async || interposer.resizes_refused.load(Ordering::SeqCst) > 0).await?;
        // Idle with T3 Code's poll every 5 s: before the fix each poll asked again.
        tokio::time::sleep(Duration::from_secs(45)).await;
        let asked = interposer.resizes_refused.load(Ordering::SeqCst);
        let told = notices.lock().unwrap().iter().filter(|n| n.contains("could not be resized")).count();
        watcher.abort();
        println!("      resize asked {asked} time(s) in 45 s, told {told} time(s), shown waking: {}", starting.load(Ordering::SeqCst));
        ensure!(asked == 1 && told == 1 && !starting.load(Ordering::SeqCst), "the refused resize was retried or shown");
        interposer.fail_resize.store(false, Ordering::SeqCst);
        m.resize("small").await?;
        step("M4: refused resize asked once, told once, never shown waking", t);
        m.keep_awake(Some(0)).await?;

        // M1: the sleep call fails.
        let t = Instant::now();
        let port = m.record().local_port;
        let code = m.auth.new_pairing_code();
        let http = reqwest::Client::new();
        let paired: Value = http
            .post(format!("http://localhost:{port}/oauth/token"))
            .form(&[("subject_token", code.as_str())])
            .send()
            .await?
            .json()
            .await?;
        let token = paired["access_token"].as_str().context("no access token")?.to_owned();
        let mut ws = open_socket(port, &token).await?;
        let config = rpc(&mut ws, "1", "server.getConfig").await?;
        ensure!(config["exit"]["_tag"] == "Success", "getConfig {config}");
        interposer.fail_sleep.store(true, Ordering::SeqCst);
        m.sleep_now().await?;
        wait_for("the sleep call refused", Duration::from_secs(180), async || interposer.refused.load(Ordering::SeqCst) > 0).await?;
        wait_for("up again, drained", Duration::from_secs(120), async || m.power() == Power::Running && m.is_quiet()).await?;
        let drained_at = Instant::now();
        println!("      sleep call refused {} times; the machine is up and drained", interposer.refused.load(Ordering::SeqCst));
        step("M1: drain, sleep call refused", t);
        let t = Instant::now();
        wait_for("Agent37's own sleep", Duration::from_secs(540), async || {
            a37.instance(&id).await.ok().flatten().is_some_and(|i| i.status == t337_lib::agent37::Status::Sleeping)
        })
        .await?;
        println!("      Agent37 put it to sleep {:.0} s after the failed call", drained_at.elapsed().as_secs_f64());
        wait_for("the app sees it asleep", Duration::from_secs(60), async || m.power() == Power::Stopped).await?;
        ensure!(m.fresh_capture().is_some(), "the capture should stand in for the machine Agent37 put to sleep");
        ws.send(Message::text(json!({"_tag": "Ping"}).to_string())).await?;
        let pong = tokio::time::timeout(Duration::from_secs(5), ws.next()).await.context("no pong")?.context("socket closed")??;
        ensure!(pong.to_text().unwrap_or_default().contains("Pong"), "the socket answered {pong:?}");
        println!("      T3 Code's socket stayed open; sleep calls refused in all: {}", interposer.refused.load(Ordering::SeqCst));
        ensure!(!notices.lock().unwrap().iter().any(|n| n.contains("won't go to sleep")), "told it won't sleep");
        step("M1: Agent37's auto-sleep took it, socket parked", t);
        interposer.fail_sleep.store(false, Ordering::SeqCst);
        drop(ws);

        let t = Instant::now();
        app.delete_machine(&m, true).await?;
        wait_for("the VM deleted", Duration::from_secs(120), async || matches!(a37.instance(&id).await, Ok(None))).await?;
        step("delete: confirmed", t);
        *made = None;
        anyhow::Ok(())
    }
    .await;
    app.shutdown();
    result
}

async fn open_socket(port: u16, token: &str) -> Result<tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>> {
    let mut req = format!("ws://localhost:{port}/ws").into_client_request()?;
    req.headers_mut().insert("authorization", format!("Bearer {token}").parse()?);
    Ok(tokio_tungstenite::connect_async(req).await?.0)
}

/// One request on the socket; its Exit.
async fn rpc(
    ws: &mut tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>,
    id: &str,
    tag: &str,
) -> Result<Value> {
    ws.send(Message::text(json!({"_tag": "Request", "id": id, "tag": tag, "payload": {}, "headers": []}).to_string())).await?;
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let msg = tokio::time::timeout(deadline.saturating_duration_since(Instant::now()), ws.next()).await?.context("socket closed")??;
        if let Message::Text(text) = msg {
            let v: Value = serde_json::from_str(text.as_str())?;
            for v in v.as_array().cloned().unwrap_or_else(|| vec![v]) {
                if v["_tag"] == "Exit" && v["requestId"] == id {
                    return Ok(v);
                }
            }
        }
    }
}

async fn t3_pid(a37: &Client, id: &str) -> Result<String> {
    Ok(a37.exec_ok(id, "cat /root/.t337/t3.pid").await?.trim().to_owned())
}

/// Deletes what this run made, and checks nothing of it is left.
async fn cleanup(a37: &Client, made: Option<&str>) {
    if let Some(id) = made {
        match a37.delete_instance(id).await {
            Ok(()) => println!("cleanup: deleted {id}"),
            Err(e) => println!("cleanup: deleting {id} FAILED: {e:#}"),
        }
    }
    match a37.instances_of(TAG).await {
        Ok(left) => {
            let ours: Vec<_> = left.iter().filter(|i| i.name.as_deref().is_some_and(|n| n.contains(PREFIX))).map(|i| i.id.clone()).collect();
            println!("cleanup: {} of this test's instances left {ours:?}", ours.len());
        }
        Err(e) => println!("cleanup: listing FAILED: {e:#}"),
    }
}
