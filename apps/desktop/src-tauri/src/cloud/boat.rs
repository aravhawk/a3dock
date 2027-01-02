//! Boat v1. The old CLI's permanent TTL needs a separate, explicitly limited trial request.
//! A stop must retain the disk. Never issue a forced stop or a fresh-machine resume.
use super::http::{self, Api, field, segment};
use super::*;
use crate::keychain::KeyStore;

pub struct Client {
    pub(super) api: Api,
}

impl Client {
    pub fn new(_: &Profile, key: &str, _: &KeyStore) -> Result<Self> {
        Ok(Self { api: Api::new(ProviderId::Boat, "https://boat.dev/api/v1", key)? })
    }

    async fn launch(&self, path: &str, mut body: Value, key: Option<&str>) -> Result<Value> {
        let mut send = |trial| {
            body["ttlSeconds"] = if trial { json!(7200) } else { Value::Null };
            let mut req = self.api.post(path).json(&body);
            if let Some(key) = key {
                req = req.header("Idempotency-Key", if trial { format!("{key}-trial") } else { key.to_owned() });
            }
            http::json(req)
        };
        match send(false).await {
            Err(e) if e.downcast_ref::<http::Refusal>().is_some_and(|r| r.trial_limit) => send(true).await,
            other => other,
        }
    }
}

fn parse(v: &Value) -> Result<Instance> {
    let status = match field(v, "state")? {
        "ready" | "running" | "idle" => Status::Running,
        "init" | "provisioning" | "provisioned" | "cloning" => Status::Starting,
        "archiving" => Status::Stopping,
        "archived" if !v["dataExpiredAt"].is_null() => Status::Failed,
        "archived" => Status::Stopped,
        "error" | "cancelled" => Status::Failed,
        other => Status::Other(other.into()),
    };
    let mut i = machine(field(v, "id")?, status, &v["labels"])?;
    i.resources.cpu = v["vcpu"].as_u64().unwrap_or_default() as u32;
    i.resources.memory = v["memoryGB"].as_u64().unwrap_or_default() as u32;
    i.name = v["name"].as_str().map(str::to_owned);
    i.slept_at =
        v["stoppedAt"].as_str().and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok()).map(|d| d.timestamp());
    Ok(i)
}

#[async_trait]
impl CloudProvider for Client {
    fn id(&self) -> ProviderId {
        ProviderId::Boat
    }

    async fn public_url(&self, id: &str, port: u16) -> Result<Option<String>> {
        let v = http::json(
            self.api
                .post(&format!("/sandboxes/{}/host", segment(id)?))
                .json(&json!({"port":port,"public":true,"localhost":true})),
        )
        .await?;
        ensure!(v["isProtected"] != true, "Boat did not make this port public.");
        Ok(Some(field(&v, "url")?.to_owned()))
    }

    async fn close_public_url(&self, id: &str, port: u16) -> Result<()> {
        http::removed(self.api.delete(&format!("/sandboxes/{}/ports/{port}", segment(id)?))).await
    }

    async fn instances(&self) -> Result<Vec<Instance>> {
        let mut result = vec![];
        let mut cursor = String::new();
        loop {
            let mut req = self.api.get("/sandboxes").query(&[("limit", 100)]);
            if !cursor.is_empty() {
                req = req.query(&[("cursor", &cursor)]);
            }
            let page = http::json(req).await?;
            for v in http::list(&page, "sandboxes")? {
                result.push(parse(v)?);
            }
            if page["pageInfo"]["hasMore"] != true {
                break;
            }
            let next = field(&page["pageInfo"], "nextCursor")?;
            ensure!(next != cursor, "Boat returned a duplicate page.");
            cursor = next.to_owned();
        }
        Ok(result)
    }

    async fn instance(&self, id: &str) -> Result<Option<Instance>> {
        http::optional(self.api.get(&format!("/sandboxes/{}", segment(id)?)))
            .await?
            .map(|v| parse(&v["sandbox"]))
            .transpose()
    }

    async fn create(&self, m: &Launch<'_>) -> Result<Instance> {
        let mut body = json!({"name":m.tag, "labels":m.labels(), "noEnv":true, "visibility":"private",
            "type":if m.size == "small" {"small"} else {"default"}, "requireDiskRetention":true});
        if !m.options.template.is_empty() {
            body["from"] = json!(m.options.template);
        }
        let v = self.launch("/sandboxes", body, Some(m.tag)).await?;
        parse(&v["sandbox"])
    }

    async fn start(&self, id: &str) -> Result<Ack> {
        self.launch(&format!("/sandboxes/{}/resume", segment(id)?), json!({"noEnv":true}), None).await?;
        Ok(ack(id, Status::Starting))
    }

    async fn sleep(&self, id: &str) -> Result<()> {
        http::response(
            self.api.post(&format!("/sandboxes/{}/stop", segment(id)?)).json(&json!({"requireDiskRetention":true})),
        )
        .await?;
        Ok(())
    }

    async fn wallet(&self) -> Result<Option<Wallet>> {
        let limits = http::json(self.api.get("/limits")).await?;
        Ok(limits["wallet"]["balanceDollars"].as_f64().map(|balance| Wallet { balance, auto_top_up: None }))
    }

    async fn resize(&self, id: &str, to: &Resize) -> Result<Resized> {
        let (cpu, _) = compute_shape(to)?;
        let path = format!("/sandboxes/{}/resume", segment(id)?);
        self.sleep(id).await?;
        wait_stopped(self, id).await?;
        let body = json!({"type": if cpu == 2 { "small" } else { "default" }, "noEnv":true});
        if let Err(error) = self.launch(&path, body, None).await {
            if error.is::<http::Refusal>() {
                self.start(id).await.context("Boat declined the resize and could not restart the previous size.")?;
            }
            return Err(error);
        }
        Ok(Resized { ack: ack(id, Status::Starting), still_updating: true })
    }

    async fn snapshot(&self, id: &str, name: &str) -> Result<String> {
        let mut saved =
            http::json(self.api.post("/saved-snapshots").json(&json!({"sandboxId":id,"name":name,"exact":true})))
                .await?;
        ensure!(
            saved["snapshot"]["name"] == name && saved["snapshot"]["sourceSandboxId"] == id,
            "Unexpected Boat snapshot."
        );
        let path = format!("/saved-snapshots/{}", segment(name)?);
        http::snapshot_ready(saved["snapshot"].take(), || self.api.get(&path), Some("snapshot")).await?;
        Ok(name.into())
    }

    async fn delete_instance(&self, id: &str) -> Result<()> {
        http::response(self.api.delete(&format!("/sandboxes/{}", segment(id)?)).header("X-Ascii-Confirm-Delete", id))
            .await?;
        Ok(())
    }

    async fn exec(&self, id: &str, command: &str) -> Result<ExecResult> {
        let v = http::json(
            self.api
                .post(&format!("/sandboxes/{}/commands", segment(id)?))
                .timeout(Duration::from_secs(620))
                .json(&json!({"user":"root","command":command,"cwd":"/root","timeoutSeconds":600})),
        )
        .await?;
        http::result(&v)
    }

    async fn route(&self, id: &str) -> Result<Edge> {
        let v = http::json(
            self.api
                .post(&format!("/sandboxes/{}/host", segment(id)?))
                .json(&json!({"port":GATEWAY,"public":false,"localhost":true})),
        )
        .await?;
        ensure!(v["access"] != "public" && v["isProtected"] != false, "Boat did not protect this port.");
        let mut url = url::Url::parse(field(&v, "url")?)?;
        let token =
            url.query_pairs().find(|(k, _)| k == "_token").context("Missing private Boat port token.")?.1.into_owned();
        url.set_query(None);
        Edge::new(&http::trusted_url(url.as_str(), &["on.boat.dev"])?).header("cookie", &format!("_port_auth={token}"))
    }

    async fn usage(&self, from: NaiveDate, to: NaiveDate, ids: &[String]) -> Result<Usage> {
        let (since, until) = http::window(from, to)?;
        http::per_machine_usage(
            ids,
            |id| {
                Ok(self
                    .api
                    .get(&format!("/sandboxes/{}/usage", segment(id)?))
                    .query(&[("since", &since), ("until", &until)]))
            },
            |id, v| {
                Ok(http::usage_row(
                    id,
                    v["dollars"].as_f64().context("Missing Boat cost.")?,
                    v["seconds"].as_i64().context("Missing Boat runtime.")?,
                ))
            },
        )
        .await
    }
}
