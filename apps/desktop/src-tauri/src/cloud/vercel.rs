//! Persistent Vercel Sandboxes. The sandbox name survives a stop, session IDs and routes
//! do not. GET with resume=false is essential for background state checks.
use super::http::{self, Api, field, segment};
use super::*;
use crate::keychain::KeyStore;

pub struct Client {
    pub(super) api: Api,
    project: String,
}

impl Client {
    pub fn new(profile: &Profile, key: &str, _: &KeyStore) -> Result<Self> {
        Ok(Self {
            api: Api::new(ProviderId::Vercel, "https://api.vercel.com", key)?,
            project: profile.workspace.clone(),
        })
    }

    async fn get(&self, id: &str, resume: bool) -> Result<Option<Value>> {
        let req = self
            .api
            .get(&format!("/v2/sandboxes/{}", segment(id)?))
            .query(&[("projectId", &self.project)])
            .query(&[("resume", resume)]);
        http::optional(req).await
    }

    async fn session(&self, id: &str) -> Result<String> {
        let resp = self.get(id, false).await?.context("Vercel sandbox no longer exists.")?;
        let vm = parse(&resp["sandbox"])?;
        ensure!(vm.id == id && vm.status == Status::Running, "Vercel session is not running.");
        Ok(segment(field(&resp["session"], "id")?)?.to_owned())
    }
}

fn parse(v: &Value) -> Result<Instance> {
    let status = match field(v, "status")? {
        "pending" => Status::Starting,
        "running" => Status::Running,
        "stopping" | "snapshotting" => Status::Stopping,
        "stopped" => Status::Stopped,
        "failed" | "aborted" => Status::Failed,
        other => Status::Other(other.into()),
    };
    let mut vm = machine(field(v, "name")?, status, &v["tags"])?;
    vm.resources.cpu = v["vcpus"].as_u64().unwrap_or_default() as u32;
    vm.resources.memory = (v["memory"].as_u64().unwrap_or_default() / 1024) as u32;
    Ok(vm)
}

fn command_result(wire: &[u8]) -> Result<ExecResult> {
    let mut result = ExecResult::default();
    for item in serde_json::Deserializer::from_slice(wire).into_iter::<Value>() {
        let v = item?;
        match v["stream"].as_str() {
            Some("stdout") => result.stdout.push_str(v["data"].as_str().context("Invalid stdout.")?),
            Some("stderr") => result.stderr.push_str(v["data"].as_str().context("Invalid stderr.")?),
            Some("error") => bail!("Vercel could not stream the command result."),
            _ => {
                if let Some(code) = v["command"]["exitCode"].as_i64() {
                    result.exit_code = Some(i32::try_from(code)?);
                }
            }
        }
    }
    ensure!(result.exit_code.is_some(), "Vercel closed the stream before command completion.");
    Ok(result)
}

#[async_trait]
impl CloudProvider for Client {
    fn uses_tag_as_id(&self) -> bool {
        true
    }
    fn id(&self) -> ProviderId {
        ProviderId::Vercel
    }

    fn ingress_port(&self) -> u16 {
        GATEWAY
    }

    fn closes_public_url(&self) -> bool {
        false
    }

    /// Sandbox routes are public already; the gateway is what guards them. A new session may
    /// get another address, and only the port declared at creation has one.
    async fn public_url(&self, id: &str, port: u16) -> Result<Option<String>> {
        if port != GATEWAY {
            return Ok(None);
        }
        Ok(Some(self.route(id).await?.url))
    }

    async fn instances(&self) -> Result<Vec<Instance>> {
        let mut result = Vec::new();
        let mut cursor = String::new();
        loop {
            let mut req = self.api.get("/v2/sandboxes").query(&[("project", &self.project)]);
            if !cursor.is_empty() {
                req = req.query(&[("cursor", &cursor)]);
            }
            let page = http::json(req).await?;
            for item in http::list(&page, "sandboxes")? {
                result.push(parse(item)?);
            }
            let Some(next) = page["pagination"]["next"].as_str().filter(|s| !s.is_empty()) else {
                break;
            };
            ensure!(next != cursor, "Vercel returned a duplicate page.");
            cursor = next.to_owned();
        }
        Ok(result)
    }

    async fn instance(&self, id: &str) -> Result<Option<Instance>> {
        self.get(id, false).await?.map(|v| parse(&v["sandbox"])).transpose()
    }

    async fn create(&self, m: &Launch<'_>) -> Result<Instance> {
        let mut body = json!({"projectId":self.project,"persistent":true,"name":m.tag,"ports":[GATEWAY],
            "resources":{"vcpus":if m.size=="large"{4}else{2}},"timeout":2700000,"tags":m.labels()});
        if !m.options.template.is_empty() {
            body["source"] = json!({"type":"snapshot","snapshotId":m.options.template});
        }
        let v = http::json(self.api.post("/v3/sandboxes").json(&body)).await?;
        parse(&v["sandbox"])
    }

    async fn start(&self, id: &str) -> Result<Ack> {
        let resp = self.get(id, true).await?.context("Vercel sandbox no longer exists.")?;
        Ok(ack(id, parse(&resp["sandbox"])?.status))
    }

    async fn sleep(&self, id: &str) -> Result<()> {
        let session = self.session(id).await?;
        http::response(self.api.post(&format!("/v2/sandboxes/sessions/{session}/stop"))).await?;
        Ok(())
    }

    async fn resize(&self, id: &str, to: &Resize) -> Result<Resized> {
        let (cpu, memory) = compute_shape(to)?;
        // Only a persistent sandbox can survive a session restart. Update
        // its next allocation before stopping the currently running one.
        let current = self.get(id, false).await?.context("Vercel sandbox no longer exists.")?;
        let vm = parse(&current["sandbox"])?;
        ensure!(
            vm.id == id && vm.status == Status::Running && current["sandbox"]["persistent"] == true,
            "Resize requires a running persistent sandbox."
        );
        let session = segment(field(&current["session"], "id")?)?;
        let patch = self
            .api
            .request(reqwest::Method::PATCH, &format!("/v2/sandboxes/{}", segment(id)?))
            .query(&[("projectId", &self.project)])
            .json(&json!({"resources":{"vcpus":cpu,"memory":memory*1024}}));
        http::response(patch).await?;
        http::response(self.api.post(&format!("/v2/sandboxes/sessions/{session}/stop"))).await?;
        wait_stopped(self, id).await?;
        Ok(Resized { ack: self.start(id).await?, still_updating: true })
    }

    async fn snapshot(&self, id: &str, _: &str) -> Result<String> {
        let session = self.session(id).await?;
        let req = self
            .api
            .post(&format!("/v2/sandboxes/sessions/{session}/snapshot"))
            .timeout(Duration::from_secs(300))
            .json(&json!({"expiration":null}));
        let saved = http::json(req).await?;
        let snapshot = &saved["snapshot"];
        ensure!(
            snapshot["status"] == "created" && snapshot["sourceSessionId"] == session,
            "Vercel did not confirm the snapshot."
        );
        Ok(segment(field(snapshot, "id")?)?.into())
    }

    async fn delete_instance(&self, id: &str) -> Result<()> {
        let req = self.api.delete(&format!("/v2/sandboxes/{}", segment(id)?)).query(&[("projectId", &self.project)]);
        http::response(req).await?;
        Ok(())
    }

    async fn exec(&self, id: &str, command: &str) -> Result<ExecResult> {
        let session = self.session(id).await?;
        let req =
            self.api.post(&format!("/v2/sandboxes/sessions/{session}/cmd")).timeout(Duration::from_secs(620)).json(
                &json!({"command":"bash","args":["-lc",command],"cwd":"/root","sudo":true,"wait":true,"logs":true}),
            );
        command_result(&http::bytes(req).await?)
    }

    async fn route(&self, id: &str) -> Result<Edge> {
        let v = self.get(id, false).await?.context("Vercel sandbox no longer exists.")?;
        let route =
            http::list(&v, "routes")?.iter().find(|r| r["port"] == GATEWAY).context("Missing Vercel gateway port.")?;
        Ok(Edge::new(&http::trusted_url(field(route, "url")?, &["vercel.run", "vercel.app"])?))
    }
}
