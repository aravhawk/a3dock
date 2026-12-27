//! The bundled Modal SDK speaks its supported gRPC protocol. Run it only for Modal
//! accounts. No login shell, API keys in arguments, ambient profile or command logging.
use super::http::{self, field, segment};
use super::*;
use crate::{branding::APP_TAG, keychain::KeyStore};
use std::{path::PathBuf, process::Stdio, sync::OnceLock};
use tokio::{io::AsyncWriteExt, process::Command};

pub(super) static RESOURCES: OnceLock<PathBuf> = OnceLock::new();

pub struct Client {
    token_id: String,
    secret: String,
}

impl Client {
    pub fn new(_: &Profile, key: &str, _: &KeyStore) -> Result<Self> {
        let (id, secret) = key.split_once(':').context("Enter the Modal token ID and token secret.")?;
        ensure!(
            !id.is_empty() && !secret.is_empty() && !key.contains(char::is_whitespace),
            "Enter both Modal token fields."
        );
        Ok(Self { token_id: id.to_owned(), secret: secret.to_owned() })
    }

    async fn call(&self, op: &str, id: &str, args: Value) -> Result<Value> {
        if !id.is_empty() {
            segment(id)?;
        }
        let binary = format!("modal-client{}", std::env::consts::EXE_SUFFIX);
        let mut command = if cfg!(debug_assertions) {
            let mut cmd = Command::new("bun");
            cmd.arg(concat!(env!("CARGO_MANIFEST_DIR"), "/../helpers/modal.ts"));
            cmd
        } else {
            Command::new(RESOURCES.get().context("Modal helper directory is unavailable.")?.join("helpers").join(binary))
        };
        let mut child = command
            .kill_on_drop(true)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .env_remove("MODAL_SERVER_URL")
            .env_remove("MODAL_PROFILE")
            .env_remove("MODAL_TOKEN_ID")
            .env_remove("MODAL_TOKEN_SECRET")
            .spawn()
            .context("Could not start the bundled Modal client.")?;
        let wire = serde_json::to_vec(&json!({"tokenId":self.token_id,"tokenSecret":self.secret,
            "app":APP_TAG,"port":GATEWAY,"action":op,"id":id,"args":args}))?;
        let secs = match op {
            "exec" => 620,
            "create" | "snapshot" => 360,
            _ => 75,
        };
        let output = tokio::time::timeout(Duration::from_secs(secs), async move {
            let mut input = child.stdin.take().context("Missing Modal client input.")?;
            input.write_all(&wire).await?;
            drop(input);
            Ok::<_, anyhow::Error>(child.wait_with_output().await?)
        })
        .await
        .context("Modal request timed out.")??;
        ensure!(output.status.success(), "Modal {op} failed. Check the token ID, secret, image and workspace quota.");
        serde_json::from_slice(&output.stdout).context("Invalid Modal client response.")
    }
}

pub(super) fn parse(v: &Value) -> Result<Instance> {
    let status = match field(v, "state")? {
        "created" | "scheduled" | "starting" => Status::Starting,
        "ready" => Status::Running,
        "terminating" => Status::Deleting,
        "terminated" if v["failed"] == true => Status::Failed,
        "terminated" => Status::Deleted,
        other => Status::Other(other.into()),
    };
    machine(field(v, "id")?, status, &v["tags"])
}

#[async_trait]
impl CloudProvider for Client {
    fn id(&self) -> ProviderId {
        ProviderId::Modal
    }

    async fn instances(&self) -> Result<Vec<Instance>> {
        self.call("list", "", Value::Null).await?.as_array().context("Invalid Modal list.")?.iter().map(parse).collect()
    }

    async fn instance(&self, id: &str) -> Result<Option<Instance>> {
        let v = self.call("get", id, Value::Null).await?;
        if v.is_null() || v["state"] == "terminated" {
            return Ok(None);
        }
        Ok(Some(parse(&v)?))
    }

    async fn create(&self, m: &Launch<'_>) -> Result<Instance> {
        let args = json!({"name":m.tag,"tags":m.labels(),"image":m.template("node:24-bookworm"),
            "cpu":m.vm.resources.cpu,"memoryMiB":m.vm.resources.memory*1024,"gpu":m.options.gpu});
        parse(&self.call("create", "", args).await?)
    }

    async fn snapshot(&self, id: &str, _: &str) -> Result<String> {
        let saved = self.call("snapshot", id, Value::Null).await?;
        Ok(format!("image:{}", segment(field(&saved, "id")?)?))
    }

    async fn delete_instance(&self, id: &str) -> Result<()> {
        self.call("delete", id, Value::Null).await.map(drop)
    }

    async fn exec(&self, id: &str, command: &str) -> Result<ExecResult> {
        http::result(&self.call("exec", id, json!({"command":command})).await?)
    }

    async fn route(&self, id: &str) -> Result<Edge> {
        let v = self.call("route", id, Value::Null).await?;
        Ok(Edge::new(&http::trusted_url(field(&v, "url")?, &["modal.host"])?))
    }
}
