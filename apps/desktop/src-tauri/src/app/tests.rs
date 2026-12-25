//! The app against the fake Agent37: the reaper, the shared poll, costs and creating machines.

use super::*;
use crate::agent37::fake::{ExecReply, FakeAgent37};
use crate::agent37::{ExecResult, Resources, Usage, UsageRow};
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
    let dir = temp_dir(test);
    if let Some(state) = state {
        Store::new(&dir).save(&state).unwrap();
    }
    let (url, stage) = serve_stand().await;
    let ran = Ran::default();
    script_vm(&fake, &stage, &ran);
    let (tx, events) = mpsc::unbounded_channel();
    let app = App::new(client(&fake, &url), desktop(&dir, "1.0"), dir.clone(), tx, "t337-test").unwrap();
    Launched { fake, app, dir, ran, _events: events }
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
    let a = vm(&fake, json!({"app": "t337-test"}));
    let stuck = vm(&fake, json!({"app": "t337-test"}));
    let made = vm(&fake, json!({"app": "t337-test", "machine": "tag-made"}));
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
        from_template: false,
        github: None,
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

/// A VM with this app's tag that it doesn't track (a lost create, another computer's t337) is
/// listed, at launch and on later polls, and the user told once; never deleted. Machines, what
/// the reaper deletes, creates under way and the base env don't count.
#[tokio::test]
async fn untracked_instances_are_reported_never_deleted() {
    let fake = FakeAgent37::start().await;
    let mine = vm(&fake, json!({"app": "t337-test"}));
    let doomed = vm(&fake, json!({"app": "t337-test"}));
    let _base = vm(&fake, json!({"app": "t337-test", "role": "baseenv"}));
    let _others = vm(&fake, json!({"app": "someone-else"}));
    let lost = vm(&fake, json!({"app": "t337-test", "machine": "tag-lost"}));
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
    vm(&l.fake, json!({"app": "t337-test", "machine": "tag-creating"}));
    l.app.poll_power().await.unwrap();
    let ids = |l: &Launched| l.app.untracked().iter().map(|u| u.id.clone()).collect::<Vec<_>>();
    assert_eq!(ids(&l), std::slice::from_ref(&lost));
    assert_eq!(notifications(&mut l), ["A VM t337 isn't tracking"]);
    l.app.poll_power().await.unwrap();
    assert!(notifications(&mut l).is_empty(), "told once");
    assert!(l.fake.instance(&lost).is_some(), "never deleted");
    // Deleted meanwhile in the dashboard: no longer listed.
    l.app.a37().delete_instance(&lost).await.unwrap();
    l.app.poll_power().await.unwrap();
    assert!(ids(&l).is_empty());
}

/// With no machine at all, the poll still lists the workspace: a lost create is found.
#[tokio::test]
async fn untracked_instances_are_found_with_no_machines() {
    let fake = FakeAgent37::start().await;
    let lost = vm(&fake, json!({"app": "t337-test", "machine": "tag-lost"}));
    let l = launch("untracked-none", fake, None).await;
    until("found by the launch's poll", || l.app.untracked().iter().any(|u| u.id == lost)).await;
}

/// A pasted key that reaches none of the tracked machines (another workspace's) is refused,
/// unless the user confirms; one that reaches any of them, or with nothing tracked, is taken.
#[tokio::test]
async fn a_key_for_another_workspace_is_refused_unless_confirmed() {
    let workspace_a = FakeAgent37::start().await;
    let workspace_b = FakeAgent37::start().await;
    let a_machine = vm(&workspace_a, json!({"app": "t337"}));
    let tracked = vec!["deleted000".to_owned(), a_machine.clone()];
    let e = check_new_key(&workspace_b.client(), &tracked, false).await.unwrap_err();
    assert!(e.to_string().starts_with(OTHER_WORKSPACE), "{e}");
    check_new_key(&workspace_b.client(), &tracked, true).await.unwrap();
    check_new_key(&workspace_a.client(), &tracked, false).await.unwrap();
    check_new_key(&workspace_b.client(), &[], false).await.unwrap();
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
    let listed = vm(&fake, json!({"app": "t337-test"}));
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
    let listed = vm(&fake, json!({"app": "t337-test"}));
    let untagged = vm(&fake, json!({"app": "someone-else"}));
    let machines = vec![record(&listed, free()), record(&untagged, free()), record("deleted000", free())];
    let l = launch("poll", fake, Some(State { machines, ..State::default() })).await;
    l.app.poll_power().await.unwrap();
    let power = |id: &str| l.app.machine(id).unwrap().power();
    assert_eq!(power("deleted000"), Power::Missing);
    assert_eq!(power(&untagged), Power::Running, "read on its own, not taken for gone");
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
    let l = launch("costs", fake, None).await;
    l.app.track_spend("deleted000", "deleted000");
    l.app.set_template(Some(TemplateRecord { name: "t".into(), snapshot_id: "snapshot01".into(), disk_gb: 10, saved_at: 0, size_bytes: 1 }));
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
    let machine = vm(&fake, json!({"app": "t337-test"}));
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
    let l = launch("create", fake, None).await;
    assert!(l.app.create_machine("dev", "small", true, Vec::new()).await.is_err(), "no template yet");
    let a37 = l.app.a37().clone();
    let source = vm(&l.fake, json!({}));
    a37.snapshot(&source, "t337-base-1", None).await.unwrap();
    let saved = a37.template("t337-base-1").await.unwrap().unwrap();
    let snapshot_id = saved.revisions[0].snapshot_id.clone().unwrap();
    l.app.set_template(Some(TemplateRecord { name: "t337-base-1".into(), snapshot_id, disk_gb: 12, saved_at: 1, size_bytes: 1 }));

    let m = l.app.create_machine("dev", "small", true, Vec::new()).await.unwrap();
    let i = l.fake.instance(&m.id()).unwrap();
    assert_eq!(i.template, "t337-base-1");
    assert_eq!(i.resources, Resources { cpu: 2, memory: 4, disk: 12 });
    assert_eq!(i.meta("app"), Some("t337-test"));
    assert!(i.meta("machine").is_some_and(|t| t.starts_with("t337-")));
    assert!(i.auto_sleep && i.auto_wake);
    assert_eq!(i.idle_timeout_seconds, Some(300));
    let port = i.public_ports.iter().find(|p| p.port == 3775).expect("the keepalive port");
    let record = m.record();
    assert_eq!(record.keepalive_url, port.url);
    assert!(record.from_template);
    assert_eq!(record.upstream_token, "up");
    assert!(l.ran.lock().unwrap().iter().any(|c| c.starts_with("bash /tmp/t337-provision-")));
    assert!(l.app.views()[0].from_template);
    assert!(OPENED.lock().unwrap().iter().any(|u| u.starts_with("t3code://pair")));
}

/// A create that fails after its VM was made hands the VM to the reaper.
#[tokio::test]
async fn a_failed_create_deletes_its_vm() {
    let fake = FakeAgent37::start().await;
    let l = launch("create-fails", fake, None).await;
    l.fake.on_exec(|_, cmd, _| {
        cmd.starts_with("bash /tmp/t337-provision-").then(|| {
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
