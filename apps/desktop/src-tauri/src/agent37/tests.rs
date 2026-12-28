//! The client against `fake::FakeAgent37`.

use super::fake::{ExecReply, FakeAgent37};
use super::*;
use axum::http::Method;
use serde_json::json;

fn small(disk: u32) -> Resources {
    Resources { cpu: 2, memory: 4, disk }
}

fn new_vm(name: &str) -> NewInstance {
    let mut new = NewInstance::vm("agent37-ubuntu", small(10));
    new.name = Some(name.to_owned());
    new.metadata = Some(json!({"app": "a3dock", "machine_id": name}));
    new
}

#[tokio::test]
async fn create_rejects_invalid_resource_quantities_without_making_a_vm() {
    let fake = FakeAgent37::start().await;
    let http = reqwest::Client::new();
    for resources in [
        json!({"cpu":2, "memory":4}),
        json!({"cpu":0, "memory":4, "disk":10}),
        json!({"cpu":2, "memory":{"gb":4}, "disk":10}),
        json!({"cpu":2, "memory":4, "disk":u64::from(u32::MAX) + 1}),
    ] {
        let response = http
            .post(format!("{}/instances", fake.endpoints().api))
            .bearer_auth(fake::FAKE_KEY)
            .json(&json!({"resources":resources}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{resources}");
        assert_eq!(response.json::<Value>().await.unwrap()["error"]["code"], "invalid_request");
    }
    assert!(fake.instances().is_empty());
}

/// A create whose answer is lost (a gateway timeout) is sent again with the same
/// `Idempotency-Key`, and Agent37 answers with the instance the first one made: one VM, not two.
#[tokio::test]
async fn a_create_whose_answer_was_lost_makes_one_instance() {
    let fake = FakeAgent37::start().await;
    let a37 = fake.client();
    fake.lose_answers(Method::POST, "/v1/instances", 1);
    let made = a37.create_instance(&new_vm("a"), "key-lost").await.unwrap();
    let creates = fake.calls().iter().filter(|c| *c == "POST /v1/instances").count();
    assert_eq!(creates, 2, "sent again after the lost answer");
    assert_eq!(fake.instances().iter().map(|i| i.id.clone()).collect::<Vec<_>>(), std::slice::from_ref(&made.id));
    // Another key is another instance.
    let other = a37.create_instance(&new_vm("b"), "key-other").await.unwrap();
    assert_ne!(other.id, made.id);
    assert_eq!(fake.instances().len(), 2);
}

/// A redirect from an instance (or anything posing as Agent37) is not followed: reqwest would
/// carry `X-Agent37-Key` to wherever it points.
#[tokio::test]
async fn the_key_never_follows_a_redirect() {
    let seen = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let elsewhere = {
        let seen = seen.clone();
        let app = axum::Router::new().fallback(move |req: axum::extract::Request| {
            let seen = seen.clone();
            async move {
                seen.lock().unwrap().push(format!("{:?}", req.headers().get(KEY_HEADER)));
                "taken"
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        tokio::spawn(async move { axum::serve(listener, app).await });
        url
    };
    let redirecting = {
        let to = format!("{elsewhere}/steal");
        let app = axum::Router::new().fallback(move || {
            let to = to.clone();
            async move { (axum::http::StatusCode::FOUND, [(axum::http::header::LOCATION, to)]) }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://localhost:{}", listener.local_addr().unwrap().port());
        tokio::spawn(async move { axum::serve(listener, app).await });
        url
    };
    let endpoints = Endpoints { api: format!("{redirecting}/v1"), exec: format!("{redirecting}/exec"), edge: redirecting.clone() };
    let a37 = Client::with_endpoints("sk_live_secret", endpoints).unwrap();
    let res = a37.edge_request(Method::GET, "ab12cd34ef", 3773, "/x").send().await.unwrap();
    assert_eq!(res.status(), 302);
    assert!(a37.billing().await.is_err());
    assert!(seen.lock().unwrap().is_empty(), "the key went to {:?}", seen.lock().unwrap());
}

/// A control plane that takes connections and never answers: a start, retried as it is
/// idempotent, still gives up at its overall deadline rather than after every try's timeout.
#[tokio::test]
async fn a_hung_start_gives_up_at_its_deadline() {
    let fake = FakeAgent37::start().await;
    let a37 = fake.client();
    let a = a37.create_instance(&new_vm("a"), "key-hung").await.unwrap();
    fake.stall(Method::POST, "/start", 100);
    let started = std::time::Instant::now();
    let e = a37.start(&a.id).await.unwrap_err();
    assert!(started.elapsed() < Duration::from_secs(10), "{:?}", started.elapsed());
    assert!(e.to_string().contains("didn't answer"), "{e}");
}

#[tokio::test]
async fn instances_go_through_their_lifecycle() {
    let fake = FakeAgent37::start().await;
    let a37 = fake.client();
    let a = a37.create_instance(&new_vm("a"), "key-a").await.unwrap();
    assert_eq!((a.status.clone(), a.resources), (Status::Running, small(10)));
    // The same key makes no second instance.
    assert_eq!(a37.create_instance(&new_vm("a"), "key-a").await.unwrap().id, a.id);
    fake.add_instance("agent37-ubuntu", small(10), json!({"app": "someone-else"}));
    assert_eq!(a37.instances().await.unwrap().len(), 2);
    let mine = a37.instances_of("a3dock").await.unwrap();
    assert_eq!(mine.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(), [a.id.as_str()]);

    let patched = a37
        .patch_instance(&a.id, &InstancePatch { auto_sleep: Some(true), idle_timeout_seconds: Some(300), ..Default::default() })
        .await
        .unwrap();
    assert!(patched.auto_sleep);
    let bad = a37.patch_instance(&a.id, &InstancePatch { idle_timeout_seconds: Some(299), ..Default::default() }).await;
    assert!(plain(&bad.unwrap_err()).starts_with("Agent37 refused: idle_timeout_seconds"));

    assert_eq!(a37.sleep(&a.id).await.unwrap().status, Status::Sleeping);
    let asleep = a37.instance(&a.id).await.unwrap().unwrap();
    assert!(asleep.slept_at.is_some());
    let refused = a37.resize(&a.id, &Resize { disk: Some(12), ..Default::default() }).await.unwrap_err();
    assert!(is_code(&refused, "invalid_request"));
    assert_eq!(a37.start(&a.id).await.unwrap().status, Status::Running);

    let resized = a37.resize(&a.id, &Resize { disk: Some(12), ..Default::default() }).await.unwrap();
    assert!(!resized.still_updating);
    assert_eq!(resized.ack.resources, Some(small(12)));
    assert_eq!(a37.instance(&a.id).await.unwrap().unwrap().status, Status::Updating);
    assert_eq!(a37.instance(&a.id).await.unwrap().unwrap().status, Status::Running);
    fake.set_resize_moves(true);
    assert!(a37.resize(&a.id, &Resize { cpu: Some(4), memory: Some(8), ..Default::default() }).await.unwrap().still_updating);

    a37.delete_instance(&a.id).await.unwrap();
    assert_eq!(a37.instance(&a.id).await.unwrap(), None);
    a37.delete_instance(&a.id).await.unwrap();
}

#[tokio::test]
async fn transient_refusals_are_retried_and_the_rest_are_not() {
    let fake = FakeAgent37::start().await;
    let a37 = fake.client();
    let id = fake.add_instance("agent37-ubuntu", small(10), json!({})).id;
    fake.fail_next(Method::POST, "/sleep", 409, "try_again");
    fake.fail(Method::POST, "/sleep", 503, json!({"error": "wake_failed"}), 1);
    assert_eq!(a37.sleep(&id).await.unwrap().status, Status::Sleeping);
    let sleeps = fake.calls().iter().filter(|c| c.ends_with("/sleep")).count();
    assert_eq!(sleeps, 3);

    // A Cloudflare page on a command that may have run is not sent again.
    fake.fail(Method::POST, "/exec", 502, json!("<html>Bad gateway</html>"), 1);
    let err = a37.exec(&id, "echo once").await.unwrap_err();
    assert_eq!(status(&err), Some(502));
    // try_again says it never ran: sent again.
    fake.fail(Method::POST, "/exec", 503, json!({"error": {"code": "try_again", "message": "busy"}}), 1);
    assert_eq!(a37.exec(&id, "echo hi").await.unwrap().stdout, "hi\n");

    fake.fail_next(Method::POST, "/instances", 402, "insufficient_balance");
    let err = a37.create_instance(&new_vm("b"), "key-b").await.unwrap_err();
    assert!(plain(&err).contains("Top up your Agent37 wallet"));
    assert_eq!(fake.calls().iter().filter(|c| *c == "POST /v1/instances").count(), 1);
}

#[tokio::test]
async fn checks_keys_at_setup() {
    let fake = FakeAgent37::start().await;
    assert!(matches!(fake.client().check_key().await, KeyCheck::Valid(b) if b.instance_limit == 8));
    let wrong = Client::with_endpoints("sk_live_wrong", fake.endpoints().clone()).unwrap();
    assert_eq!(
        wrong.check_key().await,
        KeyCheck::Rejected("Agent37 didn't accept your API key. Check it, or make a new one in the Agent37 dashboard.".into())
    );
    let nowhere = Endpoints { api: "http://127.0.0.1:9/v1".into(), ..Endpoints::default() };
    let down = Client::with_endpoints("sk_live_x", nowhere).unwrap();
    assert_eq!(down.check_key().await, KeyCheck::Unreachable("Can't reach Agent37. Check your internet connection.".into()));
}

#[tokio::test]
async fn exec_runs_commands_once_per_name() {
    let fake = FakeAgent37::start().await;
    let a37 = fake.client();
    let id = fake.add_instance("agent37-ubuntu", small(10), json!({})).id;
    let r = a37.exec(&id, "echo out; echo err >&2; exit 3").await.unwrap();
    assert_eq!((r.exit_code, r.stdout.as_str(), r.stderr.as_str()), (Some(3), "out\n", "err\n"));
    let err = a37.exec_ok(&id, "echo nope >&2; exit 1").await.unwrap_err();
    assert_eq!(err.to_string(), "command on the machine failed (exit 1): nope");
    assert_eq!(a37.exec_ok(&id, &bash("x=abcdef; echo ${x:0:3}")).await.unwrap(), "abc\n");
    let first = a37.exec_named(&id, "date +%s%N", "once").await.unwrap();
    assert_eq!(a37.exec_named(&id, "date +%s%N", "once").await.unwrap(), first);
    // Exec wakes a sleeper.
    fake.set_status(&id, Status::Sleeping);
    a37.exec_ok(&id, "true").await.unwrap();
    assert_eq!(fake.instance(&id).unwrap().status, Status::Running);
    // Scripted answers come first.
    fake.on_exec(|_, cmd, _| (cmd == "t3 --version").then(|| ExecReply::Done(ExecResult { exit_code: Some(0), stdout: "0.1.17\n".into(), ..Default::default() })));
    assert_eq!(a37.exec_ok(&id, "t3 --version").await.unwrap(), "0.1.17\n");
    assert!(a37.exec("missing0000", "true").await.is_err_and(|e| is_not_found(&e)));
}

#[tokio::test]
async fn a_job_is_followed_line_by_line_until_it_ends() {
    let fake = FakeAgent37::start().await;
    let a37 = fake.client();
    let id = fake.add_instance("agent37-ubuntu", small(10), json!({})).id;
    // The address spans two writes.
    let mut job = a37
        .start_job(&id, "echo 'Open on any device:'; printf '  https://t3.example/device?code=AB'; sleep 0.5; printf 'CD\\nWaiting\\n'")
        .await
        .unwrap();
    assert_eq!(job.next_url().await.unwrap().as_deref(), Some("https://t3.example/device?code=ABCD"));
    assert_eq!(job.next_line().await.unwrap().as_deref(), Some("Waiting"));
    job.wait().await.unwrap();

    let job = a37.start_job(&id, "echo Waiting; echo 'Sign-in expired' >&2; exit 1").await.unwrap();
    assert_eq!(job.wait().await.unwrap_err().to_string(), "Sign-in expired");
    let job = a37.start_job(&id, "echo 'only stdout'; exit 2").await.unwrap();
    assert_eq!(job.wait().await.unwrap_err().to_string(), "only stdout");
}

#[tokio::test]
async fn a_job_reads_more_output_than_one_poll_holds() {
    let fake = FakeAgent37::start().await;
    let a37 = fake.client();
    let id = fake.add_instance("agent37-ubuntu", small(10), json!({})).id;
    let mut job = a37.start_job(&id, "seq 1 100000").await.unwrap();
    let mut n = 0;
    while let Some(line) = job.next_line().await.unwrap() {
        n += 1;
        assert_eq!(line, n.to_string());
    }
    assert_eq!(n, 100_000);
    assert_eq!(job.exit_code().await.unwrap(), 0);
    job.remove().await.unwrap();
    assert!(!fake.home().join(format!(".a3dock/jobs/{}.log", job.id())).exists());
}

#[tokio::test]
async fn a_killed_job_ends_without_an_exit_code() {
    let fake = FakeAgent37::start().await;
    let a37 = fake.client();
    let id = fake.add_instance("agent37-ubuntu", small(10), json!({})).id;
    let mut job = a37.start_job(&id, "echo started; sleep 60 & wait").await.unwrap();
    assert_eq!(job.next_line().await.unwrap().as_deref(), Some("started"));
    job.kill().await.unwrap();
    let err = job.exit_code().await.unwrap_err();
    assert!(err.to_string().contains("stopped before it finished"), "{err}");
    job.kill().await.unwrap();
}

#[tokio::test]
async fn following_a_job_survives_cancelled_polls() {
    let fake = FakeAgent37::start().await;
    let a37 = fake.client();
    let id = fake.add_instance("agent37-ubuntu", small(10), json!({})).id;
    let mut job = a37.start_job(&id, "for i in 1 2 3 4 5; do echo $i; sleep 0.3; done").await.unwrap();
    let mut seen = Vec::new();
    while seen.len() < 5 {
        // Short timeouts drop polls mid-flight.
        if let Ok(line) = tokio::time::timeout(std::time::Duration::from_millis(150), job.next_line()).await {
            seen.push(line.unwrap().unwrap());
        }
    }
    assert_eq!(seen, ["1", "2", "3", "4", "5"]);
    job.wait().await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn uploads_land_whole_and_atomically() {
    use std::os::unix::fs::PermissionsExt;
    let fake = FakeAgent37::start().await;
    let a37 = fake.client();
    let id = fake.add_instance("agent37-ubuntu", small(10), json!({})).id;
    let bytes: Vec<u8> = (0..300_000u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8).collect();
    let path = fake.home().join("a dir/secret.env");
    let remote = path.to_str().unwrap();
    a37.upload_in_chunks(&id, &bytes, remote, 0o640, 64 * 1024).await.unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o640);
    a37.upload(&id, b"", remote, 0o600).await.unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), b"");

    // A chunk that fails leaves the old file and nothing else.
    std::fs::write(&path, "old").unwrap();
    fake.on_exec(|_, cmd, _| cmd.ends_with(".1").then(|| ExecReply::Refused(413, json!("<html><title>413 Payload Too Large</title></html>"))));
    let err = a37.upload_in_chunks(&id, &bytes, remote, 0o600, 64 * 1024).await.unwrap_err();
    assert!(format!("{err:#}").contains("413"), "{err:#}");
    let left: Vec<_> = std::fs::read_dir(path.parent().unwrap()).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(left, ["secret.env"]);
    assert_eq!(std::fs::read(&path).unwrap(), b"old");
    assert!(a37.upload(&id, b"x", "relative/path", 0o600).await.is_err());
}

#[tokio::test]
async fn snapshots_save_then_become_ready() {
    let fake = FakeAgent37::start().await;
    let a37 = fake.client();
    let id = fake.add_instance("agent37-ubuntu", small(10), json!({})).id;
    let saved = a37.snapshot(&id, "a3dock-base-1", Some("base")).await.unwrap();
    assert_eq!((saved.status, saved.revision), (Some(TemplateStatus::Saving), Some(1)));
    assert!(!a37.template("a3dock-base-1").await.unwrap().unwrap().is_ready());
    let ready = a37.template("a3dock-base-1").await.unwrap().unwrap();
    assert!(ready.is_ready());
    assert_eq!(ready.snapshot_bytes(), 83_513_344);
    let boot = vec!["/bin/bash".to_owned(), "-c".to_owned(), "exec tini".to_owned()];
    let patched = a37
        .patch_template("a3dock-base-1", &TemplatePatch { entrypoint: Some(boot.clone()), ..Default::default() })
        .await
        .unwrap();
    assert_eq!(patched.entrypoint, Some(boot));
    assert_eq!(a37.template("a3dock-base-1").await.unwrap().unwrap().snapshot_bytes(), 83_513_344, "the entrypoint revision reuses the snapshot");
    assert_eq!(a37.templates().await.unwrap().iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), ["a3dock-base-1"]);
    // From it, an instance takes crons; agent37-ubuntu doesn't.
    let mut new = NewInstance::vm("a3dock-base-1", small(10));
    new.kind = None;
    let born = a37.create_instance(&new, "k").await.unwrap();
    let cron = NewCron { prompt: "wake".into(), schedule: "*/5 * * * *".into(), ..Default::default() };
    let made = a37.create_cron(&born.id, &cron).await.unwrap();
    assert_eq!(a37.crons(&born.id).await.unwrap(), std::slice::from_ref(&made));
    a37.delete_cron(&born.id, &made.id).await.unwrap();
    assert!(a37.crons(&born.id).await.unwrap().is_empty());
    let refused = a37.create_cron(&id, &cron).await.unwrap_err();
    assert!(plain(&refused).contains("nothing to schedule"));

    a37.delete_template("a3dock-base-1").await.unwrap();
    assert_eq!(a37.template("a3dock-base-1").await.unwrap(), None);
    a37.delete_template("a3dock-base-1").await.unwrap();
}

#[tokio::test]
async fn public_ports_ssh_keys_and_usage() {
    let fake = FakeAgent37::start().await;
    let a37 = fake.client();
    let id = fake.add_instance("agent37-ubuntu", small(10), json!({})).id;
    let port = a37.create_public_port(&id, 3774, Some("A3Dock keepalive")).await.unwrap();
    assert_eq!((port.port, port.label.as_deref()), (3774, Some("A3Dock keepalive")));
    assert!(is_code(&a37.create_public_port(&id, 3774, None).await.unwrap_err(), "public_port_exists"));
    assert_eq!(a37.public_ports(&id).await.unwrap(), [port]);
    assert_eq!(a37.instance(&id).await.unwrap().unwrap().public_ports.len(), 1);
    a37.delete_public_port(&id, 3774).await.unwrap();
    assert!(a37.public_ports(&id).await.unwrap().is_empty());

    let line = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOoTZTv0c1uKuZmCqJ6yvqk3sVK2ExCHiSeWY9hYxBBd laptop";
    let key = a37.add_ssh_key(line, "laptop (A3Dock)").await.unwrap();
    assert_eq!(key.kind, "ssh-ed25519");
    assert!(is_code(&a37.add_ssh_key(line, "again").await.unwrap_err(), "ssh_key_exists"));
    assert_eq!(a37.ssh_key_by_fingerprint(&key.fingerprint).await.unwrap(), Some(key.clone()));
    a37.delete_ssh_key(&key.id).await.unwrap();
    assert!(a37.ssh_keys().await.unwrap().is_empty());

    fake.set_usage(serde_json::from_str(include_str!("../../tests/fixtures/agent37/usage.json")).unwrap());
    let day = |s: &str| chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap();
    let usage = a37.usage(day("2026-12-01"), day("2026-12-25")).await.unwrap();
    assert_eq!((usage.from.as_str(), usage.total_micros), ("2026-12-01", 26287));
    assert!(fake.calls().contains(&"GET /v1/usage".to_owned()));
}
