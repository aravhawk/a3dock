//! Bring an existing dedicated Linux host. The SSH config owns the identity, port, proxy,
//! host key and username. There is deliberately no cloud API or server deletion permission.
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
    tunnel: tokio::sync::Mutex<Option<Child>>,
}

impl Client {
    pub fn new(profile: &Profile, _: &str, _: &KeyStore) -> Result<Self> {
        profile.validate()?;
        Ok(Self { host: profile.workspace.clone(), tunnel: Default::default() })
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

    fn check_host(&self, id: &str) -> Result<()> {
        ensure!(self.host == id, "This SSH profile belongs to another host.");
        Ok(())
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

#[async_trait]
impl CloudProvider for Client {
    fn id(&self) -> ProviderId {
        ProviderId::Ssh
    }

    async fn validate(&self) -> Result<()> {
        let result = self.run("test \"$(uname -s)\" = Linux && test \"$(id -u)\" = 0 && command -v bash").await?;
        ensure!(result.success(), "Use a dedicated Linux host with Bash and root or passwordless sudo.");
        Ok(())
    }

    async fn instances(&self) -> Result<Vec<Instance>> {
        // An SSH host has no inventory API. Only probe a host already attached in local state.
        Ok(Vec::new())
    }

    async fn instance(&self, id: &str) -> Result<Option<Instance>> {
        self.check_host(id)?;
        self.validate().await?;
        Ok(Some(machine(id, Status::Running, &Value::Null)?))
    }

    async fn create(&self, _: &Launch<'_>) -> Result<Instance> {
        self.validate().await?;
        let preflight = self.run("test ! -e /root/.a3dock && test ! -e /root/.t3").await?;
        ensure!(preflight.success(), "This host already has a T3 installation. Choose an unused dedicated host.");
        machine(&self.host, Status::Running, &Value::Null)
    }

    async fn delete_instance(&self, id: &str) -> Result<()> {
        self.check_host(id)?;
        // Closing this owned tunnel is the only destructive action. Leave the machine intact.
        self.tunnel.lock().await.take();
        Ok(())
    }

    async fn exec(&self, id: &str, command: &str) -> Result<ExecResult> {
        self.check_host(id)?;
        self.run(command).await
    }

    async fn route(&self, id: &str) -> Result<Edge> {
        self.check_host(id)?;
        let mut tunnel = self.tunnel.lock().await;
        let local = std::net::TcpListener::bind(("127.0.0.1", 0))?.local_addr()?;
        let forward = format!("{local}:127.0.0.1:{GATEWAY}");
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
                *tunnel = Some(child);
                return Ok(Edge::new(&format!("http://{local}")));
            }
            sleep(Duration::from_millis(100)).await;
        }
        bail!("SSH forwarding did not start.")
    }
}
