//! Live check of the base env manager against the real Agent37 API. Costs a few cents.
//!
//!   T337_AGENT37_KEY=sk_live_... cargo run --example baseenv_smoke
//!
//! Sets up a base env, runs each sign-in up to its page and cancels it, saves it as a template,
//! edits it from that template, saves again, discards one mid-setup and deletes the template. No
//! account is signed in to. Its VMs are `t337-dev-p4-*` with `metadata.app: t337-dev`. It deletes
//! everything it created, and only that, even when a step fails. It serves as its own SSH
//! ProxyCommand (`baseenv_smoke tunnel <host>`). Port 1455 (Codex's callback) must be free here.

use anyhow::{bail, ensure, Context, Result};
use futures_util::future::BoxFuture;
use futures_util::FutureExt;
use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use t337_lib::agent37::{self, Client, TemplateStatus};
use t337_lib::baseenv::*;
use t337_lib::keychain::KEY_ENV;
use t337_lib::ssh::Ssh;

const APP: &str = "t337-dev";
const PREFIX: &str = "t337-dev-p4-";

/// Everything this run made, by exact name, for cleanup.
#[derive(Default)]
struct Made {
    keys: BTreeSet<String>,
    instances: BTreeSet<String>,
    templates: BTreeSet<String>,
}

/// `Persist` in a file, noting every name that passes through.
struct Recording {
    file: JsonFile,
    made: Arc<Mutex<Made>>,
}

impl Persist for Recording {
    fn load(&self) -> Result<Persisted> {
        self.file.load()
    }

    fn save(&self, state: &Persisted) -> Result<()> {
        {
            let mut made = self.made.lock().unwrap();
            if let Some(r) = &state.base_env {
                made.keys.insert(r.key.clone());
                made.instances.extend(r.instance_id.clone());
                made.templates.extend(r.saving.clone());
            }
            made.templates.extend(state.template.iter().map(|t| t.name.clone()));
            made.templates.extend(state.stale_templates.iter().cloned());
        }
        self.file.save(state)
    }
}

/// `Ssh`, noting which callback ports were forwarded.
struct Spy {
    ssh: Ssh,
    ports: Arc<Mutex<Vec<u16>>>,
}

impl Forwarder for Spy {
    fn prepare(&self) -> BoxFuture<'_, Result<()>> {
        Forwarder::prepare(&self.ssh)
    }

    fn forward<'a>(&'a self, instance: &'a str, port: u16) -> BoxFuture<'a, Result<Box<dyn Send>>> {
        async move {
            let forward = Forwarder::forward(&self.ssh, instance, port).await?;
            self.ports.lock().unwrap().push(port);
            Ok(forward)
        }
        .boxed()
    }
}

struct Harness {
    a37: Client,
    ssh: Ssh,
    data: std::path::PathBuf,
    made: Arc<Mutex<Made>>,
    ports: Arc<Mutex<Vec<u16>>>,
    pages: Arc<Mutex<Vec<String>>>,
}

impl Harness {
    /// A manager on the same persisted file, as after a relaunch.
    fn manager(&self) -> Result<BaseEnv> {
        let persist = Recording { file: JsonFile(self.data.join("baseenv.json")), made: self.made.clone() };
        let forwarder = Spy { ssh: self.ssh.clone(), ports: self.ports.clone() };
        let pages = self.pages.clone();
        let options = Options { app: APP.into(), prefix: PREFIX.into(), ..Options::default() };
        BaseEnv::with_options(
            self.a37.clone(),
            Arc::new(forwarder),
            Arc::new(persist),
            || {},
            move |url| {
                pages.lock().unwrap().push(url.to_owned());
                Ok(())
            },
            options,
        )
    }
}

fn step(name: &str, started: Instant) {
    println!("  ok  {name:<60} {:>7.2} s", started.elapsed().as_secs_f64());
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
    let data = std::env::temp_dir().join(format!("t337-baseenv-smoke-{}", random(6)));
    std::fs::create_dir_all(&data)?;
    let ssh = Ssh::new(a37.clone(), &data)?.with_tunnel_exe(std::env::current_exe()?);
    let before = a37.billing().await?.balance_usd;
    println!("balance before: ${before:.6}");
    let h = Arc::new(Harness {
        a37: a37.clone(),
        ssh,
        data: data.clone(),
        made: Default::default(),
        ports: Default::default(),
        pages: Default::default(),
    });
    // In a task, so a panic still reaches the cleanup; with a limit, so nothing bills forever.
    let task = h.clone();
    let mut running = tokio::spawn(async move { run(&task).await });
    let result = tokio::select! {
        done = &mut running => done.context("the run panicked").and_then(|r| r),
        _ = tokio::time::sleep(Duration::from_secs(20 * 60)) => Err(anyhow::anyhow!("the run took over 20 minutes")),
        _ = tokio::signal::ctrl_c() => Err(anyhow::anyhow!("interrupted")),
    };
    running.abort();
    if let Err(e) = &result {
        println!("FAILED: {e:#}");
        // Let operations still running in their own tasks record what they make.
        tokio::time::sleep(Duration::from_secs(20)).await;
    }
    let clean = cleanup(&h).await;
    let _ = std::fs::remove_dir_all(&data);
    let after = a37.billing().await?.balance_usd;
    println!("balance after:  ${after:.6} (spent ${:.6}; compute settles within 2 h)", before - after);
    usage(&h).await?;
    result.and(clean)
}

/// The base env VM, once ready with every step checked and none done.
fn expect_fresh(env: &BaseEnv, from_template: bool) -> Result<BaseEnvView> {
    let view = env.view().0.context("no base env")?;
    ensure!(view.state == EnvState::Ready, "state {:?}: {}", view.state, view.detail);
    ensure!(view.from_template == from_template, "fromTemplate {}", view.from_template);
    let done: Vec<_> = view.steps.iter().map(|s| s.done).collect();
    ensure!(done == [Some(false); 4], "steps read {done:?}");
    Ok(view)
}

/// Runs a sign-in until its page is up, checks it, cancels it and sees it gone.
async fn sign_in_and_cancel(h: &Harness, env: &BaseEnv, id: &str, which: StepId) -> Result<()> {
    let t = Instant::now();
    h.pages.lock().unwrap().clear();
    h.ports.lock().unwrap().clear();
    let running = tokio::spawn({
        let env = env.clone();
        async move { env.step(which).await }
    });
    let login = loop {
        if let Some(login) = env.view().0.and_then(|v| v.login)
            && login.phase == LoginPhase::Browser
        {
            break login;
        }
        if running.is_finished() {
            bail!("{which:?} ended before showing its page: {:?}", running.await?);
        }
        ensure!(t.elapsed() < Duration::from_secs(400), "{which:?} showed no page");
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    let url = login.url.clone().context("no address in the view")?;
    ensure!(h.pages.lock().unwrap().as_slice() == [url.clone()], "the page was not opened exactly once");
    let parsed = url::Url::parse(&url)?;
    step(&format!("{which:?}: page at {}{} shown", parsed.host_str().unwrap_or("?"), parsed.path()), t);
    if which == StepId::Github {
        let code = login.code.context("no device code")?;
        ensure!(code.len() == 9 && code.as_bytes()[4] == b'-', "odd device code shape");
        ensure!(h.ports.lock().unwrap().is_empty(), "GitHub forwarded a port");
    } else {
        let ports = h.ports.lock().unwrap().clone();
        ensure!(ports.len() == 1, "{which:?} forwarded {ports:?}");
        // The CLI's own callback server answers through the forward (a bare request signs in to
        // nothing).
        let t = Instant::now();
        let answer = reqwest::Client::new()
            .get(format!("http://127.0.0.1:{}/t337-probe", ports[0]))
            .timeout(Duration::from_secs(20))
            .send()
            .await
            .with_context(|| format!("{which:?}'s callback port {} did not answer through the forward", ports[0]))?;
        step(&format!("{which:?}: callback port {} answers HTTP {} here", ports[0], answer.status().as_u16()), t);
    }
    let t = Instant::now();
    env.cancel_login();
    let done = tokio::time::timeout(Duration::from_secs(120), running).await???;
    ensure!(!done, "a cancelled {which:?} step reported done");
    ensure!(env.view().0.is_some_and(|v| v.state == EnvState::Ready && v.login.is_none()), "not ready after cancel");
    no_leftovers(h, id).await?;
    let port = h.ports.lock().unwrap().first().copied();
    if let Some(port) = port {
        ensure!(port_closes(port).await, "port {port} still forwarded");
    }
    step(&format!("{which:?}: cancel leaves no process, job file or forward"), t);
    Ok(())
}

async fn port_closes(port: u16) -> bool {
    for _ in 0..50 {
        if tokio::net::TcpStream::connect(("127.0.0.1", port)).await.is_err() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    false
}

/// No sign-in process, listener or job file on the VM.
async fn no_leftovers(h: &Harness, id: &str) -> Result<()> {
    let left = h
        .a37
        .exec_ok(
            id,
            "ps -A -o args= | grep -E 'gh auth|claude auth|codex login|tools\\.sh login|script -qfec|net\\.createServer' | grep -v grep; \
             ls -A /root/.t337/jobs 2>/dev/null; true",
        )
        .await?;
    ensure!(left.trim().is_empty(), "left on the VM:\n{left}");
    Ok(())
}

/// What a snapshot of the VM would mostly hold: `/root`'s big folders, in MB.
async fn disk_use(h: &Harness, id: &str) -> Result<()> {
    let used = h
        .a37
        .exec_ok(id, "df -BM --output=used / /root | tail -2; du -xm --max-depth=3 /root 2>/dev/null | awk '$1>2' | sort -rn | head -14")
        .await?;
    println!("      MB used (/, /root, then folders): {}", used.split_whitespace().collect::<Vec<_>>().join(" "));
    Ok(())
}

/// Saves, watching that the old template is there for as long as the new one isn't ready.
async fn save_watched(h: &Harness, env: &BaseEnv, old: Option<&str>) -> Result<TemplateRecord> {
    let t = Instant::now();
    let saving = tokio::spawn({
        let env = env.clone();
        async move { env.save().await }
    });
    let mut both_while_saving = 0;
    while !saving.is_finished() {
        if let Some(old) = old {
            // Old first: gone here and new not ready after would be a definite violation.
            let old_there = h.a37.template(old).await?.is_some();
            let new = h.made.lock().unwrap().templates.iter().find(|n| *n != old).cloned();
            if let Some(new) = new {
                let status = h.a37.template(&new).await?.and_then(|t| t.status);
                ensure!(old_there || status == Some(TemplateStatus::Ready), "old template gone while the new one is {status:?}");
                both_while_saving += usize::from(old_there && status != Some(TemplateStatus::Ready));
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    saving.await??;
    let record = env.template_record().context("no template recorded")?;
    let (base, template) = env.view();
    let template = template.context("no template view")?;
    ensure!(base.is_none() && env.instance_id().is_none(), "the base env is still there");
    ensure!(record.size_bytes > 0 && !record.snapshot_id.is_empty(), "no size or snapshot id: {record:?}");
    let remote = h.a37.template(&record.name).await?.context("the template is not on Agent37")?;
    ensure!(remote.is_ready() && remote.entrypoint.is_none(), "template {:?} {:?}", remote.status, remote.entrypoint);
    println!(
        "      {}: {} bytes, {:.3} GB, ${:.4}/month, disk {} GB",
        record.name, record.size_bytes, template.size_gb, template.monthly, template.disk_gb
    );
    step("save: snapshot ready, recorded, VM deleted", t);
    if let Some(old) = old {
        ensure!(h.a37.template(old).await?.is_none(), "the old template {old} is still there");
        println!("      seen {both_while_saving} times with the old template kept and the new one not ready");
    }
    Ok(record)
}

async fn gone(a37: &Client, id: &str) -> Result<bool> {
    Ok(a37.instance(id).await?.is_none_or(|i| matches!(i.status, agent37::Status::Deleted | agent37::Status::Deleting)))
}

async fn run(h: &Harness) -> Result<()> {
    let env = h.manager()?;

    // A fresh base env.
    let t = Instant::now();
    let starting = tokio::spawn({
        let env = env.clone();
        async move { env.start(false).await }
    });
    let mut detail = String::new();
    let mut since = Instant::now();
    while !starting.is_finished() {
        let now = env.view().0.map(|v| v.detail).unwrap_or_default();
        if now != detail {
            if !detail.is_empty() {
                step(&format!("  {detail}"), since);
            }
            (detail, since) = (now, Instant::now());
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    starting.await??;
    let view = expect_fresh(&env, false)?;
    let id = view.id.clone();
    step(&format!("start fresh: {id} ready, nothing signed in"), t);
    let vm = h.a37.instance(&id).await?.context("gone")?;
    ensure!(!vm.auto_sleep && vm.kind == "vm" && vm.resources.disk == 10 && vm.belongs_to(APP), "VM is {vm:?}");
    let versions = h
        .a37
        .exec_ok(&id, "bash -lc 'gh --version | head -1; claude --version; codex --version; command -v ssh-keygen; ls -d /root/.t3 2>/dev/null; true'")
        .await?;
    println!("      {}", versions.trim().replace('\n', " | "));
    ensure!(versions.contains("gh version") && versions.contains("codex-cli") && !versions.contains("/root/.t3"), "tools: {versions}");

    let t = Instant::now();
    h.ssh.wait_until_reachable(&id, Duration::from_secs(180)).await?;
    let said = h.ssh.run_ok(&id, "bash -lc 'command -v claude codex gh'").await?;
    ensure!(said.lines().count() == 3, "a login shell over SSH finds {said:?}");
    step("SSH (Open terminal) reaches it; tools on a login PATH", t);

    let t = Instant::now();
    let refused = env.step(StepId::Ssh).await.map(|_| ()).err().context("the SSH step ran without GitHub")?;
    ensure!(refused.to_string() == "Sign in to GitHub first", "refused with {refused:#}");
    step("ssh step refused without GitHub", t);

    for which in [StepId::Github, StepId::Claude, StepId::Codex] {
        sign_in_and_cancel(h, &env, &id, which).await?;
    }
    expect_fresh(&env, false)?;

    // A relaunch in the middle of a sign-in.
    let t = Instant::now();
    let running = tokio::spawn({
        let env = env.clone();
        async move { env.step(StepId::Claude).await }
    });
    while env.view().0.and_then(|v| v.login).is_none_or(|l| l.phase != LoginPhase::Browser) {
        ensure!(!running.is_finished() && t.elapsed() < Duration::from_secs(200), "claude showed no page");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let relaunched = h.manager()?;
    relaunched.resume_on_launch().await?;
    let ended = tokio::time::timeout(Duration::from_secs(60), running).await??;
    ensure!(ended.is_err(), "the old sign-in reported {ended:?} after being stopped");
    expect_fresh(&relaunched, false)?;
    ensure!(relaunched.instance_id().as_deref() == Some(id.as_str()), "resume found another VM");
    no_leftovers(h, &id).await?;
    step("resume on launch: adopts the VM, stops the leftover sign-in", t);
    let env = relaunched;

    // What a save must drop, and what it must keep.
    h.a37
        .exec_ok(
            &id,
            "mkdir -p /root/.t3 /root/.t337/jobs /root/bin && echo x > /root/.t3/marker && echo x > /root/.t337/jobs/old.log && \
             echo secret > /root/.bash_history && echo secret > /root/.python_history && echo x > /tmp/t337-marker && \
             echo keep > /root/keep.txt && echo keep > /root/bin/mine",
        )
        .await?;
    disk_use(h, &id).await?;
    let first = save_watched(h, &env, None).await?;
    ensure!(gone(&h.a37, &id).await?, "the VM {id} is still there");

    // Editing it.
    let t = Instant::now();
    env.start(true).await?;
    let view = expect_fresh(&env, true)?;
    let edit = view.id.clone();
    step(&format!("start from the template: {edit} ready"), t);
    let found = h
        .a37
        .exec_ok(
            &edit,
            "for p in /root/keep.txt /root/bin/mine /root/.t3 /root/.t337/jobs/old.log /root/.bash_history /root/.python_history /tmp/t337-marker; \
             do [ -e $p ] && echo $p; done; grep -l t337-boot /usr/local/bin/agent37-entrypoint.sh 2>/dev/null; \
             bash -lc 'command -v gh claude codex ssh-keygen' | wc -l",
        )
        .await?;
    ensure!(
        found.split_whitespace().collect::<Vec<_>>() == ["/root/keep.txt", "/root/bin/mine", "4"],
        "after cleanup and the template, the VM has: {found}"
    );
    println!("      user files and tools kept; T3 marker, job log, histories and temp file gone");
    disk_use(h, &edit).await?;
    let second = save_watched(h, &env, Some(&first.name)).await?;
    ensure!(second.name != first.name, "the same name");
    ensure!(gone(&h.a37, &edit).await?, "the VM {edit} is still there");

    // Discard while still setting up.
    let t = Instant::now();
    let starting = tokio::spawn({
        let env = env.clone();
        async move { env.start(false).await }
    });
    while !env.view().0.is_some_and(|v| v.detail.starts_with("Installing")) {
        ensure!(!starting.is_finished() && t.elapsed() < Duration::from_secs(120), "no install seen");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let dropped = env.instance_id().context("no VM id")?;
    env.discard().await?;
    starting.await??;
    ensure!(env.view().0.is_none() && gone(&h.a37, &dropped).await?, "discard left {dropped}");
    ensure!(env.template_record() == Some(second.clone()), "discard touched the template");
    step("discard during setup: VM deleted, template kept", t);

    let t = Instant::now();
    env.delete_template().await?;
    ensure!(env.view().1.is_none() && h.a37.template(&second.name).await?.is_none(), "template still there");
    step("delete the template", t);
    Ok(())
}

/// Deletes what is left of this run's resources, and checks none remain.
async fn cleanup(h: &Harness) -> Result<()> {
    let (keys, mut instances, templates) = {
        let made = h.made.lock().unwrap();
        (made.keys.clone(), made.instances.clone(), made.templates.clone())
    };
    let mine = |i: &agent37::Instance| i.meta("key").is_some_and(|k| keys.contains(k));
    instances.extend(h.a37.instances().await?.iter().filter(|i| mine(i)).map(|i| i.id.clone()));
    let mut left = Vec::new();
    for id in &instances {
        if !gone(&h.a37, id).await? {
            println!("      cleaning up instance {id}");
            if let Err(e) = h.a37.delete_instance(id).await {
                left.push(format!("instance {id}: {e:#}"));
            }
        }
    }
    for name in &templates {
        if h.a37.template(name).await?.is_some() {
            println!("      cleaning up template {name}");
            if let Err(e) = h.a37.delete_template(name).await {
                left.push(format!("template {name}: {e:#}"));
            }
        }
    }
    // The key pair was made for this run, so its registration is this run's.
    if h.ssh.key_path().is_file() {
        let fp = t337_lib::ssh::fingerprint(&h.ssh.public_key().await?).context("unreadable key")?;
        if let Some(key) = h.a37.ssh_key_by_fingerprint(&fp).await? {
            h.a37.delete_ssh_key(&key.id).await?;
        }
        if h.a37.ssh_key_by_fingerprint(&fp).await?.is_some() {
            left.push(format!("ssh key {fp}"));
        }
    }
    for i in h.a37.instances().await? {
        if (instances.contains(&i.id) || mine(&i)) && !matches!(i.status, agent37::Status::Deleted | agent37::Status::Deleting) {
            left.push(format!("instance {} ({})", i.id, i.status));
        }
    }
    left.extend(h.a37.templates().await?.into_iter().filter(|t| templates.contains(&t.name)).map(|t| format!("template {}", t.name)));
    ensure!(left.is_empty(), "LEFT BEHIND: {left:?}");
    println!(
        "  ok  nothing of this run is left ({} VMs, {} templates, 1 SSH key)",
        instances.len(),
        templates.len()
    );
    Ok(())
}

/// What Agent37 has billed this run's VMs so far.
async fn usage(h: &Harness) -> Result<()> {
    let today = chrono::Utc::now().date_naive();
    let usage = h.a37.usage(today.pred_opt().unwrap_or(today), today).await?;
    let ids = h.made.lock().unwrap().instances.clone();
    let micros: i64 = ids.iter().filter_map(|id| usage.row(id)).map(|r| r.total_micros).sum();
    println!("usage so far for this run's VMs: ${:.6}", micros as f64 / 1e6);
    Ok(())
}
