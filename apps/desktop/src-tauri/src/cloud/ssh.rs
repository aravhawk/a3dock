//! Account-owned containers on an existing SSH host. Only a sandbox can be
//! destroyed. Existing, pre-container attachments keep their detach semantics.
use super::*;
use crate::keychain::KeyStore;
use std::process::Stdio;
use tokio::{
    io::AsyncWriteExt,
    net::TcpStream,
    process::{Child, Command},
    time::{sleep, timeout},
};

pub struct Client {
    host: String,
    legacy: bool,
    owner: String,
    tunnels: tokio::sync::Mutex<HashMap<String, Child>>,
}

impl Client {
    pub fn new(profile: &Profile, _: &str, keys: &KeyStore) -> Result<Self> {
        profile.validate()?;
        Ok(Self {
            host: profile.workspace.clone(),
            legacy: crate::store::Store::new(&keys.dir).load()?.machines.iter().any(|m| m.id == profile.workspace),
            owner: crate::app::key_id(&format!("ssh-container/{}", profile.id())),
            tunnels: Default::default(),
        })
    }

    fn command(&self) -> Command {
        let mut cmd = Command::new("ssh");
        cmd.kill_on_drop(true).args([
            "-T",
            "-o",
            "BatchMode=yes",
            "-o",
            "StrictHostKeyChecking=yes",
            "-o",
            "ConnectTimeout=10",
            "-o",
            "ServerAliveInterval=15",
            "-o",
            "ServerAliveCountMax=2",
            "-o",
            "ForwardAgent=no",
            "-o",
            "ForwardX11=no",
            "-o",
            "ControlMaster=no",
            "-o",
            "ControlPath=none",
        ]);
        cmd
    }

    fn driver(&self, op: &str, args: &[&str]) -> String {
        let quoted = args.iter().map(|arg| shell_quote(arg)).collect::<Vec<_>>().join(" ");
        format!("bash -c {} -- {} {op} {quoted}", shell_quote(include_str!("containers.sh")), self.owner)
    }

    async fn control(&self, op: &str, args: &[&str]) -> Result<String> {
        let output = self.run(&self.driver(op, args)).await?;
        ensure!(
            output.success(),
            "SSH sandbox {op} failed. Check Docker or Podman, ownership and available resources on the host."
        );
        Ok(output.stdout.trim().into())
    }

    fn managed(&self, id: &str) -> Result<()> {
        ensure!(id != self.host && valid_name(id), "This SSH profile does not own that sandbox.");
        Ok(())
    }

    async fn host_instance(&self) -> Result<Instance> {
        let result = self.run("test -e /root/.a3dock/suspended").await?;
        let state = if result.success() { Status::Stopped } else { Status::Running };
        machine(&self.host, state, &Value::Null)
    }

    async fn run(&self, command: &str) -> Result<ExecResult> {
        let mut child = self
            .command()
            .args(["--", &self.host, "if [ \"$(id -u)\" = 0 ]; then exec bash -s; else exec sudo -nH bash -s; fi"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .context("Start OpenSSH.")?;
        let mut stdin = child.stdin.take().context("Open SSH input.")?;
        let input = format!("export HOME=/root\ncd /root || exit 1\n{command}\n");
        let output = timeout(Duration::from_secs(620), async move {
            stdin.write_all(input.as_bytes()).await?;
            drop(stdin);
            child.wait_with_output().await
        })
        .await
        .context("SSH timed out.")??;
        ensure!(output.status.code() != Some(255), "SSH failed. Check the host alias, trusted host key and SSH agent.");
        Ok(ExecResult {
            exit_code: output.status.code(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
            truncated: false,
        })
    }
}

fn valid_name(name: &str) -> bool {
    let Some(tag) = name.strip_prefix("a3dock-") else { return false };
    let nonce = tag.strip_prefix("base-").unwrap_or(tag);
    nonce.len() == 16 && nonce.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
}

fn inventory(output: &str) -> Result<Vec<Instance>> {
    output
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            let parts: Vec<_> = line.split_whitespace().collect();
            let [name, state, nanos, bytes] = parts.as_slice() else { bail!("Invalid container listing.") };
            let name = name.trim_start_matches('/');
            ensure!(valid_name(name), "Unexpected container name.");
            let status = match *state {
                "running" => Status::Running,
                "exited" | "stopped" => Status::Stopped,
                "created" | "restarting" => Status::Starting,
                "removing" => Status::Deleting,
                "dead" => Status::Failed,
                other => Status::Other(other.into()),
            };
            let mut vm = machine(name, status, &json!({"app":crate::branding::APP_TAG,"machine":name}))?;
            vm.resources.cpu = (nanos.parse::<u64>()? / 1_000_000_000) as u32;
            vm.resources.memory = (bytes.parse::<u64>()? >> 30) as u32;
            Ok(vm)
        })
        .collect()
}

#[async_trait]
impl CloudProvider for Client {
    fn id(&self) -> ProviderId {
        ProviderId::Ssh
    }

    async fn validate(&self) -> Result<()> {
        let result = self.run("test \"$(uname -s)\" = Linux && test \"$(id -u)\" = 0 && command -v bash").await?;
        ensure!(result.success(), "Use a Linux host with Bash and root or passwordless sudo.");
        if self.legacy {
            return Ok(());
        }
        self.control("check", &[]).await.map(drop)
    }

    async fn instances(&self) -> Result<Vec<Instance>> {
        let mut machines = match self.control("list", &[]).await {
            Ok(rows) => inventory(&rows)?,
            // A previously attached host needs no engine. Omitted container
            // rows must still pass a separate successful lookup before removal.
            Err(_) if self.legacy => Vec::new(),
            Err(e) => return Err(e),
        };
        if self.legacy {
            machines.push(self.host_instance().await?);
        }
        Ok(machines)
    }

    async fn instance(&self, id: &str) -> Result<Option<Instance>> {
        if self.legacy && id == self.host {
            return self.host_instance().await.map(Some);
        }
        self.managed(id)?;
        Ok(inventory(&self.control("list", &[]).await?)?.into_iter().find(|vm| vm.id == id))
    }

    async fn create(&self, m: &Launch<'_>) -> Result<Instance> {
        self.managed(m.tag)?;
        let shape = m.resources;
        self.control(
            "create",
            &[m.tag, &shape.cpu.to_string(), &shape.memory.to_string(), m.template("node:24-bookworm")],
        )
        .await?;
        machine(m.tag, Status::Starting, &m.labels())
    }

    async fn delete_instance(&self, id: &str) -> Result<()> {
        self.tunnels.lock().await.remove(id);
        if id == self.host {
            return Ok(());
        }
        self.managed(id)?;
        self.control("delete", &[id]).await.map(drop)
    }

    fn detach_only(&self, id: &str) -> bool {
        id == self.host
    }

    async fn sleep(&self, id: &str) -> Result<()> {
        if self.legacy && self.detach_only(id) {
            let out = self.run("/root/.a3dock/boot.sh suspend").await?;
            ensure!(out.success(), "Could not suspend the attached T3 services.");
        } else {
            self.managed(id)?;
            self.control("sleep", &[id]).await?;
        }
        self.tunnels.lock().await.remove(id);
        Ok(())
    }

    async fn start(&self, id: &str) -> Result<Ack> {
        if self.legacy && self.detach_only(id) {
            let out = self.run("/root/.a3dock/boot.sh start").await?;
            ensure!(out.success(), "Could not restart the attached T3 services.");
        } else {
            self.managed(id)?;
            self.control("start", &[id]).await?;
        }
        Ok(ack(id, Status::Starting))
    }

    async fn resize(&self, id: &str, to: &Resize) -> Result<Resized> {
        if self.legacy && self.detach_only(id) {
            return super::resize_workload(self, id, to).await;
        }
        self.managed(id)?;
        let (cpu, memory) = (to.cpu.context("Missing CPU count.")?, to.memory.context("Missing memory size.")?);
        let values = self.control("resize", &[id, &cpu.to_string(), &memory.to_string()]).await?;
        ensure!(
            values == format!("{} {}", u64::from(cpu) * 1_000_000_000, u64::from(memory) << 30),
            "Unconfirmed container size."
        );
        Ok(Resized {
            ack: Ack { id: id.into(), status: Status::Running, resources: Some(Resources { cpu, memory, disk: 0 }) },
            still_updating: false,
        })
    }

    async fn snapshot(&self, id: &str, _: &str) -> Result<String> {
        self.managed(id)?;
        let image = self.control("snapshot", &[id]).await?;
        let digest = image.strip_prefix("sha256:").unwrap_or(&image);
        ensure!(
            digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit()),
            "The host did not confirm the image."
        );
        Ok(format!("sha256:{digest}"))
    }

    async fn exec(&self, id: &str, command: &str) -> Result<ExecResult> {
        if self.legacy && id == self.host {
            return self.run(command).await;
        }
        self.managed(id)?;
        let input = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, command);
        self.run(&format!("printf %s {input} | base64 -d | {}", self.driver("exec", &[id]))).await
    }

    async fn route(&self, id: &str) -> Result<Edge> {
        let port = if self.legacy && id == self.host {
            GATEWAY
        } else {
            self.managed(id)?;
            let addr: std::net::SocketAddr = self.control("port", &[id]).await?.parse()?;
            ensure!(addr.ip().is_loopback() && addr.port() > 0, "Expected a private SSH host binding.");
            addr.port()
        };
        let local = std::net::TcpListener::bind(("127.0.0.1", 0))?.local_addr()?;
        let forward = format!("{local}:127.0.0.1:{port}");
        let mut child = self
            .command()
            .args(["-N", "-o", "ExitOnForwardFailure=yes", "-L", &forward, "--", &self.host])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        for _ in 0..100 {
            ensure!(child.try_wait()?.is_none(), "SSH forwarding stopped. Check that the host permits TCP forwarding.");
            if TcpStream::connect(local).await.is_ok() {
                self.tunnels.lock().await.insert(id.into(), child);
                return Ok(Edge::new(&format!("http://{local}")));
            }
            sleep(Duration::from_millis(100)).await;
        }
        bail!("SSH forwarding did not start.")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inventory_maps_only_names_owned_by_the_container_driver() {
        let rows = inventory("/a3dock-1234567890abcdef running 2000000000 4294967296\na3dock-base-1234567890abcdef exited 4000000000 8589934592\n").unwrap();
        assert_eq!(rows[0].status, Status::Running);
        assert_eq!(rows[0].resources, Resources { cpu: 2, memory: 4, disk: 0 });
        assert_eq!(rows[1].status, Status::Stopped);
        assert_eq!(rows[1].resources.memory, 8);
        for vm in rows {
            assert!(vm.belongs_to(crate::branding::APP_TAG));
            assert_eq!(vm.meta("machine"), Some(vm.id.as_str()));
        }
        for name in ["host", "-a", "a3dock-bad", "a3dock-1234567890ABCDEF", "a3dock-../../other/path", ""] {
            assert!(!valid_name(name));
            assert!(inventory(&format!("{name} running 0 0")).is_err());
        }
        assert!(inventory("a3dock-1234567890abcdef running invalid 0").is_err());
    }
}
