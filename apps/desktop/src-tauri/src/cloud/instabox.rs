//! InstaBox v1. The API returns operations. Acknowledging an operation is not evidence
//! that the machine changed state. Reads use the observed state, never desiredState.
use super::http::{self, Api, field, segment};
use super::*;
use crate::{keychain::KeyStore, proxy::auth::random_token};
use reqwest::{Method, RequestBuilder};

pub(super) const GUEST: &[(&str, &str)] = &[(
    "host-env.sh",
    "if [ -r /etc/profile.d/zz-instabox-secrets.sh ]; then . /etc/profile.d/zz-instabox-secrets.sh; fi\n",
)];

pub struct Client {
    pub(super) api: Api,
    session: Option<oauth::Session>,
}

impl Client {
    pub fn new(_: &Profile, key: &str, keys: &KeyStore) -> Result<Self> {
        let session = key.starts_with('{').then(|| oauth::Session::load(key, keys)).transpose()?;
        let api =
            Api::new(ProviderId::Instabox, "https://api.instabox.sh/v1", if session.is_some() { "" } else { key })?;
        Ok(Self { api, session })
    }

    async fn request(&self, method: Method, path: &str) -> Result<RequestBuilder> {
        let request = self.api.request(method, path);
        match &self.session {
            Some(session) => Ok(request.bearer_auth(session.token(&self.api.client).await?)),
            None => Ok(request),
        }
    }

    async fn operation(&self, request: RequestBuilder) -> Result<()> {
        let mut op = http::json(request.header("Idempotency-Key", random_token())).await?;
        for _ in 0..60 {
            match field(&op, "state")? {
                "succeeded" => return Ok(()),
                "queued" | "running" => (),
                _ => bail!("InstaBox could not finish the operation. Check machine status in the dashboard."),
            }
            let path = format!("/operations/{}", segment(field(&op, "id")?)?);
            tokio::time::sleep(Duration::from_secs(1)).await;
            op = http::json(self.request(Method::GET, &path).await?).await?;
        }
        bail!("InstaBox operation is still pending. Check the dashboard.")
    }
}

fn parse(v: &Value) -> Result<Instance> {
    let status = match field(v, "state")? {
        "creating" | "starting" | "resuming" => Status::Starting,
        "running" => Status::Running,
        "stopping" | "suspending" => Status::Stopping,
        "resizing" | "migrating" => Status::Updating,
        "suspended" => Status::Sleeping,
        "stopped" => Status::Stopped,
        "deleting" => Status::Deleting,
        "deleted" => Status::Deleted,
        "error" => Status::Failed,
        other => Status::Other(other.into()),
    };
    let mut i = machine(field(v, "id")?, status, &v["metadata"])?;
    if v["free"] == true {
        i.kind = "fixed".into();
    }
    i.name = v["name"].as_str().map(str::to_owned);
    i.resources.cpu = v["spec"]["vcpus"].as_u64().unwrap_or_default() as u32;
    i.resources.memory = (v["spec"]["memMiB"].as_u64().unwrap_or_default() / 1024) as u32;
    i.resources.disk = v["spec"]["persistentDiskGiB"].as_u64().unwrap_or_default() as u32;
    Ok(i)
}

#[async_trait]
impl CloudProvider for Client {
    fn id(&self) -> ProviderId {
        ProviderId::Instabox
    }

    fn guest_files(&self) -> &'static [(&'static str, &'static str)] {
        GUEST
    }

    fn uses_workload(&self, vm: &Instance) -> bool {
        vm.kind == "fixed"
    }

    async fn public_url(&self, id: &str, port: u16) -> Result<Option<String>> {
        let req = self.request(Method::POST, &format!("/machines/{}/ports", segment(id)?)).await?;
        let v = http::json(req.json(&json!({"port":port,"access":"public"}))).await?;
        ensure!(v["access"] == "public", "InstaBox did not make this port public.");
        Ok(Some(field(&v, "url")?.to_owned()))
    }

    async fn close_public_url(&self, id: &str, port: u16) -> Result<()> {
        let path = format!("/machines/{}/ports/{port}", segment(id)?);
        http::removed(self.request(Method::DELETE, &path).await?).await
    }

    async fn wallet(&self) -> Result<Option<Wallet>> {
        let usage = http::json(self.request(Method::GET, "/usage").await?).await?;
        // autoTopUp in /usage reports feature availability, not opt-in.
        Ok(usage["cost"]["creditsUSD"].as_f64().map(|balance| Wallet { balance, auto_top_up: None }))
    }

    async fn instances(&self) -> Result<Vec<Instance>> {
        let mut result = vec![];
        let mut cursor = String::new();
        loop {
            let mut req = self.request(Method::GET, "/machines").await?.query(&[("limit", 100)]);
            if !cursor.is_empty() {
                req = req.query(&[("cursor", &cursor)]);
            }
            let page = http::json(req).await?;
            for v in http::list(&page, "machines")? {
                result.push(parse(v)?);
            }
            let Some(next) = page["nextCursor"].as_str().filter(|s| !s.is_empty()) else {
                break;
            };
            ensure!(next != cursor, "InstaBox returned a duplicate page.");
            cursor = next.to_owned();
        }
        Ok(result)
    }

    async fn instance(&self, id: &str) -> Result<Option<Instance>> {
        http::optional(self.request(Method::GET, &format!("/machines/{}", segment(id)?)).await?)
            .await?
            .as_ref()
            .map(parse)
            .transpose()
    }

    async fn create(&self, m: &Launch<'_>) -> Result<Instance> {
        // Personal-only sandboxes reject OAuth and workspace keys, and forbid
        // creating or restoring snapshots. Ingress is protected independently.
        let mut body = json!({"name":m.tag,"metadata":m.labels(),"secrets":m.options.secrets});
        if let Some(id) = m.options.template.strip_prefix("snapshot:") {
            body["snapshotId"] = json!(segment(id)?);
        } else if !m.options.template.is_empty() {
            body["templateId"] = json!(m.options.template);
        }
        let op =
            http::json(self.request(Method::POST, "/machines").await?.header("Idempotency-Key", m.tag).json(&body))
                .await?;
        // Return the machine ID immediately so the crash reaper owns it while creation runs.
        if op["machine"].is_object() {
            return parse(&op["machine"]);
        }
        machine(
            field(&op, "machineId")?,
            if op["state"] == "failed" { Status::Failed } else { Status::Provisioning },
            &m.labels(),
        )
    }

    async fn start(&self, id: &str) -> Result<Ack> {
        let action =
            if self.instance(id).await?.is_some_and(|i| i.status == Status::Sleeping) { "resume" } else { "start" };
        self.operation(
            self.request(Method::POST, &format!("/machines/{}/{action}", segment(id)?)).await?.json(&json!({})),
        )
        .await?;
        Ok(ack(id, Status::Starting))
    }

    async fn sleep(&self, id: &str) -> Result<()> {
        self.operation(
            self.request(Method::POST, &format!("/machines/{}/suspend", segment(id)?)).await?.json(&json!({})),
        )
        .await
    }

    async fn snapshot(&self, id: &str, name: &str) -> Result<String> {
        // Stopped-machine snapshots also work on accounts without live snapshots.
        self.operation(self.request(Method::POST, &format!("/machines/{}/stop", segment(id)?)).await?.json(&json!({})))
            .await?;
        ensure!(
            self.instance(id).await?.is_some_and(|m| m.status == Status::Stopped),
            "InstaBox has not confirmed the setup machine stopped. It may still be billing."
        );
        let request = self.request(Method::POST, &format!("/machines/{id}/snapshots")).await?;
        let saved = http::json(request.header("Idempotency-Key", name).json(&json!({"name":name}))).await?;
        let snapshot = segment(field(&saved, "id")?)?;
        ensure!(
            saved["sourceMachineId"] == id && saved["status"] == "ready",
            "InstaBox has not confirmed the snapshot. Check your dashboard."
        );
        Ok(format!("snapshot:{snapshot}"))
    }

    async fn delete_instance(&self, id: &str) -> Result<()> {
        self.operation(
            self.request(Method::DELETE, &format!("/machines/{}", segment(id)?)).await?.header("X-Confirm-Delete", id),
        )
        .await
    }

    async fn resize(&self, id: &str, to: &Resize) -> Result<Resized> {
        if to.cpu.is_some() || to.memory.is_some() {
            let (cpu, memory) = compute_shape(to)?;
            let path = format!("/machines/{}", segment(id)?);
            let request = self
                .request(Method::PATCH, &path)
                .await?
                .json(&json!({"vcpus":cpu, "memMiB":memory*1024, "apply":"restart"}));
            self.operation(request).await?;
            return Ok(Resized { ack: ack(id, Status::Starting), still_updating: true });
        }
        let size = to.disk.context("Enter the new disk size in GiB.")?;
        ensure!((1..=1024).contains(&size), "Disk size must be at most 1024 GiB.");
        let path = format!("/machines/{}", segment(id)?);
        let current = http::json(self.request(Method::GET, &path).await?).await?;
        let vm = parse(&current)?;
        ensure!(vm.id == id && vm.status == Status::Running, "Wake this machine before growing its disk.");
        ensure!(current["free"] != true, "InstaBox Free has a fixed disk. Upgrade the workspace to grow it.");
        ensure!(vm.resources.disk > 0 && size > vm.resources.disk, "Choose a larger disk. Disk shrinking is disabled.");
        // The synchronous disk-only PATCH never requests a restart or a host move.
        let req = self
            .request(Method::PATCH, &path)
            .await?
            .header("Idempotency-Key", random_token())
            .json(&json!({"persistentDiskGiB":size}));
        let updated = parse(
            &http::json(req)
                .await
                .context("Could not grow the disk online. Check the plan's disk limit and available storage.")?,
        )?;
        ensure!(
            updated.id == id && updated.resources.disk == size,
            "InstaBox did not confirm the new disk size. Refresh the machine details."
        );
        Ok(Resized {
            ack: Ack { id: id.to_owned(), status: updated.status, resources: Some(updated.resources) },
            still_updating: false,
        })
    }

    async fn exec(&self, id: &str, command: &str) -> Result<ExecResult> {
        let command = http::as_root(command);
        ensure!(command.len() <= 65536, "InstaBox command exceeds 64 KiB.");
        let req = self.request(Method::POST, &format!("/machines/{}/exec", segment(id)?)).await?;
        let v = http::json(req.timeout(Duration::from_secs(620)).json(&json!({"cmd":command,"timeoutSeconds":600})))
            .await?;
        http::result(&v)
    }

    async fn route(&self, id: &str) -> Result<Edge> {
        let req = self.request(Method::POST, &format!("/machines/{}/ports", segment(id)?)).await?;
        let v = http::json(req.json(&json!({"port":GATEWAY,"access":"private","rotateToken":true}))).await?;
        ensure!(v["access"] == "private", "A private InstaBox port is required.");
        let endpoint = http::origin(field(&v, "url")?)?;
        let label = format!("{GATEWAY}-{}.", id.trim_start_matches("m_"));
        ensure!(endpoint.host_str().is_some_and(|h| h.starts_with(&label)), "Unexpected InstaBox port address.");
        Edge::new(endpoint.as_str()).header("authorization", &format!("Bearer {}", field(&v, "token")?))
    }

    async fn usage(&self, from: NaiveDate, to: NaiveDate, _: &[String]) -> Result<Usage> {
        let (from, to) = http::window(from, to)?;
        let mut usage = Vec::new();
        loop {
            let req = self
                .request(Method::GET, "/usage/machines")
                .await?
                .query(&[("from", &from), ("to", &to)])
                .query(&[("limit", 100), ("offset", usage.len())]);
            let page = http::json(req).await?;
            let rows = http::list(&page, "machines")?;
            for v in rows {
                let price = |key: &str| v[key].as_f64().context("Missing InstaBox cost.");
                let usd = price("computeUSD")?
                    + price("diskUSD")?
                    + price("egressUSD")?
                    + v["gpuUSD"].as_f64().unwrap_or_default();
                usage.push(http::usage_row(
                    field(v, "id")?,
                    usd,
                    v["runningSeconds"].as_i64().context("Missing runtime.")?,
                ));
            }
            if rows.is_empty() || usage.len() >= page["total"].as_u64().context("Missing usage count.")? as usize {
                break;
            }
        }
        Ok(usage.into_iter().collect())
    }
}
