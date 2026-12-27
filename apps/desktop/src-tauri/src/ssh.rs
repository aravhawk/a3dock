//! SSH to Agent37 instances with the system `ssh`. There is no port to dial: `ssh` runs this app
//! as its ProxyCommand (`t337 tunnel %h`), which carries the byte stream over a WebSocket to
//! `wss://<id>-22022.agent37.app` with the workspace key, and the instance's sshd checks this
//! computer's own keypair, kept in the app data dir and registered with Agent37 once. A newly
//! registered key reaches running instances after about 2 minutes; new ones have it at boot.
//! Only `root` may log in. An open session keeps an auto-sleep instance awake.

use crate::agent37::{self, instance_host, instance_id_from_host, shell_quote, Agent37Error, Client, SshKey, KEY_HEADER};
use crate::keychain::{self, KeyStore};
use crate::process::command;
use anyhow::{anyhow, bail, Context, Result};
use base64::Engine;
use futures_util::{SinkExt, StreamExt};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::process::Command;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::{self, Message};

/// The instance port Agent37's edge hands to the instance's sshd.
pub const SSH_PORT: u16 = 22022;
/// Bytes of stdin per WebSocket frame.
const CHUNK: usize = 64 * 1024;
/// Connecting can wake a sleeping instance first.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(240);

/// The SHA256 fingerprint of an OpenSSH public key line, as `ssh-keygen -lf` and Agent37 print it.
pub fn fingerprint(public_key: &str) -> Option<String> {
    let blob = public_key.split_whitespace().nth(1)?;
    let blob = base64::engine::general_purpose::STANDARD.decode(blob).ok()?;
    let digest = Sha256::digest(&blob);
    Some(format!("SHA256:{}", base64::engine::general_purpose::STANDARD_NO_PAD.encode(digest)))
}

/// This computer's name, for its key's label on Agent37.
pub fn hostname() -> String {
    #[cfg(unix)]
    {
        let mut buf = [0u8; 256];
        // SAFETY: the buffer outlives the call, which writes at most its length.
        if unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) } == 0 {
            let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
            let name = String::from_utf8_lossy(&buf[..end]);
            let name = name.trim_end_matches(".local").trim();
            if !name.is_empty() {
                return name.to_owned();
            }
        }
    }
    std::env::var("COMPUTERNAME").unwrap_or_else(|_| "computer".to_owned())
}

/// SSH to the workspace's instances from this computer.
#[derive(Clone, Debug)]
pub struct Ssh {
    client: Client,
    account: Option<String>,
    /// `<app data dir>/ssh`: the keypair.
    dir: PathBuf,
    /// Where `open_terminal` writes its scripts.
    data_dir: PathBuf,
    /// The program `ssh` runs as ProxyCommand with `tunnel %h`: this app.
    tunnel_exe: PathBuf,
    /// The system's `ssh`.
    ssh_bin: PathBuf,
}

impl Ssh {
    /// Keeps its keypair under `app_data_dir`; tunnels through this executable.
    pub fn new(client: Client, app_data_dir: &Path) -> Result<Self> {
        let exe = std::env::current_exe().context("finding this app's executable")?;
        Ok(Self {
            client,
            account: None,
            dir: app_data_dir.join("ssh"),
            data_dir: app_data_dir.to_owned(),
            tunnel_exe: exe,
            ssh_bin: PathBuf::from("ssh"),
        })
    }

    /// Tunnels through `exe tunnel %h` instead, for a binary other than the app (tests, examples).
    pub(crate) fn with_account(mut self, account: &str) -> Self {
        self.account = (account != "default").then(|| account.to_owned());
        self
    }

    pub fn with_tunnel_exe(mut self, exe: PathBuf) -> Self {
        self.tunnel_exe = exe;
        self
    }

    pub fn key_path(&self) -> PathBuf {
        self.dir.join("id_ed25519")
    }

    /// The public key line, creating the keypair on first use.
    pub async fn public_key(&self) -> Result<String> {
        let key = self.key_path();
        let public = key.with_extension("pub");
        if !key.is_file() || !public.is_file() {
            self.generate_key(&key).await?;
        }
        Ok(std::fs::read_to_string(&public).context("reading this computer's SSH key")?.trim().to_owned())
    }

    async fn generate_key(&self, key: &Path) -> Result<()> {
        create_private_dir(&self.dir)?;
        let _ = std::fs::remove_file(key);
        let _ = std::fs::remove_file(key.with_extension("pub"));
        let out = command("ssh-keygen")
            .args(["-q", "-t", "ed25519", "-N", "", "-C", &format!("{} {}", crate::branding::NAME, hostname()), "-f"])
            .arg(key)
            .stdin(std::process::Stdio::null())
            .output()
            .await
            .context("running ssh-keygen")?;
        if !out.status.success() {
            bail!("ssh-keygen failed: {}", String::from_utf8_lossy(&out.stderr).trim());
        }
        Ok(())
    }

    /// Makes sure this computer's key is registered with the workspace, registering it (named
    /// after this computer) or finding its earlier registration. A new registration takes about
    /// 2 minutes to reach running instances: `wait_until_reachable` waits it out.
    pub async fn ensure_key(&self) -> Result<SshKey> {
        let public = self.public_key().await?;
        let fp = fingerprint(&public).ok_or_else(|| anyhow!("this computer's SSH key is unreadable"))?;
        if let Some(key) = self.client.ssh_key_by_fingerprint(&fp).await? {
            return Ok(key);
        }
        match self.client.add_ssh_key(&public, &format!("{} ({})", hostname(), crate::branding::NAME)).await {
            Ok(key) => Ok(key),
            Err(e) if agent37::is_code(&e, "ssh_key_exists") => self
                .client
                .ssh_key_by_fingerprint(&fp)
                .await?
                .ok_or_else(|| anyhow!("Agent37 says this computer's SSH key is registered, but doesn't list it")),
            Err(e) => Err(e.context("registering this computer's SSH key with Agent37")),
        }
    }

    /// `ProxyCommand` for ssh, run by the user's shell: `'<exe>' tunnel %h`. `%` is ssh's token
    /// character.
    fn proxy_command(&self) -> String {
        let exe = self.tunnel_exe.to_string_lossy().replace('%', "%%");
        let account = self.account.as_ref().map(|a| format!(" {}", shell_quote(a))).unwrap_or_default();
        format!("{} tunnel %h{account}", shell_quote(&exe))
    }

    /// The options every connection takes, then the host.
    fn args(&self, id: &str) -> Vec<String> {
        let mut args = Vec::new();
        for opt in [
            format!("ProxyCommand={}", self.proxy_command()),
            format!("IdentityFile={}", ssh_config_path(&self.key_path().to_string_lossy())),
            "IdentitiesOnly=yes".into(),
            "User=root".into(),
            // The host key changes on every boot and move; the tunnel is TLS with the key.
            "StrictHostKeyChecking=no".into(),
            "UserKnownHostsFile=/dev/null".into(),
            "ServerAliveInterval=30".into(),
            "LogLevel=ERROR".into(),
        ] {
            args.push("-o".into());
            args.push(opt);
        }
        args.push(instance_host(id));
        args
    }

    /// `ssh` to the instance, ready for a remote command as further arguments. Ignores the
    /// user's ssh config, prompts for nothing, and hands the tunnel this client's key in its
    /// environment (visible to this user's own processes only).
    pub fn command(&self, id: &str) -> Command {
        let mut cmd = command(&self.ssh_bin);
        cmd.args(["-F", "none", "-o", "BatchMode=yes", "-o", "ConnectTimeout=60"]);
        cmd.args(self.args(id));
        cmd.env(keychain::KEY_ENV, self.client.key()).stdin(std::process::Stdio::null()).kill_on_drop(true);
        cmd
    }

    /// The command line a person runs to open a shell there. Its tunnel reads the key from the
    /// keychain, so it carries none.
    pub fn command_line(&self, id: &str) -> String {
        std::iter::once("ssh".to_owned()).chain(self.args(id)).map(|a| shell_quote(&a)).collect::<Vec<_>>().join(" ")
    }

    /// Runs `remote_command` (a shell command line on the instance) and waits for it.
    pub async fn run(&self, id: &str, remote_command: &str) -> Result<std::process::Output> {
        self.command(id).arg("--").arg(remote_command).output().await.context("running ssh")
    }

    /// `run`, failing unless it exits 0, with what ssh or the command said. Returns stdout.
    pub async fn run_ok(&self, id: &str, remote_command: &str) -> Result<String> {
        let out = self.run(id, remote_command).await?;
        if !out.status.success() {
            bail!("ssh to the machine failed ({}): {}", out.status, String::from_utf8_lossy(&out.stderr).trim());
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    /// Waits until ssh gets in, as after registering a key; fails at `timeout` with what ssh
    /// said last.
    pub async fn wait_until_reachable(&self, id: &str, timeout: Duration) -> Result<()> {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let err = match self.run_ok(id, "true").await {
                Ok(_) => return Ok(()),
                Err(e) => e,
            };
            if tokio::time::Instant::now() + Duration::from_secs(5) > deadline {
                return Err(err.context("SSH didn't get into the machine in time"));
            }
            tracing::debug!("ssh to {id} not in yet: {err:#}");
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
    }

    /// Forwards a free port on this computer's loopback to `remote_port` on the instance's
    /// loopback, for as long as the returned `Forward` lives.
    pub async fn forward(&self, id: &str, remote_port: u16) -> Result<Forward> {
        let port = std::net::TcpListener::bind(("127.0.0.1", 0))?.local_addr()?.port();
        self.forward_port(id, port, remote_port).await
    }

    /// Forwards `local_port` here to `remote_port` there; an OAuth callback needs the same
    /// number on both sides. Ready once a test connection reaches the remote side.
    pub async fn forward_port(&self, id: &str, local_port: u16, remote_port: u16) -> Result<Forward> {
        // Else another listener on the port would pass the readiness check below.
        if std::net::TcpListener::bind(("127.0.0.1", local_port)).is_err() {
            bail!("port {local_port} is in use on this computer; finish or close the other sign-in first");
        }
        let mut cmd = self.command(id);
        cmd.args(["-N", "-o", "ExitOnForwardFailure=yes", "-L", &format!("127.0.0.1:{local_port}:127.0.0.1:{remote_port}")])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped());
        #[cfg(unix)]
        cmd.process_group(0);
        // A forward must be able to reap its child in Drop, even on a single-thread runtime.
        let child = cmd.into_std().spawn().context("running ssh")?;
        let mut forward = Forward { child, local_port };
        let said = Arc::new(Mutex::new(String::new()));
        if let Some(stderr) = forward.child.stderr.take() {
            let mut stderr = tokio::process::ChildStderr::from_std(stderr).context("reading ssh diagnostics")?;
            let said = said.clone();
            tokio::spawn(async move {
                let mut buf = String::new();
                let _ = stderr.read_to_string(&mut buf).await;
                said.lock().unwrap().push_str(&buf);
            });
        }
        forward.ready(remote_port, &said).await?;
        Ok(forward)
    }

    /// Opens a terminal window with a shell on the instance titled `title`. macOS: a `.command`
    /// script in the app data dir, opened with Terminal. Linux: the first terminal app found.
    /// Elsewhere, or with none found, the error holds the command to run by hand.
    pub fn open_terminal(&self, id: &str, title: &str) -> Result<()> {
        let script = self.terminal_script(id, title)?;
        let opened = open_script(&script);
        opened.map_err(|e| anyhow!("{e}. Run this in a terminal instead: {}", self.command_line(id)))
    }

    /// Writes the script a terminal runs: it sets the window title and replaces itself with ssh.
    fn terminal_script(&self, id: &str, title: &str) -> Result<PathBuf> {
        let dir = self.data_dir.join("terminal");
        std::fs::create_dir_all(&dir)?;
        let path = dir.join(format!("{id}.command"));
        let title: String = title.chars().filter(|c| !c.is_control()).collect();
        let script = format!("#!/bin/sh\nprintf '\\033]0;%s\\007' {}\nexec {}\n", shell_quote(&title), self.command_line(id));
        crate::store::write_private(&path, script.as_bytes())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700))?;
        }
        Ok(path)
    }
}

/// A path as one ssh option value (`-o Key=value`): ssh splits values on whitespace, so it goes in
/// double quotes, with a backslash before `\` and `"` as OpenSSH's own parser takes them, and `%` doubled
/// (IdentityFile expands `%` tokens). macOS's app data dir is `~/Library/Application Support/...`.
/// A `${` stays as it is: OpenSSH has no escape for it, and an app data dir never holds one.
fn ssh_config_path(path: &str) -> String {
    let mut out = String::with_capacity(path.len() + 2);
    out.push('"');
    for c in path.chars() {
        match c {
            '"' | '\\' => {
                out.push('\\');
                out.push(c);
            }
            '%' => out.push_str("%%"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn create_private_dir(dir: &Path) -> Result<()> {
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn open_script(script: &Path) -> Result<()> {
    let opened = std::process::Command::new("open").args(["-a", "Terminal"]).arg(script).status();
    if opened.is_ok_and(|s| s.success()) {
        return Ok(());
    }
    let opened = std::process::Command::new("open").arg(script).status().context("running open")?;
    if !opened.success() {
        bail!("macOS couldn't open a terminal");
    }
    Ok(())
}

#[cfg(all(unix, not(target_os = "macos")))]
fn open_script(script: &Path) -> Result<()> {
    let terminals: [(&str, &[&str]); 5] = [
        ("x-terminal-emulator", &["-e"]),
        ("gnome-terminal", &["--"]),
        ("konsole", &["-e"]),
        ("xfce4-terminal", &["-x"]),
        ("xterm", &["-e"]),
    ];
    for (program, args) in terminals {
        let Ok(path) = which::which(program) else { continue };
        let spawned = std::process::Command::new(path)
            .args(args)
            .arg(script)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
        if spawned.is_ok() {
            return Ok(());
        }
    }
    bail!("no terminal app found")
}

#[cfg(not(unix))]
fn open_script(_: &Path) -> Result<()> {
    bail!("opening a terminal isn't supported here")
}

/// A running `ssh -N -L`; dropping it closes the port.
pub struct Forward {
    child: std::process::Child,
    local_port: u16,
}

impl Forward {
    /// The port on this computer's loopback.
    pub fn local_port(&self) -> u16 {
        self.local_port
    }

    /// Waits until the local port accepts and a test connection gets through to the instance:
    /// a connection ssh can't open there is closed at once.
    async fn ready(&mut self, remote_port: u16, said: &Mutex<String>) -> Result<()> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(90);
        let mut listening = false;
        while tokio::time::Instant::now() < deadline {
            if let Some(status) = self.child.try_wait()? {
                tokio::time::sleep(Duration::from_millis(100)).await;
                let said = said.lock().unwrap().trim().to_owned();
                bail!("ssh exited ({status}): {said}");
            }
            if let Ok(mut probe) = tokio::net::TcpStream::connect(("127.0.0.1", self.local_port)).await {
                listening = true;
                // This disposable probe sends no data. Reset it on close so a simultaneous
                // close with ssh can't leave the forwarded port in TIME_WAIT.
                probe.set_zero_linger()?;
                let mut byte = [0u8; 1];
                match tokio::time::timeout(Duration::from_millis(1500), probe.read(&mut byte)).await {
                    // Still open, or the far side spoke first: it got through.
                    Err(_) | Ok(Ok(1..)) => return Ok(()),
                    Ok(_) => {}
                }
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        if listening {
            bail!("nothing answers on port {remote_port} on the machine");
        }
        bail!("ssh did not open port {}: {}", self.local_port, said.lock().unwrap().trim())
    }
}

impl Drop for Forward {
    fn drop(&mut self) {
        // ready() may already have reaped an early exit. Never signal a recycled PID.
        if !matches!(self.child.try_wait(), Ok(None)) {
            return;
        }
        // SAFETY: ssh leads its own group, created at spawn. Its PID remains reserved
        // until wait(). Stop the forward and its ProxyCommand even if they ignore TERM.
        #[cfg(unix)]
        if unsafe { libc::killpg(self.child.id() as libc::pid_t, libc::SIGKILL) } != 0 {
            let _ = self.child.kill();
        }
        #[cfg(not(unix))]
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// `wss://<id>-22022.agent37.app`: where the tunnel for an instance goes.
pub fn tunnel_url(id: &str) -> String {
    format!("wss://{id}-{SSH_PORT}.agent37.app")
}

/// TLS for the tunnel: webpki roots, ALPN `http/1.1`, as the edge expects.
fn tls_config() -> Result<Arc<rustls::ClientConfig>> {
    let roots = rustls::RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let mut config = rustls::ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .with_safe_default_protocol_versions()?
        .with_root_certificates(roots)
        .with_no_client_auth();
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(Arc::new(config))
}

/// Pipes `input` to the instance's sshd and its answers to `output` over the edge WebSocket at
/// `url` (`wss://`, or `ws://` for tests), until either side ends. Each read of `input` goes as
/// one masked binary frame; data frames come out as is; pings are answered. Backpressure holds
/// both ways: nothing is read faster than it is written on.
pub async fn tunnel(url: &str, key: &str, input: impl AsyncRead + Unpin, output: impl AsyncWrite + Unpin) -> Result<()> {
    let mut req = url.into_client_request()?;
    req.headers_mut()
        .insert(KEY_HEADER, HeaderValue::from_str(key).context("the Agent37 key is not a valid header value")?);
    let host = req.uri().host().ok_or_else(|| anyhow!("no host in {url}"))?.to_owned();
    let tls = req.uri().scheme_str() == Some("wss");
    let port = req.uri().port_u16().unwrap_or(if tls { 443 } else { 80 });
    let tcp = tokio::time::timeout(Duration::from_secs(30), tokio::net::TcpStream::connect((host.as_str(), port)))
        .await
        .map_err(|_| anyhow!("connecting to {host} timed out"))?
        .with_context(|| format!("connecting to {host}"))?;
    tcp.set_nodelay(true)?;
    let connector = if tls {
        tokio_tungstenite::Connector::Rustls(tls_config()?)
    } else {
        tokio_tungstenite::Connector::Plain
    };
    let handshake = tokio_tungstenite::client_async_tls_with_config(req, tcp, None, Some(connector));
    let (ws, _) = match tokio::time::timeout(HANDSHAKE_TIMEOUT, handshake).await {
        Err(_) => bail!("the machine's SSH didn't answer in time"),
        Ok(Err(tungstenite::Error::Http(resp))) => {
            let body = resp.body().as_deref().unwrap_or_default();
            return Err(Agent37Error::from_body("SSH tunnel", resp.status().as_u16(), body).into());
        }
        Ok(result) => result.context("opening the SSH tunnel")?,
    };
    let (mut sink, mut stream) = ws.split();
    let (mut input, mut output) = (input, output);
    let up = async {
        let mut buf = vec![0u8; CHUNK];
        loop {
            let n = input.read(&mut buf).await.context("reading ssh's input")?;
            if n == 0 {
                break;
            }
            sink.send(Message::binary(buf[..n].to_vec())).await.context("sending to the machine")?;
        }
        let _ = sink.send(Message::Close(None)).await;
        anyhow::Ok(())
    };
    let down = async {
        while let Some(msg) = stream.next().await {
            let data = match msg {
                Ok(Message::Binary(b)) => b,
                Ok(Message::Text(t)) => t.as_bytes().to_vec().into(),
                Ok(Message::Close(_)) => break,
                // Pings are answered as the stream reads on.
                Ok(_) => continue,
                Err(tungstenite::Error::ConnectionClosed | tungstenite::Error::AlreadyClosed) => break,
                Err(e) => return Err(anyhow::Error::from(e).context("reading from the machine")),
            };
            output.write_all(&data).await.context("writing ssh's output")?;
            output.flush().await?;
        }
        anyhow::Ok(())
    };
    tokio::pin!(up, down);
    tokio::select! {
        done = &mut down => done,
        sent = &mut up => {
            sent?;
            // ssh closed its end: let the far side finish within a moment.
            let _ = tokio::time::timeout(Duration::from_secs(5), down).await;
            Ok(())
        }
    }
}

/// `t337 tunnel <host>`, as ssh's ProxyCommand: no GUI, just stdin and stdout piped to the
/// instance. The key comes from `T337_AGENT37_KEY`, else the keychain. Returns the exit code.
pub fn tunnel_main(args: &[std::ffi::OsString]) -> i32 {
    let run = || -> Result<()> {
        let host = args.first().and_then(|h| h.to_str()).ok_or_else(|| anyhow!("usage: t337 tunnel <instance-id>.agent37.app"))?;
        let id = instance_id_from_host(host).ok_or_else(|| anyhow!("{host} is not an Agent37 instance host"))?;
        let mut profile = crate::cloud::Profile::legacy();
        if let Some(account) = args.get(1).and_then(|a| a.to_str()) {
            profile.account = account.into();
        }
        let key = KeyStore::for_profile(&keychain::app_data_dir()?, &profile)?
            .key()?
            .ok_or_else(|| anyhow!("Set up an Agent37 key in {} first.", crate::branding::NAME))?;
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
        let done = runtime.block_on(tunnel(&tunnel_url(id), &key, tokio::io::stdin(), tokio::io::stdout()));
        // Stdin's reader thread may still be blocked on a read: don't wait for it.
        runtime.shutdown_background();
        done
    };
    match run() {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("{} tunnel: {}", crate::branding::NAME, agent37::plain(&e));
            1
        }
    }
}

#[cfg(test)]
mod tests;
