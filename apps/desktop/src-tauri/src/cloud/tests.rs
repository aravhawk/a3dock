//! Wire contracts use a loopback HTTP server. No live credential, charge or VM is required.
use super::*;
use crate::{
    keychain::KeyStore,
    store::{State, Store},
};
use axum::{
    Router,
    body::{Body, Bytes},
    http::{HeaderMap, Method, Uri},
    response::Response,
};
use std::{collections::VecDeque, path::Path, sync::Mutex};

struct Request {
    method: Method,
    path: String,
    headers: HeaderMap,
    body: Value,
}
struct Fixture {
    requests: Arc<Mutex<Vec<Request>>>,
    server: tokio::task::JoinHandle<()>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.server.abort();
    }
}

impl Fixture {
    async fn new(api: &mut http::Api, responses: Vec<(u16, Value)>) -> Self {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let prefix = url::Url::parse(&api.base).unwrap().path().trim_end_matches('/').to_owned();
        api.base = format!("http://{}{prefix}", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(vec![]));
        let calls = requests.clone();
        let mut responses = VecDeque::from(responses);
        responses.push_back((401, json!({"message":"never echo example-credential"})));
        let queue = Arc::new(Mutex::new(responses));
        let app = Router::new().fallback(move |method: Method, uri: Uri, headers: HeaderMap, body: Bytes| {
            calls.lock().unwrap().push(Request {
                method,
                path: uri.to_string(),
                headers,
                body: if body.is_empty() { Value::Null } else { serde_json::from_slice(&body).unwrap() },
            });
            let (code, answer) = queue.lock().unwrap().pop_front().expect("unexpected control plane request");
            async move {
                let wire = answer.as_str().map(str::to_owned).unwrap_or_else(|| answer.to_string());
                Response::builder()
                    .status(code)
                    .header("content-type", "application/json")
                    .body(Body::from(wire))
                    .unwrap()
            }
        });
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self { requests, server }
    }

    async fn finish(self, client: &dyn CloudProvider) -> Vec<Request> {
        let err = client.validate().await.unwrap_err().to_string();
        assert!(err.contains("401") && !err.contains("example-credential"), "{err}");
        let calls = std::mem::take(&mut *self.requests.lock().unwrap());
        for req in &calls {
            if client.id() == ProviderId::E2b {
                assert_eq!(req.headers["x-api-key"], "example-credential");
            } else if client.id() == ProviderId::Blaxel && !req.path.starts_with("/v0/") {
                assert_eq!(req.headers["x-blaxel-authorization"], "Bearer example-credential");
                assert_eq!(req.headers["x-blaxel-workspace"], "team");
                assert!(!req.headers.contains_key("authorization"));
            } else {
                assert_eq!(req.headers["authorization"], "Bearer example-credential");
            }
            assert!(!req.path.contains("example-credential"));
        }
        calls
    }
}

fn profile(id: ProviderId) -> Profile {
    let workspace = match id {
        ProviderId::Blaxel => "team",
        ProviderId::Vercel => "prj_test",
        ProviderId::Ssh => "dev-server",
        _ => "",
    };
    Profile { provider: id, workspace: workspace.into(), ..Profile::legacy() }
}
fn keys() -> KeyStore {
    KeyStore::new(Path::new("unused"))
}
fn launch(options: &LaunchOptions) -> Launch<'static> {
    Launch {
        app: "a3dock",
        tag: "a3dock-test",
        name: Some("dev"),
        size: "small",
        resources: Resources { cpu: 2, memory: 4, disk: 10 },
        options: options.clone(),
    }
}

#[test]
fn registry_matches_every_picker_entry_and_constructs_real_clients() {
    assert_eq!(ProviderRegistry::all().len(), ProviderId::ALL.len());
    assert_eq!(ProviderId::ALL.len(), 10);
    for &id in ProviderId::ALL {
        let info = id.info();
        assert_eq!(info.id, id);
        assert_eq!(serde_json::to_value(id).unwrap(), id.as_str());
        assert!(!info.idle_cost.is_empty() && !info.session.is_empty() && !info.wake.is_empty());
        assert_eq!(info.capabilities.auto_sleep, info.sleep != "None");
        assert!(!info.capabilities.instant_wake || info.sleep == "Memory");
        assert!(info.capabilities.ssh_exec_transport);
        assert!(info.capabilities.auto_sleep && info.capabilities.resize && info.capabilities.previews);
        assert!(
            info.capabilities.template_builder && info.capabilities.snapshots_or_base_env && info.template.is_some()
        );
        let mut launch = LaunchOptions { template: "team-base".into(), ..Default::default() };
        launch.validate(id).unwrap();
        launch.template = "unsafe\nname".into();
        assert!(launch.validate(id).is_err());
        let credential = if id == ProviderId::Modal { "ak-test:as-test" } else { "example-credential" };
        let p = ProviderRegistry::connect(&profile(id), credential, &keys()).unwrap();
        assert_eq!(p.id(), id);
        assert_eq!(p.agent37().is_some(), id == ProviderId::Agent37);
        if info.capabilities.api_key_auth {
            assert!(ProviderRegistry::connect(&profile(id), "", &keys()).is_err());
        }
    }
}

#[test]
fn default_account_keeps_state_and_credentials_while_profiles_isolate_endpoints() {
    let root = std::env::temp_dir().join(format!("profiles-{}", crate::proxy::auth::random_token()));
    struct Cleanup(std::path::PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let _cleanup = Cleanup(root.clone());
    let mut profiles = Profiles::load(&root).unwrap();
    let legacy = profiles.selected().unwrap();
    assert_eq!(legacy.dir(&root).unwrap(), root);
    assert_eq!(legacy.key_name().unwrap(), "agent37-api-key");
    assert_eq!(crate::keychain::SERVICE, "dev.aravjain.a3dock");
    Store::new(&root).save(&State { retired_ports: vec![34826], ..Default::default() }).unwrap();
    let mut e2b = profile(ProviderId::E2b);
    e2b.endpoint = "https://api.machines.minitap.ai".into();
    profiles.select(e2b.clone()).unwrap();
    let mut another = e2b.clone();
    another.endpoint = "https://api.other.com".into();
    assert!(profiles.select(another.clone()).is_err());
    another.account = "other".into();
    profiles.select(another.clone()).unwrap();
    assert_ne!(e2b.key_name().unwrap(), another.key_name().unwrap());
    assert_ne!(e2b.dir(&root).unwrap(), another.dir(&root).unwrap());
    profiles.save(&root).unwrap();
    assert_eq!(Profiles::load(&root).unwrap().selected(), Some(&another));
    assert_eq!(Store::new(&root).load().unwrap().retired_ports, vec![34826]);
    {
        let old = KeyStore::new(&root);
        old.save("legacy").unwrap();
        let new = KeyStore::for_profile(&root, &another).unwrap();
        new.save("separate").unwrap();
        assert_eq!(
            KeyStore::for_profile(&root, &Profile::legacy()).unwrap().load().unwrap().as_deref(),
            Some("legacy")
        );
        assert_eq!(KeyStore::for_profile(&root, &e2b).unwrap().load().unwrap(), None);
        assert!(!std::fs::read_to_string(root.join(crate::branding::PROFILE_FILE)).unwrap().contains("separate"));
    }
    another.account = "../escape".into();
    assert!(another.dir(&root).is_err());
}

#[test]
fn reject_invalid_accounts_routes_and_template_options() {
    assert!(serde_json::from_value::<Profile>(json!({"account": "default"})).is_err());
    assert_eq!(serde_json::from_value::<Profile>(json!({"provider":"boat"})).unwrap(), profile(ProviderId::Boat));
    for endpoint in [
        "http://api.example.com",
        "https://name:key@api.example.com",
        "https://api.example.com/x",
        "https://api.example.com?key=1",
    ] {
        let mut p = profile(ProviderId::E2b);
        p.endpoint = endpoint.into();
        assert!(p.validate().is_err());
    }
    assert!(http::trusted_url("https://daytona.com.example.org", &["daytona.com"]).is_err());
    assert!(http::segment("..").is_err());
    let mut p = profile(ProviderId::Ssh);
    for bad in ["-v", "root@host", "prod; command", "host\nother"] {
        p.workspace = bad.into();
        assert!(p.validate().is_err());
    }
    let opts = LaunchOptions { secrets: vec!["SERVICE_API_KEY".into()], ..Default::default() };
    assert!(opts.validate(ProviderId::Instabox).is_ok());
    assert!(opts.validate(ProviderId::Boat).is_err());
    assert!(
        LaunchOptions { secrets: vec!["KEY=value".into()], ..Default::default() }
            .validate(ProviderId::Instabox)
            .is_err()
    );
}

#[tokio::test]
async fn boat_trial_retry_preserves_disk_and_distinguishes_archiving_from_archived() {
    let mut c = boat::Client::new(&profile(ProviderId::Boat), "example-credential", &keys()).unwrap();
    let server = Fixture::new(
        &mut c.api,
        vec![
            (400, json!({"code":"trial_auto_stop_required"})),
            (201, json!({"sandbox":{"id":"bx_1","state":"ready","labels":{"app":"a3dock"}}})),
            (200, json!({"exitCode":4,"stdout":"out","stderr":"err","timedOut":false})),
            (200, json!({"url":"https://test-3777.on.boat.dev?_token=port-secret","access":"private"})),
            (202, json!({"status":"archiving"})),
            (200, json!({"sandbox":{"id":"bx_1","state":"archiving"}})),
            (200, json!({"sandbox":{"id":"bx_1","state":"archived"}})),
            (200, json!({})),
            (200, json!({"dollars":0.125,"seconds":180})),
            (204, json!("")),
        ],
    )
    .await;
    let machine =
        c.create(&launch(&LaunchOptions { template: "my-tools".into(), ..Default::default() })).await.unwrap();
    assert!(machine.belongs_to("a3dock"));
    assert_eq!(machine.status, Status::Running);
    assert_eq!(c.exec("bx_1", "false").await.unwrap().exit_code, Some(4));
    let edge = c.route("bx_1").await.unwrap();
    assert_eq!(edge.headers["cookie"], "_port_auth=port-secret");
    assert!(!edge.url.contains("secret"));
    c.sleep("bx_1").await.unwrap();
    assert_eq!(c.instance("bx_1").await.unwrap().unwrap().status, Status::Stopping);
    assert_eq!(c.instance("bx_1").await.unwrap().unwrap().status, Status::Stopped);
    c.start("bx_1").await.unwrap();
    let today = chrono::Utc::now().date_naive();
    assert_eq!(c.usage(today, today, &["bx_1".into()]).await.unwrap().row("bx_1").unwrap().total_micros, 125000);
    c.delete_instance("bx_1").await.unwrap();
    let r = server.finish(&c).await;
    assert_eq!((&r[0].method, r[0].path.as_str()), (&Method::POST, "/api/v1/sandboxes"));
    assert!(r[0].body["ttlSeconds"].is_null());
    assert_eq!(r[0].body["from"], "my-tools");
    assert_eq!(r[1].body["ttlSeconds"], 7200);
    assert_ne!(r[0].headers["idempotency-key"], r[1].headers["idempotency-key"]);
    assert_eq!(r[4].body, json!({"requireDiskRetention":true}));
    assert_eq!(r[7].path, "/api/v1/sandboxes/bx_1/resume");
    assert_eq!(r[9].headers["x-ascii-confirm-delete"], "bx_1");
}

#[tokio::test]
async fn instabox_uses_operations_and_observed_state_plus_org_list_prices() {
    let mut c = instabox::Client::new(&profile(ProviderId::Instabox), "example-credential", &keys()).unwrap();
    let server=Fixture::new(&mut c.api,vec![
        (202,json!({"id":"op_1","machineId":"m_1","state":"queued"})),
        (200,json!({"id":"m_1","state":"running","desiredState":"suspended"})),
        (200,json!({"exitCode":0,"stdout":"ok","stderr":"","timedOut":false})),
        (200,json!({"access":"private","url":"https://3777-1.apps.instabox.sh/","token":"ibp_ok"})),
        (202,json!({"state":"succeeded"})),
        (200,json!({"id":"m_1","state":"suspended"})),
        (200,json!({"state":"succeeded"})),
        (200,json!({"total":1,"machines":[{"id":"m_1","computeUSD":0.03,"diskUSD":0.01,"egressUSD":0.02,"runningSeconds":60}]})),
        (200,json!({"state":"succeeded"}))
    ]).await;
    let opts =
        LaunchOptions { secrets: vec!["SERVICE_KEY".into()], template: "snapshot:s_1".into(), ..Default::default() };
    assert_eq!(c.create(&launch(&opts)).await.unwrap().id, "m_1");
    assert_eq!(c.instance("m_1").await.unwrap().unwrap().status, Status::Running);
    assert_eq!(c.exec("m_1", "pwd").await.unwrap().stdout, "ok");
    assert_eq!(c.route("m_1").await.unwrap().headers["authorization"], "Bearer ibp_ok");
    c.sleep("m_1").await.unwrap();
    c.start("m_1").await.unwrap();
    let today = chrono::Utc::now().date_naive();
    assert_eq!(c.usage(today, today, &[]).await.unwrap().row("m_1").unwrap().total_micros, 60000);
    c.delete_instance("m_1").await.unwrap();
    let r = server.finish(&c).await;
    assert_eq!(r[0].body["snapshotId"], "s_1");
    assert!(
        r[0].body.get("private").is_none(),
        "Personal-only machines cannot be created with OAuth or restored from snapshots"
    );
    assert_eq!(r[0].body["secrets"], json!(["SERVICE_KEY"]));
    assert_eq!(r[3].body["access"], "private");
    assert_eq!(r[4].path, "/v1/machines/m_1/suspend");
    assert!(r[4].headers.contains_key("idempotency-key"));
    assert_eq!(r[6].path, "/v1/machines/m_1/resume");
    assert_eq!(r[8].headers["x-confirm-delete"], "m_1");
}

#[tokio::test]
async fn agent37_adapter_keeps_control_plane_edge_and_lifecycle_semantics() {
    let fake = agent37::fake::FakeAgent37::start().await;
    let p = Provider::from(fake.client());
    let i = p.create(&launch(&LaunchOptions::default())).await.unwrap();
    assert_eq!(p.instances_of("a3dock").await.unwrap()[0].id, i.id);
    let edge = p.edge(&i.id, 3773, "unused").unwrap();
    assert!(!edge.portable);
    assert!(edge.headers.contains_key(agent37::KEY_HEADER));
    p.sleep(&i.id).await.unwrap();
    assert_eq!(p.instance(&i.id).await.unwrap().unwrap().status, Status::Sleeping);
    p.start(&i.id).await.unwrap();
    assert_eq!(p.instance(&i.id).await.unwrap().unwrap().status, Status::Running);
    let (reference, meter) = p.save_image(&i.id, "saved-profile").await.unwrap();
    assert_eq!(reference, "saved-profile");
    assert!(meter.is_some());
    assert_eq!(meter, fake.template(&reference).unwrap().revisions[0].snapshot_id);
    fake.fail_next(Method::GET, "/v1/instances", 403, "denied");
    assert!(p.instances().await.is_err());
    p.delete_instance(&i.id).await.unwrap();
    assert!(fake.calls().contains(&format!("POST /v1/instances/{}/sleep", i.id)));
}

#[tokio::test]
async fn daytona_reports_truncation_on_any_log_page() {
    for (first, last) in [(true, false), (false, true), (false, false)] {
        let mut c = daytona::Client::new(&profile(ProviderId::Daytona), "example-credential", &keys()).unwrap();
        let server = Fixture::new(
            &mut c.api,
            vec![
                (200, json!({"id":"p1","exitCode":0,"logs":{
                    "frames":[{"channel":"stdout","data":"out"}],
                    "truncatedHead":first,"nextCursor":"next","eof":false
                }})),
                (200, json!({
                    "frames":[{"channel":"stderr","data":"err"}],
                    "truncatedHead":last,"nextCursor":"end","eof":true
                })),
            ],
        )
        .await;
        c.use_fixture_toolbox("d1");
        let result = c.exec("d1", "example").await.unwrap();
        assert_eq!(result.stdout, "out");
        assert_eq!(result.stderr, "err");
        assert_eq!(result.truncated, first || last);
        let calls = server.finish(&c).await;
        assert_eq!(calls[1].path, "/d1/processes/p1/logs?cursor=next");
    }
}

#[tokio::test]
async fn daytona_maps_terminal_api_statuses() {
    let mut c = daytona::Client::new(&profile(ProviderId::Daytona), "example-credential", &keys()).unwrap();
    let cases = [
        ("failed", Status::Failed),
        ("lost", Status::Failed),
        ("deleting", Status::Deleting),
        ("deleted", Status::Deleted),
    ];
    let responses = cases.iter().map(|(status, _)| (200, json!({"id":"d1","status":status}))).collect();
    let server = Fixture::new(&mut c.api, responses).await;
    for (raw, expected) in cases {
        assert_eq!(c.instance("d1").await.unwrap().unwrap().status, expected, "{raw}");
    }
    server.finish(&c).await;
}

#[tokio::test]
async fn daytona_creates_a_private_vm_and_requests_pause_then_start() {
    let mut c = daytona::Client::new(&profile(ProviderId::Daytona), "example-credential", &keys()).unwrap();
    let server = Fixture::new(
        &mut c.api,
        vec![
            (202, json!({"id":"d1","status":"pending"})),
            (200, json!({"sandboxes":[{"id":"d1","status":"started","labels":{"machine":"a3dock-test"}}]})),
            (200, json!({"url":"https://3777-d1.daytona.works","token":"preview"})),
            (200, json!({})),
            (200, json!({"id":"d1","status":"paused"})),
            (200, json!({"id":"d1","status":"paused"})),
            (200, json!({})),
            (204, json!("")),
        ],
    )
    .await;
    assert_eq!(c.create(&launch(&LaunchOptions::default())).await.unwrap().status, Status::Starting);
    assert_eq!(c.instances().await.unwrap()[0].status, Status::Running);
    assert_eq!(c.route("d1").await.unwrap().headers["x-daytona-preview-token"], "preview");
    c.sleep("d1").await.unwrap();
    assert_eq!(c.instance("d1").await.unwrap().unwrap().status, Status::Sleeping);
    c.start("d1").await.unwrap();
    c.delete_instance("d1").await.unwrap();
    let r = server.finish(&c).await;
    assert_eq!(r[0].path, "/sandboxes");
    assert_eq!(r[0].body["persistent"], true);
    assert_eq!(r[0].body["cpu"], 1.0);
    assert_eq!(r[0].body["memory_mib"], 4096);
    assert_eq!(r[0].body["disk_mib"], 10240);
    assert!(r[0].body.get("image").is_none());
    assert!(r[1].path.starts_with("/sandboxes/search?"));
    assert_eq!(r[0].body["lifecycle_policy"]["timeout_seconds"], 86400);
    assert_eq!(r[0].body["lifecycle_policy"]["on_timeout"], "pause");
    assert_eq!(r[0].body["lifecycle_policy"]["idle_expiry_seconds"], 1800);
    assert_eq!(r[0].body["lifecycle_policy"]["on_idle_timeout"], "pause");
    assert_eq!(r[2].method, Method::POST);
    assert_eq!(r[2].path, "/sandboxes/d1/ports/3777/preview-url");
    assert_eq!(r[3].path, "/sandboxes/d1/pause");
    assert_eq!(r[6].path, "/sandboxes/d1/resume");
    assert_eq!(r[7].method, Method::DELETE);
}

#[tokio::test]
async fn e2b_compatible_endpoint_has_separate_envd_and_traffic_tokens() {
    let mut profile = profile(ProviderId::E2b);
    profile.endpoint = "https://api.machines.minitap.ai".into();
    let mut c = e2b::Client::new(&profile, "example-credential", &keys()).unwrap();
    assert!(!c.info().capabilities.template_builder);
    assert_eq!(c.info().name, "Minitap Machines");
    assert!(c.snapshot("box1", "test").await.is_err());
    let session = json!({"sandboxID":"box1","domain":"machines.minitap.ai","trafficAccessToken":"traffic","envdAccessToken":"envd"});
    let server = Fixture::new(
        &mut c.api,
        vec![
            (201, session.clone()),
            (204, json!("")),
            (200, json!([{"sandboxID":"box1","state":"paused"}])),
            (201, session),
            (204, json!("")),
        ],
    )
    .await;
    c.create(&launch(&LaunchOptions::default())).await.unwrap();
    let edge = c.route("box1").await.unwrap();
    assert_eq!(edge.url, "https://3777-box1.machines.minitap.ai");
    assert_eq!(edge.headers["e2b-traffic-access-token"], "traffic");
    assert_eq!(edge.headers.len(), 1);
    c.sleep("box1").await.unwrap();
    assert_eq!(c.instances().await.unwrap()[0].status, Status::Sleeping);
    c.start("box1").await.unwrap();
    c.delete_instance("box1").await.unwrap();
    let r = server.finish(&c).await;
    assert_eq!(r[0].path, "/v2/sandboxes");
    assert_eq!(r[0].body["network"]["allowPublicTraffic"], false);
    assert_eq!(r[0].body["autoPause"], true);
    assert_eq!(r[1].path, "/sandboxes/box1/pause");
    assert!(r[2].path.contains("state=running%2Cpaused"));
    assert_eq!(r[3].path, "/v2/sandboxes/box1/connect");
    assert_eq!(r[4].method, Method::DELETE);
}

#[tokio::test]
async fn sprites_versioned_contract_maps_memory_and_disk_and_spend_limit() {
    let mut c = sprites::Client::new(&profile(ProviderId::Sprites), "example-credential", &keys()).unwrap();
    let server = Fixture::new(
        &mut c.api,
        vec![
            (201, json!({"name":"a3dock-test","status":"running","labels":["app=a3dock","machine=a3dock-test"]})),
            (200, json!("{\"type\":\"status\"}\n{\"type\":\"exec\",\"exit_status\":0,\"stdout\":\"ok\"}\n")),
            (200, json!({"type":"stopped"})),
            (200, json!({"name":"a3dock-test","status":"suspended"})),
            (200, json!({"name":"a3dock-test","status":"warm"})),
            (200, json!({"type":"resumed"})),
            (200, json!({})),
            (200, json!({"type":"error"})),
        ],
    )
    .await;
    let i = c.create(&launch(&LaunchOptions::default())).await.unwrap();
    assert!(i.belongs_to("a3dock"));
    assert_eq!(c.exec(&i.id, "pwd").await.unwrap().stdout, "ok");
    c.sleep(&i.id).await.unwrap();
    assert_eq!(c.instance(&i.id).await.unwrap().unwrap().status, Status::Sleeping);
    assert_eq!(c.instance(&i.id).await.unwrap().unwrap().status, Status::Stopped);
    c.start(&i.id).await.unwrap();
    c.set_limit(&i.id, Some(5.25)).await.unwrap();
    assert!(c.sleep(&i.id).await.is_err());
    let r = server.finish(&c).await;
    assert_eq!(r[0].headers["sprites-api-version"], "2026-12-01");
    assert_eq!(r[0].body["config"]["auto_idle"], "suspend");
    assert_eq!(r[1].body["argv"], json!(["bash", "-lc", "pwd"]));
    assert_eq!(r[2].path, "/v1/sprites/a3dock-test/suspend");
    assert_eq!(r[6].method, Method::PUT);
    assert_eq!(r[6].body, json!({"spend_limit":{"amount_cents":525}}));
}

#[tokio::test]
async fn blaxel_standby_is_distinct_from_deployment() {
    let mut c = blaxel::Client::new(&profile(ProviderId::Blaxel), "example-credential", &keys()).unwrap();
    let meta = json!({"name":"sandbox","url":"https://sbx-test.bl.run","labels":{"app":"a3dock"}});
    let server = Fixture::new(
        &mut c.api,
        vec![
            (201, json!({"metadata":meta,"status":"DEPLOYING"})),
            (200, json!({"data":[{"metadata":meta,"status":"DEPLOYED","state":"STANDBY"}]})),
            (200, json!({"metadata":meta,"status":"DEPLOYED","state":"RUNNING"})),
            (204, json!("")),
        ],
    )
    .await;
    assert_eq!(c.create(&launch(&LaunchOptions::default())).await.unwrap().status, Status::Starting);
    assert_eq!(c.instances().await.unwrap()[0].status, Status::Sleeping);
    assert_eq!(c.instance("sandbox").await.unwrap().unwrap().status, Status::Running);
    let edge = c.route("sandbox").await.unwrap();
    assert_eq!(edge.url, "https://sbx-test.bl.run/port/3777");
    assert_eq!(edge.headers["x-blaxel-workspace"], "team");
    c.delete_instance("sandbox").await.unwrap();
    let r = server.finish(&c).await;
    assert_eq!(r[0].path, "/v0/sandboxes");
    assert_eq!(r[0].headers["x-blaxel-workspace"], "team");
    assert_eq!(r[0].body["spec"]["runtime"]["ports"][0]["target"], 3777);
    assert_eq!(r[3].method, Method::DELETE);
}

#[tokio::test]
async fn blaxel_waits_for_long_commands_and_uses_the_data_plane_for_standby_and_resume() {
    let mut c = blaxel::Client::new(&profile(ProviderId::Blaxel), "example-credential", &keys()).unwrap();
    let server = Fixture::new(
        &mut c.api,
        vec![
            (200, json!({"name":"first","status":"running"})),
            (200, json!({"name":"first","status":"running"})),
            (200, json!({"name":"first","status":"completed","exitCode":0,"stdout":"ready"})),
            (200, json!({"name":"second","status":"failed","exitCode":17,"stderr":"error"})),
            (204, json!("")),
            (200, json!([])),
        ],
    )
    .await;
    c.use_fixture_endpoint("dev");
    let result = c.exec("dev", "echo ready").await.unwrap();
    assert!(result.success());
    assert_eq!(result.stdout, "ready");
    let failed = c.exec("dev", "exit 17").await.unwrap();
    assert_eq!(failed.exit_code, Some(17));
    assert_eq!(failed.stderr, "error");
    c.sleep("dev").await.unwrap();
    assert_eq!(c.start("dev").await.unwrap().status, Status::Starting);
    let calls = server.finish(&c).await;
    assert_eq!(calls[0].path, "/process");
    assert_eq!(calls[0].method, Method::POST);
    assert_eq!(calls[0].body["waitForCompletion"], false);
    assert_eq!(calls[0].body["timeout"], 600);
    assert!(calls[0].body["command"].as_str().unwrap().contains("echo ready"));
    assert_eq!(calls[1].path, "/process/first/wait?timeout=55");
    assert_eq!(calls[2].path, calls[1].path);
    assert_eq!(calls[4].path, "/standby");
    assert_eq!(calls[4].method, Method::POST);
    assert_eq!(calls[5].path, "/process");
    assert_eq!(calls[5].method, Method::GET);
}

#[tokio::test]
async fn vercel_never_resumes_on_a_poll_and_executes_in_the_current_session() {
    let mut c = vercel::Client::new(&profile(ProviderId::Vercel), "example-credential", &keys()).unwrap();
    let running = json!({"sandbox":{"name":"box","status":"running"},"session":{"id":"session-1"}});
    let server = Fixture::new(
        &mut c.api,
        vec![
            (201, running.clone()),
            (200, running.clone()),
            (
                200,
                json!(
                    "{\"command\":{\"id\":\"c\"}}\n{\"stream\":\"stdout\",\"data\":\"ok\"}\n{\"command\":{\"exitCode\":0}}"
                ),
            ),
            (200, running.clone()),
            (200, json!({})),
            (200, json!({"sandbox":{"name":"box","status":"stopped"}})),
            (200, running),
            (200, json!({})),
        ],
    )
    .await;
    c.create(&launch(&LaunchOptions::default())).await.unwrap();
    assert_eq!(c.exec("box", "pwd").await.unwrap().stdout, "ok");
    c.sleep("box").await.unwrap();
    assert_eq!(c.instance("box").await.unwrap().unwrap().status, Status::Stopped);
    c.start("box").await.unwrap();
    c.delete_instance("box").await.unwrap();
    let r = server.finish(&c).await;
    assert_eq!(r[0].path, "/v3/sandboxes");
    assert_eq!(r[0].body["persistent"], true);
    assert_eq!(r[2].path, "/v2/sandboxes/sessions/session-1/cmd");
    assert_eq!(r[2].body["logs"], true);
    assert_eq!(r[4].path, "/v2/sandboxes/sessions/session-1/stop");
    assert_eq!(r[5].path, "/v2/sandboxes/box?projectId=prj_test&resume=false");
    assert!(r[6].path.ends_with("resume=true"));
    assert_eq!(r[7].method, Method::DELETE);
}

#[tokio::test]
async fn ssh_detaches_only_its_host_and_modal_does_not_simulate_pause_by_termination() {
    let ssh = ssh::Client::new(&profile(ProviderId::Ssh), "", &keys()).unwrap();
    assert!(ssh.sleep("dev-server").await.is_err());
    assert!(ssh.delete_instance("another").await.is_err());
    ssh.delete_instance("dev-server").await.unwrap();
    assert!(modal::Client::new(&profile(ProviderId::Modal), "secret", &keys()).is_err());
    let modal = modal::Client::new(&profile(ProviderId::Modal), "ak-test:as-test", &keys()).unwrap();
    assert!(modal.sleep("sb-test").await.is_err());
    for (state, expected) in
        [("starting", Status::Starting), ("ready", Status::Running), ("terminated", Status::Deleted)]
    {
        assert_eq!(super::modal::parse(&json!({"id":"sb-test","state":state})).unwrap().status, expected);
    }
}

#[tokio::test]
async fn ignored_boat_pause_is_retried_then_independently_verified_without_forcing() {
    let mut c = boat::Client::new(&profile(ProviderId::Boat), "example-credential", &keys()).unwrap();
    let ready = json!({"sandbox":{"id":"bx_1","state":"running"}});
    let server = Fixture::new(
        &mut c.api,
        vec![
            (202, json!({})),
            (200, ready.clone()),
            (200, ready.clone()),
            (200, ready),
            (202, json!({})),
            (200, json!({"sandbox":{"id":"bx_1","state":"archiving"}})),
            (200, json!({"sandbox":{"id":"bx_1","state":"archived"}})),
        ],
    )
    .await;
    let provider = Provider::new(c);
    assert_eq!(provider.verified_sleep("bx_1").await.unwrap().status, Status::Stopped);
    let requests = server.finish(&*provider).await;
    let stops: Vec<_> = requests.iter().filter(|r| r.method == Method::POST).collect();
    assert_eq!(stops.len(), 2);
    assert!(stops.iter().all(|s| s.body == json!({"requireDiskRetention":true})));
}

#[tokio::test]
async fn instabox_operation_success_without_observed_sleep_is_a_failure() {
    let mut c = instabox::Client::new(&profile(ProviderId::Instabox), "example-credential", &keys()).unwrap();
    let mut replies = vec![];
    for observations in [3, 3, 10] {
        replies.push((202, json!({"state":"succeeded"})));
        replies
            .extend((0..observations).map(|_| (200, json!({"id":"m_1","state":"running","desiredState":"suspended"}))));
    }
    let server = Fixture::new(&mut c.api, replies).await;
    let provider = Provider::new(c);
    assert!(provider.verified_sleep("m_1").await.unwrap_err().to_string().contains("has not confirmed"));
    let requests = server.finish(&*provider).await;
    assert_eq!(requests.iter().filter(|r| r.method == Method::POST).count(), 3);
    assert!(requests.iter().all(|r| r.method != Method::DELETE));
}

#[tokio::test]
async fn snapshots_wait_for_the_saved_artifact_and_preserve_source_identity() {
    let mut boat = boat::Client::new(&profile(ProviderId::Boat), "example-credential", &keys()).unwrap();
    let f = Fixture::new(
        &mut boat.api,
        vec![
            (202, json!({"snapshot":{"name":"base","sourceSandboxId":"m","status":"saving"}})),
            (200, json!({"snapshot":{"name":"base","sourceSandboxId":"m","status":"ready"}})),
        ],
    )
    .await;
    assert_eq!(boat.snapshot("m", "base").await.unwrap(), "base");
    let calls = f.finish(&boat).await;
    assert_eq!(calls[0].body, json!({"name":"base","sandboxId":"m","exact":true}));
    assert_eq!(calls[1].path, "/api/v1/saved-snapshots/base");

    let mut ib = instabox::Client::new(&profile(ProviderId::Instabox), "example-credential", &keys()).unwrap();
    let f = Fixture::new(
        &mut ib.api,
        vec![
            (202, json!({"state":"succeeded"})),
            (200, json!({"state":"running","id":"m"})),
            (202, json!({"state":"succeeded"})),
            (200, json!({"state":"stopped","id":"m"})),
            (201, json!({"sourceMachineId":"m","id":"sn_example","status":"ready"})),
        ],
    )
    .await;
    assert!(ib.snapshot("m", "base").await.unwrap_err().to_string().contains("billing"));
    assert_eq!(ib.snapshot("m", "base").await.unwrap(), "snapshot:sn_example");
    let calls = f.finish(&ib).await;
    assert_eq!(calls[2].path, "/v1/machines/m/stop");
    assert_eq!(calls[4].path, "/v1/machines/m/snapshots");
    assert_eq!(calls[4].headers["idempotency-key"], "base");

    let mut day = daytona::Client::new(&profile(ProviderId::Daytona), "example-credential", &keys()).unwrap();
    let f = Fixture::new(
        &mut day.api,
        vec![
            (200, json!({"id":"img_1","status":"pending"})),
            (200, json!({"id":"img_1","name":"base","status":"ready"})),
        ],
    )
    .await;
    assert_eq!(day.snapshot("m", "base").await.unwrap(), "base");
    let calls = f.finish(&day).await;
    assert_eq!(calls[0].path, "/sandboxes/m/images");
    assert_eq!(calls[0].body, json!({"name":"base"}));
    assert_eq!(calls[1].path, "/images/img_1");

    let mut e2b = e2b::Client::new(&profile(ProviderId::E2b), "example-credential", &keys()).unwrap();
    let f = Fixture::new(&mut e2b.api, vec![(201, json!({"snapshotID":"snap","names":["base"]}))]).await;
    assert_eq!(e2b.snapshot("m", "base").await.unwrap(), "snap");
    let calls = f.finish(&e2b).await;
    assert_eq!(calls[0].body, json!({"name":"base","memory":false}));
    assert_eq!(calls[0].path, "/sandboxes/m/snapshots");
}

#[tokio::test]
async fn checkpoint_forks_and_session_snapshots_use_the_right_source() {
    let mut vercel = vercel::Client::new(&profile(ProviderId::Vercel), "example-credential", &keys()).unwrap();
    let f = Fixture::new(
        &mut vercel.api,
        vec![
            (200, json!({"sandbox":{"name":"m","status":"running"},"session":{"id":"ss"}})),
            (201, json!({"snapshot":{"id":"snap","sourceSessionId":"ss","status":"created"}})),
        ],
    )
    .await;
    assert_eq!(vercel.snapshot("m", "base").await.unwrap(), "snap");
    let calls = f.finish(&vercel).await;
    assert_eq!(calls[1].path, "/v2/sandboxes/sessions/ss/snapshot");

    let mut blaxel = blaxel::Client::new(&profile(ProviderId::Blaxel), "example-credential", &keys()).unwrap();
    let f = Fixture::new(
        &mut blaxel.api,
        vec![
            (201, json!({"id":"sn","status":"pending"})),
            (200, json!({"id":"sn","status":"ready"})),
            (200, json!({"type":"sandbox","name":"a3dock-test"})),
        ],
    )
    .await;
    let options = LaunchOptions { template: blaxel.snapshot("m", "base").await.unwrap(), ..Default::default() };
    assert_eq!(blaxel.create(&launch(&options)).await.unwrap().id, "a3dock-test");
    let calls = f.finish(&blaxel).await;
    assert_eq!(calls[0].body["source"]["name"], "m");
    assert_eq!(calls[2].path, "/v0/snapshots/sn/fork");
    assert_eq!(calls[2].body, json!({"targetType":"sandbox","targetName":"a3dock-test"}));

    let mut sprites = sprites::Client::new(&profile(ProviderId::Sprites), "example-credential", &keys()).unwrap();
    let f = Fixture::new(
        &mut sprites.api,
        vec![
            (200, json!({"type":"complete"})),
            (200, json!({"id":"base"})),
            (200, json!({"type":"complete","sprite_name":"a3dock-test"})),
            (200, json!({"name":"a3dock-test","status":"running"})),
        ],
    )
    .await;
    let options = LaunchOptions { template: sprites.snapshot("m", "base").await.unwrap(), ..Default::default() };
    assert_eq!(options.template, "m/base");
    assert_eq!(sprites.create(&launch(&options)).await.unwrap().id, "a3dock-test");
    let calls = f.finish(&sprites).await;
    assert_eq!(calls[2].path, "/v1/sprites/m/fork");
    assert_eq!(calls[2].body, json!({"id":"base","new_sprite_name":"a3dock-test"}));
    assert_eq!(calls[3].method, Method::PUT);
    assert_eq!(calls[3].body["url_settings"]["auth"], "sprite");
}

#[tokio::test]
async fn deletion_requires_an_independent_read_and_never_reissues_a_mutation() {
    let mut boat = boat::Client::new(&profile(ProviderId::Boat), "example-credential", &keys()).unwrap();
    let running = json!({"sandbox":{"id":"bx_1","state":"running"}});
    let mut responses = vec![(204, Value::Null), (200, running.clone()), (404, Value::Null), (204, Value::Null)];
    responses.extend(vec![(200, running); 16]);
    let server = Fixture::new(&mut boat.api, responses).await;
    let p = Provider::new(boat);
    let current = machine("bx_1", Status::Running, &Value::Null).unwrap();
    assert!(p.delete_and_confirm("different", &current).await.is_err());
    p.delete_and_confirm("bx_1", &current).await.unwrap();
    let error = p.delete_and_confirm("bx_1", &current).await.unwrap_err();
    assert!(error.to_string().contains("still be billing"));
    let requests = server.finish(&*p).await;
    assert_eq!(requests.iter().filter(|r| r.method == Method::DELETE).count(), 2);
}

#[tokio::test]
async fn a_deleted_meter_is_unknown_and_does_not_zero_the_account() {
    let mut boat = boat::Client::new(&profile(ProviderId::Boat), "example-credential", &keys()).unwrap();
    let server = Fixture::new(
        &mut boat.api,
        vec![(404, Value::Null), (200, json!({"seconds":60,"dollars":0.25})), (403, Value::Null)],
    )
    .await;
    let today = chrono::Utc::now().date_naive();
    let ids = ["one".into(), "two".into()];
    let usage = boat.usage(today, today, &ids).await.unwrap();
    assert_eq!(ids.iter().filter(|id| usage.unavailable(id)).count(), 1);
    assert_eq!(ids.iter().filter_map(|id| usage.row(id)).map(|row| row.total_micros).sum::<i64>(), 250000);
    assert!(boat.usage(today, today, &ids[..1]).await.is_err());
    server.finish(&boat).await;
}

#[test]
fn fork_recovery_uses_the_exact_allocation_nonce_even_with_inherited_labels() {
    let p = ProviderRegistry::connect(&profile(ProviderId::Blaxel), "example-credential", &keys()).unwrap();
    let tag = "a3dock-f34a5j8vclh7b981";
    let inherited = json!({"app":"a3dock","machine":"a3dock-aaaaaaaaaaaaaaaa"});
    let fork = machine(tag, Status::Running, &inherited).unwrap();
    assert!(p.matches_launch(&fork, "a3dock", tag));
    assert!(!p.matches_launch(&fork, "a3dock", "a3dock-aaaaaaaaaaaaaaaa"));
    let other = machine("a3dock-old", Status::Running, &Value::Null).unwrap();
    assert!(!p.matches_launch(&other, "a3dock", "a3dock-old"));
    let p = ProviderRegistry::connect(&profile(ProviderId::Boat), "example-credential", &keys()).unwrap();
    assert!(!p.matches_launch(&fork, "a3dock", tag));
    assert!(p.matches_launch(&fork, "a3dock", "a3dock-aaaaaaaaaaaaaaaa"));
}

#[tokio::test]
async fn instabox_disk_only_patch_never_shrinks_restarts_or_changes_a_free_machine() {
    let mut c = instabox::Client::new(&profile(ProviderId::Instabox), "example-credential", &keys()).unwrap();
    let vm =
        |size: u32, free: bool| json!({"id":"m_1","state":"running","free":free,"spec":{"persistentDiskGiB":size}});
    let server = Fixture::new(
        &mut c.api,
        vec![
            (200, vm(20, true)),
            (200, vm(40, false)),
            (200, vm(20, false)),
            (200, vm(32, false)),
            (200, vm(32, false)),
            (200, vm(32, false)),
        ],
    )
    .await;
    let grow = |size| Resize { disk: Some(size), ..Default::default() };
    assert!(c.resize("m_1", &grow(1025)).await.is_err());
    assert!(c.resize("m_1", &grow(32)).await.unwrap_err().to_string().contains("Free"));
    assert!(c.resize("m_1", &grow(32)).await.unwrap_err().to_string().contains("shrinking"));
    let resized = c.resize("m_1", &grow(32)).await.unwrap();
    assert_eq!(resized.ack.resources.unwrap().disk, 32);
    assert!(!resized.still_updating);
    assert!(c.resize("m_1", &grow(40)).await.unwrap_err().to_string().contains("did not confirm"));
    let calls = server.finish(&c).await;
    assert_eq!(calls[3].method, Method::PATCH);
    assert_eq!(calls[3].path, "/v1/machines/m_1");
    assert_eq!(calls[3].body, json!({"persistentDiskGiB":32}));
    assert!(calls[3].headers.contains_key("idempotency-key"));
    assert_eq!(calls.iter().filter(|c| c.method != Method::GET).count(), 2);
}

#[tokio::test]
async fn daytona_grows_online_and_restarts_after_a_declined_cold_resize() {
    let mut client = daytona::Client::new(&profile(ProviderId::Daytona), "example-credential", &keys()).unwrap();
    let running = json!({"id":"d1","status":"running","cpu":2,"memory_mib":4096,"disk_mib":10240});
    let server = Fixture::new(
        &mut client.api,
        vec![
            (200, running.clone()),
            (200, json!({"id":"d1","status":"resizing"})),
            (200, running.clone()),
            (200, json!({})),
            (200, json!({"id":"d1","status":"stopped"})),
            (402, json!({"message":"quota"})),
            (200, json!({"id":"d1","status":"stopped"})),
            (200, json!({})),
            (200, running),
        ],
    )
    .await;
    let result = client.resize("d1", &Resize { cpu: Some(4), memory: Some(8), disk: None }).await.unwrap();
    assert!(result.still_updating);
    assert_eq!(result.ack.status, Status::Updating);
    let error = client.resize("d1", &Resize { disk: Some(15), ..Default::default() }).await.unwrap_err();
    assert!(error.to_string().contains("402"));
    assert!(client.resize("d1", &Resize { disk: Some(5), ..Default::default() }).await.is_err());
    let requests = server.finish(&client).await;
    let posts: Vec<_> = requests.iter().filter(|r| r.method == Method::POST).map(|r| r.path.as_str()).collect();
    assert_eq!(
        posts,
        ["/sandboxes/d1/resize", "/sandboxes/d1/stop", "/sandboxes/d1/resize", "/sandboxes/d1/start"]
    );
    assert_eq!(requests[1].body, json!({"cores":4,"memory_mib":8192}));
    assert_eq!(requests[5].body, json!({"disk_mib":15360}));
}

#[tokio::test]
async fn boat_resumes_into_the_requested_class_and_keeps_its_reported_balance() {
    let mut c = boat::Client::new(&profile(ProviderId::Boat), "example-credential", &keys()).unwrap();
    let server = Fixture::new(
        &mut c.api,
        vec![
            (200, json!({"wallet":{"balanceDollars":-0.4}})),
            (200, json!({"wallet":null})),
            (200, json!({})),
            (200, json!({"sandbox":{"id":"b1","state":"archived"}})),
            (200, json!({"sandbox":{"id":"b1","state":"provisioning"}})),
            (200, json!({"sandbox":{"id":"b1","state":"running","vcpu":4,"memoryGB":8}})),
        ],
    )
    .await;
    let wallet = c.wallet().await.unwrap().unwrap();
    assert_eq!(wallet.balance, -0.4);
    assert!(wallet.auto_top_up.is_none());
    assert!(c.wallet().await.unwrap().is_none());
    let result = c.resize("b1", &Resize { cpu: Some(4), memory: Some(8), disk: None }).await.unwrap();
    assert!(result.still_updating);
    let vm = c.instance("b1").await.unwrap().unwrap();
    assert_eq!((vm.resources.cpu, vm.resources.memory), (4, 8));
    let calls = server.finish(&c).await;
    assert!(calls[0].path.ends_with("/limits"));
    assert!(calls[2].path.ends_with("/b1/stop"));
    assert_eq!(calls[2].body["requireDiskRetention"], true);
    assert!(calls[4].path.ends_with("/b1/resume"));
    assert_eq!(calls[4].body, json!({"type":"default","noEnv":true,"ttlSeconds":null}));
}

#[tokio::test]
async fn instabox_sizes_eligible_machines_and_uses_credits_not_the_plan_allowance() {
    let mut c = instabox::Client::new(&profile(ProviderId::Instabox), "example-credential", &keys()).unwrap();
    let server = Fixture::new(
        &mut c.api,
        vec![
            (200, json!({"cost":{"creditRemainingUSD":79.0,"creditsUSD":8.5,"autoTopUp":true}})),
            (200, json!({"id":"m1","state":"running","free":true})),
            (200, json!({"id":"m2","state":"running","free":false})),
            (202, json!({"id":"op","state":"succeeded"})),
        ],
    )
    .await;
    let wallet = c.wallet().await.unwrap().unwrap();
    assert_eq!(wallet.balance, 8.5);
    assert!(wallet.auto_top_up.is_none());
    assert!(c.uses_workload(&c.instance("m1").await.unwrap().unwrap()));
    assert!(!c.uses_workload(&c.instance("m2").await.unwrap().unwrap()));
    let result = c.resize("m2", &Resize { cpu: Some(4), memory: Some(8), disk: None }).await.unwrap();
    assert!(result.still_updating);
    let calls = server.finish(&c).await;
    assert_eq!(calls[0].path, "/v1/usage");
    assert_eq!(calls[3].method, Method::PATCH);
    assert_eq!(calls[3].path, "/v1/machines/m2");
    assert_eq!(calls[3].body, json!({"vcpus":4,"memMiB":8192,"apply":"restart"}));
    assert!(calls[3].headers.contains_key("idempotency-key"));
}

#[tokio::test]
async fn e2b_uses_the_created_shape_before_the_first_poll() {
    let mut c = e2b::Client::new(&profile(ProviderId::E2b), "example-credential", &keys()).unwrap();
    let server = Fixture::new(&mut c.api, vec![
        (201, json!({"sandboxID":"elastic","cpuCount":2,"memoryMB":4096})),
        (200, json!({"sandboxID":"elastic","state":"running","cpuCount":2,"memoryMB":4096,"maxCpuCount":4,"maxMemoryMB":8192})),
        (201, json!({"sandboxID":"fixed","cpuCount":2,"memoryMB":4096})),
        (200, json!({"sandboxID":"fixed","state":"running","cpuCount":2,"memoryMB":4096})),
        (200, json!([{"sandboxID":"elastic","state":"running","cpuCount":2,"memoryMB":4096},
            {"sandboxID":"fixed","state":"running","cpuCount":2,"memoryMB":4096}])),
    ]).await;
    let p = Provider::new(c);
    let receipt = p.create(&launch(&LaunchOptions::default())).await.unwrap();
    assert_eq!(receipt.status, Status::Starting);
    let elastic = p.wait_ready(&receipt).await.unwrap();
    let fixed = p.wait_ready(&p.create(&launch(&LaunchOptions::default())).await.unwrap()).await.unwrap();
    assert_eq!((elastic.resources.cpu, elastic.resources.memory), (2, 4));
    assert!(!p.uses_workload(&elastic));
    assert!(p.uses_workload(&fixed));
    let listed = p.instances().await.unwrap();
    assert!(!p.uses_workload(&listed[0]), "list rows lack the template maxima");
    assert!(p.uses_workload(&listed[1]));
    let calls = server.finish(&*p).await;
    assert_eq!(calls.len(), 6);
    for (i, id) in [(0, "elastic"), (2, "fixed")] {
        assert_eq!(calls[i].method, Method::POST);
        assert_eq!(calls[i].path, "/v2/sandboxes");
        assert_eq!(calls[i + 1].method, Method::GET);
        assert_eq!(calls[i + 1].path, format!("/sandboxes/{id}"));
    }
    for req in &calls[4..] {
        assert_eq!(req.method, Method::GET);
        assert_eq!(req.path, "/v2/sandboxes?state=running%2Cpaused&limit=100");
    }
}

#[tokio::test]
async fn e2b_distinguishes_fixed_templates_and_refreshes_credentials_on_resize() {
    let mut c = e2b::Client::new(&profile(ProviderId::E2b), "example-credential", &keys()).unwrap();
    let server = Fixture::new(&mut c.api, vec![
        (200, json!({"sandboxID":"box","state":"running","cpuCount":2,"memoryMB":4096})),
        (200, json!({"sandboxID":"box","state":"running","maxCpuCount":4,"maxMemoryMB":8192,"cpuCount":2,"memoryMB":4096})),
        (204, json!("")),
        (200, json!({"sandboxID":"box","state":"paused"})),
        (201, json!({"sandboxID":"box","cpuCount":4,"memoryMB":8192,"envdAccessToken":"env","trafficAccessToken":"traffic"})),
    ]).await;
    assert!(c.uses_workload(&c.instance("box").await.unwrap().unwrap()));
    let elastic = c.instance("box").await.unwrap().unwrap();
    assert!(!c.uses_workload(&elastic));
    assert_eq!(elastic.resources.memory, 4);
    let result = c.resize("box", &Resize { cpu: Some(4), memory: Some(8), disk: None }).await.unwrap();
    assert!(result.still_updating);
    let _ = c.route("box").await.unwrap();
    let calls = server.finish(&c).await;
    assert_eq!(calls[2].path, "/sandboxes/box/pause");
    assert_eq!(calls[4].path, "/v2/sandboxes/box/connect");
    assert_eq!(calls[4].body, json!({"timeout":3600, "cpuCount":4, "memoryMB":8192}));
}

#[tokio::test]
async fn vercel_only_restarts_a_persistent_sandbox_after_patch_acceptance() {
    let mut c = vercel::Client::new(&profile(ProviderId::Vercel), "example-credential", &keys()).unwrap();
    let state =
        |persistent| json!({"sandbox":{"name":"box","status":"running","persistent":persistent},"session":{"id":"ss"}});
    let server = Fixture::new(
        &mut c.api,
        vec![
            (200, state(false)),
            (200, state(true)),
            (403, json!({})),
            (200, state(true)),
            (200, json!({})),
            (200, json!({})),
            (200, json!({"sandbox":{"name":"box","status":"stopped"}})),
            (200, json!({"sandbox":{"name":"box","status":"running","vcpus":4,"memory":8192}})),
        ],
    )
    .await;
    let to = Resize { cpu: Some(4), memory: Some(8), disk: None };
    assert!(c.resize("box", &to).await.is_err());
    assert!(c.resize("box", &to).await.is_err());
    assert!(c.resize("box", &to).await.unwrap().still_updating);
    let calls = server.finish(&c).await;
    assert_eq!(calls[4].method, Method::PATCH);
    assert_eq!(calls[4].path, "/v2/sandboxes/box?projectId=prj_test");
    assert_eq!(calls[4].body, json!({"resources":{"vcpus":4,"memory":8192}}));
    assert_eq!(calls[5].path, "/v2/sandboxes/sessions/ss/stop");
    assert!(calls[6].path.ends_with("resume=false"));
    assert!(calls[7].path.ends_with("resume=true"));
}

#[tokio::test]
async fn sprites_confirms_allocation_before_restarting_with_a_persistent_disk() {
    let mut c = sprites::Client::new(&profile(ProviderId::Sprites), "example-credential", &keys()).unwrap();
    let server = Fixture::new(
        &mut c.api,
        vec![
            (200, json!({"name":"box","status":"running","config":{"max_cpus":2,"max_ram_gb":4}})),
            (200, json!({"name":"box","status":"running","config":{"max_cpus":4,"max_ram_gb":8}})),
            (200, json!({"type":"sprite_stopped"})),
            (200, json!({"name":"box","status":"cold"})),
            (200, json!({"type":"sprite_started"})),
        ],
    )
    .await;
    let to = Resize { cpu: Some(4), memory: Some(8), disk: None };
    assert!(c.resize("box", &to).await.is_err());
    assert!(c.resize("box", &to).await.unwrap().still_updating);
    let calls = server.finish(&c).await;
    assert_eq!(calls[1].method, Method::PUT);
    assert_eq!(calls[1].body, json!({"config":{"max_cpus":4,"max_ram_gb":8}}));
    assert_eq!(calls[2].body, json!({"cold":true}));
    assert!(calls[4].path.ends_with("/box/start"));
}

#[tokio::test]
#[ignore = "requires a Daytona project key and creates a temporary V2 sandbox"]
async fn daytona_v2_live_start() -> Result<()> {
    let key = std::env::var("DAYTONA_API_KEY").ok().filter(|s| !s.is_empty())
        .context("DAYTONA_API_KEY is required for Daytona V2 live verification")?;
    let client = daytona::Client::new(&profile(ProviderId::Daytona), &key, &keys())?;
    let tag = format!("a3dock-smoke-{}", chrono::Utc::now().timestamp_millis());
    let request = Launch { tag: &tag, ..launch(&LaunchOptions::default()) };
    let vm = client.create(&request).await?;
    let check = async {
        for _ in 0..60 {
            let current = client.instance(&vm.id).await?.context("Sandbox disappeared")?;
            match current.status {
                Status::Running => {
                    println!("Daytona V2 started {} at {}", vm.id, chrono::Utc::now().to_rfc3339());
                    let result = client.exec(&vm.id, "printf a3dock-v2").await?;
                    ensure!(result.exit_code == Some(0) && result.stdout == "a3dock-v2", "Toolbox check failed");
                    return Ok(());
                }
                Status::Failed | Status::Deleted => bail!("Daytona failed to start the sandbox"),
                _ => tokio::time::sleep(Duration::from_secs(2)).await,
            }
        }
        bail!("Daytona did not confirm startup")
    }.await;
    client.delete_instance(&vm.id).await?;
    check
}

#[tokio::test]
async fn daytona_linux_resize_preserves_the_running_workspace_when_unsupported() {
    let mut client = daytona::Client::new(&profile(ProviderId::Daytona), "example-credential", &keys()).unwrap();
    let vm = json!({"id":"d1","class":"linux","status":"running","cpu":1,"memory_mib":4096,"disk_mib":10240});
    let server = Fixture::new(&mut client.api, vec![(200, vm)]).await;
    let err = client.resize("d1", &Resize { disk: Some(15), ..Default::default() }).await.unwrap_err();
    assert!(err.to_string().contains("Linux"));
    let calls = server.finish(&client).await;
    assert_eq!(calls.len(), 2); // Includes the fixture validation read.
    assert!(calls.iter().all(|call| call.method == Method::GET));
}

/// Each provider's answer to "where do outside MCP clients reach this machine", over its own
/// control plane. A provider added to the registry fails here until it has one, or says it has none.
#[tokio::test]
async fn every_provider_gives_outside_clients_an_https_origin_or_says_it_has_none() {
    for &id in ProviderId::ALL {
        match id {
            ProviderId::Agent37 => {
                let fake = agent37::fake::FakeAgent37::start().await;
                let p = Provider::from(fake.client());
                let i = p.create(&launch(&LaunchOptions::default())).await.unwrap();
                let origin = p.public_origin(&i.id, p.ingress_port()).await.unwrap();
                assert!(origin.starts_with("https://"));
                assert_eq!(p.public_origin(&i.id, p.ingress_port()).await.unwrap(), origin, "the same address");
                assert_eq!(fake.instance(&i.id).unwrap().public_ports[0].port, PUBLIC);
                p.close_public_url(&i.id, p.ingress_port()).await.unwrap();
                assert!(fake.instance(&i.id).unwrap().public_ports.is_empty());
            }
            ProviderId::Blaxel => {
                let mut c = blaxel::Client::new(&profile(id), "example-credential", &keys()).unwrap();
                let preview = json!({"spec":{"port":3777,"public":true,"url":"https://abc.preview.bl.run/"}});
                let server = Fixture::new(&mut c.api, vec![(404, json!({})), (200, preview), (200, json!({}))]).await;
                assert_origin(&c, "box", "https://abc.preview.bl.run").await;
                let r = server.finish(&c).await;
                assert_eq!(r[1].path, "/v0/sandboxes/box/previews");
                assert_eq!(r[1].body["spec"], json!({"port":3777,"public":true}));
                assert_eq!((&r[2].method, r[2].path.as_str()), (&Method::DELETE, "/v0/sandboxes/box/previews/a3dock-public-3777"));
            }
            ProviderId::Daytona => {
                let mut c = daytona::Client::new(&profile(id), "example-credential", &keys()).unwrap();
                let port = json!({"port":3779,"public":true,"url":"https://3779-box.proxy.daytona.works"});
                let server = Fixture::new(&mut c.api, vec![(201, port), (204, json!(""))]).await;
                assert_origin(&c, "box", "https://3779-box.proxy.daytona.works").await;
                let r = server.finish(&c).await;
                assert_eq!((&r[0].method, r[0].path.as_str()), (&Method::PUT, "/sandboxes/box/ports/3779"));
                assert_eq!(r[0].body, json!({"public":true}));
                assert_eq!(r[1].method, Method::DELETE);
            }
            ProviderId::Boat => {
                let mut c = boat::Client::new(&profile(id), "example-credential", &keys()).unwrap();
                let hosted = json!({"url":"https://box-3779.on.boat.dev","access":"public","isProtected":false});
                let server = Fixture::new(&mut c.api, vec![(200, hosted), (200, json!({}))]).await;
                assert_origin(&c, "box", "https://box-3779.on.boat.dev").await;
                let r = server.finish(&c).await;
                assert_eq!(r[0].body, json!({"port":3779,"public":true,"localhost":true}));
                assert!(r[1].path.ends_with("/sandboxes/box/ports/3779"));
            }
            ProviderId::Instabox => {
                let mut c = instabox::Client::new(&profile(id), "example-credential", &keys()).unwrap();
                let port = json!({"access":"public","url":"https://3779-box.instabox.app"});
                let server = Fixture::new(&mut c.api, vec![(201, port), (200, json!({}))]).await;
                assert_origin(&c, "box", "https://3779-box.instabox.app").await;
                let r = server.finish(&c).await;
                assert_eq!(r[0].body, json!({"port":3779,"access":"public"}));
                assert_eq!(r[1].method, Method::DELETE);
            }
            ProviderId::Sprites => {
                let mut c = sprites::Client::new(&profile(id), "example-credential", &keys()).unwrap();
                let open = json!({"url":"https://box-a1.sprites.app","url_settings":{"auth":"public"}});
                let shut = json!({"url":"https://box-a1.sprites.app","url_settings":{"auth":"sprite"}});
                let server = Fixture::new(&mut c.api, vec![(200, open), (200, shut)]).await;
                assert_origin(&c, "box", "https://box-a1.sprites.app").await;
                let r = server.finish(&c).await;
                assert_eq!(r[0].body, json!({"url_settings":{"auth":"public"}}));
                assert_eq!(r[1].body, json!({"url_settings":{"auth":"sprite"}}));

                // The account token never travels to a URL that no longer checks it.
                let mut c = sprites::Client::new(&profile(id), "example-credential", &keys()).unwrap();
                let open = json!({"url":"https://box-a1.sprites.app","url_settings":{"auth":"public"}});
                let shut = json!({"url":"https://box-a1.sprites.app","url_settings":{"auth":"sprite"}});
                let server = Fixture::new(&mut c.api, vec![(200, open), (200, shut)]).await;
                assert!(!c.route("box").await.unwrap().headers.contains_key("authorization"));
                assert!(c.route("box").await.unwrap().headers.contains_key("authorization"));
                server.finish(&c).await;
            }
            ProviderId::Vercel => {
                let mut c = vercel::Client::new(&profile(id), "example-credential", &keys()).unwrap();
                let sandbox = json!({"routes":[{"port":3777,"url":"https://sb-abc.vercel.run"}]});
                let server = Fixture::new(&mut c.api, vec![(200, sandbox)]).await;
                assert_origin(&c, "box", "https://sb-abc.vercel.run").await;
                assert!(!c.closes_public_url());
                server.finish(&c).await;
            }
            ProviderId::Modal => {
                let mut c = modal::Client::new(&profile(id), "ak-test:as-test", &keys()).unwrap();
                c.fixture = Some(Box::new(|op, _, _| {
                    assert_eq!(op, "route");
                    Ok(json!({"url":"https://abc.modal.host"}))
                }));
                assert_origin(&c, "sb-box", "https://abc.modal.host").await;
                assert!(!c.closes_public_url());
            }
            ProviderId::E2b => {
                let mut c = e2b::Client::new(&profile(id), "example-credential", &keys()).unwrap();
                let open = json!({"sandboxID":"box","envdAccessToken":"process","trafficAccessToken":null});
                let shut = json!({"sandboxID":"old","envdAccessToken":"process","trafficAccessToken":"port"});
                let created = json!({"sandboxID":"box","envdAccessToken":"process"});
                let server = Fixture::new(&mut c.api, vec![(201, created), (200, open), (200, shut)]).await;
                let options = LaunchOptions { public: true, ..Default::default() };
                options.validate(id).unwrap();
                assert!(options.validate(ProviderId::Daytona).is_err());
                c.create(&launch(&options)).await.unwrap();
                c.start("box").await.unwrap();
                assert_origin(&c, "box", "https://3777-box.e2b.app").await;
                let e = c.public_url("old", GATEWAY).await.unwrap_err().to_string();
                assert!(e.contains("private traffic"), "{e}");
                let r = server.finish(&c).await;
                assert_eq!(r[0].body["network"], json!({"allowPublicTraffic":true,"exposeLocalhostPorts":false}));
                assert_eq!(r[0].body["autoResume"], json!({"enabled":true}));
            }
            ProviderId::Ssh => {
                assert!(!id.capabilities().mcp_access);
                let c = ssh::Client::new(&profile(id), "", &keys()).unwrap();
                assert!(c.public_url("box", PUBLIC).await.unwrap().is_none());
                continue;
            }
        }
        assert!(id.capabilities().mcp_access, "{id:?}");
    }
}

/// The origin, then the address taken down (a no-op where only the guest can refuse).
async fn assert_origin(c: &impl CloudProvider, id: &str, expected: &str) {
    let port = c.ingress_port();
    let url = c.public_url(id, port).await.unwrap().expect("a public address");
    assert_eq!(url.trim_end_matches('/'), expected);
    if c.closes_public_url() {
        c.close_public_url(id, port).await.unwrap();
    }
}
