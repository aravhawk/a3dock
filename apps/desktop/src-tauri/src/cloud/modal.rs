//! The bundled Modal SDK speaks its supported gRPC protocol. Run it only for Modal
//! accounts. No login shell, API keys in arguments, ambient profile or command logging.
use super::checkpoint::{Session, Sessions};
use super::http::{self, field, segment};
use super::*;
use crate::{branding::APP_TAG, keychain::KeyStore};
use std::{path::PathBuf, process::Stdio, sync::OnceLock};
use tokio::{io::AsyncWriteExt, process::Command};

pub(super) static RESOURCES: OnceLock<PathBuf> = OnceLock::new();

#[cfg(test)]
type Fixture = Box<dyn Fn(&str, &str, Value) -> Result<Value> + Send + Sync>;

pub struct Client {
    token_id: String,
    secret: String,
    sessions: Sessions,
    previous: HashMap<String, String>,
    #[cfg(test)]
    pub(super) fixture: Option<Fixture>,
}

impl Client {
    pub fn new(_: &Profile, key: &str, keys: &KeyStore) -> Result<Self> {
        let (id, secret) = key.split_once(':').context("Enter the Modal token ID and token secret.")?;
        ensure!(
            !id.is_empty() && !secret.is_empty() && !key.contains(char::is_whitespace),
            "Enter both Modal token fields."
        );
        let previous =
            crate::store::Store::new(&keys.dir).load()?.machines.into_iter().map(|m| (m.id, m.size)).collect();
        Ok(Self {
            token_id: id.to_owned(),
            secret: secret.to_owned(),
            sessions: Sessions::load(&keys.dir)?,
            previous,
            #[cfg(test)]
            fixture: None,
        })
    }

    async fn call(&self, op: &str, id: &str, args: Value) -> Result<Value> {
        if !id.is_empty() {
            segment(id)?;
        }
        #[cfg(test)]
        if let Some(fixture) = &self.fixture {
            return fixture(op, id, args);
        }
        let binary = format!("modal-client{}", std::env::consts::EXE_SUFFIX);
        let mut command = if cfg!(debug_assertions) {
            let mut cmd = Command::new("bun");
            cmd.arg(concat!(env!("CARGO_MANIFEST_DIR"), "/../helpers/modal.ts"));
            cmd
        } else {
            Command::new(
                RESOURCES.get().context("Modal helper directory is unavailable.")?.join("helpers").join(binary),
            )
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

    fn ingress_port(&self) -> u16 {
        GATEWAY
    }

    fn closes_public_url(&self) -> bool {
        false
    }

    /// The sandbox's tunnel is public already; the gateway is what guards it. A restored
    /// sandbox gets another address, and only the port it was created with has one.
    async fn public_url(&self, id: &str, port: u16) -> Result<Option<String>> {
        if port != GATEWAY {
            return Ok(None);
        }
        Ok(Some(self.route(id).await?.url))
    }

    async fn instances(&self) -> Result<Vec<Instance>> {
        let mut found = self.inventory().await?;
        let mut logical = Vec::new();
        for (id, session) in self.sessions.list() {
            let mut matches = found.iter().enumerate().filter_map(|(i, vm)| {
                let matched = match &session.current {
                    Some(current) => current == &vm.id,
                    None => session.restoring && session.owns(vm),
                };
                matched.then_some(i)
            });
            let at = matches.next();
            ensure!(matches.next().is_none(), "Multiple sessions have this tag. Check the Modal dashboard.");
            if let Some(at) = at {
                if let Some(vm) = self.sessions.observe(&id, &session, found.swap_remove(at))? {
                    logical.push(vm);
                }
            } else if session.current.is_none()
                && session.image.is_some()
                && let Some(vm) = session.describe(&id, None)?
            {
                // A list omission never declares a physical machine gone.
                logical.push(vm);
            }
        }
        logical.extend(found);
        Ok(logical)
    }

    async fn instance(&self, id: &str) -> Result<Option<Instance>> {
        let Some(session) = self.sessions.get(id) else {
            return self.observed(id).await;
        };
        let observed = match &session.current {
            Some(physical) => self.observed(physical).await?,
            None if session.restoring => self.recover(&session).await?,
            None => None,
        };
        match observed {
            Some(vm) => self.sessions.observe(id, &session, vm),
            None => session.describe(id, None),
        }
    }

    async fn create(&self, m: &Launch<'_>) -> Result<Instance> {
        let mut session = Session::new(m, "");
        let vm = self.allocate(&session, m.template("node:24-bookworm")).await?;
        session.current = Some(vm.id.clone());
        // An allocation interrupted here remains discoverable by the durable
        // launch tag and the ordinary reaper.
        self.sessions.save(&vm.id, Some(&session))?;
        Ok(vm)
    }

    fn retry_sleep(&self) -> bool {
        false
    }

    async fn sleep(&self, id: &str) -> Result<()> {
        let _guard = self.sessions.lock(id).await;
        self.checkpoint(id).await
    }

    async fn start(&self, id: &str) -> Result<Ack> {
        let _guard = self.sessions.lock(id).await;
        self.restore(id).await
    }

    async fn snapshot(&self, id: &str, _: &str) -> Result<String> {
        let saved = self.call("snapshot", &self.sessions.physical(id)?, Value::Null).await?;
        let image = segment(field(&saved, "id")?)?;
        ensure!(image.starts_with("im-"), "Modal did not confirm the filesystem image.");
        Ok(format!("image:{image}"))
    }

    async fn resize(&self, id: &str, to: &Resize) -> Result<Resized> {
        let _guard = self.sessions.lock(id).await;
        ensure!(to.disk.is_none(), "Modal manages filesystem capacity.");
        self.checkpoint(id).await?;
        let mut session = self.sessions.get(id).context("Missing Modal checkpoint.")?;
        session.cpu = to.cpu.unwrap_or(session.cpu);
        session.memory = to.memory.unwrap_or(session.memory);
        self.sessions.save(id, Some(&session))?;
        Ok(Resized { ack: self.restore(id).await?, still_updating: true })
    }

    async fn delete_instance(&self, id: &str) -> Result<()> {
        let _guard = self.sessions.lock(id).await;
        if let Some(mut session) = self.sessions.get(id) {
            let current = match &session.current {
                Some(physical) => self.observed(physical).await?,
                None if session.restoring => self.recover(&session).await?,
                None => None,
            };
            if let Some(vm) = current {
                ensure!(session.owns(&vm), "The session does not belong to this machine.");
                self.call("delete", &vm.id, Value::Null).await?;
                ensure!(self.observed(&vm.id).await?.is_none(), "Modal has not confirmed deletion.");
            }
            session.current = None;
            session.restoring = false;
            session.retired.extend(session.image.take());
            if !session.retired.is_empty() {
                self.sessions.save(id, Some(&session))?;
                self.collect_checkpoints(id, &mut session).await?;
            }
            self.sessions.save(id, None)
        } else {
            self.call("delete", id, Value::Null).await.map(drop)
        }
    }

    async fn exec(&self, id: &str, command: &str) -> Result<ExecResult> {
        http::result(&self.call("exec", &self.sessions.physical(id)?, json!({"command":command})).await?)
    }

    async fn route(&self, id: &str) -> Result<Edge> {
        let v = self.call("route", &self.sessions.physical(id)?, Value::Null).await?;
        Ok(Edge::new(&http::trusted_url(field(&v, "url")?, &["modal.host"])?))
    }
}

impl Client {
    async fn inventory(&self) -> Result<Vec<Instance>> {
        self.call("list", "", Value::Null).await?.as_array().context("Invalid Modal list.")?.iter().map(parse).collect()
    }

    async fn observed(&self, id: &str) -> Result<Option<Instance>> {
        let v = self.call("get", id, Value::Null).await?;
        if v.is_null() {
            return Ok(None);
        }
        let vm = parse(&v)?;
        ensure!(vm.id == id, "Modal returned a different session.");
        Ok((v["state"] != "terminated").then_some(vm))
    }

    async fn allocate(&self, session: &Session, image: &str) -> Result<Instance> {
        let args = json!({"name":session.tag, "tags":session.labels(), "image":image,
            "cpu":session.cpu, "memoryMiB":session.memory * 1024, "gpu":session.gpu});
        let vm = parse(&self.call("create", "", args).await?)?;
        segment(&vm.id)?;
        ensure!(vm.id.starts_with("sb-") && session.owns(&vm), "Modal did not confirm ownership of the new session.");
        Ok(vm)
    }

    async fn recover(&self, session: &Session) -> Result<Option<Instance>> {
        let mut matches = self.inventory().await?.into_iter().filter(|vm| session.owns(vm));
        let first = matches.next();
        ensure!(matches.next().is_none(), "Multiple sessions have this tag. Check the Modal dashboard.");
        Ok(first)
    }

    async fn checkpoint(&self, id: &str) -> Result<()> {
        // Older live machines had no session map. Adopt only a stored ID with
        // matching ownership, preserving its configured work profile.
        if self.sessions.get(id).is_none() {
            let size = self.previous.get(id).context("This session has no saved launch settings. Keep it running.")?;
            let shape = crate::machine::provision::size(size)?;
            let vm = self.observed(id).await?.context("The previous Modal sandbox has ended.")?;
            ensure!(vm.belongs_to(APP_TAG), "The previous sandbox belongs to another app.");
            let session = Session {
                tag: vm.meta("machine").context("Missing machine label.")?.to_owned(),
                app: APP_TAG.into(),
                cpu: shape.cpu,
                memory: shape.memory_gb,
                gpu: vm.meta("gpu").unwrap_or_default().into(),
                current: Some(id.into()),
                image: None,
                retired: vec![],
                slept_at: None,
                restoring: false,
            };
            self.sessions.save(id, Some(&session))?;
        }
        if self.sessions.get(id).is_some_and(|s| s.restoring) {
            self.instance(id).await?;
        }
        let mut session = self.sessions.get(id).context("Missing sandbox session.")?;
        ensure!(!session.restoring, "A restore is still in progress.");
        let Some(current) = session.current.clone() else {
            ensure!(session.image.is_some(), "No saved filesystem.");
            return Ok(());
        };
        if let Some(vm) = self.observed(&current).await? {
            ensure!(
                vm.status == Status::Running && session.owns(&vm),
                "This Modal session is not ready to checkpoint."
            );
            // Never terminate unless the SDK returned a durable, non-expiring
            // filesystem image AND we have committed its reference locally.
            let saved = self.snapshot(id, "").await?;
            session.retired.extend(session.image.replace(saved.clone()));
            session.retired.retain(|old| old != &saved);
            session.slept_at = Some(chrono::Utc::now().timestamp());
            self.sessions.save(id, Some(&session))?;
            self.call("delete", &current, Value::Null).await?;
            ensure!(self.observed(&current).await?.is_none(), "Modal has not confirmed the session stopped.");
        } else {
            ensure!(session.image.is_some(), "This sandbox ended without a saved image.");
        }
        session.current = None;
        self.sessions.save(id, Some(&session))?;
        if let Err(e) = self.collect_checkpoints(id, &mut session).await {
            tracing::warn!("Retrying old Modal snapshot cleanup on the next stop or delete: {e:#}");
        }
        Ok(())
    }

    async fn collect_checkpoints(&self, id: &str, session: &mut Session) -> Result<()> {
        ensure!(session.current.is_none() && !session.restoring, "A sandbox is still using this image.");
        while let Some(saved) = session.retired.last() {
            ensure!(session.image.as_ref() != Some(saved), "Cannot remove the active checkpoint.");
            let image = saved
                .strip_prefix("image:")
                .filter(|s| s.starts_with("im-") && s.len() > 3)
                .context("Invalid Modal checkpoint reference.")?;
            self.call("deleteImage", image, Value::Null).await?;
            session.retired.pop();
            self.sessions.save(id, Some(session))?;
        }
        Ok(())
    }

    async fn restore(&self, id: &str) -> Result<Ack> {
        let mut session = self.sessions.get(id).context("This machine has no saved launch settings.")?;
        if let Some(current) = &session.current
            && let Some(vm) = self.observed(current).await?
        {
            self.sessions.observe(id, &session, vm.clone())?;
            return Ok(ack(id, vm.status));
        }
        let image = session.image.clone().context("No saved filesystem. Check the Modal dashboard.")?;
        let recovered = if session.restoring { self.recover(&session).await? } else { None };
        session.restoring = true;
        session.current = None;
        self.sessions.save(id, Some(&session))?;
        let vm = match recovered {
            Some(vm) => vm,
            None => self.allocate(&session, &image).await?,
        };
        // Keep the last known good image until readiness is confirmed. A
        // failed boot or lost create reply can then be retried after restart.
        self.sessions.observe(id, &session, vm.clone())?;
        Ok(ack(id, vm.status))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{collections::VecDeque, sync::Mutex};

    struct Dir(PathBuf);
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn client(root: &Dir, replies: Vec<(&'static str, &'static str, Value)>) -> Client {
        let mut c = Client::new(&Profile::legacy(), "ak-example:as-example", &KeyStore::new(&root.0)).unwrap();
        let replies = Mutex::new(VecDeque::from(replies));
        c.fixture = Some(Box::new(move |action, id, args| {
            let (expected, physical, response) = replies.lock().unwrap().pop_front().expect("unexpected SDK call");
            assert_eq!(action, expected);
            assert_eq!(id, physical);
            if action == "create" {
                assert_eq!(args["image"], "image:im-checkpoint");
                assert_eq!(args["tags"], json!({"app":"a3dock","machine":"owned"}));
                assert_eq!(args["gpu"], "T4");
                assert_eq!(args["memoryMiB"], 4096);
            }
            if response == "lost" {
                bail!("interrupted");
            }
            Ok(response)
        }));
        c
    }

    fn live(root: &Dir) {
        Sessions::load(&root.0)
            .unwrap()
            .save(
                "sb-old",
                Some(&Session {
                    tag: "owned".into(),
                    app: "a3dock".into(),
                    cpu: 2,
                    memory: 4,
                    gpu: "T4".into(),
                    current: Some("sb-old".into()),
                    image: None,
                    retired: vec![],
                    slept_at: None,
                    restoring: false,
                }),
            )
            .unwrap();
    }

    fn row(id: &str, state: &str) -> Value {
        json!({"id":id,"state":state,"tags":{"app":"a3dock","machine":"owned"}})
    }

    #[tokio::test]
    async fn a_missing_checkpoint_never_terminates_the_only_copy() {
        let root = Dir(crate::machine::tests::temp_dir("no-checkpoint"));
        live(&root);
        for answer in [json!("lost"), json!({"id":"not-an-image"})] {
            let c = client(&root, vec![("get", "sb-old", row("sb-old", "ready")), ("snapshot", "sb-old", answer)]);
            assert!(c.sleep("sb-old").await.is_err());
            let saved = c.sessions.get("sb-old").unwrap();
            assert_eq!(saved.current.as_deref(), Some("sb-old"));
            assert!(saved.image.is_none());
        }
    }

    #[tokio::test]
    async fn deleting_a_sleeping_session_retries_without_touching_user_templates() {
        let root = Dir(crate::machine::tests::temp_dir("collect-modal"));
        live(&root);
        let c = client(
            &root,
            vec![
                ("snapshot", "sb-old", json!({"id":"im-template"})),
                ("get", "sb-old", row("sb-old", "ready")),
                ("snapshot", "sb-old", json!({"id":"im-checkpoint"})),
                ("delete", "sb-old", Value::Null),
                ("get", "sb-old", Value::Null),
                ("deleteImage", "im-checkpoint", json!("lost")),
            ],
        );
        assert_eq!(c.snapshot("sb-old", "user").await.unwrap(), "image:im-template");
        c.sleep("sb-old").await.unwrap();
        assert!(c.delete_instance("sb-old").await.is_err());
        drop(c);
        let c = client(
            &root,
            vec![("list", "", json!([row("sb-unrelated", "ready")])), ("deleteImage", "im-checkpoint", Value::Null)],
        );
        // An unconfirmed image deletion cannot block polling of other sessions.
        let visible = c.instances().await.unwrap();
        assert_eq!(visible.len(), 1);
        assert_eq!(visible[0].id, "sb-unrelated");
        assert!(c.instance("sb-old").await.is_err());
        assert!(c.start("sb-old").await.is_err());
        c.delete_instance("sb-old").await.unwrap();
        assert!(Sessions::load(&root.0).unwrap().list().is_empty());
    }

    #[tokio::test]
    async fn interrupted_restore_recovers_one_logical_machine_and_reuses_the_pairing() {
        let root = Dir(crate::machine::tests::temp_dir("recover-modal"));
        live(&root);
        let c = client(
            &root,
            vec![
                ("get", "sb-old", row("sb-old", "ready")),
                ("snapshot", "sb-old", json!({"id":"im-checkpoint"})),
                ("delete", "sb-old", Value::Null),
                ("get", "sb-old", row("sb-old", "terminated")),
                ("create", "", json!("lost")),
            ],
        );
        c.sleep("sb-old").await.unwrap();
        assert_eq!(c.instance("sb-old").await.unwrap().unwrap().status, Status::Stopped);
        assert!(c.start("sb-old").await.is_err());
        drop(c);
        let c = client(
            &root,
            vec![
                ("list", "", json!([row("sb-new", "starting")])),
                ("get", "sb-new", row("sb-new", "ready")),
                ("exec", "sb-new", json!({"exitCode":0,"stdout":"ok","stderr":""})),
                ("get", "sb-new", row("sb-new", "ready")),
                ("delete", "sb-new", Value::Null),
                ("get", "sb-new", Value::Null),
                ("deleteImage", "im-checkpoint", Value::Null),
            ],
        );
        let rows = c.instances().await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, "sb-old");
        assert_eq!(rows[0].status, Status::Starting);
        assert_eq!(c.sessions.get("sb-old").unwrap().image.as_deref(), Some("image:im-checkpoint"));
        assert_eq!(c.instance("sb-old").await.unwrap().unwrap().status, Status::Running);
        assert!(c.sessions.get("sb-old").unwrap().image.is_none());
        assert_eq!(c.sessions.get("sb-old").unwrap().retired, ["image:im-checkpoint"]);
        assert_eq!(c.exec("sb-old", "true").await.unwrap().stdout, "ok");
        c.delete_instance("sb-old").await.unwrap();
        assert!(Sessions::load(&root.0).unwrap().list().is_empty());
    }
}
