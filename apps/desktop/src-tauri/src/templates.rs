//! Provider-native templates. A setup VM is always separate from project machines.
//! Persist the launch tag first and the provider ID immediately after allocation.
//! An interrupted save leaves both the setup VM and the previous template visible.
use crate::{
    app::App,
    baseenv::{self, BaseEnvLogin, BaseEnvStep, LoginPhase, StepId},
    cloud::{Launch, LaunchOptions, Status},
    machine::{login, provision},
    proxy::{auth::random_token, preview},
    recipe::Recipe,
    store::write_private,
};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::{
    path::{Path, PathBuf},
    sync::Mutex,
    time::Duration,
};
use tokio::sync::watch;

const BUILDER: &str = include_str!("machine/template.sh");
const IDLE_SECS: i64 = 1800;

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Image {
    pub name: String,
    pub reference: String,
    pub saved_at: i64,
    /// Only Sprite checkpoints need to retain the source machine.
    pub source: Option<String>,
    /// Account-local usage row for separately billed image storage.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub meter: Option<String>,
    #[serde(default)]
    pub recipe: Option<Recipe>,
    #[serde(default)]
    pub portable: bool,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Draft {
    pub name: String,
    pub id: Option<String>,
    pub tag: String,
    pub tools: bool,
    #[serde(default)]
    pub packages: Vec<String>,
    pub prepared: bool,
    pub last_open: i64,
    pub paused: bool,
    pub cleanup: bool,
    pub warning: bool,
}

#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Catalog {
    pub images: Vec<Image>,
    pub active: String,
    pub draft: Option<Draft>,
}

impl Catalog {
    pub fn billable_ids(&self) -> impl Iterator<Item = &str> {
        self.draft
            .iter()
            .filter_map(|d| d.id.as_deref())
            .chain(self.images.iter().filter_map(|i| i.source.as_deref()))
            .chain(self.images.iter().filter_map(|i| i.meter.as_deref()))
    }

    pub fn owns(&self, id: &str, tag: &str) -> bool {
        self.draft.as_ref().is_some_and(|draft| draft.id.as_deref() == Some(id) || draft.tag == tag)
            || self.images.iter().any(|image| image.source.as_deref() == Some(id))
    }

    /// Resolve local recipes before the request reaches any cloud SDK. Never
    /// send a foreign or stale provider image ID across accounts.
    pub fn resolve(&self, options: &mut LaunchOptions) -> Result<Option<Recipe>> {
        if !options.template.starts_with("portable:") {
            return Ok(None);
        }
        let image = self
            .images
            .iter()
            .find(|i| i.portable && i.reference == options.template)
            .context("This synced template is no longer available.")?;
        let recipe = image.recipe.clone().context("Sync this template again.")?;
        let recipe = Recipe::checked(recipe.tools, recipe.packages)?;
        options.template = std::mem::take(&mut options.base);
        Ok(Some(recipe))
    }

    fn select(&mut self, reference: String) -> Result<()> {
        ensure!(
            reference.is_empty() || self.images.iter().any(|i| i.reference == reference),
            "Select a saved template."
        );
        self.active = reference;
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "camelCase", deny_unknown_fields)]
pub enum Action {
    Start {
        name: String,
        source: String,
        tools: bool,
        #[serde(default)]
        packages: Vec<String>,
    },
    SaveRecipe {
        name: String,
        source: String,
        tools: bool,
        #[serde(default)]
        packages: Vec<String>,
    },
    Forget {
        reference: String,
    },
    Open,
    Resume,
    Refresh,
    SignIn {
        step: StepId,
    },
    CancelLogin,
    Pause,
    Save,
    Discard,
    Select {
        reference: String,
    },
}

/// Transient device codes and sign-in details must never enter the saved
/// template catalog, MCP responses or diagnostics.
#[derive(Clone, Default, PartialEq, Serialize)]
pub struct Checklist {
    steps: Vec<BaseEnvStep>,
    login: Option<BaseEnvLogin>,
}

pub struct Templates {
    checklist: Mutex<Checklist>,
    cancel: watch::Sender<()>,
    path: PathBuf,
    catalog: Mutex<Catalog>,
    reconciling: tokio::sync::Mutex<()>,
    working: tokio::sync::Mutex<()>,
    terminal: watch::Sender<()>,
}

impl Templates {
    pub fn load(dir: &Path) -> Result<Self> {
        let path = dir.join("templates.json");
        let catalog = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).context("reading the provider template catalog")?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Catalog::default(),
            Err(e) => return Err(e.into()),
        };
        Ok(Self {
            path,
            catalog: Mutex::new(catalog),
            reconciling: tokio::sync::Mutex::new(()),
            working: tokio::sync::Mutex::new(()),
            terminal: watch::channel(()).0,
            cancel: watch::channel(()).0,
            checklist: Default::default(),
        })
    }

    pub fn view(&self) -> Catalog {
        self.catalog.lock().unwrap().clone()
    }

    /// A list can be incomplete. Confirm each omission by name before changing
    /// the local catalog, and never hold the editor lock across network calls.
    pub async fn reconcile_agent37(&self, client: &crate::agent37::Client) -> Result<bool> {
        let Ok(_refresh) = self.reconciling.try_lock() else { return Ok(false) };
        let before = self.view();
        if before.images.iter().all(|image| image.portable) {
            return Ok(false);
        }
        let listed = client.templates().await?;
        let mut missing = Vec::new();
        for image in &before.images {
            if !image.portable && !listed.iter().any(|t| t.name == image.reference) && client.template(&image.reference).await?.is_none() {
                missing.push(image);
            }
        }
        if missing.is_empty() {
            return Ok(false);
        }
        let Ok(_edit) = self.working.try_lock() else { return Ok(false) };
        let mut current = self.view();
        current.images.retain(|image| !missing.contains(&image));
        if missing.iter().any(|image| image.reference == current.active)
            && !current.images.iter().any(|image| image.reference == current.active)
        {
            current.active.clear();
        }
        self.commit(&current)?;
        Ok(true)
    }

    pub fn checklist(&self) -> Checklist {
        self.checklist.lock().unwrap().clone()
    }

    pub fn billing_status(&self) -> (bool, bool) {
        let catalog = self.catalog.lock().unwrap();
        match &catalog.draft {
            Some(draft) => (!draft.paused, draft.warning || draft.cleanup),
            None => (false, false),
        }
    }

    pub fn busy(&self) -> bool {
        self.working.try_lock().is_err()
    }

    pub fn disconnect(&self) {
        self.terminal.send_replace(());
    }

    fn commit(&self, catalog: &Catalog) -> Result<()> {
        write_private(&self.path, &serde_json::to_vec_pretty(catalog)?)?;
        *self.catalog.lock().unwrap() = catalog.clone();
        Ok(())
    }

    /// Repeated sync updates the same local recipe. A sync never switches
    /// the destination's active image or contacts a cloud provider.
    pub(crate) fn import(&self, image: Image) -> Result<()> {
        let _lock = self.working.try_lock().context("A template operation is running.")?;
        let mut catalog = self.view();
        ensure!(
            image.portable && image.source.is_none() && image.meter.is_none() && image.recipe.is_some(),
            "Invalid portable template."
        );
        if let Some(old) = catalog.images.iter_mut().find(|i| i.reference == image.reference) {
            ensure!(old.portable, "This name is in use by a native image.");
            *old = image;
        } else {
            catalog.images.push(image);
        }
        self.commit(&catalog)
    }

    pub async fn run(&self, app: &App, action: Action) -> Result<()> {
        if matches!(action, Action::CancelLogin) {
            self.cancel.send_replace(());
            return Ok(());
        }
        let lock = self.working.try_lock().context("Wait for the template operation to finish.")?;
        app.shared.changed();
        let result = self.apply(app, action).await;
        drop(lock);
        app.shared.changed();
        result
    }

    async fn apply(&self, app: &App, action: Action) -> Result<()> {
        let provider = app.provider();
        let mut data = self.view();
        if let Action::Forget { reference } = action {
            let at = data.images.iter().position(|i| i.reference == reference).context("Select a saved template.")?;
            ensure!(data.images[at].source.is_none(), "Keep the source of a retained checkpoint until you delete it.");
            app.forget_developer(&reference)?;
            if data.active == reference {
                data.active.clear();
            }
            data.images.remove(at);
            return self.commit(&data);
        }
        if let Action::Select { reference } = action {
            data.select(reference)?;
            return self.commit(&data);
        }
        if matches!(action, Action::Start { .. } | Action::Open | Action::Resume | Action::SignIn { .. })
            && let Some(reason) = app.shared.budget_warning(None)
        {
            bail!("{reason}. Check the monthly spending cap.");
        }
        if let Action::Start { name, source, tools, packages } | Action::SaveRecipe { name, source, tools, packages } =
            &action
        {
            let name = name.trim();
            ensure!(data.draft.is_none(), "Finish or discard the open template first.");
            ensure!(
                !name.is_empty() && name.len() <= 64 && !name.contains(char::is_control),
                "Enter a template name of up to 64 characters."
            );
            let mut options = LaunchOptions { template: source.trim().into(), ..Default::default() };
            let mut packages = packages.clone();
            let mut tools = *tools;
            // A child of a native image already has its parent's files. Keep
            // its declared packages too, so a later cross-account replay also
            // reproduces inherited tools on the destination's base image.
            let inherited = data.resolve(&mut options)?.or_else(|| {
                data.images.iter().find(|i| i.reference == options.template).and_then(|i| i.recipe.clone())
            });
            if let Some(recipe) = inherited {
                tools |= recipe.tools;
                packages.extend(recipe.packages);
            }
            let recipe = Recipe::checked(tools, packages)?;
            if matches!(action, Action::SaveRecipe { .. }) {
                ensure!(
                    source.is_empty() || data.images.iter().any(|i| i.reference == *source && i.recipe.is_some()),
                    "Choose a template with declared tools and packages."
                );
                let reference = format!("portable:{}", crate::app::random_tag());
                data.images.push(Image {
                    name: name.into(),
                    reference: reference.clone(),
                    source: None,
                    meter: None,
                    portable: true,
                    recipe: Some(recipe),
                    saved_at: chrono::Utc::now().timestamp(),
                });
                data.active = reference;
                return self.commit(&data);
            }
            ensure!(
                provider.info().capabilities.template_builder,
                "This host accepts portable templates and named base images."
            );
            options.validate(provider.id())?;
            let tag = format!("{}-base-{}", crate::branding::APP_TAG, crate::app::random_tag());
            let draft = Draft {
                name: name.into(),
                tag: tag.clone(),
                tools: recipe.tools,
                packages: recipe.packages,
                id: None,
                paused: false,
                prepared: false,
                cleanup: false,
                last_open: chrono::Utc::now().timestamp(),
                warning: false,
            };
            *self.checklist.lock().unwrap() = Checklist::default();
            data.draft = Some(draft);
            self.commit(&data)?;
            let resources = provision::size("small")?.resources(10);
            let created = provider
                .create(&Launch { app: &app.shared.app_tag, tag: &tag, name: None, size: "small", options, resources })
                .await?;
            data.draft.as_mut().unwrap().id = Some(created.id.clone());
            self.commit(&data)?;
            app.track_spend(&created.id, "");
            app.shared.persist();
            provider.wait_ready(&created).await?;
        }
        let mut draft = data.draft.clone().context("Create a template first.")?;
        // Recover a response lost between provider allocation and committing the ID.
        if draft.id.is_none() {
            let mut matching = provider
                .instances()
                .await?
                .into_iter()
                .filter(|vm| provider.matches_launch(vm, &app.shared.app_tag, &draft.tag));
            draft.id = matching.next().map(|vm| vm.id);
            ensure!(matching.next().is_none(), "More than one setup VM has this tag. Check your provider dashboard.");
            if draft.id.is_none() && matches!(action, Action::Discard) {
                data.draft = None;
                return self.commit(&data);
            }
            data.draft = Some(draft.clone());
            self.commit(&data)?;
        }
        let id = draft
            .id
            .clone()
            .context("Allocation not found. Check the provider dashboard, then discard this draft to retry.")?;
        ensure!(!app.machines().iter().any(|m| m.id() == id), "A project machine cannot become a template.");
        app.track_spend(&id, "");
        if matches!(action, Action::Discard) || draft.cleanup {
            return self.cleanup(app, data, &id).await;
        }
        if matches!(action, Action::Pause) {
            self.disconnect();
            let pause = provider.verified_sleep(&id).await;
            draft.paused = pause.is_ok();
            draft.warning = pause.is_err();
            draft.last_open = chrono::Utc::now().timestamp();
            data.draft = Some(draft);
            self.commit(&data)?;
            pause.context("Sleep is unconfirmed. This setup machine may still be billing.")?;
            return Ok(());
        }
        let current = provider
            .instance(&id)
            .await?
            .context("The setup VM no longer exists. Discard the draft to start again.")?;
        ensure!(current.id == id, "The provider returned a different setup machine.");
        if matches!(action, Action::Refresh) {
            // Merely opening the panel must never wake a draft.
            if matches!(current.status, Status::Sleeping | Status::Stopped) {
                draft.paused = true;
                draft.warning = false;
                data.draft = Some(draft);
                return self.commit(&data);
            }
            if current.status != Status::Running || !draft.prepared {
                return Ok(());
            }
            return self.refresh(app, &id).await;
        }
        if matches!(current.status, Status::Sleeping | Status::Stopped) {
            if let Some(reason) = app.shared.budget_warning(None) {
                bail!("{reason}. Saving this template requires waking the setup machine.");
            }
            provider.invalidate(&id);
            provider.start(&id).await?;
            let mut resuming = current;
            resuming.status = Status::Starting;
            provider.wait_ready(&resuming).await?;
        } else {
            provider.wait_ready(&current).await?;
        }
        draft.paused = false;
        draft.warning = false;
        draft.last_open = chrono::Utc::now().timestamp();
        data.draft = Some(draft.clone());
        self.commit(&data)?;
        if matches!(action, Action::Save) {
            ensure!(draft.prepared, "Finish preparing the template before saving.");
            // Seal again on a retry. Crucial on Blaxel, where an image includes processes.
            provider.exec_ok(&id, &format!("bash -c {} -- seal", crate::cloud::shell_quote(BUILDER))).await?;
            self.disconnect();
            let name = format!("{}-{}", crate::branding::APP_TAG, crate::app::random_tag());
            let (reference, meter) = provider.save_image(&id, &name).await?;
            if let Some(row) = &meter {
                app.track_spend(row, "");
            }
            let source = provider.retain_snapshot_source().then(|| id.clone());
            data.images.push(Image {
                name: draft.name.clone(),
                reference: reference.clone(),
                source,
                meter,
                portable: false,
                recipe: Some(Recipe::checked(draft.tools, draft.packages.clone())?),
                saved_at: chrono::Utc::now().timestamp(),
            });
            data.active = reference;
            draft.cleanup = true;
            data.draft = Some(draft);
            self.commit(&data)?;
            return self
                .cleanup(app, data, &id)
                .await
                .context("Template saved. The setup machine still needs cleanup.");
        }
        if !draft.prepared {
            provider.upload(&id, provision::PORTABLE_SH.as_bytes(), "/root/.a3dock/portable.sh", 0o700).await?;
            provider.exec_ok(&id, "bash /root/.a3dock/portable.sh").await?;
            provider.upload(&id, provision::TOOLS_SH.as_bytes(), "/root/.a3dock/tools.sh", 0o700).await?;
            Recipe::checked(draft.tools, draft.packages.clone())?.install(provider, &id).await?;
            draft.prepared = true;
            data.draft = Some(draft);
            self.commit(&data)?;
        }
        if matches!(action, Action::Start { .. } | Action::Resume) {
            // A failed status check leaves the terminal and retry available.
            self.refresh(app, &id).await?;
            return Ok(());
        }
        if let Action::SignIn { step } = action {
            let result = self.sign_in(app, &id, step).await;
            self.checklist.lock().unwrap().login = None;
            let status = self.refresh(app, &id).await;
            return result.and(status);
        }
        let key = self.gateway(app, &id).await?;
        let edge = preview::terminal(provider, &id, &key, &Default::default()).await?;
        let mut closed = self.terminal.subscribe();
        preview::serve(edge, None, async move {
            let _ = closed.changed().await;
        })
        .await
    }

    async fn gateway(&self, app: &App, id: &str) -> Result<String> {
        let provider = app.provider();
        self.disconnect();
        let key = random_token();
        provider.upload(id, provision::GATEWAY_MJS.as_bytes(), "/root/.a3dock/template.mjs", 0o600).await?;
        provider
            .upload(id, &serde_json::to_vec(&serde_json::json!({"secret":key}))?, "/root/.a3dock/template.json", 0o600)
            .await?;
        provider.exec_ok(id, &format!("bash -c {} -- open", crate::cloud::shell_quote(BUILDER))).await?;
        provider.invalidate(id);
        provider.prepare(id).await?;
        Ok(key)
    }

    async fn refresh(&self, app: &App, id: &str) -> Result<()> {
        let status = app.provider().exec_ok(id, "/root/.a3dock/tools.sh status").await?;
        let status = baseenv::Status::parse(&status)?;
        self.checklist.lock().unwrap().steps = baseenv::steps(Some(&status));
        app.shared.changed();
        Ok(())
    }

    async fn sign_in(&self, app: &App, id: &str, step: StepId) -> Result<()> {
        let provider = app.provider();
        let mut cancel = self.cancel.subscribe();
        let (tool, name) = match step {
            StepId::Github => ("gh", "GitHub"),
            StepId::Claude => ("claude", "Claude Code"),
            StepId::Codex => ("codex", "Codex"),
            StepId::Ssh => {
                provider.exec_ok(id, "/root/.a3dock/tools.sh install ssh-keygen gh").await?;
                return provider.exec_ok(id, "/root/.a3dock/tools.sh ssh-key 'A3Dock template'").await.map(drop);
            }
        };
        let show = |phase, code| {
            self.checklist.lock().unwrap().login = Some(BaseEnvLogin { step, phase, code, url: None });
            app.shared.changed();
        };
        show(LoginPhase::Starting, None);
        provider.exec_ok(id, &format!("/root/.a3dock/tools.sh install {tool}")).await?;
        let key = if step == StepId::Github { String::new() } else { self.gateway(app, id).await? };
        if cancel.has_changed()? {
            return Ok(());
        }
        let mut job = provider.start_job(id, &format!("exec /root/.a3dock/tools.sh login {tool}")).await?;
        let timeouts = login::Timeouts { page: Duration::from_secs(90), approve: Duration::from_secs(600) };
        let result = tokio::select! {
            biased;
            _ = cancel.changed() => Err(login::Cancelled.into()),
            done = login::follow_login(&mut job, name, &timeouts,
                |port| {
                    ensure!(port == provision::RELAY_PORT, "Unexpected callback service.");
                    provider.gateway(id, port, &key)
                },
                app.shared.http.clone(),
                |url, code| {
                    crate::app::open_web_page(url)?;
                    show(LoginPhase::Browser, code);
                    Ok(())
                },
            ) => done,
        };
        show(LoginPhase::Finishing, None);
        login::finish_login(provider, id, tool, &job, result.is_err()).await;
        match result {
            Err(e) if e.is::<login::Cancelled>() => Ok(()),
            other => other,
        }
    }

    async fn cleanup(&self, app: &App, mut data: Catalog, id: &str) -> Result<()> {
        self.disconnect();
        let provider = app.provider();
        // Commit the user's intent first. After an interruption, retry only
        // cleanup, never the snapshot or setup operation.
        if let Some(draft) = &mut data.draft {
            draft.cleanup = true;
            self.commit(&data)?;
        }
        if let Some(instance) = provider.instance(id).await? {
            ensure!(instance.id == id, "The provider returned a different setup machine.");
            if data.images.iter().any(|i| i.source.as_deref() == Some(id)) {
                if !matches!(instance.status, Status::Sleeping | Status::Stopped) {
                    provider.verified_sleep(id).await?;
                }
            } else {
                provider.delete_and_confirm(id, &instance).await?;
            }
        }
        provider.invalidate(id);
        data.draft = None;
        *self.checklist.lock().unwrap() = Checklist::default();
        self.commit(&data)
    }

    pub async fn pause_if_idle(&self, app: &App) {
        let Some(draft) = self.view().draft else {
            return;
        };
        if draft.id.is_none()
            || draft.cleanup
            || draft.paused
            || chrono::Utc::now().timestamp() - draft.last_open < IDLE_SECS
        {
            return;
        }
        let Ok(_guard) = self.working.try_lock() else {
            return;
        };
        if self.view().draft.as_ref() != Some(&draft) {
            return;
        }
        // Inspect the control plane first. A command itself can resume an idle
        // sandbox, so never probe the terminal of a machine that has paused.
        let id = draft.id.as_deref().unwrap();
        let Ok(Some(vm)) = app.provider().instance(id).await else {
            return;
        };
        if matches!(vm.status, Status::Sleeping | Status::Stopped) {
            let mut data = self.view();
            if let Some(draft) = &mut data.draft {
                draft.paused = true;
                draft.warning = false;
            }
            if self.commit(&data).is_ok() {
                app.shared.changed();
            }
            return;
        }
        if vm.status != Status::Running {
            return;
        }
        // The terminal holds this lock until the user closes its tab.
        if draft.prepared && app.provider().exec_ok(id, "flock -n /root/.a3dock/terminal.lock true").await.is_err() {
            return;
        }
        if let Err(e) = self.apply(app, Action::Pause).await {
            app.shared.notify("Template may still be billing", format!("{e:#}"));
        }
        app.shared.changed();
    }
}

#[cfg(test)]
mod workflow_tests;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_checkpoint_keeps_the_source_tracked_and_only_known_templates_can_be_selected() {
        let mut catalog = Catalog::default();
        assert!(catalog.select("other".into()).is_err());
        catalog.images.push(Image {
            name: "Rust".into(),
            reference: "a/v1".into(),
            source: Some("a".into()),
            meter: Some("snapshot".into()),
            saved_at: 0,
            recipe: None,
            portable: false,
        });
        catalog.select("a/v1".into()).unwrap();
        assert!(catalog.owns("a", ""));
        assert!(!catalog.owns("b", ""));
        assert!(!catalog.owns("snapshot", ""));
        assert_eq!(catalog.billable_ids().collect::<Vec<_>>(), ["a", "snapshot"]);
        assert_eq!(catalog.active, "a/v1");
        catalog.select(String::new()).unwrap();
        assert_eq!(catalog.images.len(), 1);
    }
}
