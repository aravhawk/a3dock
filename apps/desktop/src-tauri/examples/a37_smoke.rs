//! Live end-to-end check of the Agent37 platform layer against the real API. Costs a few cents.
//!
//!   T337_AGENT37_KEY=sk_live_... cargo run --example a37_smoke
//!
//! Creates one small VM (`t337-dev-p1-*`, metadata `app: t337-dev`), runs exec, a job, an upload,
//! sleep and wake, a disk resize, a snapshot, SSH through this binary's own tunnel and a port
//! forward, then deletes everything it created, and only that, even when a step fails. It serves
//! as its own ProxyCommand (`a37_smoke tunnel <host>`) unless `A37_SMOKE_TUNNEL_EXE` names the
//! app's binary. `A37_SMOKE_PROBE_ONLY=1` stops after the exec size probe.

use anyhow::{bail, ensure, Context, Result};
use sha2::{Digest, Sha256};
use std::time::{Duration, Instant};
use t337_lib::agent37::{self, Client, NewInstance, Resize, Resources, Status};
use t337_lib::keychain::KEY_ENV;
use t337_lib::ssh::Ssh;

/// What this run made, for cleanup.
#[derive(Default)]
struct Made {
    instance: Option<String>,
    template: Option<String>,
    ssh_key: Option<String>,
}

fn step(name: &str, started: Instant) {
    println!("  ok  {name:<48} {:>7.2} s", started.elapsed().as_secs_f64());
}

fn random(n: usize) -> String {
    use rand::Rng;
    let mut rng = rand::thread_rng();
    (0..n).map(|_| char::from(b"abcdefghijklmnopqrstuvwxyz0123456789"[rng.gen_range(0..36)])).collect()
}

fn main() -> Result<()> {
    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    if args.first().is_some_and(|a| a == "tunnel") {
        std::process::exit(t337_lib::ssh::tunnel_main(&args[1..]));
    }
    tracing_subscriber::fmt().with_env_filter(std::env::var("RUST_LOG").unwrap_or_else(|_| "warn".into())).init();
    tokio::runtime::Runtime::new()?.block_on(run_all())
}

async fn run_all() -> Result<()> {
    let key = std::env::var(KEY_ENV).context("set T337_AGENT37_KEY")?;
    let a37 = Client::new(&key)?;
    let data = std::env::temp_dir().join(format!("t337-a37-smoke-{}", random(6)));
    std::fs::create_dir_all(&data)?;
    let before = a37.billing().await?.balance_usd;
    println!("balance before: ${before:.6}");
    let mut made = Made::default();
    let result = run(&a37, &data, &mut made).await;
    if let Err(e) = &result {
        println!("FAILED: {e:#}");
    }
    cleanup(&a37, &made).await;
    let _ = std::fs::remove_dir_all(&data);
    let after = a37.billing().await?.balance_usd;
    println!("balance after:  ${after:.6} (spent ${:.6}; compute settles within 2 h)", before - after);
    result
}

async fn run(a37: &Client, data: &std::path::Path, made: &mut Made) -> Result<()> {
    let tag = random(8);
    let name = format!("t337-dev-p1-{tag}");

    let t = Instant::now();
    let mut new = NewInstance::vm("agent37-ubuntu", Resources { cpu: 2, memory: 4, disk: 10 });
    new.name = Some(name.clone());
    new.metadata = Some(serde_json::json!({"app": "t337-dev"}));
    let vm = a37.create_instance(&new, &format!("t337-dev-p1-{tag}")).await?;
    made.instance = Some(vm.id.clone());
    let id = vm.id.as_str();
    ensure!(vm.status == Status::Running, "created {}", vm.status);
    step(&format!("create {id}"), t);
    ensure!(a37.instances_of("t337-dev").await?.iter().any(|i| i.id == id), "not listed");

    let t = Instant::now();
    let out = a37.exec_ok(id, &agent37::bash("x=agent37; echo ${x:0:5} $(whoami) $HOME")).await?;
    ensure!(out.trim() == "agent root /root", "exec said {out:?}");
    step("exec (bash via sh)", t);

    let t = Instant::now();
    let probe = |n: usize| format!(": {}; echo ok", "a".repeat(n));
    for kib in [200, 720, 990, 1100] {
        let said = match a37.exec(id, &probe(kib * 1024)).await {
            Ok(r) => format!("exit {:?} {}", r.exit_code, r.said()),
            Err(e) => format!("{e:#}"),
        };
        println!("      one {kib} KiB command: {said}");
    }
    step("probe the per-command size limit", t);
    if std::env::var_os("A37_SMOKE_PROBE_ONLY").is_some() {
        return Ok(());
    }

    let t = Instant::now();
    let mut job = a37.start_job(id, "echo starting; sleep 1; echo 'Open https://example.com/device?code=T337 to sign in'; sleep 300").await?;
    let url = tokio::time::timeout(Duration::from_secs(30), job.next_url()).await??;
    ensure!(url.as_deref() == Some("https://example.com/device?code=T337"), "job url {url:?}");
    step("job: follow to its URL", t);
    let t = Instant::now();
    job.kill().await?;
    let ended = tokio::time::timeout(Duration::from_secs(30), job.exit_code()).await?;
    ensure!(ended.is_err(), "a killed job reported an exit code");
    job.remove().await?;
    step("job: kill, and see it gone", t);
    let t = Instant::now();
    let failing = a37.start_job(id, "echo working; echo 'it broke' >&2; exit 3").await?;
    let err = tokio::time::timeout(Duration::from_secs(30), failing.wait()).await?.unwrap_err();
    ensure!(err.to_string() == "it broke", "job failure said {err}");
    step("job: a failure says its stderr", t);

    let t = Instant::now();
    let bytes: Vec<u8> = (0..1_500_000).map(|_| rand::random::<u8>()).collect();
    let path = "/root/.t337/smoke/blob.bin";
    a37.upload(id, &bytes, path, 0o600).await?;
    let remote = a37.exec_ok(id, &format!("sha256sum {path} | cut -d' ' -f1; stat -c %a {path}")).await?;
    let local: String = Sha256::digest(&bytes).iter().map(|b| format!("{b:02x}")).collect();
    ensure!(remote.split_whitespace().collect::<Vec<_>>() == [local.as_str(), "600"], "uploaded file differs: {remote}");
    step("upload 1.5 MB, sha256 and mode match", t);

    let t = Instant::now();
    let sleeper = a37.exec_background(id, "sleep 100000").await?;
    let ack = a37.sleep(id).await?;
    ensure!(ack.status == Status::Sleeping, "sleep answered {}", ack.status);
    step("sleep", t);
    let asleep = a37.instance(id).await?.context("instance gone")?;
    ensure!(asleep.status == Status::Sleeping && asleep.slept_at.is_some(), "reads {} after sleep", asleep.status);
    let t = Instant::now();
    let ack = a37.start(id).await?;
    ensure!(ack.status == Status::Running, "start answered {}", ack.status);
    a37.exec_ok(id, &format!("kill -0 {sleeper}")).await.context("a process didn't survive sleep")?;
    step("wake with start; a process survived", t);

    let t = Instant::now();
    let resized = a37.resize(id, &Resize { disk: Some(12), ..Default::default() }).await?;
    println!("      resize answered {} (still updating: {})", resized.ack.status, resized.still_updating);
    wait_running(a37, id).await?;
    let df = wait_exec(a37, id, "df -BG --output=size /root | tail -1").await?;
    ensure!(df.trim() == "12G", "disk after resize: {df}");
    step("resize disk 10 -> 12 GB, usable", t);

    let t = Instant::now();
    let template = format!("t337-dev-p1-{}", random(8));
    made.template = Some(template.clone());
    let saved = a37.snapshot(id, &template, Some("t337 dev smoke")).await?;
    println!("      snapshot answered {:?}", saved.status);
    loop {
        let t = a37.template(&template).await?.context("template gone")?;
        if t.is_ready() {
            println!("      ready: revision {:?}, {} bytes", t.revision, t.snapshot_bytes());
            break;
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
    a37.delete_template(&template).await?;
    ensure!(a37.template(&template).await?.is_none(), "template still there");
    made.template = None;
    step("snapshot to a template, ready, deleted", t);

    // The app's own binary when given (`t337 tunnel %h`), else this one.
    let exe = std::env::var_os("A37_SMOKE_TUNNEL_EXE").map_or_else(std::env::current_exe, |p| Ok(p.into()))?;
    println!("      tunnel: {}", exe.display());
    let ssh = Ssh::new(a37.clone(), data)?.with_tunnel_exe(exe);
    let t = Instant::now();
    let key = ssh.ensure_key().await?;
    made.ssh_key = Some(key.id.clone());
    ensure!(ssh.ensure_key().await?.id == key.id, "a second ensure_key registered again");
    step(&format!("register this computer's key {}", key.fingerprint), t);
    let t = Instant::now();
    ssh.wait_until_reachable(id, Duration::from_secs(300)).await?;
    step("wait for the key to reach the running VM", t);
    let t = Instant::now();
    let said = ssh.run_ok(id, "echo ok").await?;
    ensure!(said.trim() == "ok", "ssh said {said:?}");
    step("ssh <id> 'echo ok' through the Rust tunnel", t);

    let t = Instant::now();
    let pulled = ssh.run_ok(id, "head -c 15000000 /dev/urandom | base64 -w0").await?;
    ensure!(pulled.len() == 20_000_000, "pulled {} bytes", pulled.len());
    step("ssh: 20 MB of output down the tunnel", t);
    let t = Instant::now();
    let mut up = ssh.command(id);
    up.arg("--").arg("sha256sum | cut -d' ' -f1").stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped());
    let mut child = up.spawn()?;
    let mut stdin = child.stdin.take().context("no stdin")?;
    let blob = bytes.repeat(7);
    let sent = blob.clone();
    let writer = tokio::spawn(async move {
        use tokio::io::AsyncWriteExt;
        stdin.write_all(&sent).await
    });
    let out = child.wait_with_output().await?;
    writer.await??;
    let local: String = Sha256::digest(&blob).iter().map(|b| format!("{b:02x}")).collect();
    ensure!(String::from_utf8_lossy(&out.stdout).trim() == local, "sha256 over ssh stdin differs");
    step("ssh: 10.5 MB up the tunnel, sha256 matches", t);

    let t = Instant::now();
    let server = a37
        .start_job(id, "mkdir -p /tmp/www && echo t337-forward > /tmp/www/index.html && cd /tmp/www && exec python3 -m http.server 8765 --bind 127.0.0.1")
        .await?;
    wait_exec(a37, id, "curl -fsS http://127.0.0.1:8765/").await?;
    let forward = ssh.forward(id, 8765).await?;
    let body = reqwest::get(format!("http://127.0.0.1:{}/", forward.local_port())).await?.text().await?;
    ensure!(body.trim() == "t337-forward", "forward served {body:?}");
    drop(forward);
    server.kill().await?;
    server.remove().await?;
    step("forward a VM loopback port here", t);
    Ok(())
}

async fn wait_running(a37: &Client, id: &str) -> Result<()> {
    for _ in 0..120 {
        if a37.instance(id).await?.is_some_and(|i| i.status == Status::Running) {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    bail!("{id} never read running")
}

/// Runs `command` until it succeeds, as right after a boot.
async fn wait_exec(a37: &Client, id: &str, command: &str) -> Result<String> {
    let mut last = None;
    for _ in 0..60 {
        match a37.exec_ok(id, command).await {
            Ok(out) => return Ok(out),
            Err(e) => last = Some(e),
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    Err(last.unwrap_or_else(|| anyhow::anyhow!("never ran")))
}

async fn cleanup(a37: &Client, made: &Made) {
    if let Some(key) = &made.ssh_key {
        report("delete ssh key", a37.delete_ssh_key(key).await);
    }
    if let Some(name) = &made.template {
        report("delete template", a37.delete_template(name).await);
    }
    if let Some(id) = &made.instance {
        report(&format!("delete {id}"), a37.delete_instance(id).await);
        let gone = a37.instance(id).await.map(|i| i.is_none());
        println!("      {id} gone: {gone:?}");
    }
}

fn report(what: &str, r: Result<()>) {
    match r {
        Ok(()) => println!("  ok  {what}"),
        Err(e) => println!("  !!  {what}: {e:#}"),
    }
}
