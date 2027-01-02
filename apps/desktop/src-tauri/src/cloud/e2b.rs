//! E2B v2 control plane and envd Connect streaming protocol. The control-plane key never
//! reaches a guest. envd and the preview edge use distinct, per-session tokens.
use super::http::{self, Api, field, segment};
use super::*;
use crate::keychain::KeyStore;
use base64::{Engine, engine::general_purpose::STANDARD};
use std::sync::LazyLock;

const ENVD: u16 = 49983;
// These production domains support the shared envd endpoint from the SDK.
const SHARED_DOMAINS: &[&str] = &["e2b.app", "e2b.dev", "e2b.pro"];
#[derive(Clone)]
struct Session {
    domain: String,
    envd: String,
    /// None: the sandbox was created with public traffic.
    traffic: Option<String>,
}

pub struct Client {
    pub(super) api: Api,
    domain: String,
    sessions: tokio::sync::Mutex<HashMap<String, Session>>,
    // Only SandboxDetail reports the template maxima. Inventory and create
    // describe current resources, which do not imply fixed limits.
    elastic: RwLock<HashMap<String, bool>>,
}

impl Client {
    pub fn new(profile: &Profile, key: &str, _: &KeyStore) -> Result<Self> {
        let base = if profile.endpoint.is_empty() { "https://api.e2b.app" } else { &profile.endpoint };
        let url = http::origin(base)?;
        let domain =
            url.domain().context("Enter the DNS name of an E2B-compatible API.")?.trim_start_matches("api.").to_owned();
        Ok(Self {
            api: Api::new(ProviderId::E2b, base, key)?,
            domain,
            sessions: Default::default(),
            elastic: Default::default(),
        })
    }

    fn credentials(&self, v: &Value) -> Result<Session> {
        let domain = v["domain"].as_str().unwrap_or(&self.domain);
        let official = self.domain == "e2b.app" && SHARED_DOMAINS.contains(&domain);
        ensure!(
            domain.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-'))
                && (official || domain == self.domain || domain.ends_with(&format!(".{}", self.domain))),
            "Unexpected sandbox domain."
        );
        Ok(Session {
            domain: domain.to_owned(),
            envd: field(v, "envdAccessToken")?.into(),
            traffic: v["trafficAccessToken"].as_str().filter(|t| !t.is_empty()).map(str::to_owned),
        })
    }

    fn command_request(&self, id: &str, session: &Session, command: &str) -> Result<reqwest::RequestBuilder> {
        let domain = &session.domain;
        let host = if self.domain == "e2b.app" && SHARED_DOMAINS.contains(&domain.as_str()) {
            format!("sandbox.{domain}")
        } else {
            format!("{ENVD}-{id}.{domain}")
        };
        Ok(self
            .api
            .client
            .post(format!("https://{host}/process.Process/Start"))
            .timeout(Duration::from_secs(620))
            .basic_auth("root", Some(""))
            .header("X-Access-Token", &session.envd)
            .header("E2b-Sandbox-Id", id)
            .header("E2b-Sandbox-Port", ENVD)
            .header("Content-Type", "application/connect+json")
            .header("Connect-Protocol-Version", "1")
            .header("Connect-Timeout-Ms", "600000")
            .body(request_body(command)?))
    }

    async fn session(&self, id: &str) -> Result<Session> {
        let mut sessions = self.sessions.lock().await;
        if let Some(s) = sessions.get(id) {
            return Ok(s.clone());
        }
        let mut body = json!({"timeout":3600});
        if self.domain == "machines.minitap.ai" {
            body["autoPause"] = json!(true);
        }
        let v = http::json(self.api.post(&format!("/v2/sandboxes/{}/connect", segment(id)?)).json(&body)).await?;
        ensure!(field(&v, "sandboxID")? == id, "E2B returned another machine.");
        let session = self.credentials(&v)?;
        sessions.insert(id.to_owned(), session.clone());
        Ok(session)
    }
}

fn parse(v: &Value) -> Result<Instance> {
    let status = match field(v, "state")? {
        "running" if v["pausing"] == true => Status::Stopping,
        "running" => Status::Running,
        "paused" => Status::Sleeping,
        "killed" => Status::Deleted,
        other => Status::Other(other.into()),
    };
    let mut vm = machine(field(v, "sandboxID")?, status, &v["metadata"])?;
    apply_shape(&mut vm, v);
    Ok(vm)
}

fn apply_shape(vm: &mut Instance, v: &Value) {
    vm.resources.cpu = v["cpuCount"].as_u64().unwrap_or_default() as u32;
    vm.resources.memory = (v["memoryMB"].as_u64().unwrap_or_default() / 1024) as u32;
    if v["maxCpuCount"].as_u64().is_some_and(|n| n >= 4) && v["maxMemoryMB"].as_u64().is_some_and(|n| n >= 8192) {
        vm.kind = "resizable".into();
    }
}

fn request_body(command: &str) -> Result<Vec<u8>> {
    let json = serde_json::to_vec(&json!({"process":{"cmd":"/bin/bash","args":["-lc",command]},"stdin":false}))?;
    let mut buf = vec![0];
    buf.extend_from_slice(&u32::try_from(json.len())?.to_be_bytes());
    buf.extend(json);
    Ok(buf)
}

fn process_output(mut bytes: &[u8]) -> Result<ExecResult> {
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let mut exit = None;
    let mut trailer = false;
    while !bytes.is_empty() {
        ensure!(!trailer && bytes.len() >= 5, "Malformed envd frame.");
        let flags = bytes[0];
        let length = u32::from_be_bytes(bytes[1..5].try_into()?) as usize;
        bytes = &bytes[5..];
        ensure!(length <= bytes.len() && matches!(flags, 0 | 2), "Incomplete or compressed envd frame.");
        let v: Value = serde_json::from_slice(&bytes[..length])?;
        bytes = &bytes[length..];
        if flags == 2 {
            ensure!(v["error"].is_null(), "The sandbox command stream ended with an error.");
            trailer = true;
            continue;
        }
        let event = &v["event"];
        if let Some(chunk) = event["data"]["stdout"].as_str() {
            stdout.extend(STANDARD.decode(chunk)?);
        }
        if let Some(chunk) = event["data"]["stderr"].as_str() {
            stderr.extend(STANDARD.decode(chunk)?);
        }
        let end = &event["end"];
        if end.is_object() {
            ensure!(
                end["exited"] == true && end["error"].as_str().is_none_or(str::is_empty),
                "envd command did not exit cleanly."
            );
            exit = Some(i32::try_from(end["exitCode"].as_i64().unwrap_or(0))?);
        }
    }
    ensure!(exit.is_some() && trailer, "Lost the sandbox command stream before completion.");
    Ok(ExecResult {
        exit_code: exit,
        stdout: String::from_utf8_lossy(&stdout).into_owned(),
        stderr: String::from_utf8_lossy(&stderr).into_owned(),
        truncated: false,
    })
}

#[async_trait]
impl CloudProvider for Client {
    fn id(&self) -> ProviderId {
        ProviderId::E2b
    }

    fn info(&self) -> &'static ProviderInfo {
        // Minitap has named templates but no E2B create-snapshot API. Treat other
        // compatible hosts conservatively until they have a verified contract.
        static OTHER: LazyLock<ProviderInfo> = LazyLock::new(|| {
            let mut info = ProviderId::E2b.info().clone();
            info.capabilities.template_builder = false;
            info.capabilities.mcp_access = false;
            info.capabilities.wake_on_request = false;
            info.capabilities.public_at_creation = false;
            info.sizing = Sizing::Workload;
            info.name = "E2B compatible".into();
            info.session = "Host dependent".into();
            info.session_short = "Host".into();
            info.wake = "Host dependent".into();
            info.capabilities.instant_wake = false;
            info.idle_cost = "Pause retention, memory and charges depend on your host.".into();
            info
        });
        static MINITAP: LazyLock<ProviderInfo> = LazyLock::new(|| {
            let mut info = (*OTHER).clone();
            info.name = "Minitap Machines".into();
            info.wake = "Memory resume".into();
            info.capabilities.instant_wake = true;
            info.idle_cost = "Paused storage is billed. Paused machines expire after 30 days.".into();
            info.template = Some("Minitap template name".into());
            info
        });
        match self.domain.as_str() {
            "e2b.app" => self.id().info(),
            "machines.minitap.ai" => &MINITAP,
            _ => &OTHER,
        }
    }

    fn ingress_port(&self) -> u16 {
        GATEWAY
    }

    fn closes_public_url(&self) -> bool {
        false
    }

    async fn public_url(&self, id: &str, port: u16) -> Result<Option<String>> {
        if self.domain != "e2b.app" || port != GATEWAY {
            return Ok(None);
        }
        let s = self.session(segment(id)?).await?;
        ensure!(
            s.traffic.is_none(),
            "This sandbox was created with private traffic, which E2B cannot change. Create a new machine with its public address on."
        );
        Ok(Some(format!("https://{GATEWAY}-{id}.{}", s.domain)))
    }

    async fn instances(&self) -> Result<Vec<Instance>> {
        let mut result = Vec::new();
        let mut cursor = String::new();
        loop {
            let mut req = self.api.get("/v2/sandboxes").query(&[("state", "running,paused"), ("limit", "100")]);
            if !cursor.is_empty() {
                req = req.query(&[("nextToken", &cursor)]);
            }
            let response = http::response(req).await?;
            let next =
                response.headers().get("x-next-token").and_then(|v| v.to_str().ok()).unwrap_or_default().to_owned();
            let page: Vec<Value> = response.json().await.map_err(reqwest::Error::without_url)?;
            for v in page {
                result.push(parse(&v)?);
            }
            if next.is_empty() {
                break;
            }
            ensure!(next != cursor, "E2B returned a duplicate page.");
            cursor = next;
        }
        Ok(result)
    }

    async fn instance(&self, id: &str) -> Result<Option<Instance>> {
        let Some(v) = http::optional(self.api.get(&format!("/sandboxes/{}", segment(id)?))).await? else {
            return Ok(None);
        };
        let vm = parse(&v)?;
        ensure!(vm.id == id, "E2B returned a different machine.");
        if vm.status == Status::Running {
            self.elastic.write().unwrap().insert(id.into(), vm.kind == "resizable");
        }
        Ok(Some(vm))
    }

    async fn create(&self, m: &Launch<'_>) -> Result<Instance> {
        let mut body = json!({"templateID":m.template("base"),"timeout":3600,"autoPause":true,
            "metadata":m.labels(),"network":{"allowPublicTraffic":false}});
        if self.domain == "e2b.app" {
            body["autoPauseMemory"] = json!(true);
            if m.options.public {
                // Only listeners on all interfaces become reachable: the keyed gateway among
                // them, T3 on loopback not. A request to the address resumes a paused sandbox.
                body["network"] = json!({"allowPublicTraffic":true,"exposeLocalhostPorts":false});
                body["autoResume"] = json!({"enabled":true});
            }
        } else {
            ensure!(!m.options.public, "This host does not support a public address.");
        }
        let v = http::json(self.api.post("/v2/sandboxes").header("Idempotency-Key", m.tag).json(&body)).await?;
        let id = segment(field(&v, "sandboxID")?)?;
        if let Ok(session) = self.credentials(&v) {
            self.sessions.lock().await.insert(id.into(), session);
        }
        // Have wait_ready read SandboxDetail after the allocation ID has
        // been safely recorded, before applying any guest workload limits.
        let status = if self.domain == "e2b.app" { Status::Starting } else { Status::Running };
        let mut vm = machine(id, status, &m.labels())?;
        apply_shape(&mut vm, &v);
        Ok(vm)
    }

    async fn start(&self, id: &str) -> Result<Ack> {
        self.sessions.lock().await.remove(id);
        self.session(id).await?;
        Ok(ack(id, Status::Running))
    }

    async fn sleep(&self, id: &str) -> Result<()> {
        let body = if self.domain == "e2b.app" { json!({"memory":true}) } else { json!({}) };
        http::response(self.api.post(&format!("/sandboxes/{}/pause", segment(id)?)).json(&body)).await?;
        self.sessions.lock().await.remove(id);
        Ok(())
    }

    fn uses_workload(&self, vm: &Instance) -> bool {
        self.domain != "e2b.app" || !self.elastic.read().unwrap().get(&vm.id).copied().unwrap_or(vm.kind == "resizable")
    }

    async fn resize(&self, id: &str, to: &Resize) -> Result<Resized> {
        let (cpu, memory) = compute_shape(to)?;
        self.sleep(id).await?;
        wait_stopped(self, id).await?;
        let req = self
            .api
            .post(&format!("/v2/sandboxes/{}/connect", segment(id)?))
            .json(&json!({"timeout":3600, "cpuCount":cpu, "memoryMB":memory*1024}));
        let response = match http::json(req).await {
            Ok(response) => response,
            Err(e) => {
                if e.is::<http::Refusal>() {
                    self.start(id).await.context("E2B declined the resize and could not resume the previous shape.")?;
                }
                return Err(e);
            }
        };
        ensure!(field(&response, "sandboxID")? == id, "E2B returned another machine.");
        let session = self.credentials(&response)?;
        self.sessions.lock().await.insert(id.into(), session);
        Ok(Resized { ack: ack(id, Status::Running), still_updating: true })
    }

    async fn snapshot(&self, id: &str, name: &str) -> Result<String> {
        ensure!(self.info().capabilities.template_builder, "Use a template built by the configured host.");
        let req = self
            .api
            .post(&format!("/sandboxes/{}/snapshots", segment(id)?))
            .header("Idempotency-Key", name)
            .timeout(Duration::from_secs(300))
            .json(&json!({"name":name,"memory":false}));
        let saved = http::json(req).await?;
        Ok(segment(field(&saved, "snapshotID")?)?.into())
    }

    async fn delete_instance(&self, id: &str) -> Result<()> {
        http::response(self.api.delete(&format!("/sandboxes/{}", segment(id)?))).await?;
        self.sessions.lock().await.remove(id);
        self.elastic.write().unwrap().remove(id);
        Ok(())
    }

    async fn exec(&self, id: &str, command: &str) -> Result<ExecResult> {
        let s = self.session(segment(id)?).await?;
        let req = self.command_request(id, &s, command)?;
        process_output(&http::bytes(req).await?)
    }

    async fn route(&self, id: &str) -> Result<Edge> {
        // On desktop restart the first observation can be a list row.
        if self.domain == "e2b.app" && !self.elastic.read().unwrap().contains_key(id) {
            self.instance(id).await?.context("E2B sandbox no longer exists.")?;
        }
        let s = self.session(segment(id)?).await?;
        let edge = Edge::new(&format!("https://{GATEWAY}-{id}.{}", s.domain));
        match &s.traffic {
            Some(token) => edge.header("e2b-traffic-access-token", token),
            None => Ok(edge),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn envd_uses_only_the_process_token_and_the_host_appropriate_to_each_deployment() {
        let keys = KeyStore::new(std::path::Path::new("unused"));
        for (endpoint, domain, host) in [
            ("", "e2b.app", "sandbox.e2b.app"),
            ("", "e2b.dev", "sandbox.e2b.dev"),
            ("https://api.machines.minitap.ai", "machines.minitap.ai", "49983-box1.machines.minitap.ai"),
        ] {
            let profile = Profile { provider: ProviderId::E2b, endpoint: endpoint.into(), ..Profile::legacy() };
            let client = Client::new(&profile, "control", &keys).unwrap();
            let session = json!({"domain":domain,"envdAccessToken":"process","trafficAccessToken":"port"});
            let request =
                client.command_request("box1", &client.credentials(&session).unwrap(), "pwd").unwrap().build().unwrap();
            assert_eq!(request.url().as_str(), format!("https://{host}/process.Process/Start"));
            let headers = request.headers();
            assert_eq!(headers["x-access-token"], "process");
            assert_eq!(headers["e2b-sandbox-id"], "box1");
            assert_eq!(headers["e2b-sandbox-port"], "49983");
            assert_eq!(headers["content-type"], "application/connect+json");
            assert_eq!(headers["connect-protocol-version"], "1");
            assert!(headers["authorization"].to_str().unwrap().starts_with("Basic "));
            assert!(!headers.contains_key("x-api-key") && !headers.contains_key("e2b-traffic-access-token"));
            let mut unexpected = session;
            unexpected["domain"] = json!("e2b.app.invalid");
            assert!(client.credentials(&unexpected).is_err());
        }
    }

    #[test]
    fn connect_request_and_events_reassemble_split_utf8_and_require_final_status() {
        let request = request_body("pwd").unwrap();
        assert_eq!(request[0], 0);
        assert_eq!(u32::from_be_bytes(request[1..5].try_into().unwrap()) as usize, request.len() - 5);
        assert_eq!(serde_json::from_slice::<Value>(&request[5..]).unwrap()["process"]["args"][1], "pwd");
        let mut wire = vec![];
        for (flag, v) in [
            (0, json!({"event":{"data":{"stdout":"4g=="}}})),
            (0, json!({"event":{"data":{"stdout":"nJM="}}})),
            (0, json!({"event":{"data":{"stderr":"eA=="}}})),
            (0, json!({"event":{"end":{"exited":true,"exitCode":7}}})),
            (2, json!({})),
        ] {
            let json = serde_json::to_vec(&v).unwrap();
            wire.push(flag);
            wire.extend((json.len() as u32).to_be_bytes());
            wire.extend(json);
        }
        let result = process_output(&wire).unwrap();
        assert_eq!((result.exit_code, result.stdout.as_str(), result.stderr.as_str()), (Some(7), "✓", "x"));
        assert!(process_output(&wire[..wire.len() - 1]).is_err());
    }
}
