//! Agent37 keeps its idempotent commands, edge, workspace clock and wallet semantics.
use super::*;
use agent37::{Client as Native, KeyCheck};

pub(super) const GUEST: &[(&str, &str)] = &[
    ("host-boot.sh", include_str!("agent/host-boot.sh")),
    ("host-env.sh", include_str!("agent/host-env.sh")),
    ("host-wake.mjs", include_str!("agent/host-wake.mjs")),
];

pub(super) fn connect(_: &Profile, key: &str, _: &crate::keychain::KeyStore) -> Result<Native> {
    Native::new(key)
}

impl From<Native> for Provider {
    fn from(client: Native) -> Self {
        Self::new(client)
    }
}

pub fn edge(client: &Native, id: &str, port: u16) -> Result<Edge> {
    let mut edge = Edge::new(&client.edge_url(id, port)).header(agent37::KEY_HEADER, client.key())?;
    edge.portable = false;
    Ok(edge)
}

fn instance_spec(request: &Launch<'_>) -> agent37::NewInstance {
    use crate::machine::provision::{IDLE_TIMEOUT_SECS, instance_name};
    let mut vm = agent37::NewInstance::vm(request.template("agent37-ubuntu"), request.resources);
    vm.metadata = Some(request.labels());
    if !request.options.template.is_empty() {
        vm.kind = None; // A snapshot carries its own type.
    }
    if let Some(name) = request.name {
        vm.name = Some(instance_name(name));
        vm.auto_sleep = true;
        vm.idle_timeout_seconds = Some(IDLE_TIMEOUT_SECS);
        vm.auto_wake = Some(true);
    }
    vm
}

#[async_trait]
impl CloudProvider for Native {
    fn id(&self) -> ProviderId {
        ProviderId::Agent37
    }
    fn agent37(&self) -> Option<&Native> {
        Some(self)
    }
    fn clock_offset(&self) -> chrono::TimeDelta {
        Native::clock_offset(self)
    }
    fn guest_files(&self) -> &'static [(&'static str, &'static str)] {
        GUEST
    }
    fn boot_hook(&self) -> bool {
        true
    }
    fn retry_sleep(&self) -> bool {
        false
    }
    fn direct_edge(&self, id: &str, port: u16) -> Result<Option<Edge>> {
        edge(self, id, port).map(Some)
    }
    /// The direct link already points at T3's own port; paired devices keep that address.
    fn direct_link_port(&self) -> u16 {
        crate::machine::provision::T3_PORT
    }
    fn upload_chunk(&self) -> usize {
        upload::CHUNK
    }
    async fn exec_read(&self, id: &str, command: &str) -> Result<ExecResult> {
        Native::exec_read(self, id, command).await
    }
    async fn exec_named(&self, id: &str, command: &str, name: &str) -> Result<ExecResult> {
        Native::exec_named(self, id, command, name).await
    }
    async fn exec_background(&self, id: &str, script: &str) -> Result<u32> {
        Native::exec_background(self, id, script).await
    }
    fn hourly(&self, size: &shape::Size) -> Option<f64> {
        Some(size.hourly())
    }
    fn monthly_per_gb(&self) -> Option<f64> {
        Some(agent37::pricing::DISK_USD_PER_GB_MONTH)
    }
    async fn wallet(&self) -> Result<Option<Wallet>> {
        let bill = self.billing().await?;
        Ok(Some(Wallet { balance: bill.balance_usd, auto_top_up: Some(bill.auto_top_up.is_some_and(|t| t.enabled)) }))
    }
    async fn keepalive_url(&self, id: &str) -> Result<String> {
        use crate::machine::provision::KEEPALIVE_PORT;
        match self.create_public_port(id, KEEPALIVE_PORT, Some(&format!("{} keepalive", crate::branding::NAME))).await {
            Ok(port) => Ok(port.url),
            Err(e) if agent37::is_code(&e, "public_port_exists") => self
                .public_ports(id)
                .await?
                .into_iter()
                .find(|p| p.port == KEEPALIVE_PORT)
                .map(|p| p.url)
                .context("The provider did not return the existing keepalive port."),
            Err(e) => Err(e.context("opening the machine's keepalive port")),
        }
    }
    /// A public port with a random slug: unguessable, unlike a prefix. Agent37's edge wakes a
    /// sleeping instance for a request to it.
    async fn public_url(&self, id: &str, port: u16) -> Result<Option<String>> {
        let label = format!("{} other devices", crate::branding::NAME);
        match self.create_public_port(id, port, Some(&label)).await {
            Ok(p) => Ok(Some(p.url)),
            Err(e) if agent37::is_code(&e, "public_port_exists") => self
                .public_ports(id)
                .await?
                .into_iter()
                .find(|p| p.port == port)
                .map(|p| Some(p.url))
                .context("The provider did not return the existing public port."),
            Err(e) => Err(e.context("opening the machine's public address")),
        }
    }
    async fn close_public_url(&self, id: &str, port: u16) -> Result<()> {
        self.delete_public_port(id, port).await
    }

    async fn restore_access(&self) -> Result<()> {
        if let KeyCheck::Rejected(why) = self.check_key().await {
            bail!("{why}");
        }
        Ok(())
    }

    async fn validate(&self) -> Result<()> {
        match self.check_key().await {
            KeyCheck::Valid(_) => Ok(()),
            KeyCheck::Rejected(reason) | KeyCheck::Unreachable(reason) => bail!("{reason}"),
        }
    }
    async fn instances(&self) -> Result<Vec<Instance>> {
        Native::instances(self).await
    }
    async fn instance(&self, id: &str) -> Result<Option<Instance>> {
        Native::instance(self, id).await
    }
    async fn create(&self, request: &Launch<'_>) -> Result<Instance> {
        let vm = instance_spec(request);
        if !request.options.template.is_empty() {
            let template = self.template(&request.options.template).await?.context("Template no longer exists.")?;
            ensure!(template.is_ready(), "This template is not ready.");
            ensure!(template.name == vm.template, "The provider returned another template.");
        }
        self.create_instance(&vm, request.tag).await
    }
    async fn delete_instance(&self, id: &str) -> Result<()> {
        Native::delete_instance(self, id).await
    }
    async fn exec(&self, id: &str, command: &str) -> Result<ExecResult> {
        Native::exec(self, id, command).await
    }
    async fn route(&self, id: &str) -> Result<Edge> {
        edge(self, id, crate::machine::provision::T3_PORT)
    }
    async fn start(&self, id: &str) -> Result<Ack> {
        Native::start(self, id).await
    }
    async fn sleep(&self, id: &str) -> Result<()> {
        Native::sleep(self, id).await.map(drop)
    }
    async fn snapshot(&self, id: &str, name: &str) -> Result<String> {
        Ok(self.save_image(id, name).await?.0)
    }
    async fn save_image(&self, id: &str, name: &str) -> Result<(String, Option<String>)> {
        Native::snapshot(self, id, name, Some(crate::branding::NAME)).await?;
        for _ in 0..120 {
            if let Some(image) = self.template(name).await? {
                ensure!(image.name == name, "The provider returned another image.");
                if image.is_ready() {
                    let meter = image.revisions.into_iter().find_map(|r| r.snapshot_id);
                    return Ok((image.name, meter));
                }
                ensure!(image.status != Some(agent37::TemplateStatus::Failed), "Template save failed.");
            }
            tokio::time::sleep(Duration::from_secs(3)).await;
        }
        bail!("The template has not finished saving. Check the provider dashboard.")
    }
    async fn resize(&self, id: &str, to: &Resize) -> Result<Resized> {
        Native::resize(self, id, to).await
    }
    async fn usage(&self, from: NaiveDate, to: NaiveDate, _: &[String]) -> Result<Usage> {
        Ok(Native::usage(self, from, to).await?.instances.into_iter().collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::baseenv::TemplateRecord;
    use crate::machine::provision::{NewMachine, launch};

    fn new_instance(machine: &NewMachine<'_>) -> Result<agent37::NewInstance> {
        Ok(instance_spec(&launch(machine, &LaunchOptions::default())?))
    }

    fn template() -> TemplateRecord {
        TemplateRecord {
            name: "a3dock-base-2".into(),
            snapshot_id: "snap".into(),
            disk_gb: 12,
            saved_at_ms: 0,
            size_bytes: 1,
        }
    }

    #[test]
    fn asks_for_an_auto_sleeping_vm() {
        let m = NewMachine {
            name: "dev",
            size: "large",
            template: None,
            t3_version: "0.1.17",
            local_port: 1,
            app_tag: "a3dock",
            machine_tag: "tag1",
        };
        let v = serde_json::to_value(new_instance(&m).unwrap()).unwrap();
        assert_eq!(
            v,
            serde_json::json!({"template":"agent37-ubuntu","type":"vm","resources":{"cpu":4,"memory":8,"disk":20},
                "region":"us","name":"A3Dock: dev","metadata":{"app":"a3dock","machine":"tag1"},
                "auto_sleep":true,"idle_timeout_seconds":300,"auto_wake":true})
        );
        // From the template: its disk floor, and no type (the snapshot has one).
        let t = template();
        let v = serde_json::to_value(new_instance(&NewMachine { template: Some(&t), size: "small", ..m }).unwrap())
            .unwrap();
        assert_eq!(v["template"], "a3dock-base-2");
        assert_eq!(v["resources"], serde_json::json!({"cpu":2,"memory":4,"disk":12}));
        assert!(v.get("type").is_none());
        let v = serde_json::to_value(new_instance(&NewMachine { template: Some(&t), ..m }).unwrap()).unwrap();
        assert_eq!(v["resources"], serde_json::json!({"cpu":4,"memory":8,"disk":20}), "a large machine's disk is bigger");
        assert!(new_instance(&NewMachine { size: "default", ..m }).is_err());
    }
}
