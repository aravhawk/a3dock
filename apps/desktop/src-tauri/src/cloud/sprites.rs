//! Sprites 2. A warm-stopped Sprite has lost its processes, unlike a suspended one.
use super::http::{self, Api, field, segment};
use super::*;
use crate::keychain::KeyStore;

pub struct Client {
    pub(super) api: Api,
}

impl Client {
    pub fn new(_: &Profile, key: &str, _: &KeyStore) -> Result<Self> {
        Ok(Self { api: Api::new(ProviderId::Sprites, "https://api.sprites.dev/v1", key)? })
    }
    async fn url_auth(&self, id: &str, auth: &str) -> Result<Value> {
        let path = format!("/sprites/{}", segment(id)?);
        let req = self.api.request(reqwest::Method::PUT, &path).json(&json!({"url_settings":{"auth":auth}}));
        let v = http::json(req).await?;
        ensure!(v["url_settings"]["auth"] == auth, "Sprites did not confirm who may open this URL.");
        Ok(v)
    }
    async fn transition(&self, id: &str, op: &str) -> Result<()> {
        events(&http::bytes(self.api.post(&format!("/sprites/{}/{op}", segment(id)?)).json(&json!({}))).await?)?;
        Ok(())
    }
}

fn parse(v: &Value) -> Result<Instance> {
    let status = match field(v, "status")? {
        "cold" | "warm" => Status::Stopped,
        "suspended" => Status::Sleeping,
        "running" => Status::Running,
        "deleting" => Status::Deleting,
        "error" => Status::Failed,
        other => Status::Other(other.into()),
    };
    let mut labels = json!({});
    if let Some(items) = v["labels"].as_array() {
        for (key, value) in items.iter().filter_map(|v| v.as_str()?.split_once('=')) {
            labels[key] = json!(value);
        }
    }
    let mut vm = machine(field(v, "name")?, status, &labels)?;
    vm.resources.cpu = v["config"]["max_cpus"].as_u64().unwrap_or_default() as u32;
    vm.resources.memory = v["config"]["max_ram_gb"].as_f64().unwrap_or_default() as u32;
    Ok(vm)
}

fn events(wire: &[u8]) -> Result<Option<Value>> {
    let mut result = None;
    for item in serde_json::Deserializer::from_slice(wire).into_iter::<Value>() {
        let event = item?;
        ensure!(event["type"] != "error" && event["error"].is_null(), "Sprites reported an operation error.");
        if event["type"] == "exec" {
            result = Some(event);
        }
    }
    Ok(result)
}

// List-price estimate from the versioned usage buckets. Cold storage already includes RAM images.
fn cost(bucket: &Value) -> Result<f64> {
    let n = |k: &str| bucket[k].as_f64().context("Incomplete Sprites metering data.");
    Ok(n("cpu_time_sec")? * 0.0385 / 3600.0
        + n("reserved_memory_byte_sec")? * 0.021875 / 1e9 / 3600.0
        + (n("hot_storage_byte_sec")? * 0.000683 + n("storage_byte_sec")? * 0.000027) / 1073741824.0 / 3600.0
        + n("storage_write_requests")? * 0.005 / 1000.0)
}

#[async_trait]
impl CloudProvider for Client {
    fn uses_tag_as_id(&self) -> bool {
        true
    }
    fn id(&self) -> ProviderId {
        ProviderId::Sprites
    }

    fn ingress_port(&self) -> u16 {
        GATEWAY
    }

    /// A Sprite has one URL, for its one HTTP service: the gateway, which then guards it alone.
    async fn public_url(&self, id: &str, port: u16) -> Result<Option<String>> {
        if port != GATEWAY {
            return Ok(None);
        }
        Ok(Some(field(&self.url_auth(id, "public").await?, "url")?.to_owned()))
    }

    async fn close_public_url(&self, id: &str, _port: u16) -> Result<()> {
        self.url_auth(id, "sprite").await.map(drop)
    }

    async fn instances(&self) -> Result<Vec<Instance>> {
        let mut result = Vec::new();
        let mut cursor = String::new();
        loop {
            let mut req = self.api.get("/sprites");
            if !cursor.is_empty() {
                req = req.query(&[("continuation_token", &cursor)]);
            }
            let page = http::json(req).await?;
            for v in http::list(&page, "sprites")? {
                result.push(parse(v)?);
            }
            if page["has_more"] != true {
                break;
            }
            let next = field(&page, "next_continuation_token")?;
            ensure!(next != cursor, "Sprites returned a duplicate page.");
            cursor = next.to_owned();
        }
        Ok(result)
    }

    async fn instance(&self, id: &str) -> Result<Option<Instance>> {
        http::optional(self.api.get(&format!("/sprites/{}", segment(id)?))).await?.as_ref().map(parse).transpose()
    }

    async fn create(&self, m: &Launch<'_>) -> Result<Instance> {
        if !m.options.template.is_empty() {
            let (source, checkpoint) =
                m.options.template.split_once('/').context("Enter a Sprite and checkpoint as sprite/checkpoint.")?;
            let fork = self
                .api
                .post(&format!("/sprites/{}/fork", segment(source)?))
                .json(&json!({"id":segment(checkpoint)?,"new_sprite_name":m.tag}));
            events(&http::bytes(fork).await?)?;
            let path = format!("/sprites/{}", segment(m.tag)?);
            let update = self.api.request(reqwest::Method::PUT, &path).json(&json!({
                "labels":[format!("app={}",m.app), format!("machine={}",m.tag)],"url_settings":{"auth":"sprite"},
                "config":{"auto_idle":"suspend","idle_timeout_ms":30000,
                    "max_cpus":m.resources.cpu,"max_ram_gb":m.resources.memory},
                "services":{"http":{"endpoint":{"port":GATEWAY,"protocol":"http"}}}
            }));
            let vm = parse(&http::json(update).await?)?;
            ensure!(vm.id == m.tag, "Sprites returned a different fork.");
            if vm.status != Status::Running {
                self.start(m.tag).await?;
            }
            return machine(m.tag, Status::Starting, &m.labels());
        }
        let v = http::json(self.api.post("/sprites").json(&json!({
            "name":m.tag, "labels":[format!("app={}",m.app), format!("machine={}",m.tag)], "start":true,
            "config":{"auto_idle":"suspend","idle_timeout_ms":30000,
                    "max_cpus":m.resources.cpu,"max_ram_gb":m.resources.memory},
            "url_settings":{"auth":"sprite"}, "services":{"http":{"endpoint":{"port":GATEWAY,"protocol":"http"}}}
        })))
        .await?;
        let mut vm = parse(&v)?;
        if matches!(vm.status, Status::Stopped | Status::Sleeping) {
            vm.status = Status::Starting;
        }
        Ok(vm)
    }

    async fn start(&self, id: &str) -> Result<Ack> {
        self.transition(id, "start").await?;
        Ok(ack(id, Status::Starting))
    }

    async fn sleep(&self, id: &str) -> Result<()> {
        self.transition(id, "suspend").await
    }

    async fn resize(&self, id: &str, to: &Resize) -> Result<Resized> {
        let (cpu, memory) = compute_shape(to)?;
        let path = format!("/sprites/{}", segment(id)?);
        let update =
            self.api.request(reqwest::Method::PUT, &path).json(&json!({"config":{"max_cpus":cpu,"max_ram_gb":memory}}));
        let vm = parse(&http::json(update).await?)?;
        ensure!(
            vm.id == id && vm.resources.cpu == cpu && vm.resources.memory == memory,
            "Sprites did not confirm the new resources."
        );
        // A cold start applies the new host allocation. Wait for the stop
        // result before restarting and keep the filesystem intact.
        let stop = self.api.post(&format!("{path}/stop")).json(&json!({"cold":true}));
        events(&http::bytes(stop).await?)?;
        wait_stopped(self, id).await?;
        Ok(Resized { ack: self.start(id).await?, still_updating: true })
    }

    fn retain_snapshot_source(&self) -> bool {
        true
    }

    async fn snapshot(&self, id: &str, name: &str) -> Result<String> {
        let path = format!("/sprites/{}", segment(id)?);
        let request =
            self.api.post(&format!("{path}/checkpoint")).timeout(Duration::from_secs(300)).json(&json!({"id":name}));
        events(&http::bytes(request).await?)?;
        let saved = http::json(self.api.get(&format!("{path}/checkpoints/{}", segment(name)?))).await?;
        ensure!(saved["id"] == name, "Sprites did not confirm the checkpoint.");
        Ok(format!("{id}/{name}"))
    }

    async fn delete_instance(&self, id: &str) -> Result<()> {
        http::response(self.api.delete(&format!("/sprites/{}", segment(id)?))).await?;
        Ok(())
    }

    async fn exec(&self, id: &str, command: &str) -> Result<ExecResult> {
        let req = self.api.post(&format!("/sprites/{}/exec", segment(id)?)).timeout(Duration::from_secs(620))
            .json(&json!({"argv":["bash","-lc",command],"user":"root","dir":"/root","stream":false,"output_encoding":"text","timeout_ms":600000}));
        let mut v = events(&http::bytes(req).await?)?.context("Sprites returned no command result.")?;
        v["exitCode"] = v["exit_status"].clone();
        http::result(&v)
    }

    async fn route(&self, id: &str) -> Result<Edge> {
        let v = http::json(self.api.get(&format!("/sprites/{}", segment(id)?))).await?;
        // "public" while outside clients may use it; the gateway key still guards everything else.
        ensure!(
            matches!(v["url_settings"]["auth"].as_str(), Some("sprite" | "public")),
            "This Sprite needs a known service URL setting."
        );
        let edge = Edge::new(&http::trusted_url(field(&v, "url")?, &["sprites.app"])?);
        // A public URL checks nothing, so it would hand the account's token to the guest.
        if v["url_settings"]["auth"] == "public" {
            return Ok(edge);
        }
        edge.header("authorization", &self.api.bearer())
    }

    async fn usage(&self, from: NaiveDate, to: NaiveDate, ids: &[String]) -> Result<Usage> {
        let (start, end) = http::window(from, to)?;
        http::per_machine_usage(
            ids,
            |id| Ok(self.api.get(&format!("/usage/{}", segment(id)?)).query(&[("start", &start), ("end", &end)])),
            |id, v| {
                ensure!(v["partial"] != true, "Sprites metering is incomplete.");
                let dollars = http::list(v, "usage")?.iter().map(cost).sum::<Result<f64>>()?;
                Ok(http::usage_row(id, dollars, 0))
            },
        )
        .await
    }

    async fn set_limit(&self, id: &str, dollars: Option<f64>) -> Result<()> {
        let limit = dollars.map(|n| json!({"amount_cents":(n*100.0).round() as u64}));
        let req = self.api.request(reqwest::Method::PUT, &format!("/sprites/{}", segment(id)?));
        http::response(req.json(&json!({"spend_limit":limit}))).await?;
        Ok(())
    }
}
