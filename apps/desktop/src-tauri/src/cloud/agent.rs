//! Agent37 keeps its idempotent commands, edge, workspace clock and wallet semantics.
use super::*;
use agent37::{Client, KeyCheck};

impl From<Client> for Provider {
    fn from(client: Client) -> Self {
        Self::new(client)
    }
}

pub fn edge(client: &Client, id: &str, port: u16) -> Result<Edge> {
    let mut edge = Edge::new(&client.edge_url(id, port)).header(agent37::KEY_HEADER, client.key())?;
    edge.portable = false;
    Ok(edge)
}

#[async_trait]
impl CloudProvider for Client {
    fn id(&self) -> ProviderId {
        ProviderId::Agent37
    }
    fn agent37(&self) -> Option<&Client> {
        Some(self)
    }
    fn clock_offset(&self) -> chrono::TimeDelta {
        Client::clock_offset(self)
    }
    async fn validate(&self) -> Result<()> {
        match self.check_key().await {
            KeyCheck::Valid(_) => Ok(()),
            KeyCheck::Rejected(reason) | KeyCheck::Unreachable(reason) => bail!("{reason}"),
        }
    }
    async fn instances(&self) -> Result<Vec<Instance>> {
        Client::instances(self).await
    }
    async fn instance(&self, id: &str) -> Result<Option<Instance>> {
        Client::instance(self, id).await
    }
    async fn create(&self, request: &Launch<'_>) -> Result<Instance> {
        self.create_instance(request.vm, request.tag).await
    }
    async fn delete_instance(&self, id: &str) -> Result<()> {
        Client::delete_instance(self, id).await
    }
    async fn exec(&self, id: &str, command: &str) -> Result<ExecResult> {
        Client::exec(self, id, command).await
    }
    async fn route(&self, id: &str) -> Result<Edge> {
        edge(self, id, crate::machine::provision::T3_PORT)
    }
    async fn start(&self, id: &str) -> Result<Ack> {
        Client::start(self, id).await
    }
    async fn sleep(&self, id: &str) -> Result<()> {
        Client::sleep(self, id).await.map(drop)
    }
    async fn resize(&self, id: &str, to: &Resize) -> Result<Resized> {
        Client::resize(self, id, to).await
    }
    async fn usage(&self, from: NaiveDate, to: NaiveDate, _: &[String]) -> Result<Usage> {
        Ok(Client::usage(self, from, to).await?.instances.into_iter().collect())
    }
}
