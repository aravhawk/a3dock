//! Headless driver for development: runs the app model and proxies without the tray.
//! Reads commands from stdin: list | create <name> [size] [template] | pair <id> | wake <id> |
//! sleep <id> | keep <id> [minutes] (keep awake; none: until stopped, 0 ends it) |
//! resize <id> <size> | github <id> | connect <id> | terminal <id> | delete <id> [discard] | costs
//!
//! The key comes from `A3DOCK_AGENT37_KEY` or the keychain; `A3DOCK_DATA_DIR` and `A3DOCK_APP_TAG`
//! (`metadata.app` of its machines, "a3dock" by default) keep it apart from the app's own.

use std::sync::Arc;
use a3dock_lib::app::{self, App, Setup};
use a3dock_lib::keychain::KeyStore;
use a3dock_lib::machine::Event;
use tokio::io::{AsyncBufReadExt, BufReader};

fn main() -> anyhow::Result<()> {
    // ssh runs this binary as its ProxyCommand too.
    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    if args.first().is_some_and(|a| a == "tunnel") {
        std::process::exit(a3dock_lib::ssh::tunnel_main(&args[1..]));
    }
    tokio::runtime::Runtime::new()?.block_on(run())
}

async fn run() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(std::env::var("RUST_LOG").unwrap_or_else(|_| "info,a3dock_lib=debug".into()))
        .init();
    let dir = match std::env::var("A3DOCK_DATA_DIR") {
        Ok(dir) => std::path::PathBuf::from(dir),
        Err(_) => dirs::data_dir().ok_or_else(|| anyhow::anyhow!("no data dir"))?.join("a3dock-dev"),
    };
    let (setup, a37, t3) = app::check_setup(&KeyStore::new(&dir)).await;
    let (Setup::Ready, Some(a37), Some(t3)) = (setup, a37, t3) else {
        anyhow::bail!("setup incomplete: {setup:?}");
    };
    let tag = std::env::var("A3DOCK_APP_TAG").unwrap_or_else(|_| app::APP_TAG.to_owned());
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let app = App::new(a37, t3, dir, tx, &tag)?;
    let saver = app.clone();
    tokio::spawn(async move {
        while let Some(ev) = rx.recv().await {
            match ev {
                Event::Persist => saver.save(),
                Event::Changed => {}
                Event::Notify { title, body } => println!("NOTIFY {title}: {body}"),
            }
        }
    });
    let env = app.base_env().expect("Agent37 base env").clone();
    tokio::spawn(async move {
        if let Err(e) = env.resume_on_launch().await {
            println!("ERROR resuming the base env: {e:#}");
        }
    });
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    while let Some(line) = lines.next_line().await? {
        let words: Vec<String> = line.split_whitespace().map(str::to_owned).collect();
        let app = app.clone();
        tokio::spawn(async move {
            if let Err(e) = command(&app, &words).await {
                println!("ERROR {e:#}");
            }
        });
    }
    std::future::pending::<()>().await;
    Ok(())
}

async fn command(app: &Arc<App>, words: &[String]) -> anyhow::Result<()> {
    let arg = |i: usize| words.get(i).cloned().unwrap_or_default();
    match words.first().map(String::as_str) {
        Some("list") => {
            for v in app.views() {
                println!("{} {} [{:?}] {} paired={} disk={:?}", v.id, v.name, v.state, v.detail, v.paired, v.disk);
            }
        }
        Some("create") => {
            let size = words.get(2).cloned().unwrap_or_else(|| "small".into());
            let m = app.create_machine(&arg(1), &size, arg(3) == "template", Vec::new()).await?;
            println!("CREATED {} on port {}", m.id(), m.record().local_port);
        }
        Some("pair") => app.pair(&*app.machine(&arg(1))?)?,
        Some("upgrade") => app.machine(&arg(1))?.upgrade_if_needed().await?,
        Some("wake") => app.machine(&arg(1))?.ensure_awake("a3dock-dev").await?,
        Some("sleep") => app.machine(&arg(1))?.sleep_now().await?,
        Some("resize") => app.machine(&arg(1))?.resize(&arg(2)).await?,
        Some("github") => app.machine(&arg(1))?.sign_in_github().await?,
        Some("connect") => app.machine(&arg(1))?.turn_on_connect().await?,
        Some("terminal") => app.open_terminal(&arg(1)).await?,
        Some("keep") => app.machine(&arg(1))?.keep_awake(words.get(2).map(|m| m.parse()).transpose()?).await?,
        Some("delete") => app.delete_machine(&*app.machine(&arg(1))?, arg(2) == "discard").await?,
        Some("costs") => {
            app.refresh_costs().await;
            println!("{:?}", app.costs());
        }
        _ => println!("?"),
    }
    Ok(())
}
