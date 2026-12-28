//! Headless driver for development: runs the app model and proxies without the tray.
//! Reads commands from stdin: list | create <name> [size] [template] | pair <id> | wake <id> |
//! sleep <id> | keep <id> [minutes] (keep awake; none: until stopped, 0 ends it) |
//! resize <id> <size> | github <id> | connect <id> | terminal <id> | delete <id> [discard] | costs
//!
//! Uses the profiles and credentials in A3DOCK_DATA_DIR. Prefix a command with
//! @provider/account to address a particular connection. A3DOCK_APP_TAG overrides
//! the default machine label for isolated development runs. Background messages
//! identify connections by provider and position in the enabled profiles.

use a3dock_lib::{
    app::{self, App},
    cloud::{ProviderId, ProviderRegistry},
    fleet::Fleet,
    keychain::KeyStore,
    machine::Event,
    t3desktop::T3Desktop,
};
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, BufReader};

/// Only the provider enum and a process-local ordinal belong in background output.
/// Profile names, provider errors and notification text can all contain private data.
enum Notice {
    ConnectFailed,
    ResumeFailed,
    Notification,
}

impl Notice {
    fn message(self, provider: ProviderId, position: usize) -> String {
        let label = format!("{} #{}", provider.as_str(), position + 1);
        match self {
            Self::ConnectFailed => format!("{label} could not connect. Check provider settings."),
            Self::ResumeFailed => format!("{label} could not resume earlier setup. Check the setup machine."),
            Self::Notification => format!("NOTIFY {label} Check machine status and billing."),
        }
    }
}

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
    let t3 = T3Desktop::locate().ok_or_else(|| anyhow::anyhow!("Install T3 Code first."))?;
    let fleet = Fleet::default();
    fleet.load(&dir)?;
    let tag = std::env::var("A3DOCK_APP_TAG").unwrap_or_else(|_| app::APP_TAG.to_owned());
    for (position, profile) in fleet.profiles().enabled().enumerate() {
        let provider_id = profile.provider;
        let keys = KeyStore::for_profile(&dir, profile)?;
        let (provider, credential_id) = match ProviderRegistry::restore(profile, &keys).await {
            Ok(Some(connected)) => connected,
            Ok(None) => continue,
            Err(_) => {
                eprintln!("{}", Notice::ConnectFailed.message(provider_id, position));
                continue;
            }
        };
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let workspace = app::Workspace { profile: profile.clone(), credential_id, ports: fleet.ports() };
        let app = App::with_provider(provider, workspace, t3.clone(), profile.dir(&dir)?, tx, &tag, None)?;
        fleet.insert(profile, app.clone());
        tokio::spawn(async move {
            if let Some(env) = app.base_env()
                && env.resume_on_launch().await.is_err()
            {
                eprintln!("{}", Notice::ResumeFailed.message(provider_id, position));
            }
            while let Some(ev) = rx.recv().await {
                match ev {
                    Event::Persist => app.save(),
                    Event::Changed => {}
                    Event::Notify { .. } => println!("{}", Notice::Notification.message(provider_id, position)),
                }
            }
        });
    }
    anyhow::ensure!(fleet.accounts().iter().any(|a| a.ready), "Connect a provider account first.");
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    while let Some(line) = lines.next_line().await? {
        let words: Vec<String> = line.split_whitespace().map(str::to_owned).collect();
        let account = words.first().and_then(|w| w.strip_prefix('@'));
        let offset = usize::from(account.is_some());
        let target = fleet.app(account);
        tokio::spawn(async move {
            let result = match target {
                Ok(app) => command(&app, &words[offset..]).await,
                Err(e) => Err(e),
            };
            if let Err(e) = result {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn background_messages_distinguish_connections_using_only_public_labels() {
        for &provider in ProviderId::ALL {
            let id = provider.as_str();
            assert_eq!(
                Notice::ConnectFailed.message(provider, 0),
                format!("{id} #1 could not connect. Check provider settings.")
            );
            assert_eq!(
                Notice::ResumeFailed.message(provider, 0),
                format!("{id} #1 could not resume earlier setup. Check the setup machine.")
            );
            for position in [0, 1] {
                assert_eq!(
                    Notice::Notification.message(provider, position),
                    format!("NOTIFY {id} #{} Check machine status and billing.", position + 1)
                );
            }
        }
    }
}
