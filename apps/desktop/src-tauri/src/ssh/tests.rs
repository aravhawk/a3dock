//! The tunnel against a local WebSocket server, and the ssh command lines.

use super::*;
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request as WsRequest, Response as WsResponse};

/// Accepts one WebSocket carrying `key`, pings it, and echoes every frame back. Any other key
/// gets the edge's 401.
async fn echo_server(key: &'static str) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (tcp, _) = listener.accept().await.unwrap();
        #[allow(clippy::result_large_err)] // tungstenite's callback type
        let check = |req: &WsRequest, resp: WsResponse| -> std::result::Result<WsResponse, ErrorResponse> {
            if req.headers().get("x-agent37-key").and_then(|v| v.to_str().ok()) == Some(key) {
                return Ok(resp);
            }
            let body = r#"{"error":"invalid_api_key","message":"This instance URL requires authentication."}"#;
            Err(tungstenite::http::Response::builder().status(401).body(Some(body.to_owned())).unwrap())
        };
        let Ok(ws) = tokio_tungstenite::accept_hdr_async(tcp, check).await else { return };
        let (mut tx, mut rx) = ws.split();
        tx.send(Message::Ping(b"hi".to_vec().into())).await.unwrap();
        while let Some(Ok(msg)) = rx.next().await {
            match msg {
                Message::Binary(b) => tx.send(Message::Binary(b)).await.unwrap(),
                Message::Pong(p) => assert_eq!(&p[..], b"hi"),
                Message::Close(_) => break,
                _ => {}
            }
        }
    });
    format!("ws://{addr}")
}

#[tokio::test]
async fn the_tunnel_carries_bytes_exactly_both_ways() {
    let url = echo_server("sk_live_good").await;
    let data: Vec<u8> = (0..3_000_000u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 11) as u8).collect();
    let (mut ssh_in, tunnel_in) = tokio::io::duplex(64 * 1024);
    let (tunnel_out, mut ssh_out) = tokio::io::duplex(64 * 1024);
    let tunnel = tokio::spawn(async move { super::tunnel(&url, "sk_live_good", tunnel_in, tunnel_out).await });
    let sent = data.clone();
    let writer = tokio::spawn(async move {
        ssh_in.write_all(&sent).await.unwrap();
        // ssh_in drops here: stdin EOF.
    });
    let mut echoed = vec![0u8; data.len()];
    ssh_out.read_exact(&mut echoed).await.unwrap();
    assert!(echoed == data, "echoed bytes differ");
    writer.await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), tunnel).await.unwrap().unwrap().unwrap();
}

#[tokio::test]
async fn the_tunnel_says_plainly_when_the_key_is_refused() {
    let url = echo_server("sk_live_good").await;
    let err = super::tunnel(&url, "sk_live_bad", tokio::io::empty(), tokio::io::sink()).await.unwrap_err();
    assert_eq!(agent37::status(&err), Some(401));
    assert!(agent37::plain(&err).starts_with("Agent37 didn't accept your API key"), "{}", agent37::plain(&err));
    assert!(!format!("{err:#}").contains("sk_live_bad"));
}

#[test]
fn fingerprints_match_ssh_keygen() {
    let dir = std::env::temp_dir().join(format!("a3dock-fp-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let key = dir.join("k");
    let made = std::process::Command::new("ssh-keygen").args(["-q", "-t", "ed25519", "-N", "", "-f"]).arg(&key).status();
    if !made.is_ok_and(|s| s.success()) {
        eprintln!("no ssh-keygen here; skipped");
        return;
    }
    let listed = std::process::Command::new("ssh-keygen").arg("-lf").arg(key.with_extension("pub")).output().unwrap();
    let expected = String::from_utf8(listed.stdout).unwrap().split_whitespace().nth(1).unwrap().to_owned();
    let public = std::fs::read_to_string(key.with_extension("pub")).unwrap();
    assert_eq!(fingerprint(&public), Some(expected));
    assert_eq!(fingerprint("not a key"), None);
    let _ = std::fs::remove_dir_all(&dir);
}

fn ssh_with_exe(exe: &str) -> Ssh {
    let client = Client::new("sk_live_test").unwrap();
    Ssh::new(client, Path::new("/data/a3dock")).unwrap().with_tunnel_exe(PathBuf::from(exe))
}

#[test]
fn command_lines_survive_spaces_and_quotes() {
    let ssh = ssh_with_exe("/Applications/A3Dock beta.app/Contents/MacOS/a3dock");
    let args = ssh.args("ab12cd34ef");
    assert_eq!(args[1], "ProxyCommand='/Applications/A3Dock beta.app/Contents/MacOS/a3dock' tunnel %h");
    assert_eq!(args.last().unwrap(), "ab12cd34ef.agent37.app");
    assert!(args.contains(&"IdentityFile=\"/data/a3dock/ssh/id_ed25519\"".to_owned()));
    // What a person pastes into sh comes back as the same words.
    let line = ssh.command_line("ab12cd34ef");
    let out = std::process::Command::new("sh").arg("-c").arg(format!("printf '%s\\n' {}", &line["ssh ".len()..])).output().unwrap();
    let words: Vec<String> = String::from_utf8(out.stdout).unwrap().lines().map(str::to_owned).collect();
    assert_eq!(words, args);
    assert!(!line.contains("sk_live"), "the key never goes into a command line");
    assert_eq!(ssh_with_exe("/odd/100%/a3dock").proxy_command(), "/odd/100%%/a3dock tunnel %h");
}

#[test]
fn paths_are_quoted_as_ssh_parses_option_values() {
    assert_eq!(ssh_config_path("/a b/id"), r#""/a b/id""#);
    assert_eq!(ssh_config_path(r#"/a"b\c/100%/id"#), r#""/a\"b\\c/100%%/id""#);
}

/// `ssh -G` prints the options ssh ends up with: the key path with a space in it (macOS's
/// "Application Support") is one value, not "extra arguments at end of line".
#[cfg(unix)]
#[test]
fn ssh_takes_a_key_path_with_spaces() {
    if which::which("ssh").is_err() {
        eprintln!("no ssh here; skipped");
        return;
    }
    let dir = std::env::temp_dir().join(format!("a3dock-ssh-G-{}/Application Support/dev.a3dock's app", std::process::id()));
    let client = Client::new("sk_live_test").unwrap();
    let ssh = Ssh::new(client, &dir).unwrap().with_tunnel_exe(PathBuf::from("/Applications/A3Dock beta.app/Contents/MacOS/a3dock"));
    let out = std::process::Command::new("ssh").args(["-F", "none", "-G"]).args(ssh.args("ab12cd34ef")).output().unwrap();
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "ssh -G failed: {}", String::from_utf8_lossy(&out.stderr));
    let option = |name: &str| said.lines().find_map(|l| l.strip_prefix(&format!("{name} "))).map(str::to_owned);
    assert_eq!(option("identityfile"), Some(ssh.key_path().to_string_lossy().into_owned()));
    assert_eq!(option("proxycommand").as_deref(), Some("'/Applications/A3Dock beta.app/Contents/MacOS/a3dock' tunnel %h"));
    assert_eq!(option("user").as_deref(), Some("root"));
    assert_eq!(option("hostname").as_deref(), Some("ab12cd34ef.agent37.app"));
}

/// The script Terminal runs hands ssh the same options, spaces and quotes in its paths included.
#[cfg(unix)]
#[test]
fn the_terminal_script_survives_spaces_and_quotes_in_paths() {
    use std::os::unix::fs::PermissionsExt;
    if which::which("ssh").is_err() {
        eprintln!("no ssh here; skipped");
        return;
    }
    let root = std::env::temp_dir().join(format!("a3dock-term-sp-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let data = root.join("Application Support").join("it's \"a3dock\"");
    let client = Client::new("sk_live_test").unwrap();
    let ssh = Ssh::new(client, &data).unwrap().with_tunnel_exe(PathBuf::from("/Applications/A3Dock beta.app/a3dock"));
    let script = ssh.terminal_script("ab12cd34ef", "A3Dock · dev").unwrap();
    // An `ssh` first on PATH that only prints what it was given.
    let bin = root.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let real = which::which("ssh").unwrap();
    std::fs::write(bin.join("ssh"), format!("#!/bin/sh\nexec '{}' -F none -G \"$@\"\n", real.display())).unwrap();
    std::fs::set_permissions(bin.join("ssh"), std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap_or_default());
    let out = std::process::Command::new(&script).env("PATH", path).output().unwrap();
    assert!(out.status.success(), "the script failed: {}", String::from_utf8_lossy(&out.stderr));
    let said = String::from_utf8_lossy(&out.stdout);
    let key = ssh.key_path().to_string_lossy().into_owned();
    assert!(said.lines().any(|l| l == format!("identityfile {key}")), "{said}");
    assert!(said.lines().any(|l| l == "proxycommand '/Applications/A3Dock beta.app/a3dock' tunnel %h"), "{said}");
    let _ = std::fs::remove_dir_all(&root);
}

#[cfg(unix)]
#[test]
fn the_terminal_script_runs_ssh_with_a_title() {
    let dir = std::env::temp_dir().join(format!("a3dock-term-{}", std::process::id()));
    let client = Client::new("sk_live_test").unwrap();
    let ssh = Ssh::new(client, &dir).unwrap().with_tunnel_exe(PathBuf::from("/opt/a3dock"));
    let script = ssh.terminal_script("ab12cd34ef", "A3Dock · it's mine").unwrap();
    let text = std::fs::read_to_string(&script).unwrap();
    assert!(text.starts_with("#!/bin/sh\nprintf '\\033]0;%s\\007' 'A3Dock · it'\\''s mine'\nexec ssh "), "{text}");
    assert!(!text.contains("sk_live"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Stands in for `ssh -N -L 127.0.0.1:<local>:127.0.0.1:<remote>`: listens on the local port
/// and holds each connection open, as when the far side answered.
#[cfg(unix)]
const FAKE_SSH: &str = r#"#!/bin/sh
for a in "$@"; do case "$a" in 127.0.0.1:*:127.0.0.1:*) spec="$a" ;; esac; done
port=$(echo "$spec" | cut -d: -f2)
exec perl -MIO::Socket::INET -e '
  $SIG{TERM} = "IGNORE";
  alarm 30;
  my $s = IO::Socket::INET->new(LocalAddr => "127.0.0.1", LocalPort => $ARGV[0], Listen => 5, ReuseAddr => 1) or die "bind: $!";
  my @held;
  while (my $c = $s->accept) { push @held, $c }
' "$port"
"#;

#[cfg(unix)]
fn fake_ssh_dir(name: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let dir = std::env::temp_dir().join(format!("a3dock-ssh-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let bin = dir.join("ssh");
    std::fs::write(&bin, FAKE_SSH).unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    dir
}

#[cfg(unix)]
#[tokio::test]
async fn a_forward_is_ready_once_it_reaches_the_far_side_and_frees_its_port_when_dropped() {
    let dir = fake_ssh_dir("forward");
    let ssh = Ssh { ssh_bin: dir.join("ssh"), ..ssh_with_exe("/opt/a3dock") };
    let forward = ssh.forward("ab12cd34ef", 43327).await.unwrap();
    let port = forward.local_port();
    let pid = forward.child.id() as libc::pid_t;
    let bind = || std::net::TcpListener::bind(("127.0.0.1", port));
    assert_eq!(bind().unwrap_err().kind(), std::io::ErrorKind::AddrInUse);
    drop(forward);
    // SAFETY: only query this forward's child, with no status pointer. Drop must
    // have reaped it already, without needing another turn of the Tokio runtime.
    let waited = unsafe { libc::waitpid(pid, std::ptr::null_mut(), libc::WNOHANG) };
    let error = std::io::Error::last_os_error();
    assert_eq!(waited, -1, "ssh child {pid} was not reaped");
    assert_eq!(error.raw_os_error(), Some(libc::ECHILD));
    // Keep the first successful bind instead of releasing the port and testing it again.
    let mut rebound = bind();
    for _ in 0..50 {
        if rebound.is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        rebound = bind();
    }
    assert!(rebound.is_ok(), "port {port} still held: {rebound:?}");
    let _ = std::fs::remove_dir_all(&dir);
}
