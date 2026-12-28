//! Linux VM snapshots support pause. Container snapshots must never silently degrade to stop.
use super::http::{self, Api, field, segment};
use super::*;
use crate::keychain::KeyStore;

pub struct Client {
    pub(super) api: Api,
    toolboxes: RwLock<HashMap<String, String>>,
}

impl Client {
    pub fn new(_: &Profile, key: &str, _: &KeyStore) -> Result<Self> {
        Ok(Self {
            api: Api::new(ProviderId::Daytona, "https://app.daytona.io/api", key)?,
            toolboxes: Default::default(),
        })
    }

    fn parse(&self, v: &Value) -> Result<Instance> {
        let id = segment(field(v, "id")?)?;
        let status = match field(v, "state")? {
            "started" => Status::Running,
            "paused" => Status::Sleeping,
            "stopped" | "archived" => Status::Stopped,
            "pausing" | "stopping" | "archiving" => Status::Stopping,
            "starting" | "resuming" | "restoring" | "creating" | "pending_build" | "building_snapshot"
            | "pulling_snapshot" | "forking" => Status::Starting,
            "resizing" | "snapshotting" => Status::Updating,
            "error" | "build_failed" => Status::Failed,
            "destroying" => Status::Deleting,
            "destroyed" => Status::Deleted,
            other => Status::Other(other.into()),
        };
        if let Some(url) = v["toolboxProxyUrl"].as_str().filter(|s| !s.is_empty()) {
            self.toolboxes.write().unwrap().insert(id.into(), http::trusted_url(url, &["daytona.io"])?);
        }
        let mut vm = machine(id, status, &v["labels"])?;
        let gb = |key: &str| v[key].as_f64().filter(|x| x.is_finite() && *x > 0.).unwrap_or_default() as u32;
        vm.resources = Resources { cpu: gb("cpu"), memory: gb("memory"), disk: gb("disk") };
        vm.kind = v["sandboxClass"].as_str().unwrap_or_default().into();
        Ok(vm)
    }

    async fn wait_for(&self, id: &str, state: Status) -> Result<Instance> {
        for _ in 0..120 {
            let vm = self.instance(id).await?.context("Daytona sandbox was removed.")?;
            ensure!(vm.id == id && vm.status != Status::Failed, "Daytona could not change sandbox state.");
            if vm.status == state {
                return Ok(vm);
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
        bail!("Daytona has not confirmed the sandbox state.")
    }

    async fn toolbox(&self, id: &str) -> Result<String> {
        if let Some(url) = self.toolboxes.read().unwrap().get(id) {
            return Ok(url.clone());
        }
        let v = http::json(self.api.get(&format!("/sandbox/{}/toolbox-proxy-url", segment(id)?))).await?;
        let url = http::trusted_url(field(&v, "url")?, &["daytona.io"])?;
        self.toolboxes.write().unwrap().insert(id.into(), url.clone());
        Ok(url)
    }
}

#[async_trait]
impl CloudProvider for Client {
    fn id(&self) -> ProviderId {
        ProviderId::Daytona
    }

    async fn instances(&self) -> Result<Vec<Instance>> {
        let mut result = Vec::new();
        let mut cursor = String::new();
        loop {
            let mut req = self.api.get("/sandbox").query(&[("limit", 100)]);
            if !cursor.is_empty() {
                req = req.query(&[("cursor", &cursor)]);
            }
            let page = http::json(req).await?;
            for v in http::list(&page, "items")? {
                result.push(self.parse(v)?);
            }
            let Some(next) = page["nextCursor"].as_str().filter(|s| !s.is_empty()) else {
                break;
            };
            ensure!(next != cursor, "Daytona returned a duplicate page.");
            cursor = next.to_owned();
        }
        Ok(result)
    }

    async fn instance(&self, id: &str) -> Result<Option<Instance>> {
        http::optional(self.api.get(&format!("/sandbox/{}", segment(id)?))).await?.map(|v| self.parse(&v)).transpose()
    }

    async fn create(&self, m: &Launch<'_>) -> Result<Instance> {
        let snapshot = m.template(if m.size == "large" { "daytona-vm-large" } else { "daytona-vm-medium" });
        let v = http::json(self.api.post("/sandbox").json(&json!({
            "name":m.tag, "snapshot":snapshot, "user":"root", "labels":m.labels(), "public":false,
            "autoStopInterval":0, "autoPauseInterval":30
        })))
        .await?;
        self.parse(&v)
    }

    async fn start(&self, id: &str) -> Result<Ack> {
        self.toolboxes.write().unwrap().remove(id);
        http::response(self.api.post(&format!("/sandbox/{}/start", segment(id)?))).await?;
        Ok(ack(id, Status::Starting))
    }

    async fn sleep(&self, id: &str) -> Result<()> {
        http::response(self.api.post(&format!("/sandbox/{}/pause", segment(id)?))).await?;
        Ok(())
    }

    async fn resize(&self, id: &str, to: &Resize) -> Result<Resized> {
        let current = self.instance(id).await?.context("Daytona sandbox was removed.")?;
        ensure!(current.id == id && current.status == Status::Running, "Wake the sandbox before resizing.");
        let r = current.resources;
        ensure!(to.disk.is_none_or(|d| r.disk > 0 && d > r.disk), "Disk shrinking is disabled.");
        let cold = to.disk.is_some()
            || to.cpu.is_some_and(|v| r.cpu == 0 || v < r.cpu)
            || to.memory.is_some_and(|v| r.memory == 0 || v < r.memory);
        let path = format!("/sandbox/{}", segment(id)?);
        if cold {
            http::response(self.api.post(&format!("{path}/stop"))).await?;
            self.wait_for(id, Status::Stopped).await?;
        }
        // Disk changes and downsizing need a stopped sandbox. Restart the
        // original shape even when the control plane declines the change.
        let resized = async {
            let req = self.api.post(&format!("{path}/resize")).json(to).timeout(Duration::from_secs(300));
            let vm = self.parse(&http::json(req).await?)?;
            ensure!(vm.id == id, "Daytona returned another sandbox.");
            if cold && vm.status != Status::Stopped {
                self.wait_for(id, Status::Stopped).await?;
            }
            Ok::<_, anyhow::Error>(vm)
        }
        .await;
        if cold {
            self.start(id).await.context("Daytona could not restart the sandbox after resizing. Use Wake to retry.")?;
        }
        let vm = resized?;
        Ok(Resized { ack: ack(id, if cold { Status::Starting } else { vm.status }), still_updating: true })
    }

    async fn snapshot(&self, id: &str, name: &str) -> Result<String> {
        let req = self
            .api
            .post(&format!("/sandbox/{}/snapshot", segment(id)?))
            .json(&json!({"name":name,"includeMemory":false}));
        let started = http::json(req.timeout(Duration::from_secs(300))).await?;
        ensure!(started["id"] == id, "Daytona returned another machine.");
        for _ in 0..120 {
            let page = http::json(self.api.get("/snapshots").query(&[("sourceSandboxId", id), ("name", name)])).await?;
            if let Some(snapshot) =
                http::list(&page, "items")?.iter().find(|v| v["name"] == name && v["sourceSandboxId"] == id)
            {
                match field(snapshot, "state")? {
                    "active" => return Ok(name.to_owned()),
                    "error" | "build_failed" | "removing" => bail!("Daytona failed to build the snapshot."),
                    _ => (),
                }
            }
            tokio::time::sleep(Duration::from_secs(3)).await;
        }
        bail!("Daytona is still building the snapshot. Check its status before retrying.")
    }

    async fn delete_instance(&self, id: &str) -> Result<()> {
        http::response(self.api.delete(&format!("/sandbox/{}", segment(id)?))).await?;
        self.toolboxes.write().unwrap().remove(id);
        Ok(())
    }

    async fn exec(&self, id: &str, command: &str) -> Result<ExecResult> {
        let url = format!("{}/{}/process/execute", self.toolbox(id).await?, segment(id)?);
        let req =
            self.api.client.post(url).header("authorization", self.api.bearer()).timeout(Duration::from_secs(620));
        let v = http::json(req.json(&json!({"command":command,"cwd":"/root","timeout":600}))).await?;
        let mut out = http::result(&v)?;
        out.stdout = v["result"].as_str().context("Missing Daytona command output.")?.to_owned();
        Ok(out)
    }

    async fn route(&self, id: &str) -> Result<Edge> {
        let v = http::json(self.api.get(&format!("/sandbox/{}/ports/{GATEWAY}/preview-url", segment(id)?))).await?;
        let url =
            http::trusted_url(field(&v, "url")?, &["daytona.io", "daytona.works", "daytona.link", "daytona.dev"])?;
        Edge::new(&url)
            .header("x-daytona-preview-token", field(&v, "token")?)?
            .header("x-daytona-skip-preview-warning", "true")
    }
}
