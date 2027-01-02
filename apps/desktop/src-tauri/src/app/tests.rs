//! The app against the fake Agent37: the reaper, the shared poll, costs and creating machines.

use super::*;
use crate::agent37::fake::{ExecReply, FakeAgent37};
use crate::agent37::{ExecResult, Resources, Usage, UsageRow};
use crate::baseenv::tests::FakeForwarder;
use crate::baseenv::{LoginPhase, Persisted, StepId};
use crate::machine::tests::{client, desktop, script_vm, serve_stand, temp_dir, Ran};
use axum::http::Method;
use serde_json::json;

#[test]
fn valid_name() {
    for ok in ["dev", "0", "a-b-", &"a".repeat(32)] {
        assert!(super::valid_name(ok), "{ok}");
    }
    for bad in ["", "-dev", "Dev", "my dev", "dév", &"a".repeat(33)] {
        assert!(!super::valid_name(bad), "{bad}");
    }
}

#[test]
fn spend_counts_only_in_its_periods() {
    let spend = Spend { machine: "m".into(), at: 100, day: 100, today: 1.0, awake_secs_today: 60, month: 5.0 };
    let same_day = super::usage(&spend, 100, 0);
    assert_eq!((same_day.today, same_day.awake_secs_today, same_day.month), (1.0, 60, 5.0));
    let later_day = super::usage(&spend, 200, 0);
    assert_eq!((later_day.today, later_day.awake_secs_today, later_day.month), (0.0, 0, 5.0));
    let later_month = super::usage(&spend, 300, 300);
    assert_eq!((later_month.today, later_month.month), (0.0, 0.0));
}

#[test]
fn opens_only_https_pages() {
    assert!(open_web_page("https://agent37.com/billing").is_ok());
    for bad in ["http://agent37.com", "file:///etc/passwd", "t3code://pair", "javascript:alert(1)", "https://"] {
        assert!(open_web_page(bad).is_err(), "{bad}");
    }
}

struct Launched {
    fake: FakeAgent37,
    app: Arc<App>,
    dir: PathBuf,
    ran: Ran,
    _events: mpsc::UnboundedReceiver<Event>,
}

impl Drop for Launched {
    fn drop(&mut self) {
        self.app.shutdown();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// The app on a fake Agent37 with `state` saved from an earlier launch.
async fn launch(test: &str, fake: FakeAgent37, state: Option<State>) -> Launched {
    launch_with(test, fake, state, Persisted::default()).await
}

/// Also with `base_env` saved by an earlier launch's base env. Its VM runs the stub `tools.sh`
/// in the fake's home, and no SSH.
async fn launch_with(test: &str, fake: FakeAgent37, state: Option<State>, base_env: Persisted) -> Launched {
    let dir = temp_dir(test);
    if let Some(state) = state {
        Store::new(&dir).save(&state).unwrap();
    }
    JsonFile(dir.join(BASE_ENV_FILE)).save(&base_env).unwrap();
    let (url, stage) = serve_stand().await;
    let ran = Ran::default();
    script_vm(&fake, &stage, &ran);
    let (tx, events) = mpsc::unbounded_channel();
    let setup = BaseEnvSetup { forwarder: Arc::new(FakeForwarder::default()), options: crate::baseenv::tests::options(&fake) };
    let app = App::with_base_env(client(&fake, &url), desktop(&dir, "1.0"), dir.clone(), tx, "a3dock-test", Some(setup)).unwrap();
    Launched { fake, app, dir, ran, _events: events }
}

fn template(name: &str, snapshot_id: &str, disk_gb: u32) -> TemplateRecord {
    TemplateRecord { name: name.into(), snapshot_id: snapshot_id.into(), disk_gb, saved_at_ms: 1, size_bytes: 1 }
}

fn with_template(t: TemplateRecord) -> Persisted {
    Persisted { template: Some(t), ..Persisted::default() }
}

async fn until(what: &str, done: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn instance(id: &str) -> Doomed {
    Doomed { instance: Some(id.into()), tag: None }
}

fn tagged(tag: &str) -> Doomed {
    Doomed { instance: None, tag: Some(tag.into()) }
}

fn vm(fake: &FakeAgent37, metadata: serde_json::Value) -> String {
    fake.add_instance("agent37-ubuntu", Resources { cpu: 2, memory: 4, disk: 10 }, metadata).id
}

/// What a quit left to delete is deleted at the next launch, kept through refused deletes and
/// failed reads, and dropped only once Agent37 has no such instance after a delete ran. A
/// create whose answer never came is found by its tag; one that made nothing is dropped after a
/// second look.
#[tokio::test]
async fn reaper_deletes_until_agent37_confirms() {
    let fake = FakeAgent37::start().await;
    let a = vm(&fake, json!({"app": "a3dock-test"}));
    let stuck = vm(&fake, json!({"app": "a3dock-test"}));
    let made = vm(&fake, json!({"app": "a3dock-test", "machine": "tag-made"}));
    let refused = json!({"error": {"code": "internal_error", "message": "down"}});
    fake.fail(Method::DELETE, &format!("/instances/{a}"), 500, refused.clone(), 2);
    fake.fail(Method::DELETE, &format!("/instances/{stuck}"), 500, refused.clone(), 1000);
    let doomed = vec![instance(&a), instance("ghost00000"), instance(&stuck), tagged("tag-made"), tagged("tag-none")];
    let l = launch("reaper", fake, Some(State { doomed, ..State::default() })).await;
    let doomed = || l.app.doomed.lock().unwrap().clone();
    let gone = |id: &str| l.fake.instance(id).is_none();

    until("the first pass", || l.fake.calls().iter().any(|c| c.ends_with(&format!("DELETE /v1/instances/{made}")) || c == &format!("DELETE /v1/instances/{made}"))).await;
    assert!(gone(&made), "found by its tag and deleted");
    assert!(!gone(&a), "its delete was refused");
    for _ in 0..6 {
        l.app.reaper.notify_one();
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
    until("all but the stuck one confirmed", || doomed() == [instance(&stuck)]).await;
    assert!(gone(&a), "deleted on a later try");
    l.app.save();
    assert_eq!(Store::new(&l.dir).load().unwrap().doomed, [instance(&stuck)], "saved for the next launch");
}

/// A machine's saved record, on local `port`.
fn record(id: &str, port: u16) -> crate::store::Machine {
    crate::store::Machine {
        id: id.into(),
        name: format!("m{port}"),
        size: "small".into(),
        upstream_token: "up".into(),
        watchdog_secret: "s".into(),
        keepalive_url: "https://k.agent37.app".into(),
        local_port: port,
        t3_version: "1.0".into(),
        provision_revision: String::new(),
        environment_id: "env".into(),
        client_tokens: Vec::new(),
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
    }
}

fn free() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

fn notifications(l: &mut Launched) -> Vec<String> {
    let mut titles = Vec::new();
    while let Ok(ev) = l._events.try_recv() {
        if let Event::Notify { title, .. } = ev {
            titles.push(title);
        }
    }
    titles
}

/// A VM with this app's tag that it doesn't track (a lost create, another computer's A3Dock) is
/// listed, at launch and on later polls, and the user told once; never deleted. Machines, what
/// the reaper deletes, creates under way and the base env don't count.
#[tokio::test]
async fn untracked_instances_are_reported_never_deleted() {
    let fake = FakeAgent37::start().await;
    let mine = vm(&fake, json!({"app": "a3dock-test"}));
    let doomed = vm(&fake, json!({"app": "a3dock-test"}));
    let _base = vm(&fake, json!({"app": "a3dock-test", "role": "baseenv"}));
    let _others = vm(&fake, json!({"app": "someone-else"}));
    let lost = vm(&fake, json!({"app": "a3dock-test", "machine": "tag-lost"}));
    // The reaper leaves this one alone: its delete is refused.
    fake.fail(Method::DELETE, &format!("/instances/{doomed}"), 500, json!({"error": {"code": "internal_error", "message": "down"}}), 1000);
    let state = State { machines: vec![record(&mine, free())], doomed: vec![instance(&doomed)], ..State::default() };
    let mut l = launch("untracked", fake, Some(state)).await;
    l.app.creating.lock().unwrap().push(Creating {
        name: "new".into(),
        step: String::new(),
        port: free(),
        tag: "tag-creating".into(),
        instance: None,
    });
    // Made by that create, its answer not back yet.
    vm(&l.fake, json!({"app": "a3dock-test", "machine": "tag-creating"}));
    l.app.poll_power().await.unwrap();
    let ids = |l: &Launched| l.app.untracked().iter().map(|u| u.id.clone()).collect::<Vec<_>>();
    assert_eq!(ids(&l), std::slice::from_ref(&lost));
    assert_eq!(notifications(&mut l), ["A VM A3Dock isn't tracking"]);
    l.app.poll_power().await.unwrap();
    assert!(notifications(&mut l).is_empty(), "told once");
    assert!(l.fake.instance(&lost).is_some(), "never deleted");
    // Deleted meanwhile in the dashboard: no longer listed.
    l.app.provider().delete_instance(&lost).await.unwrap();
    l.app.poll_power().await.unwrap();
    assert!(ids(&l).is_empty());
}

/// With no machine at all, the poll still lists the workspace: a lost create is found.
#[tokio::test]
async fn untracked_instances_are_found_with_no_machines() {
    let fake = FakeAgent37::start().await;
    let lost = vm(&fake, json!({"app": "a3dock-test", "machine": "tag-lost"}));
    let l = launch("untracked-none", fake, None).await;
    until("found by the launch's poll", || l.app.untracked().iter().any(|u| u.id == lost)).await;
}

/// A pasted key that reaches none of the tracked machines (another workspace's) is refused,
/// unless the user confirms; one that reaches any of them, or with nothing tracked, is taken.
#[tokio::test]
async fn a_key_for_another_workspace_is_refused_unless_confirmed() {
    let workspace_a = FakeAgent37::start().await;
    let workspace_b = FakeAgent37::start().await;
    let a_machine = vm(&workspace_a, json!({"app": "a3dock"}));
    let tracked = vec!["deleted000".to_owned(), a_machine.clone()];
    let e = check_provider(&workspace_b.client().into(), &tracked, false).await.unwrap_err();
    assert!(e.to_string().starts_with(OTHER_WORKSPACE), "{e}");
    check_provider(&workspace_b.client().into(), &tracked, true).await.unwrap();
    check_provider(&workspace_a.client().into(), &tracked, false).await.unwrap();
    check_provider(&workspace_b.client().into(), &[], false).await.unwrap();
    assert_ne!(key_id("sk_live_a"), key_id("sk_live_b"));
    assert!(!key_id("sk_live_a").contains("sk_live"));
}

/// Running on a key for another workspace than the one its state was made with: no machine is
/// taken for deleted and no pending delete for done, on 404s alone. Switching back finds them.
#[tokio::test]
async fn another_workspaces_key_deletes_nothing_from_the_state() {
    let fake = FakeAgent37::start().await;
    let state = State {
        machines: vec![record("inworkspa0", free())],
        doomed: vec![instance("doomedina0")],
        key_id: Some(key_id("sk_live_workspace_a")),
        ..State::default()
    };
    let l = launch("other-workspace", fake, Some(state)).await;
    for _ in 0..3 {
        l.app.poll_power().await.unwrap();
        l.app.reaper.notify_one();
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let m = l.app.machine("inworkspa0").unwrap();
    assert_ne!(m.power(), Power::Missing);
    assert!(m.not_in_workspace());
    assert_eq!(l.app.views()[0].detail, "Not in this key's Agent37 workspace");
    assert_eq!(l.app.doomed.lock().unwrap().clone(), [instance("doomedina0")], "still to delete");
    l.app.save();
    let saved = Store::new(&l.dir).load().unwrap();
    assert_eq!(saved.key_id, Some(key_id("sk_live_workspace_a")), "still the state's own key");
    assert_eq!(saved.machines.len(), 1);
}

/// A new key that lists one of the machines reaches them all: from then on Agent37 not having
/// one means it is gone, and the state remembers the key.
#[tokio::test]
async fn a_key_that_lists_a_machine_is_trusted_from_then_on() {
    let fake = FakeAgent37::start().await;
    let listed = vm(&fake, json!({"app": "a3dock-test"}));
    let state = State {
        machines: vec![record(&listed, free()), record("deleted000", free())],
        key_id: Some(key_id("sk_live_rotated_away")),
        ..State::default()
    };
    let l = launch("key-vouched", fake, Some(state)).await;
    l.app.poll_power().await.unwrap();
    assert_eq!(l.app.machine("deleted000").unwrap().power(), Power::Missing);
    l.app.save();
    assert_eq!(Store::new(&l.dir).load().unwrap().key_id, Some(key_id(crate::agent37::fake::FAKE_KEY)));
}

/// A machine missing from the list is gone only once Agent37 says so of it.
#[tokio::test]
async fn a_machine_is_missing_only_on_agent37s_word() {
    let fake = FakeAgent37::start().await;
    let listed = vm(&fake, json!({"app": "a3dock-test"}));
    let untagged = vm(&fake, json!({"app": "someone-else"}));
    let machines = vec![record(&listed, free()), record(&untagged, free()), record("deleted000", free())];
    let l = launch("poll", fake, Some(State { machines, ..State::default() })).await;
    l.app.poll_power().await.unwrap();
    let power = |id: &str| l.app.machine(id).unwrap().power();
    assert_eq!(power("deleted000"), Power::Missing);
    // Settled: the launch's first wake may still be priming it, as Starting.
    let settled = l.app.machine(&untagged).unwrap().settled_power().await;
    assert_eq!(settled, Power::Running, "read on its own, not taken for gone");
    assert_ne!(power(&listed), Power::Missing);
}

/// Costs count this app's usage rows only: its machines, the ones it deleted, the template.
#[tokio::test]
async fn costs_count_this_apps_rows_only() {
    let fake = FakeAgent37::start().await;
    let row = |id: &str, micros: i64| UsageRow { id: id.into(), total_micros: micros, awake_minutes: 2, ..Default::default() };
    fake.set_usage(Usage {
        instances: vec![row("deleted000", 500_000), row("someoneelse", 9_000_000), row("snapshot01", 10_000)],
        ..Default::default()
    });
    let l = launch_with("costs", fake, None, with_template(template("t", "snapshot01", 10))).await;
    l.app.track_spend("deleted000", "deleted000");
    l.app.refresh_costs().await;
    let costs = l.app.costs();
    assert!((costs.today - 0.51).abs() < 1e-9, "{costs:?}");
    assert!((costs.month - 0.51).abs() < 1e-9, "{costs:?}");
}

/// A gone instance's row goes once it bills nothing this month: the state doesn't keep every
/// instance ever made. A machine's stays, at zero.
#[tokio::test]
async fn spend_of_gone_instances_is_dropped_once_it_bills_nothing() {
    let fake = FakeAgent37::start().await;
    let machine = vm(&fake, json!({"app": "a3dock-test"}));
    let old = Spend { machine: "gone000000".into(), at: 0, day: 0, today: 0.0, awake_secs_today: 0, month: 0.0 };
    let state = State {
        machines: vec![record(&machine, free())],
        spend: [("gone000000".to_owned(), old.clone()), (machine.clone(), Spend { machine: machine.clone(), ..old })].into(),
        ..State::default()
    };
    let l = launch("spend-retain", fake, Some(state)).await;
    l.app.refresh_costs().await;
    let spend = l.app.spend.lock().unwrap().clone();
    assert!(!spend.contains_key("gone000000"), "{spend:?}");
    assert!(spend.contains_key(&machine));
}

/// From the template: its name and disk floor, auto sleep, the keepalive port, then T3; the
/// machine remembers where it came from.
#[tokio::test]
async fn creates_a_machine_from_the_template() {
    let fake = FakeAgent37::start().await;
    // On Agent37 and recorded as the base env saved it, from a 12 GB disk.
    let a37 = fake.client();
    a37.snapshot(&vm(&fake, json!({})), "a3dock-base-1", None).await.unwrap();
    let saved = a37.template("a3dock-base-1").await.unwrap().unwrap();
    let snapshot_id = saved.revisions[0].snapshot_id.clone().unwrap();
    let l = launch_with("create", fake, None, with_template(template("a3dock-base-1", &snapshot_id, 12))).await;

    let m = l.app.create_machine("dev", "small", true, Vec::new()).await.unwrap();
    let i = l.fake.instance(&m.id()).unwrap();
    assert_eq!(i.template, "a3dock-base-1");
    assert_eq!(i.resources, Resources { cpu: 2, memory: 4, disk: 12 });
    assert_eq!(i.meta("app"), Some("a3dock-test"));
    assert!(i.meta("machine").is_some_and(|t| t.starts_with("a3dock-")));
    assert!(i.auto_sleep && i.auto_wake);
    assert_eq!(i.idle_timeout_seconds, Some(300));
    let port = i.public_ports.iter().find(|p| p.port == 3775).expect("the keepalive port");
    let record = m.record();
    assert_eq!(record.keepalive_url, port.url);
    assert!(record.from_template);
    assert_eq!(record.upstream_token, "up");
    assert!(l.ran.lock().unwrap().iter().any(|c| c.starts_with("bash /tmp/a3dock-provision-")));
    assert!(l.app.views()[0].from_template);
    assert!(OPENED.lock().unwrap().iter().any(|u| u.starts_with("t3code://pair")));
}

/// A launch needs a durable way to recover its VM even if the provider's reply is lost.
#[tokio::test]
async fn an_unsavable_reservation_never_allocates_a_billable_machine() {
    let l = launch("reservation-fails", FakeAgent37::start().await, None).await;
    std::fs::create_dir(l.dir.join("state.tmp")).unwrap();
    let Err(e) = l.app.create_machine("dev", "small", false, Vec::new()).await else { panic!("created") };
    assert!(format!("{e:#}").contains("before allocation"));
    assert!(l.fake.instances().is_empty());
    assert!(l.app.views().is_empty());
    assert!(l.app.ports.lock().unwrap().is_empty());
}

/// A create that fails after its VM was made hands the VM to the reaper.
#[tokio::test]
async fn a_failed_create_deletes_its_vm() {
    let fake = FakeAgent37::start().await;
    let l = launch("create-fails", fake, None).await;
    l.fake.on_exec(|_, cmd, _| {
        cmd.starts_with("bash /tmp/a3dock-provision-").then(|| {
            ExecReply::Done(ExecResult { exit_code: Some(1), stderr: "T3 install failed".into(), ..Default::default() })
        })
    });
    let Err(e) = l.app.create_machine("dev", "large", false, Vec::new()).await else { panic!("created") };
    assert!(format!("{e:#}").contains("T3 install failed"), "{e:#}");
    assert!(l.app.views().is_empty());
    until("its VM deleted", || l.fake.instances().is_empty()).await;
    l.app.reaper.notify_one();
    until("confirmed", || l.app.doomed.lock().unwrap().is_empty()).await;
}

impl Launched {
    fn stub(&self, file: &str) {
        let dir = self.fake.home().join("stub");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(file), "").unwrap();
    }

    fn base_env(&self) -> Option<crate::baseenv::BaseEnvView> {
        self.app.base_env().expect("Agent37 base env").view().0
    }
}

/// The base env as the panel's commands drive it through the app: it shows creating, then
/// ready; its VM is no machine and no untracked VM, but its usage counts; a sign-in resolves;
/// the save makes the template (shown, the base env gone), which a machine is then made from
/// with its name and disk; deleting the template leaves that machine; open_terminal takes the
/// base env's id.
#[tokio::test]
async fn the_base_env_makes_the_template_machines_start_from() {
    let fake = FakeAgent37::start().await;
    let mut l = launch("baseenv", fake, None).await;
    let env = l.app.base_env().expect("Agent37 base env").clone();
    env.resume_on_launch().await.unwrap();
    assert_eq!(env.view(), (None, None));
    let Err(e) = l.app.create_machine("dev", "small", true, Vec::new()).await else { panic!("made without a template") };
    assert!(e.to_string().contains("no base env template"), "{e}");

    l.stub("hold-install");
    let starting = tokio::spawn({
        let env = env.clone();
        async move { env.start(false).await }
    });
    until("installing", || l.base_env().is_some_and(|v| v.state == EnvState::Creating && v.detail.starts_with("Installing"))).await;
    let id = env.instance_id().unwrap();
    assert!(l.app.check_key_change().is_err(), "a key change while it is set up");
    assert!(l.app.terminal_target(&id).unwrap().1.ends_with("base env"));
    l.app.poll_power().await.unwrap();
    assert!(l.app.views().is_empty() && l.app.untracked().is_empty(), "the base env is no machine");
    assert!(notifications(&mut l).is_empty());
    l.stub("release-install");
    starting.await.unwrap().unwrap();
    let view = l.base_env().unwrap();
    assert_eq!((view.state, view.id.as_str()), (EnvState::Ready, id.as_str()));
    assert_eq!(view.steps.iter().map(|s| s.done).collect::<Vec<_>>(), [Some(false); 4]);
    l.app.check_key_change().unwrap();

    // Its VM bills: counted with the app's costs.
    let row = UsageRow { id: id.clone(), total_micros: 20_000, awake_minutes: 1, ..Default::default() };
    l.fake.set_usage(Usage { instances: vec![row], ..Default::default() });
    l.app.refresh_costs().await;
    assert!((l.app.costs().month - 0.02).abs() < 1e-9, "{:?}", l.app.costs());

    let signing_in = tokio::spawn({
        let env = env.clone();
        async move { env.step(StepId::Github).await }
    });
    until("the device code", || {
        l.base_env().and_then(|v| v.login).is_some_and(|g| g.phase == LoginPhase::Browser && g.code.as_deref() == Some("ABCD-1234"))
    })
    .await;
    assert!(OPENED.lock().unwrap().iter().any(|u| u == "https://github.com/login/device"));
    let e = l.app.check_key_change().unwrap_err();
    assert!(e.to_string().contains("sign-in"), "{e}");
    l.stub("approve");
    assert!(signing_in.await.unwrap().unwrap(), "the step resolves done");

    env.save().await.unwrap();
    let (base_env, shown) = env.view();
    assert!(base_env.is_none() && env.instance_id().is_none(), "the base env is gone after the save");
    let t = l.app.template().expect("the template");
    assert!(t.name.starts_with("a3dock-base-"), "{t:?}");
    assert_eq!(shown.map(|v| v.disk_gb), Some(10));
    assert!(l.fake.instance(&id).is_none(), "its VM deleted");
    assert!(l.app.terminal_target(&id).is_err());

    let m = l.app.create_machine("dev", "small", true, Vec::new()).await.unwrap();
    let i = l.fake.instance(&m.id()).unwrap();
    assert_eq!((i.template.as_str(), i.resources), (t.name.as_str(), Resources { cpu: 2, memory: 4, disk: 10 }));
    assert!(m.record().from_template);
    assert_eq!(l.app.views().iter().map(|v| v.name.as_str()).collect::<Vec<_>>(), ["dev"]);

    env.delete_template().await.unwrap();
    assert!(l.app.template().is_none() && env.view().1.is_none());
    assert!(l.fake.template(&t.name).is_none(), "deleted on Agent37");
    assert!(l.fake.instance(&m.id()).is_some(), "the machine stays");
}

/// Shutting the app down (the key cleared or changed) ends a sign-in on the base env: its step
/// resolves cancelled, and the key may change.
#[tokio::test]
async fn shutdown_ends_a_base_env_sign_in() {
    let fake = FakeAgent37::start().await;
    let l = launch("baseenv-shutdown", fake, None).await;
    let env = l.app.base_env().expect("Agent37 base env").clone();
    env.start(false).await.unwrap();
    let signing_in = tokio::spawn({
        let env = env.clone();
        async move { env.step(StepId::Claude).await }
    });
    until("the sign-in page", || l.base_env().and_then(|v| v.login).is_some_and(|g| g.phase == LoginPhase::Browser)).await;
    assert!(l.app.check_key_change().is_err());
    l.app.shutdown();
    assert!(!signing_in.await.unwrap().unwrap(), "cancelled");
    l.app.check_key_change().unwrap();
}

/// After a key change, `baseenv.json` stays when the key's workspace has what it names, and is
/// moved aside (not deleted) when it has none of it.
#[tokio::test]
async fn another_workspaces_base_env_is_set_aside() {
    let workspace_a = FakeAgent37::start().await;
    let workspace_b = FakeAgent37::start().await;
    let dir = temp_dir("baseenv-aside");
    assert_eq!(set_aside_other_workspaces_base_env(&dir, &workspace_b.client()).await.unwrap(), None, "no file");
    let a37 = workspace_a.client();
    a37.snapshot(&vm(&workspace_a, json!({})), "a3dock-base-a", None).await.unwrap();
    let file = JsonFile(dir.join(BASE_ENV_FILE));
    let saved = with_template(template("a3dock-base-a", "snap", 10));
    file.save(&saved).unwrap();
    assert_eq!(set_aside_other_workspaces_base_env(&dir, &a37).await.unwrap(), None);
    assert_eq!(file.load().unwrap(), saved, "kept for its own workspace");
    let set_aside = set_aside_other_workspaces_base_env(&dir, &workspace_b.client()).await.unwrap();
    assert_eq!(set_aside.map(|t| t.name).as_deref(), Some("a3dock-base-a"));
    assert_eq!(file.load().unwrap(), Persisted::default(), "the new key starts with none");
    let aside: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.file_name().unwrap().to_string_lossy().starts_with("baseenv.other-workspace-"))
        .collect();
    assert_eq!(aside.len(), 1);
    assert_eq!(JsonFile(aside[0].clone()).load().unwrap(), saved, "kept aside");
    let _ = std::fs::remove_dir_all(&dir);
}
