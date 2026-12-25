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
    let dir = std::env::temp_dir().join(format!("t337-fp-{}", std::process::id()));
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
    Ssh::new(client, Path::new("/data/t337")).unwrap().with_tunnel_exe(PathBuf::from(exe))
}

#[test]
fn command_lines_survive_spaces_and_quotes() {
    let ssh = ssh_with_exe("/Applications/t337 beta.app/Contents/MacOS/t337");
    let args = ssh.args("ab12cd34ef");
    assert_eq!(args[1], "ProxyCommand='/Applications/t337 beta.app/Contents/MacOS/t337' tunnel %h");
    assert_eq!(args.last().unwrap(), "ab12cd34ef.agent37.app");
    assert!(args.contains(&"IdentityFile=/data/t337/ssh/id_ed25519".to_owned()));
    // What a person pastes into sh comes back as the same words.
    let line = ssh.command_line("ab12cd34ef");
    let out = std::process::Command::new("sh").arg("-c").arg(format!("printf '%s\\n' {}", &line["ssh ".len()..])).output().unwrap();
    let words: Vec<String> = String::from_utf8(out.stdout).unwrap().lines().map(str::to_owned).collect();
    assert_eq!(words, args);
    assert!(!line.contains("sk_live"), "the key never goes into a command line");
    assert_eq!(ssh_with_exe("/odd/100%/t337").proxy_command(), "/odd/100%%/t337 tunnel %h");
}

#[cfg(unix)]
#[test]
fn the_terminal_script_runs_ssh_with_a_title() {
    let dir = std::env::temp_dir().join(format!("t337-term-{}", std::process::id()));
    let client = Client::new("sk_live_test").unwrap();
    let ssh = Ssh::new(client, &dir).unwrap().with_tunnel_exe(PathBuf::from("/opt/t337"));
    let script = ssh.terminal_script("ab12cd34ef", "t337 · it's mine").unwrap();
    let text = std::fs::read_to_string(&script).unwrap();
    assert!(text.starts_with("#!/bin/sh\nprintf '\\033]0;%s\\007' 't337 · it'\\''s mine'\nexec ssh "), "{text}");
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
  my $s = IO::Socket::INET->new(LocalAddr => "127.0.0.1", LocalPort => $ARGV[0], Listen => 5, ReuseAddr => 1) or die "bind: $!";
  my @held;
  while (my $c = $s->accept) { push @held, $c }
' "$port"
"#;

#[cfg(unix)]
fn fake_ssh_dir(name: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let dir = std::env::temp_dir().join(format!("t337-ssh-{name}-{}", std::process::id()));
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
    let ssh = Ssh { ssh_bin: dir.join("ssh"), ..ssh_with_exe("/opt/t337") };
    let forward = ssh.forward("ab12cd34ef", 43327).await.unwrap();
    let port = forward.local_port();
    drop(forward);
    let free = || std::net::TcpListener::bind(("127.0.0.1", port)).is_ok();
    for _ in 0..50 {
        if free() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(free(), "port {port} still held");
    let _ = std::fs::remove_dir_all(&dir);
}
