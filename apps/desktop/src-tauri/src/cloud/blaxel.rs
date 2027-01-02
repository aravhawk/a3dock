//! The control plane exposes deployment status separately from live standby state.
//! Only access the sandbox data plane on explicit wake or while the VM is running.
use super::http::{self, Api, field, segment};
use super::*;
use crate::keychain::KeyStore;
use reqwest::{Method, RequestBuilder};

pub struct Client {
    pub(super) api: Api,
    workspace: String,
    urls: RwLock<HashMap<String, String>>,
}

impl Client {
    #[cfg(test)]
    pub(super) fn use_fixture_endpoint(&self, id: &str) {
        self.urls.write().unwrap().insert(id.into(), self.api.base.trim_end_matches("/v0").into());
    }

    pub fn new(profile: &Profile, key: &str, _: &KeyStore) -> Result<Self> {
        Ok(Self {
            api: Api::new(ProviderId::Blaxel, "https://api.blaxel.ai/v0", key)?,
            workspace: profile.workspace.clone(),
            urls: Default::default(),
        })
    }

    fn request(&self, method: Method, path: &str) -> RequestBuilder {
        self.api.request(method, path).header("X-Blaxel-Workspace", &self.workspace)
    }

    fn parse(&self, v: &Value) -> Result<Instance> {
        let metadata = &v["metadata"];
        let name = segment(field(metadata, "name")?)?;
        let status = match v["status"].as_str() {
            Some("DEPLOYED") => match v["state"].as_str() {
                Some("STANDBY") => Status::Sleeping,
                Some("RUNNING") => Status::Running,
                _ => Status::Other("pending".into()),
            },
            Some("DEACTIVATED" | "ARCHIVED") => Status::Stopped,
            Some("DELETING") => Status::Deleting,
            Some("TERMINATED") => Status::Deleted,
            Some("FAILED") => Status::Failed,
            Some("ARCHIVING" | "DEACTIVATING") => Status::Stopping,
            _ => Status::Starting,
        };
        if let Some(url) = metadata["url"].as_str().filter(|s| !s.is_empty()) {
            self.urls.write().unwrap().insert(name.into(), http::trusted_url(url, &["bl.run", "run.blaxel.ai"])?);
        }
        machine(name, status, &metadata["labels"])
    }

    async fn url(&self, id: &str) -> Result<String> {
        if !self.urls.read().unwrap().contains_key(id) {
            self.instance(id).await?.context("Sandbox no longer exists.")?;
        }
        self.urls.read().unwrap().get(id).cloned().context("Blaxel has not assigned a machine endpoint.")
    }

    async fn data(&self, id: &str, method: Method, path: &str) -> Result<RequestBuilder> {
        let url = format!("{}{path}", self.url(id).await?);
        Ok(self
            .api
            .client
            .request(method, url)
            .header("X-Blaxel-Authorization", self.api.bearer())
            .header("X-Blaxel-Workspace", &self.workspace))
    }
}

#[async_trait]
impl CloudProvider for Client {
    fn uses_tag_as_id(&self) -> bool {
        true
    }
    fn id(&self) -> ProviderId {
        ProviderId::Blaxel
    }

    fn standby_ready(&self) -> bool {
        true
    }

    fn ingress_port(&self) -> u16 {
        GATEWAY
    }

    async fn public_url(&self, id: &str, port: u16) -> Result<Option<String>> {
        let path = format!("/sandboxes/{}/previews", segment(id)?);
        let name = format!("a3dock-public-{port}");
        let preview = match http::optional(self.request(Method::GET, &format!("{path}/{name}"))).await? {
            Some(found) => found,
            None => {
                let body = json!({"metadata":{"name":name},"spec":{"port":port,"public":true}});
                http::json(self.request(Method::POST, &path).json(&body)).await?
            }
        };
        ensure!(
            preview["spec"]["public"] == true && preview["spec"]["port"] == port,
            "Blaxel did not make this preview public."
        );
        Ok(Some(field(&preview["spec"], "url")?.to_owned()))
    }

    async fn close_public_url(&self, id: &str, port: u16) -> Result<()> {
        let path = format!("/sandboxes/{}/previews/a3dock-public-{port}", segment(id)?);
        http::removed(self.request(Method::DELETE, &path)).await
    }

    async fn instances(&self) -> Result<Vec<Instance>> {
        let mut result = Vec::new();
        let mut cursor = String::new();
        loop {
            let mut req = self.request(Method::GET, "/sandboxes");
            if !cursor.is_empty() {
                req = req.query(&[("cursor", &cursor)]);
            }
            let page = http::json(req).await?;
            let items = page.as_array().or_else(|| page["data"].as_array()).context("Invalid Blaxel list.")?;
            for item in items {
                result.push(self.parse(item)?);
            }
            let Some(next) = page["meta"]["nextCursor"].as_str().filter(|s| !s.is_empty()) else {
                break;
            };
            ensure!(next != cursor, "Blaxel returned a duplicate page.");
            cursor = next.to_owned();
        }
        Ok(result)
    }

    async fn instance(&self, id: &str) -> Result<Option<Instance>> {
        let req = self.request(Method::GET, &format!("/sandboxes/{}", segment(id)?));
        http::optional(req).await?.map(|v| self.parse(&v)).transpose()
    }

    async fn create(&self, m: &Launch<'_>) -> Result<Instance> {
        if let Some(snapshot) = m.options.template.strip_prefix("snapshot:") {
            let path = format!("/snapshots/{}/fork", segment(snapshot)?);
            let created =
                http::json(self.request(Method::POST, &path).json(&json!({"targetType":"sandbox","targetName":m.tag})))
                    .await?;
            ensure!(created["type"] == "sandbox" && created["name"] == m.tag, "Unexpected Blaxel fork.");
            return machine(m.tag, Status::Starting, &m.labels());
        }
        let req = self.request(Method::POST, "/sandboxes").json(&json!({
            "metadata":{"name":m.tag,"labels":m.labels()},
            "spec":{"runtime":{"image":m.template("blaxel/base-image:latest"),"memory":if m.size=="large"{8192}else{4096},
                "ports":[{"name":"gateway","target":GATEWAY,"protocol":"HTTP"}]}}
        }));
        self.parse(&http::json(req).await?)
    }

    async fn start(&self, id: &str) -> Result<Ack> {
        // Contact with the data plane restores a standby sandbox.
        let _ = http::response(self.data(id, Method::GET, "/process").await?).await?;
        Ok(ack(id, Status::Starting))
    }

    async fn sleep(&self, id: &str) -> Result<()> {
        http::response(self.data(id, Method::POST, "/standby").await?).await?;
        Ok(())
    }

    async fn snapshot(&self, id: &str, name: &str) -> Result<String> {
        let req = self.request(Method::POST, "/snapshots").json(&json!({"name":name,"source":{"name":id}}));
        let saved = http::json(req).await?;
        let reference = segment(field(&saved, "id")?)?.to_owned();
        let path = format!("/snapshots/{reference}");
        http::snapshot_ready(saved, || self.request(Method::GET, &path), None).await?;
        Ok(format!("snapshot:{reference}"))
    }

    async fn delete_instance(&self, id: &str) -> Result<()> {
        http::response(self.request(Method::DELETE, &format!("/sandboxes/{}", segment(id)?))).await?;
        self.urls.write().unwrap().remove(id);
        Ok(())
    }

    async fn exec(&self, id: &str, command: &str) -> Result<ExecResult> {
        // waitForCompletion caps the process at 60 s. Provisioning can take ten minutes.
        let req = self.data(id, Method::POST, "/process").await?.json(&json!({
            "command":http::as_root(command), "waitForCompletion":false, "timeout":600, "restartOnFailure":false
        }));
        let mut v = http::json(req).await?;
        let name = segment(field(&v, "name")?)?.to_owned();
        for _ in 0..12 {
            match v["status"].as_str() {
                Some("completed" | "failed") => return http::result(&v),
                Some("running") => (),
                _ => bail!("Blaxel stopped the command before completion."),
            }
            v = http::json(
                self.data(id, Method::GET, &format!("/process/{name}/wait"))
                    .await?
                    .query(&[("timeout", 55)])
                    .timeout(Duration::from_secs(65)),
            )
            .await?;
        }
        bail!("Blaxel command timed out.")
    }

    async fn route(&self, id: &str) -> Result<Edge> {
        Edge::new(&format!("{}/port/{GATEWAY}", self.url(id).await?))
            .header("X-Blaxel-Authorization", &self.api.bearer())?
            .header("X-Blaxel-Workspace", &self.workspace)
    }
}
