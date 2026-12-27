//! Account lifetime is independent from the selected picker row. Only a credential change
//! stops a specific model and its tasks. The MCP listener belongs to the whole fleet.
use super::*;
use crate::{
    cloud::{Profile, Provider, ProviderId, ProviderRegistry, oauth},
    t3desktop::T3Desktop,
};
use anyhow::{Context, bail, ensure};
use std::path::Path;

fn root(handle: &AppHandle) -> anyhow::Result<std::path::PathBuf> {
    Ok(handle.path().app_data_dir()?)
}

fn start(handle: &AppHandle, profile: &Profile, cloud: Provider, identity: String, t3: T3Desktop) -> anyhow::Result<()> {
    let ui = handle.state::<Ui>();
    let dir = profile.dir(&root(handle)?)?;
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let workspace = app::Workspace { profile: profile.clone(), credential_id: identity, ports: ui.fleet.ports() };
    let app = App::with_provider(cloud, workspace, t3, dir, tx, app::APP_TAG, None)?;
    ui.fleet.insert(profile, app.clone());
    let mut tasks = vec![
        tauri::async_runtime::spawn(events(handle.clone(), app.clone(), rx)),
        tauri::async_runtime::spawn(background(handle.clone(), app.clone())),
    ];
    if let Some(env) = app.base_env().cloned() {
        let restore = env.clone();
        tasks.push(tauri::async_runtime::spawn(async move {
            if let Err(e) = restore.resume_on_launch().await {
                tracing::warn!("resuming the base env: {e:#}");
            }
        }));
        tasks.push(tauri::async_runtime::spawn(refresh_base_env(handle.clone(), env)));
    }
    if let Some(ssh) = app.ssh().cloned() {
        tasks.push(tauri::async_runtime::spawn(async move {
            if let Err(e) = ssh.ensure_key().await {
                tracing::warn!("registering the Agent37 SSH key: {e:#}");
            }
        }));
    }
    ui.tasks.lock().unwrap().insert(profile.id(), tasks);
    let mut mcp = ui.mcp_server.lock().unwrap();
    if mcp.is_none() {
        let (fleet, handle) = (ui.fleet.clone(), handle.clone());
        *mcp = Some(tauri::async_runtime::spawn(async move {
            if let Err(e) = mcp::serve_fleet(fleet).await {
                notify(&handle, crate::branding::NAME, &format!("Coding agents cannot reach the app: {e:#}"));
            }
        }));
    }
    Ok(())
}

fn stop(ui: &Ui, id: &str) {
    if let Some(tasks) = ui.tasks.lock().unwrap().remove(id) {
        for task in tasks {
            task.abort();
        }
    }
    ui.fleet.stop(id);
}

fn select_current(handle: &AppHandle) {
    let ui = handle.state::<Ui>();
    *ui.account.lock().unwrap() = None;
    if let Ok(app) = ui.app() {
        ui.setup.lock().unwrap().setup = Setup::Ready;
        if let Err(e) = apply_autostart(handle, ui.fleet.start_at_login()) {
            tracing::warn!("start at login: {e}");
        }
        let handle = handle.clone();
        tauri::async_runtime::spawn(async move {
            refresh_account(&handle, &app).await;
            emit_state(&handle);
        });
    } else {
        let setup =
            if ui.fleet.active().is_some() && T3Desktop::locate().is_none() { Setup::InstallT3 } else { Setup::ApiKey };
        ui.setup.lock().unwrap().setup = setup;
    }
    emit_state(handle);
}

fn identity(profile: &Profile, credential: &str) -> String {
    let value = match profile.provider {
        ProviderId::Ssh => profile.workspace.clone(),
        ProviderId::Instabox => oauth::identity(credential),
        _ => credential.to_owned(),
    };
    app::key_id(&value)
}

async fn restore(handle: &AppHandle, root: &Path) -> anyhow::Result<()> {
    let ui = handle.state::<Ui>();
    ui.fleet.load(root)?;
    let mut accounts = ui.fleet.profiles();
    let t3 = T3Desktop::locate();
    for profile in accounts.enabled().cloned().collect::<Vec<_>>() {
        if ui.fleet.app(Some(&profile.id())).is_ok() {
            continue;
        }
        let result = async {
            let keys = KeyStore::for_profile(root, &profile)?;
            let credential = if profile.provider == ProviderId::Ssh {
                String::new()
            } else {
                let Some(key) = keys.key()? else {
                    accounts.disconnect(&profile.id());
                    return Ok::<(), anyhow::Error>(());
                };
                key
            };
            let cloud = ProviderRegistry::connect(&profile, &credential, &keys)?;
            // A network outage must not cost the user their offline captures. Agent37's
            // explicit credential rejection still returns to its setup screen.
            if let Some(a37) = cloud.agent37()
                && let crate::agent37::KeyCheck::Rejected(why) = a37.check_key().await
            {
                bail!("{why}");
            }
            if let Some(t3) = &t3 {
                start(handle, &profile, cloud, identity(&profile, &credential), t3.clone())?;
            }
            Ok(())
        }
        .await;
        if let Err(e) = result {
            notify(handle, &format!("Could not open {}", profile.id()), &format!("{e:#}"));
        }
    }
    if accounts != ui.fleet.profiles() {
        ui.fleet.commit(root, accounts)?;
    }
    Ok(())
}

pub(super) async fn init(handle: AppHandle) {
    let ui = handle.state::<Ui>();
    let _guard = ui.init_lock.lock().await;
    let result = async { restore(&handle, &root(&handle)?).await }.await;
    if let Err(e) = result {
        notify(&handle, "Could not load provider accounts", &format!("{e:#}"));
    }
    select_current(&handle);
    refresh_mcp(&handle).await;
}

async fn connect(
    handle: &AppHandle,
    profile: Profile,
    provided: String,
    oauth_client: Option<String>,
    confirm: bool,
) -> anyhow::Result<()> {
    let ui = handle.state::<Ui>();
    let root = root(handle)?;
    let mut profiles = ui.fleet.profiles();
    profiles.select(profile.clone())?;
    let id = profile.id();
    let keys = KeyStore::for_profile(&root, &profile)?;
    let directory = profile.dir(&root)?;
    let tracked = app::tracked_instances(&crate::store::Store::new(&directory).load()?);
    let may_change = || ui.fleet.app(Some(&id)).map_or(Ok(()), |app| app.check_key_change());
    may_change()?;
    let credential = if let Some(client) = oauth_client {
        ensure!(profile.provider.capabilities().oauth_auth, "This account requires an API key.");
        oauth::sign_in(client.trim()).await?
    } else {
        let key = provided.trim();
        ensure!(!key.starts_with('{'), "Paste an API key or use Sign in with InstaBox.");
        key.to_owned()
    };
    let provider = ProviderRegistry::connect(&profile, &credential, &keys)?;
    if let Some(a37) = provider.agent37() {
        app::check_new_key(a37, &tracked, confirm).await?;
    } else {
        provider.validate().await?;
        if !tracked.is_empty() {
            let mut matched = false;
            for machine in tracked.iter().take(10) {
                if provider.instance(machine).await?.is_some() {
                    matched = true;
                    break;
                }
            }
            ensure!(matched, "This credential cannot see the existing machines. Add it under a new account name.");
        }
    }
    may_change()?;
    let previous = keys.load()?;
    if profile.provider != ProviderId::Ssh {
        keys.save(&credential)?;
    }
    if let Err(e) = ui.fleet.commit(&root, profiles) {
        if profile.provider != ProviderId::Ssh {
            match previous {
                Some(ref key) => keys.save(key)?,
                None => keys.delete()?,
            }
        }
        return Err(e);
    }
    stop(&ui, &id);
    if let Some(a37) = provider.agent37()
        && let Some(template) = app::set_aside_other_workspaces_base_env(&directory, a37).await?
    {
        notify(
            handle,
            "Template belongs to a different workspace",
            &format!("{} remains in the previous Agent37 workspace. Its storage can still be billed there.", template.name),
        );
    }
    if let Some(t3) = T3Desktop::locate() {
        start(handle, &profile, provider, identity(&profile, &credential), t3)?;
    }
    select_current(handle);
    Ok(())
}

#[tauri::command]
pub(super) async fn set_api_key(
    handle: AppHandle,
    ui: State<'_, Ui>,
    key: String,
    confirm: Option<bool>,
    profile: Option<Profile>,
    oauth_client: Option<String>,
) -> Res {
    let _guard = ui.init_lock.lock().await;
    ui.setup.lock().unwrap().busy = true;
    emit_state(&handle);
    let result =
        connect(&handle, profile.unwrap_or_else(Profile::legacy), key, oauth_client, confirm.unwrap_or(false)).await;
    ui.setup.lock().unwrap().busy = false;
    emit_state(&handle);
    result.map_err(err)
}

#[tauri::command]
pub(super) async fn select_account(handle: AppHandle, ui: State<'_, Ui>, id: String) -> Res {
    let _guard = ui.init_lock.lock().await;
    let mut profiles = ui.fleet.profiles();
    let profile = profiles.enabled().find(|p| p.id() == id).cloned().context("Unknown account.").map_err(err)?;
    profiles.select(profile).map_err(err)?;
    ui.fleet.commit(&root(&handle).map_err(err)?, profiles).map_err(err)?;
    select_current(&handle);
    Ok(())
}

#[tauri::command]
pub(super) async fn clear_api_key(handle: AppHandle, ui: State<'_, Ui>) -> Res {
    let _guard = ui.init_lock.lock().await;
    let root = root(&handle).map_err(err)?;
    let mut profiles = ui.fleet.profiles();
    let profile = profiles.selected().cloned().context("No account selected.").map_err(err)?;
    if let Ok(app) = ui.app() {
        app.check_key_change().map_err(err)?;
    }
    let keys = KeyStore::for_profile(&root, &profile).map_err(err)?;
    crate::developer::clear(&profile.dir(&root).map_err(err)?).map_err(err)?;
    if profile.provider != ProviderId::Ssh {
        keys.delete().map_err(err)?;
    }
    stop(&ui, &profile.id());
    profiles.disconnect(&profile.id());
    let empty = profiles.enabled().next().is_none();
    ui.fleet.commit(&root, profiles).map_err(err)?;
    if empty && let Some(server) = ui.mcp_server.lock().unwrap().take() {
        server.abort();
    }
    select_current(&handle);
    Ok(())
}
