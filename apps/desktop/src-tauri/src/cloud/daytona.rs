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
        Ok(Self { api: Api::new(ProviderId::Daytona, "https://app.daytona.io/api", key)?, toolboxes: Default::default() })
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
        vm.kind = v["sandboxClass"].as_str().unwrap_or_default().into();
        Ok(vm)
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

    async fn snapshot(&self, id: &str, name: &str) -> Result<String> {
        let req =
            self.api.post(&format!("/sandbox/{}/snapshot", segment(id)?)).json(&json!({"name":name,"includeMemory":false}));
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
        let req = self.api.client.post(url).header("authorization", self.api.bearer()).timeout(Duration::from_secs(620));
        let v = http::json(req.json(&json!({"command":command,"cwd":"/root","timeout":600}))).await?;
        let mut out = http::result(&v)?;
        out.stdout = v["result"].as_str().context("Missing Daytona command output.")?.to_owned();
        Ok(out)
    }

    async fn route(&self, id: &str) -> Result<Edge> {
        let v = http::json(self.api.get(&format!("/sandbox/{}/ports/{GATEWAY}/preview-url", segment(id)?))).await?;
        let url = http::trusted_url(field(&v, "url")?, &["daytona.io", "daytona.works", "daytona.link", "daytona.dev"])?;
        Edge::new(&url)
            .header("x-daytona-preview-token", field(&v, "token")?)?
            .header("x-daytona-skip-preview-warning", "true")
    }
}
