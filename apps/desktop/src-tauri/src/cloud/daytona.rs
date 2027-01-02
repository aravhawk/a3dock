//! Daytona V2 persistent Linux sandboxes. Resume preserves process state across pauses.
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
            api: Api::new(ProviderId::Daytona, "https://api.daytona.com", key)?,
            toolboxes: Default::default(),
        })
    }

    fn parse(&self, v: &Value) -> Result<Instance> {
        let id = segment(field(v, "id")?)?;
        let status = match field(v, "status")? {
            "running" | "started" => Status::Running,
            "paused" => Status::Sleeping,
            "stopped" | "archived" => Status::Stopped,
            "pausing" | "stopping" | "archiving" => Status::Stopping,
            "pending" | "queued" | "starting" | "resuming" | "restoring" | "creating" | "pending_build" | "building_snapshot"
            | "pulling_snapshot" | "forking" => Status::Starting,
            "resizing" | "snapshotting" => Status::Updating,
            "failed" | "lost" | "error" | "build_failed" => Status::Failed,
            "deleting" | "destroying" => Status::Deleting,
            "deleted" | "destroyed" => Status::Deleted,
            other => Status::Other(other.into()),
        };
        if let Some(url) = v["toolbox_proxy_url"].as_str().filter(|s| !s.is_empty()) {
            self.toolboxes.write().unwrap().insert(id.into(), http::trusted_url(url, &["daytona.com"])?);
        }
        let mut vm = machine(id, status, &v["labels"])?;
        let gb = |key: &str| v[key].as_f64().filter(|x| x.is_finite() && *x > 0.).unwrap_or_default() as u32;
        // Daytona reports physical cores and MiB. The picker uses vCPUs and GiB.
        let cpu = (v["cpu"].as_f64().unwrap_or_default() * 2.0) as u32;
        vm.resources = Resources { cpu, memory: gb("memory_mib") / 1024, disk: gb("disk_mib") / 1024 };
        vm.kind = v["class"].as_str().unwrap_or_default().into();
        Ok(vm)
    }

    async fn wait_for(&self, id: &str, state: Status) -> Result<Instance> {
        for _ in 0..120 {
            let vm = self.instance(id).await?.context("Daytona sandbox was removed.")?;
            ensure!(vm.id == id && !matches!(vm.status, Status::Failed | Status::Deleting | Status::Deleted), "Daytona could not change sandbox state.");
            if vm.status == state {
                return Ok(vm);
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
        bail!("Daytona has not confirmed the sandbox state.")
    }

    #[cfg(test)]
    pub(super) fn use_fixture_toolbox(&self, id: &str) {
        self.toolboxes.write().unwrap().insert(id.into(), self.api.base.clone());
    }

    async fn toolbox(&self, id: &str) -> Result<String> {
        if let Some(url) = self.toolboxes.read().unwrap().get(id) {
            return Ok(url.clone());
        }
        self.instance(id).await?.context("Daytona sandbox was removed.")?;
        self.toolboxes.read().unwrap().get(id).cloned().context("Missing Daytona toolbox URL.")
    }
}

#[async_trait]
impl CloudProvider for Client {
    fn id(&self) -> ProviderId {
        ProviderId::Daytona
    }

    async fn public_url(&self, id: &str, port: u16) -> Result<Option<String>> {
        let path = format!("/sandboxes/{}/ports/{port}", segment(id)?);
        let req = self.api.request(reqwest::Method::PUT, &path).json(&json!({"public":true}));
        let v = http::json(req).await?;
        ensure!(v["public"] == true, "Daytona did not make this port public.");
        Ok(Some(field(&v, "url")?.to_owned()))
    }

    async fn close_public_url(&self, id: &str, port: u16) -> Result<()> {
        http::removed(self.api.delete(&format!("/sandboxes/{}/ports/{port}", segment(id)?))).await
    }

    async fn instances(&self) -> Result<Vec<Instance>> {
        let mut result = Vec::new();
        let mut cursor = String::new();
        loop {
            let mut req = self.api.get("/sandboxes/search").query(&[("limit", 100)]);
            if !cursor.is_empty() {
                req = req.query(&[("cursor", &cursor)]);
            }
            let page = http::json(req).await?;
            for v in http::list(&page, "sandboxes")? {
                result.push(self.parse(v)?);
            }
            let Some(next) = page["next_cursor"].as_str().filter(|s| !s.is_empty()) else {
                break;
            };
            ensure!(next != cursor, "Daytona returned a duplicate page.");
            cursor = next.to_owned();
        }
        Ok(result)
    }

    async fn instance(&self, id: &str) -> Result<Option<Instance>> {
        http::optional(self.api.get(&format!("/sandboxes/{}", segment(id)?))).await?.map(|v| self.parse(&v)).transpose()
    }

    async fn create(&self, m: &Launch<'_>) -> Result<Instance> {
        let cpu = f64::from(m.resources.cpu) / 2.0;
        let memory = u64::from(m.resources.memory) * 1024;
        let mut body = json!({
            "name":m.tag, "user":"root", "labels":m.labels(), "persistent":true,
            "cpu":cpu, "cores_max":cpu, "memory_mib":memory, "memory_max_mib":memory,
            "disk_mib":u64::from(m.resources.disk) * 1024,
            "lifecycle_policy":{
                "timeout_seconds":86400, "on_timeout":"pause",
                "idle_expiry_seconds":1800, "on_idle_timeout":"pause"
            }
        });
        if !m.template("").is_empty() {
            body["image"] = json!(m.template(""));
        }
        let v = http::json(self.api.post("/sandboxes").json(&body)).await?;
        self.parse(&v)
    }

    async fn start(&self, id: &str) -> Result<Ack> {
        self.toolboxes.write().unwrap().remove(id);
        let vm = self.instance(id).await?.context("Daytona sandbox was removed.")?;
        let action = if vm.status == Status::Sleeping { "resume" } else { "start" };
        http::response(self.api.post(&format!("/sandboxes/{}/{action}", segment(id)?)).json(&json!({}))).await?;
        Ok(ack(id, Status::Starting))
    }

    async fn sleep(&self, id: &str) -> Result<()> {
        http::response(self.api.post(&format!("/sandboxes/{}/pause", segment(id)?))).await?;
        Ok(())
    }

    async fn resize(&self, id: &str, to: &Resize) -> Result<Resized> {
        let current = self.instance(id).await?.context("Daytona sandbox was removed.")?;
        ensure!(current.id == id && current.status == Status::Running, "Wake the sandbox before resizing.");
        let r = current.resources;
        ensure!(to.disk.is_none_or(|d| r.disk > 0 && d > r.disk), "Disk shrinking is disabled.");
        // The public V2 API rejects Linux resize. Never stop a running workspace
        // for a change the control plane cannot apply.
        ensure!(current.kind != "linux", "Daytona V2 does not yet support resizing Linux sandboxes.");
        let cold = to.disk.is_some()
            || to.cpu.is_some_and(|v| r.cpu == 0 || v < r.cpu)
            || to.memory.is_some_and(|v| r.memory == 0 || v < r.memory);
        let path = format!("/sandboxes/{}", segment(id)?);
        if cold {
            http::response(self.api.post(&format!("{path}/stop"))).await?;
            self.wait_for(id, Status::Stopped).await?;
        }
        // Disk changes and downsizing need a stopped sandbox. Restart the
        // original shape even when the control plane declines the change.
        let resized = async {
            let mut body = json!({});
            if let Some(cpu) = to.cpu { body["cores"] = json!(cpu); }
            if let Some(memory) = to.memory { body["memory_mib"] = json!(u64::from(memory) * 1024); }
            if let Some(disk) = to.disk { body["disk_mib"] = json!(u64::from(disk) * 1024); }
            let req = self.api.post(&format!("{path}/resize")).json(&body).timeout(Duration::from_secs(300));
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
        let req = self.api.post(&format!("/sandboxes/{}/images", segment(id)?)).json(&json!({"name":name}));
        let started = http::json(req.timeout(Duration::from_secs(300))).await?;
        let image_id = segment(field(&started, "id")?)?;
        for _ in 0..120 {
            let image = http::json(self.api.get(&format!("/images/{image_id}"))).await?;
            ensure!(image["id"] == image_id && image["name"] == name, "Daytona returned another image.");
            match field(&image, "status")? {
                "ready" => return Ok(name.to_owned()),
                "error" | "failed" | "deleted" => bail!("Daytona failed to build the image."),
                _ => tokio::time::sleep(Duration::from_secs(3)).await,
            }
        }
        bail!("Daytona is still building the image. Check its status before retrying.")
    }

    async fn delete_instance(&self, id: &str) -> Result<()> {
        http::response(self.api.delete(&format!("/sandboxes/{}", segment(id)?))).await?;
        self.toolboxes.write().unwrap().remove(id);
        Ok(())
    }

    async fn exec(&self, id: &str, command: &str) -> Result<ExecResult> {
        let url = format!("{}/{}/processes", self.toolbox(id).await?, segment(id)?);
        let req = self.api.client.post(&url).header("authorization", self.api.bearer())
            .query(&[("waitMs", "610000"), ("logs", "text")]).timeout(Duration::from_secs(620));
        let v = http::json(req.json(&json!({"shellCommand":command,"cwd":"/root","timeoutMs":600000}))).await?;
        let mut out = http::result(&v)?;
        let mut page = v["logs"].clone();
        let mut cursor = String::new();
        loop {
            out.truncated |= page["truncatedHead"] == true;
            for frame in http::list(&page, "frames")? {
                let data = frame["data"].as_str().context("Invalid Daytona log frame.")?;
                if frame["channel"] == "stderr" { out.stderr.push_str(data); } else { out.stdout.push_str(data); }
            }
            if page["eof"] == true { break; }
            let next = field(&page, "nextCursor")?;
            ensure!(next != cursor, "Daytona returned a duplicate log page.");
            cursor = next.to_owned();
            let path = format!("{url}/{}/logs", segment(field(&v, "id")?)?);
            page = http::json(self.api.client.get(path).header("authorization", self.api.bearer())
                .query(&[("cursor", &cursor)])).await?;
        }
        Ok(out)
    }

    async fn route(&self, id: &str) -> Result<Edge> {
        let v = http::json(self.api.post(&format!("/sandboxes/{}/ports/{GATEWAY}/preview-url", segment(id)?))).await?;
        let url =
            http::trusted_url(field(&v, "url")?, &["daytona.com", "daytona.works", "daytona.link", "daytona.dev"])?;
        Edge::new(&url)
            .header("x-daytona-preview-token", field(&v, "token")?)?
            .header("x-daytona-skip-preview-warning", "true")
    }
}
