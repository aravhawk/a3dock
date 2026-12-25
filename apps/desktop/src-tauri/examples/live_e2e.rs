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
const PREFIX: &str = "t337-dev-p3-";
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
    let before = a37.billing().await?.balance_usd;
    println!("balance before: ${before:.6}");
    let data = std::env::temp_dir().join(format!("t337-live-e2e-{}", random(6)));
    std::fs::create_dir_all(&data)?;
    let mut made: Option<String> = None;
    let result = run(&a37, &data, &mut made).await;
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
