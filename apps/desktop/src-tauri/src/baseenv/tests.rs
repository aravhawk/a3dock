//! Against `FakeAgent37`, whose exec runs a stub `tools.sh` in a real local shell. Every path the
//! manager touches is under the fake's temp home: cleanup gets it as `$HOME` and as the root.

use super::*;
use crate::agent37::fake::{ExecReply, FakeAgent37};
use crate::agent37::{ExecResult, Resources, Status as VmStatus};
use axum::http::Method;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::time::Instant;

/// Behaves as tools.sh does, scripted by files under `$HOME/stub`.
pub(crate) const STUB: &str = r#"#!/usr/bin/env bash
H="$(cd "$(dirname "$0")/.." && pwd)"
S="$H/stub"
mkdir -p "$S"
echo "$*" >>"$S/calls"
wait_for() { while [ ! -e "$S/$1" ]; do sleep 0.05; done; }
case "$1" in
  install)
    [ -e "$S/fail-install-$2" ] && { echo "no network for $2" >&2; exit 1; }
    [ -e "$S/hold-install" ] && wait_for release-install
    [ -e "$S/slow-install" ] && sleep 30
    echo "{\"$2\":\"1.0\"}" ;;
  status)
    if [ -e "$S/status.json" ]; then cat "$S/status.json"; else
      echo '{"gh":{"signedIn":false,"account":null},"ssh":{"key":false,"publicKey":null,"onGitHub":null},"claude":{"signedIn":false,"account":null,"method":null},"codex":{"signedIn":false,"method":null}}'
    fi ;;
  ssh-key)
    [ -e "$S/fail-ssh" ] && { echo "adding the key to GitHub failed" >&2; exit 1; }
    echo "$2" >"$S/ssh-title"
    echo '{"publicKey":"x","added":true}' ;;
  login)
    case "$2" in
      gh) echo "A3DOCK_URL https://github.com/login/device"; echo "A3DOCK_CODE ABCD-1234" ;;
      claude) echo "A3DOCK_URL https://claude.com/oauth?redirect_uri=http%3A%2F%2Flocalhost%3A43327%2Fcallback"
        echo "A3DOCK_CALLBACK 43327"; echo "A3DOCK_RELAY 3776" ;;
      codex) echo "A3DOCK_URL https://auth.openai.com/oauth?redirect_uri=http%3A%2F%2F127.0.0.1%3A1455%2Fcb"
        echo "A3DOCK_CALLBACK 1455" ;;
    esac
    [ -e "$S/silent" ] && sleep 30
    # As a CLI under `script`: in a process group of its own, which the job's group kill misses.
    set -m
    sleep 30 >/dev/null 2>&1 &
    echo "$!" >"$S/cli.pid"
    set +m
    while [ ! -e "$S/approve" ] && [ ! -e "$S/deny" ]; do sleep 0.05; done
    kill "$(cat "$S/cli.pid")" 2>/dev/null
    [ -e "$S/deny" ] && { echo "authorization was denied" >&2; exit 1; }
    echo A3DOCK_DONE
    [ -e "$S/slow-finish" ] && sleep 1
    exit 0 ;;
esac
"#;

#[derive(Default)]
struct Memory(Mutex<Persisted>);

impl Persist for Memory {
    fn load(&self) -> Result<Persisted> {
        Ok(self.0.lock().unwrap().clone())
    }

    fn save(&self, state: &Persisted) -> Result<()> {
        *self.0.lock().unwrap() = state.clone();
        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct FakeForwarder {
    log: Arc<Mutex<Vec<String>>>,
    fail: AtomicBool,
}

struct Closes(Arc<Mutex<Vec<String>>>);

impl Drop for Closes {
    fn drop(&mut self) {
        self.0.lock().unwrap().push("closed".into());
    }
}

impl Forwarder for FakeForwarder {
    fn prepare(&self) -> BoxFuture<'_, Result<()>> {
        self.log.lock().unwrap().push("prepare".into());
        async { Ok(()) }.boxed()
    }

    fn forward<'a>(&'a self, _: &'a str, port: u16) -> BoxFuture<'a, Result<Box<dyn Send>>> {
        self.log.lock().unwrap().push(format!("forward {port}"));
        async move {
            if self.fail.load(Ordering::SeqCst) {
                bail!("port {port} is in use on this computer");
            }
            Ok(Box::new(Closes(self.log.clone())) as Box<dyn Send>)
        }
        .boxed()
    }
}

struct Setup {
    fake: FakeAgent37,
    env: BaseEnv,
    store: Arc<Memory>,
    forwarder: Arc<FakeForwarder>,
    opened: Arc<Mutex<Vec<String>>>,
    seen: Arc<Mutex<Vec<String>>>,
}

/// Everything under the fake's home, with the stub `tools.sh` and short waits.
pub(crate) fn options(fake: &FakeAgent37) -> Options {
    let home = fake.home().to_string_lossy().into_owned();
    Options {
        system_root: format!("{home}/sys"),
        home,
        tools: STUB.into(),
        url_timeout: Duration::from_secs(15),
        login_timeout: Duration::from_secs(30),
        snapshot_timeout: Duration::from_secs(20),
        snapshot_poll: Duration::from_millis(10),
        ..Options::default()
    }
}

async fn setup() -> Setup {
    setup_with(Persisted::default(), |_| {}).await
}

async fn setup_with(saved: Persisted, change: impl FnOnce(&mut Options)) -> Setup {
    let fake = FakeAgent37::start().await;
    let store = Arc::new(Memory(Mutex::new(saved)));
    let forwarder = Arc::new(FakeForwarder::default());
    let opened = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::new(Mutex::new(Vec::new()));
    let mut options = options(&fake);
    change(&mut options);
    let env = manager(&fake, &store, &forwarder, &opened, options);
    Setup { fake, env, store, forwarder, opened, seen }
}

fn manager(
    fake: &FakeAgent37,
    store: &Arc<Memory>,
    forwarder: &Arc<FakeForwarder>,
    opened: &Arc<Mutex<Vec<String>>>,
    options: Options,
) -> BaseEnv {
    let opened = opened.clone();
    let open = move |url: &str| {
        opened.lock().unwrap().push(url.to_owned());
        Ok(())
    };
    BaseEnv::with_options(fake.client(), forwarder.clone(), store.clone(), || {}, open, options).unwrap()
}

impl Setup {
    fn stub(&self) -> PathBuf {
        let dir = self.fake.home().join("stub");
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn touch(&self, name: &str) {
        std::fs::write(self.stub().join(name), "").unwrap();
    }

    fn calls_made(&self) -> String {
        std::fs::read_to_string(self.stub().join("calls")).unwrap_or_default()
    }

    fn view(&self) -> BaseEnvView {
        self.env.view().0.expect("a base env")
    }

    fn template_name(&self) -> String {
        self.env.template_record().expect("a template").name
    }

    fn persisted(&self) -> Persisted {
        self.store.load().unwrap()
    }

    fn done(&self) -> Vec<Option<bool>> {
        self.view().steps.iter().map(|s| s.done).collect()
    }

    /// Where `call` first appears in the fake's log.
    fn position(&self, call: &str) -> Option<usize> {
        self.fake.calls().iter().position(|c| c == call)
    }

    async fn until(&self, what: impl Fn(&Setup) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !what(self) {
            assert!(Instant::now() < deadline, "timed out; view {:?}; seen {:?}", self.env.view(), self.seen.lock().unwrap());
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    fn step_in_background(&self, step: StepId) -> tokio::task::JoinHandle<Result<bool>> {
        let env = self.env.clone();
        tokio::spawn(async move { env.step(step).await })
    }
}

fn alive(pid_file: &Path) -> bool {
    let pid = std::fs::read_to_string(pid_file).unwrap();
    let out = std::process::Command::new("ps").args(["-o", "stat=", "-p", pid.trim()]).output().unwrap();
    let stat = String::from_utf8_lossy(&out.stdout);
    !stat.trim().is_empty() && !stat.trim().starts_with('Z')
}

#[tokio::test]
async fn starts_a_fresh_base_env() {
    let s = setup().await;
    s.env.start(false).await.unwrap();
    let view = s.view();
    assert_eq!((view.state, view.detail.as_str(), view.from_template), (EnvState::Ready, "", false));
    assert_eq!(s.done(), [Some(false); 4]);
    let vm = s.fake.instance(&view.id).unwrap();
    assert_eq!(vm.template, "agent37-ubuntu");
    assert_eq!(vm.resources, Resources { cpu: 2, memory: 4, disk: 10 });
    assert_eq!((vm.kind.as_str(), vm.region.as_str(), vm.auto_sleep), ("vm", "us", false));
    assert_eq!((vm.meta("app"), vm.meta("role")), (Some("a3dock"), Some("baseenv")));
    assert!(vm.name.as_deref().unwrap().starts_with("a3dock-baseenv-"));
    assert_eq!(s.env.instance_id(), Some(view.id.clone()));
    let calls = s.calls_made();
    assert_eq!(calls.lines().collect::<Vec<_>>(), ["install gh", "install claude", "install codex", "install ssh-keygen", "status"]);
    assert_eq!(s.forwarder.log.lock().unwrap()[0], "prepare");
    assert!(s.persisted().base_env.unwrap().installed);
    let again = s.env.start(false).await.unwrap_err();
    assert!(again.to_string().contains("already have a base env"));
    assert_eq!(s.fake.instances().len(), 1);
}

#[tokio::test]
async fn saves_edits_and_replaces_the_template_only_once_the_new_one_is_ready() {
    let s = setup().await;
    s.env.start(false).await.unwrap();
    let first_vm = s.view().id;
    s.env.save().await.unwrap();
    let first = s.env.template_record().unwrap();
    assert!(first.name.starts_with("a3dock-base-"), "{}", first.name);
    assert_eq!((first.disk_gb, first.size_bytes), (10, 83_513_344));
    assert!(!first.snapshot_id.is_empty() && first.saved_at_ms > 0);
    assert!(s.env.view().0.is_none());
    assert!(s.fake.instance(&first_vm).is_none());
    assert!(s.persisted().base_env.is_none() && s.persisted().stale_templates.is_empty());

    s.env.start(true).await.unwrap();
    let view = s.view();
    assert!(view.from_template);
    let vm = s.fake.instance(&view.id).unwrap();
    assert_eq!(vm.template, first.name);
    assert_eq!(vm.meta("from"), Some(first.name.as_str()));

    s.env.save().await.unwrap();
    let second = s.template_name();
    assert_ne!(second, first.name);
    assert!(s.fake.template(&first.name).is_none() && s.fake.template(&second).is_some());
    assert!(s.fake.instances().is_empty());
    let calls = s.fake.calls();
    let ready = calls.iter().rposition(|c| *c == format!("GET /v1/templates/{second}")).unwrap();
    let old_gone = s.position(&format!("DELETE /v1/templates/{}", first.name)).unwrap();
    // The fake reads `saving` once, so the last read is the ready one.
    assert_eq!(calls.iter().filter(|c| **c == format!("GET /v1/templates/{second}")).count(), 2);
    assert!(ready < old_gone, "{calls:?}");
    assert!(old_gone < s.position(&format!("DELETE /v1/instances/{}", view.id)).unwrap());
}

fn template(name: &str) -> TemplateRecord {
    TemplateRecord { name: name.into(), snapshot_id: "snap".into(), disk_gb: 12, saved_at_ms: 1, size_bytes: 1_000_000_000 }
}

/// A setup with a saved template that Agent37 has.
async fn with_template() -> Setup {
    let s = setup().await;
    s.env.start(false).await.unwrap();
    s.env.save().await.unwrap();
    s
}

#[tokio::test]
async fn an_edit_keeps_the_disk_the_template_needs() {
    let fake_template = template("a3dock-base-old");
    let s = setup_with(Persisted { template: Some(fake_template), ..Default::default() }, |_| {}).await;
    let vm = s.fake.add_instance("agent37-ubuntu", Resources { cpu: 2, memory: 4, disk: 12 }, json!({}));
    s.fake.client().snapshot(&vm.id, "a3dock-base-old", None).await.unwrap();
    s.fake.client().template("a3dock-base-old").await.unwrap();
    s.env.start(true).await.unwrap();
    assert_eq!(s.fake.instance(&s.view().id).unwrap().resources.disk, 12);
}

#[tokio::test]
async fn an_edit_of_a_vanished_template_forgets_it() {
    let s = setup_with(Persisted { template: Some(template("a3dock-base-gone")), ..Default::default() }, |_| {}).await;
    let e = s.env.start(true).await.unwrap_err();
    assert!(e.to_string().contains("no longer has your template"), "{e}");
    assert!(s.env.view().1.is_none() && s.env.view().0.is_none());
    assert!(s.fake.instances().is_empty());
}

#[tokio::test]
async fn a_failed_save_keeps_the_old_template_and_the_base_env() {
    let s = with_template().await;
    let old = s.template_name();
    s.env.start(true).await.unwrap();
    let id = s.view().id;

    // The snapshot call is refused.
    s.fake.fail_next(Method::POST, "/snapshot", 400, "invalid_request");
    let e = s.env.save().await.unwrap_err();
    assert!(agent37::plain(&e).starts_with("saving your template: Agent37 refused"), "{}", agent37::plain(&e));
    assert_eq!((s.view().state, s.view().detail.as_str()), (EnvState::Ready, ""));
    assert_eq!(s.template_name(), old);

    // The snapshot fails on Agent37: the half-made template is deleted.
    let failed = json!({"name": "x", "scope": "workspace", "status": "failed"});
    s.fake.fail(Method::GET, "/templates/", 200, failed, 1);
    s.env.save().await.unwrap_err();
    assert_eq!(s.template_name(), old);
    assert!(s.fake.template(&old).is_some() && s.fake.instance(&id).is_some());
    let left = s.fake.client().templates().await.unwrap();
    assert_eq!(left.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), [old.as_str()]);
    assert!(s.persisted().stale_templates.is_empty() && s.persisted().base_env.unwrap().saving.is_none());

    // The cleanup removed tools.sh: a refresh puts it back.
    assert!(!s.fake.home().join(".a3dock/tools.sh").exists());
    s.env.refresh().await.unwrap();
    assert!(s.fake.home().join(".a3dock/tools.sh").exists());
    s.env.save().await.unwrap();
    assert!(s.fake.template(&old).is_none() && s.fake.instances().is_empty());
}

#[tokio::test]
async fn a_snapshot_that_never_gets_ready_keeps_the_old_template() {
    let s = setup_with(Persisted::default(), |o| o.snapshot_timeout = Duration::from_millis(100)).await;
    s.env.start(false).await.unwrap();
    s.env.save().await.unwrap();
    let old = s.template_name();
    s.env.start(true).await.unwrap();
    let saving = json!({"name": "x", "scope": "workspace", "status": "saving"});
    s.fake.fail(Method::GET, "/templates/", 200, saving, 1000);
    let e = s.env.save().await.unwrap_err();
    assert!(format!("{e:#}").contains("took too long"), "{e:#}");
    assert_eq!(s.template_name(), old);
    assert!(s.fake.template(&old).is_some());
}

#[tokio::test]
async fn a_failed_delete_of_the_old_template_is_retried() {
    let s = with_template().await;
    let old = s.template_name();
    s.env.start(true).await.unwrap();
    s.fake.fail_next(Method::DELETE, "/templates/", 400, "invalid_request");
    s.env.save().await.unwrap();
    assert_eq!(s.persisted().stale_templates, std::slice::from_ref(&old));
    assert_ne!(s.template_name(), old);
    s.env.refresh().await.unwrap();
    assert!(s.persisted().stale_templates.is_empty() && s.fake.template(&old).is_none());
}

#[tokio::test]
async fn a_saved_base_env_whose_vm_stays_can_be_discarded() {
    let s = setup().await;
    s.env.start(false).await.unwrap();
    s.fake.fail_next(Method::DELETE, "/instances/", 400, "invalid_request");
    let e = s.env.save().await.unwrap_err();
    assert!(e.to_string().contains("your template is saved"), "{e}");
    assert_eq!(s.view().state, EnvState::Failed);
    let saved = s.template_name();
    s.env.discard().await.unwrap();
    assert!(s.env.view().0.is_none() && s.fake.instances().is_empty());
    assert_eq!(s.template_name(), saved);
}

#[tokio::test]
async fn cleans_the_vm_before_the_snapshot() {
    let s = setup().await;
    s.env.start(false).await.unwrap();
    let home = s.fake.home().to_owned();
    let root = home.join("sys");
    let write = |path: PathBuf, text: &str| {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    let gone = [
        ".a3dock/jobs/gh.raw",
        ".a3dock/install-claude.log",
        ".t3/userdata/settings.json",
        ".local/bin/t3",
        ".bash_history",
        ".zsh_history",
        ".python_history",
        ".local/share/fish/fish_history",
        "sys/tmp/a3dock-provision-abc.sh",
        "sys/usr/local/bin/t3",
    ];
    for path in gone {
        write(home.join(path), "x");
    }
    let kept = [".ssh/id_ed25519", ".claude/.credentials.json", ".codex/auth.json", ".profile", ".local/bin/claude", "notes.txt"];
    for path in kept {
        write(home.join(path), "keep");
    }
    write(root.join("etc/machine-info"), "PRETTY_HOSTNAME=box\n");
    let entrypoint = root.join("usr/local/bin/agent37-entrypoint.sh");
    write(entrypoint.clone(), "#!/bin/bash\n[ ! -x /root/.a3dock/boot.sh ] || /root/.a3dock/boot.sh start || true # a3dock-boot\nexec dockerd\n");
    s.env.save().await.unwrap();
    for path in gone {
        assert!(!home.join(path).exists(), "{path} is left");
    }
    assert!(!home.join(".a3dock").exists(), ".a3dock is left");
    for path in kept {
        assert_eq!(std::fs::read_to_string(home.join(path)).unwrap(), "keep", "{path}");
    }
    assert!(!root.join("etc/machine-info").exists());
    assert_eq!(std::fs::read_to_string(entrypoint).unwrap(), "#!/bin/bash\nexec dockerd\n");
}

#[tokio::test]
async fn a_cleanup_that_leaves_t3_files_fails_the_save() {
    let s = setup().await;
    s.env.start(false).await.unwrap();
    s.fake.on_exec(|_, command, _| {
        command.contains("could not remove").then(|| {
            ExecReply::Done(ExecResult { exit_code: Some(1), stderr: "could not remove: /root/.t3\n".into(), ..Default::default() })
        })
    });
    let e = s.env.save().await.unwrap_err();
    assert!(format!("{e:#}").contains("/root/.t3"), "{e:#}");
    assert!(s.env.view().1.is_none());
    assert!(!s.fake.calls().iter().any(|c| c.ends_with("/snapshot")));
}

#[tokio::test]
async fn signs_in_to_github_with_a_device_code() {
    let s = setup().await;
    s.env.start(false).await.unwrap();
    let step = s.step_in_background(StepId::Github);
    s.until(|s| s.view().login.is_some_and(|l| l.phase == LoginPhase::Browser)).await;
    let login = s.view().login.unwrap();
    assert_eq!(login.step, StepId::Github);
    assert_eq!(login.code.as_deref(), Some("ABCD-1234"));
    assert_eq!(login.url.as_deref(), Some("https://github.com/login/device"));
    assert_eq!(*s.opened.lock().unwrap(), ["https://github.com/login/device"]);

    // One thing at a time there.
    let busy = s.env.step(StepId::Claude).await.unwrap_err();
    assert!(busy.to_string().contains("still open"), "{busy}");
    assert!(s.env.save().await.is_err());

    std::fs::write(
        s.stub().join("status.json"),
        r#"{"gh":{"signedIn":true,"account":"octo"},"ssh":{"key":false},"claude":{},"codex":{}}"#,
    )
    .unwrap();
    s.touch("approve");
    assert!(step.await.unwrap().unwrap());
    let view = s.view();
    assert_eq!(view.login, None);
    assert_eq!((view.steps[0].done, view.steps[0].detail.as_deref()), (Some(true), Some("octo")));
    assert_eq!(s.done(), [Some(true), Some(false), Some(false), Some(false)]);
    assert!(s.persisted().base_env.unwrap().login_job.is_none());
    assert!(s.forwarder.log.lock().unwrap().iter().all(|l| l == "prepare"), "no port for a device code");
    let jobs = std::fs::read_dir(s.fake.home().join(".a3dock/jobs")).unwrap().count();
    assert_eq!(jobs, 0, "job files hold sign-in addresses");
}

#[tokio::test]
async fn forwards_the_callback_port_before_opening_the_page() {
    for (step, port) in [(StepId::Claude, 43327), (StepId::Codex, 1455)] {
        let s = setup().await;
        s.env.start(false).await.unwrap();
        let running = s.step_in_background(step);
        s.until(|s| s.view().login.is_some_and(|l| l.phase == LoginPhase::Browser)).await;
        assert_eq!(s.view().login.unwrap().code, None);
        assert_eq!(*s.forwarder.log.lock().unwrap(), ["prepare".to_owned(), format!("forward {port}")]);
        assert_eq!(s.opened.lock().unwrap().len(), 1);
        s.touch("approve");
        assert!(running.await.unwrap().unwrap());
        assert_eq!(s.forwarder.log.lock().unwrap().last().unwrap(), "closed");
    }
}

#[tokio::test]
async fn cancel_returns_false_and_leaves_no_process() {
    let s = setup().await;
    s.env.start(false).await.unwrap();
    for step in [StepId::Claude, StepId::Github] {
        let _ = std::fs::remove_file(s.stub().join("cli.pid"));
        let running = s.step_in_background(step);
        let pid = s.stub().join("cli.pid");
        s.until(|s| {
            std::fs::read_to_string(&pid).is_ok_and(|p| !p.trim().is_empty())
                && s.view().login.is_some_and(|l| l.phase == LoginPhase::Browser)
        })
        .await;
        assert!(alive(&pid));
        s.env.cancel_login();
        assert!(!running.await.unwrap().unwrap());
        assert!(!alive(&pid), "the sign-in's CLI is still running");
        assert_eq!((s.view().state, s.view().login), (EnvState::Ready, None));
        assert!(s.persisted().base_env.unwrap().login_job.is_none());
    }
    assert_eq!(s.forwarder.log.lock().unwrap().last().unwrap(), "closed");
}

#[tokio::test]
async fn cancel_right_away_still_applies() {
    let s = setup().await;
    s.env.start(false).await.unwrap();
    let running = s.step_in_background(StepId::Claude);
    s.until(|s| s.view().login.is_some()).await;
    s.env.cancel_login();
    assert!(!tokio::time::timeout(Duration::from_secs(10), running).await.unwrap().unwrap().unwrap());
    assert_eq!((s.view().state, s.view().login), (EnvState::Ready, None));
}

#[tokio::test]
async fn a_finishing_sign_in_is_not_cancelled() {
    let s = setup().await;
    s.env.start(false).await.unwrap();
    s.touch("slow-finish");
    s.touch("approve");
    let running = s.step_in_background(StepId::Codex);
    s.until(|s| s.view().login.is_some_and(|l| l.phase == LoginPhase::Finishing)).await;
    s.env.cancel_login();
    assert!(running.await.unwrap().unwrap());
}

#[tokio::test]
async fn a_failed_or_silent_sign_in_leaves_the_base_env_ready() {
    let s = setup_with(Persisted::default(), |o| o.url_timeout = Duration::from_secs(5)).await;
    s.env.start(false).await.unwrap();
    s.touch("deny");
    let e = s.env.step(StepId::Github).await.unwrap_err();
    assert_eq!(agent37::plain(&e), "signing in to GitHub: authorization was denied");
    assert_eq!((s.view().state, s.view().login), (EnvState::Ready, None));

    std::fs::remove_file(s.stub().join("deny")).unwrap();
    s.forwarder.fail.store(true, Ordering::SeqCst);
    let e = s.env.step(StepId::Codex).await.unwrap_err();
    assert!(agent37::plain(&e).contains("port 1455 is in use"), "{}", agent37::plain(&e));
    assert!(s.opened.lock().unwrap().iter().all(|u| !u.contains("openai")));

    s.env.inner.client.exec(&s.view().id, "true").await.unwrap();
    assert_eq!(s.view().state, EnvState::Ready);
}

#[tokio::test]
async fn a_sign_in_nobody_approves_times_out() {
    let s = setup_with(Persisted::default(), |o| o.login_timeout = Duration::from_secs(2)).await;
    s.env.start(false).await.unwrap();
    let e = s.env.step(StepId::Github).await.unwrap_err();
    assert!(format!("{e:#}").contains("wasn't approved in time"), "{e:#}");
    assert!(!alive(&s.stub().join("cli.pid")));
}

#[tokio::test]
async fn a_dropped_caller_does_not_leave_a_step_half_done() {
    let s = setup().await;
    s.env.start(false).await.unwrap();
    let running = s.step_in_background(StepId::Github);
    s.until(|s| s.view().login.is_some_and(|l| l.phase == LoginPhase::Browser)).await;
    running.abort();
    s.touch("approve");
    s.until(|s| s.view().login.is_none()).await;
    assert!(s.persisted().base_env.unwrap().login_job.is_none());
}

#[tokio::test]
async fn the_ssh_key_needs_github() {
    let s = setup().await;
    s.env.start(false).await.unwrap();
    let e = s.env.step(StepId::Ssh).await.unwrap_err();
    assert_eq!(e.to_string(), "Sign in to GitHub first");
    assert!(!s.calls_made().lines().any(|l| l.starts_with("ssh-key ")));

    let public = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl";
    let status = |on: bool| {
        json!({"gh":{"signedIn":true,"account":"octo"},"ssh":{"key":on,"publicKey":on.then_some(public),"onGitHub":on.then_some(true)},
            "claude":{"signedIn":true,"account":null,"method":"claude.ai"},"codex":{"signedIn":true,"method":"ChatGPT"}})
        .to_string()
    };
    std::fs::write(s.stub().join("status.json"), status(false)).unwrap();
    assert!(s.env.step(StepId::Ssh).await.unwrap());
    assert_eq!(std::fs::read_to_string(s.stub().join("ssh-title")).unwrap().trim(), "A3Dock base env");
    std::fs::write(s.stub().join("status.json"), status(true)).unwrap();
    s.env.refresh().await.unwrap();
    let steps = s.view().steps;
    assert_eq!(steps[1].done, Some(true));
    assert_eq!(steps[1].detail, crate::ssh::fingerprint(public));
    assert_eq!(steps[2].detail.as_deref(), Some("claude.ai"));
    assert_eq!(steps[3].detail.as_deref(), Some("ChatGPT"));

    s.touch("fail-ssh");
    let e = s.env.step(StepId::Ssh).await.unwrap_err();
    assert!(format!("{e:#}").contains("adding the key to GitHub failed"), "{e:#}");
    assert_eq!(s.view().state, EnvState::Ready);
}

#[tokio::test]
async fn a_failed_install_fails_the_base_env_and_discard_removes_it() {
    let s = setup().await;
    s.touch("fail-install-codex");
    let e = s.env.start(false).await.unwrap_err();
    assert!(format!("{e:#}").contains("installing Codex"), "{e:#}");
    let view = s.view();
    assert_eq!(view.state, EnvState::Failed);
    assert!(view.detail.starts_with("installing Codex on the base env:") && view.detail.contains("no network"), "{}", view.detail);
    assert!(s.env.step(StepId::Github).await.is_err());
    assert!(s.env.save().await.is_err());
    s.env.discard().await.unwrap();
    assert!(s.env.view().0.is_none() && s.fake.instances().is_empty());
}

#[tokio::test]
async fn a_refused_create_fails_in_plain_words() {
    let s = setup().await;
    s.fake.fail_next(Method::POST, "/instances", 402, "insufficient_balance");
    s.env.start(false).await.unwrap_err();
    let view = s.view();
    assert_eq!((view.id.as_str(), view.state), ("", EnvState::Failed));
    assert!(view.detail.contains("wallet is too low"), "{}", view.detail);
    s.env.discard().await.unwrap();
    assert!(s.env.view().0.is_none());
}

#[tokio::test]
async fn discard_during_creating_deletes_the_vm() {
    let s = setup().await;
    s.touch("slow-install");
    let env = s.env.clone();
    let starting = tokio::spawn(async move { env.start(false).await });
    s.until(|s| s.env.view().0.is_some_and(|v| v.detail.starts_with("Installing"))).await;
    assert_eq!(s.view().state, EnvState::Creating);
    let began = Instant::now();
    s.env.discard().await.unwrap();
    assert!(began.elapsed() < Duration::from_secs(10), "discard waited the install out");
    starting.await.unwrap().unwrap();
    assert!(s.env.view().0.is_none() && s.fake.instances().is_empty());
}

#[tokio::test]
async fn discard_stops_a_sign_in_and_keeps_the_record_when_delete_fails() {
    let s = setup().await;
    s.env.start(false).await.unwrap();
    let running = s.step_in_background(StepId::Github);
    s.until(|s| s.view().login.is_some_and(|l| l.phase == LoginPhase::Browser)).await;
    s.fake.fail_next(Method::DELETE, "/instances/", 400, "invalid_request");
    s.env.discard().await.unwrap_err();
    assert!(!running.await.unwrap().unwrap());
    assert_eq!(s.view().state, EnvState::Failed);
    s.env.discard().await.unwrap();
    assert!(s.env.view().0.is_none() && s.fake.instances().is_empty());
}

#[tokio::test]
async fn deletes_the_template() {
    let s = with_template().await;
    let name = s.template_name();
    s.fake.fail_next(Method::DELETE, "/templates/", 400, "invalid_request");
    s.env.delete_template().await.unwrap_err();
    assert_eq!(s.template_name(), name, "still shown, to try again");
    s.env.delete_template().await.unwrap();
    assert!(s.env.view().1.is_none() && s.fake.template(&name).is_none());
    s.env.delete_template().await.unwrap();
}

/// Another manager over the same store, as after a relaunch.
fn relaunch(s: &Setup) -> BaseEnv {
    manager(&s.fake, &s.store, &s.forwarder, &s.opened, options(&s.fake))
}

#[tokio::test]
async fn resumes_the_base_env_after_a_relaunch_and_stops_a_leftover_sign_in() {
    let s = setup().await;
    s.env.start(false).await.unwrap();
    let id = s.view().id;
    let job = s.fake.client().start_job(&id, "sleep 30").await.unwrap();
    s.env.update_record(|r| r.login_job = Some(LoginJob { id: job.id().into(), pid: job.pid() }));
    let env = relaunch(&s);
    let view = env.view().0.unwrap();
    assert_eq!((view.state, view.detail.as_str()), (EnvState::Creating, "Checking your base env…"));
    env.resume_on_launch().await.unwrap();
    let view = env.view().0.unwrap();
    assert_eq!((view.id, view.state), (id, EnvState::Ready));
    assert_eq!(view.steps[0].done, Some(false));
    assert!(s.persisted().base_env.unwrap().login_job.is_none());
    let mut job = job;
    assert!(job.exit_code().await.is_err(), "it was killed");
}

#[tokio::test]
async fn resume_adopts_only_a_base_env_of_this_app() {
    let s = setup().await;
    let small = Resources { cpu: 2, memory: 4, disk: 10 };
    s.fake.add_instance("agent37-ubuntu", small, json!({"app": "other", "role": "baseenv"}));
    s.fake.add_instance("agent37-ubuntu", small, json!({"app": "a3dock", "machine_id": "m"}));
    s.env.resume_on_launch().await.unwrap();
    assert!(s.env.view().0.is_none());
    let vm = s.fake.add_instance("a3dock-base-x", small, json!({"app": "a3dock", "role": "baseenv", "key": "k", "from": "a3dock-base-x"}));
    s.fake.set_status(&vm.id, VmStatus::Stopped);
    s.env.resume_on_launch().await.unwrap();
    let view = s.view();
    assert_eq!((view.id.clone(), view.state, view.from_template), (vm.id.clone(), EnvState::Ready, true));
    assert_eq!(s.fake.instance(&vm.id).unwrap().status, VmStatus::Running);
}

#[tokio::test]
async fn resume_forgets_a_vanished_base_env_but_not_on_a_failed_list() {
    let record = BaseEnvRecord { instance_id: Some("gone000000".into()), key: "k".into(), installed: true, ..Default::default() };
    let s = setup_with(Persisted { base_env: Some(record), ..Default::default() }, |_| {}).await;
    s.fake.fail(Method::GET, "/instances", 400, json!({"error": {"code": "invalid_request", "message": "nope"}}), 1);
    s.env.resume_on_launch().await.unwrap_err();
    assert_eq!(s.view().state, EnvState::Failed);
    assert!(s.view().detail.starts_with("Couldn't check on your base env"));
    // The next refresh tries again.
    s.env.refresh().await.unwrap();
    assert!(s.env.view().0.is_none() && s.persisted().base_env.is_none());
}

#[tokio::test]
async fn refresh_forgets_a_base_env_deleted_elsewhere() {
    let s = setup().await;
    s.env.start(false).await.unwrap();
    s.fake.client().delete_instance(&s.view().id).await.unwrap();
    s.env.refresh().await.unwrap();
    assert!(s.env.view().0.is_none());
}

#[tokio::test]
async fn resume_finishes_an_interrupted_save() {
    let s = with_template().await;
    let old = s.template_name();
    s.env.start(true).await.unwrap();
    let id = s.view().id;
    s.fake.client().snapshot(&id, "a3dock-base-new", None).await.unwrap();
    s.env.update_record(|r| (r.saving, r.saving_disk_gb) = (Some("a3dock-base-new".into()), 11));
    let env = relaunch(&s);
    env.resume_on_launch().await.unwrap();
    let template = env.template_record().unwrap();
    assert_eq!((template.name.as_str(), template.disk_gb), ("a3dock-base-new", 11));
    assert!(s.fake.template(&old).is_none() && s.fake.instances().is_empty());
    assert!(env.view().0.is_none());
}

#[tokio::test]
async fn resume_after_a_save_that_never_started_keeps_the_base_env() {
    let s = setup().await;
    s.env.start(false).await.unwrap();
    s.env.update_record(|r| r.saving = Some("a3dock-base-never".into()));
    let env = relaunch(&s);
    env.resume_on_launch().await.unwrap();
    assert_eq!(env.view().0.unwrap().state, EnvState::Ready);
    assert!(s.persisted().base_env.unwrap().saving.is_none());
}

/// Makes the next `reads` reads of a template answer that it is still being saved.
fn keep_saving(s: &Setup, reads: u32) {
    let saving = json!({"name": "x", "scope": "workspace", "status": "saving"});
    s.fake.fail(Method::GET, "/templates/", 200, saving, reads);
}

#[tokio::test]
async fn deletes_the_template_beside_a_sign_in() {
    let s = with_template().await;
    let name = s.template_name();
    s.env.start(true).await.unwrap();
    let running = s.step_in_background(StepId::Github);
    s.until(|s| s.view().login.is_some_and(|l| l.phase == LoginPhase::Browser)).await;
    s.env.delete_template().await.unwrap();
    assert!(s.env.view().1.is_none() && s.fake.template(&name).is_none());
    assert!(s.view().login.is_some(), "the sign-in goes on");
    s.touch("approve");
    assert!(running.await.unwrap().unwrap());
}

#[tokio::test]
async fn delete_template_spares_one_saved_while_it_swept() {
    let s = with_template().await;
    let old = s.template_name();
    s.env.note(|p| p.stale_templates.push("a3dock-base-stale".into()));
    let mut deleting = Box::pin(s.env.do_delete_template());
    // Stops at the sweep's request; a save finishes before it is answered.
    assert!(futures_util::poll!(deleting.as_mut()).is_pending());
    s.env.note(|p| p.template = Some(template("a3dock-base-new")));
    deleting.await.unwrap();
    assert_eq!(s.template_name(), "a3dock-base-new");
    assert!(s.fake.template(&old).is_none());
    assert!(!s.fake.calls().iter().any(|c| c == "DELETE /v1/templates/a3dock-base-new"));
}

#[tokio::test]
async fn discard_is_refused_during_a_save() {
    let s = setup().await;
    s.env.start(false).await.unwrap();
    keep_saving(&s, 100);
    let env = s.env.clone();
    let saving = tokio::spawn(async move { env.save().await });
    s.until(|s| s.env.view().0.is_some_and(|v| v.state == EnvState::Saving)).await;
    let e = s.env.discard().await.unwrap_err();
    assert!(e.to_string().contains("being saved"), "{e}");
    saving.await.unwrap().unwrap();
    assert!(s.env.view().1.is_some() && s.fake.instances().is_empty());
}

#[tokio::test]
async fn discard_is_refused_while_a_resumed_save_finishes() {
    let s = setup().await;
    s.env.start(false).await.unwrap();
    s.fake.client().snapshot(&s.view().id, "a3dock-base-new", None).await.unwrap();
    s.env.update_record(|r| (r.saving, r.saving_disk_gb) = (Some("a3dock-base-new".into()), 10));
    keep_saving(&s, 100);
    let env = relaunch(&s);
    let resuming = tokio::spawn({
        let env = env.clone();
        async move { env.resume_on_launch().await }
    });
    // Also before the resume has got as far as the snapshot.
    s.until(|_| env.inner.state.lock().unwrap().busy.is_some()).await;
    let e = env.discard().await.unwrap_err();
    assert!(e.to_string().contains("being saved"), "{e}");
    resuming.await.unwrap().unwrap();
    assert_eq!(env.template_record().unwrap().name, "a3dock-base-new");
    env.discard().await.unwrap();
}

#[tokio::test]
async fn resume_shows_a_failed_vm_which_can_be_discarded() {
    let s = setup().await;
    s.env.start(false).await.unwrap();
    let id = s.view().id;
    s.fake.set_status(&id, VmStatus::Failed);
    let env = relaunch(&s);
    env.resume_on_launch().await.unwrap();
    let view = env.view().0.unwrap();
    assert_eq!((view.id, view.state), (id, EnvState::Failed));
    assert!(view.detail.starts_with("Agent37 couldn't run the base env."), "{}", view.detail);
    env.discard().await.unwrap();
    assert!(env.view().0.is_none() && s.fake.instances().is_empty());
}

fn refuse_list(s: &Setup) {
    let body = json!({"error": {"code": "invalid_request", "message": "nope"}});
    s.fake.fail(Method::GET, "/instances", 400, body, 1);
}

/// A base env this computer has no record of.
fn orphan(s: &Setup) -> String {
    let small = Resources { cpu: 2, memory: 4, disk: 10 };
    s.fake.add_instance("agent37-ubuntu", small, json!({"app": "a3dock", "role": "baseenv", "key": "k"})).id
}

#[tokio::test]
async fn a_failed_lookup_without_a_record_is_tried_again() {
    let s = setup().await;
    let id = orphan(&s);
    refuse_list(&s);
    s.env.resume_on_launch().await.unwrap_err();
    assert!(s.env.view().0.is_none());
    s.env.refresh().await.unwrap();
    assert_eq!(s.view().id, id);
}

#[tokio::test]
async fn start_looks_again_before_making_a_second_vm() {
    let s = setup().await;
    let id = orphan(&s);
    refuse_list(&s);
    s.env.resume_on_launch().await.unwrap_err();
    // Still unable to look: nothing is created.
    refuse_list(&s);
    s.env.start(false).await.unwrap_err();
    assert!(s.env.view().0.is_none());
    let e = s.env.start(false).await.unwrap_err();
    assert!(e.to_string().contains("already have a base env"), "{e}");
    assert_eq!(s.view().id, id);
    assert_eq!(s.fake.instances().len(), 1);
}

/// A record whose create was never answered, made `age` ago.
fn unanswered(age: Duration) -> Persisted {
    let created_at_ms = now_ms() - age.as_millis() as u64;
    let record = BaseEnvRecord { key: "k".into(), created_at_ms, ..Default::default() };
    Persisted { base_env: Some(record), ..Default::default() }
}

#[tokio::test]
async fn resume_waits_for_a_create_still_in_flight() {
    let s = setup_with(unanswered(Duration::from_secs(1)), |_| {}).await;
    s.env.resume_on_launch().await.unwrap();
    assert_eq!((s.view().state, s.view().detail.as_str()), (EnvState::Creating, "Checking your base env…"));
    assert!(s.env.start(false).await.is_err());
    let id = orphan(&s);
    s.env.refresh().await.unwrap();
    assert_eq!((s.view().id, s.view().state), (id, EnvState::Ready));
}

#[tokio::test]
async fn resume_forgets_a_create_that_never_showed_up() {
    let s = setup_with(unanswered(Duration::from_secs(6 * 60)), |_| {}).await;
    s.env.resume_on_launch().await.unwrap();
    assert!(s.env.view().0.is_none() && s.persisted().base_env.is_none());
}

#[test]
fn serializes_as_types_ts_has_it() {
    let view = BaseEnvView {
        id: "abc".into(),
        state: EnvState::Ready,
        detail: String::new(),
        from_template: true,
        size: "small",
        steps: steps(None),
        login: Some(BaseEnvLogin { step: StepId::Github, phase: LoginPhase::Starting, code: None, url: None }),
        hourly: 0.015,
    };
    let expected: Value = serde_json::from_str(
        r#"{"id":"abc","state":"ready","detail":"","fromTemplate":true,"size":"small",
        "steps":[{"id":"github","label":"GitHub","done":null,"detail":null},
                 {"id":"ssh","label":"SSH key for GitHub","done":null,"detail":null},
                 {"id":"claude","label":"Claude Code","done":null,"detail":null},
                 {"id":"codex","label":"Codex","done":null,"detail":null}],
        "login":{"step":"github","phase":"starting","code":null,"url":null},"hourly":0.015}"#,
    )
    .unwrap();
    assert_eq!(serde_json::to_value(&view).unwrap(), expected);
    let states = [EnvState::Creating, EnvState::Saving, EnvState::Failed];
    assert_eq!(serde_json::to_value(states).unwrap(), json!(["creating", "saving", "failed"]));
    assert_eq!(serde_json::to_value([LoginPhase::Browser, LoginPhase::Finishing]).unwrap(), json!(["browser", "finishing"]));
    assert_eq!(serde_json::from_value::<StepId>(json!("ssh")).unwrap(), StepId::Ssh);
    let template = TemplateRecord { saved_at_ms: 1_700_000_000_000, size_bytes: 2_500_000_000, ..template("t") };
    assert_eq!(
        serde_json::to_value(TemplateView::from(&template)).unwrap(),
        json!({"savedAt": 1_700_000_000_000u64, "sizeGb": 2.5, "monthly": 0.2, "diskGb": 12})
    );
}

#[test]
fn keeps_state_in_a_json_file() {
    let dir = std::env::temp_dir().join(format!("a3dock-baseenv-{}", random(10)));
    let file = JsonFile(dir.join("baseenv.json"));
    assert_eq!(file.load().unwrap(), Persisted::default());
    let state = Persisted {
        template: Some(template("a3dock-base-a")),
        base_env: Some(BaseEnvRecord { key: "k".into(), ..Default::default() }),
        stale_templates: vec!["b".into()],
    };
    file.save(&state).unwrap();
    assert_eq!(file.load().unwrap(), state);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn finds_the_callback_port() {
    use super::signin::callback_port;
    assert_eq!(callback_port("https://x.example/a?redirect_uri=http%3A%2F%2Flocalhost%3A43327%2Fcb"), Some(43327));
    assert_eq!(callback_port("https://x.example/a?redirect_uri=https%3A%2F%2Fplatform.claude.com%2Fcb"), None);
    assert_eq!(callback_port("https://github.com/login/device"), None);
}
