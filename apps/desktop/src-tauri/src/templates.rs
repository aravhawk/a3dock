//! Provider-native templates. A setup VM is always separate from project machines.
//! Persist the launch tag first and the provider ID immediately after allocation.
//! An interrupted save leaves both the setup VM and the previous template visible.
use crate::{
    agent37::NewInstance,
    app::App,
    cloud::{Launch, LaunchOptions, ProviderId, Resources, Status},
    machine::provision,
    proxy::{auth::random_token, preview},
    store::write_private,
};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::{
    path::{Path, PathBuf},
    sync::Mutex,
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
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Draft {
    pub name: String,
    pub id: Option<String>,
    pub tag: String,
    pub tools: bool,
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
        self.draft.iter().filter_map(|d| d.id.as_deref()).chain(self.images.iter().filter_map(|i| i.source.as_deref()))
    }

    pub fn owns(&self, id: &str, tag: &str) -> bool {
        self.draft.as_ref().is_some_and(|draft| draft.id.as_deref() == Some(id) || draft.tag == tag)
            || self.images.iter().any(|image| image.source.as_deref() == Some(id))
    }

    fn select(&mut self, reference: String) -> Result<()> {
        ensure!(reference.is_empty() || self.images.iter().any(|i| i.reference == reference), "Select a saved template.");
        self.active = reference;
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "camelCase", deny_unknown_fields)]
pub enum Action {
    Start { name: String, source: String, tools: bool },
    Open,
    Pause,
    Save,
    Discard,
    Select { reference: String },
}

pub struct Templates {
    path: PathBuf,
    catalog: Mutex<Catalog>,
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
        Ok(Self { path, catalog: Mutex::new(catalog), working: tokio::sync::Mutex::new(()), terminal: watch::channel(()).0 })
    }

    pub fn view(&self) -> Catalog {
        self.catalog.lock().unwrap().clone()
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

    pub async fn run(&self, app: &App, action: Action) -> Result<()> {
        let lock = self.working.try_lock().context("Wait for the template operation to finish.")?;
        app.shared.changed();
        let result = self.apply(app, action).await;
        drop(lock);
        app.shared.changed();
        result
    }

    async fn apply(&self, app: &App, action: Action) -> Result<()> {
        let provider = app.provider();
        ensure!(provider.capabilities().template_builder, "Use this provider's own base environment settings.");
        let mut data = self.view();
        if let Action::Select { reference } = action {
            data.select(reference)?;
            return self.commit(&data);
        }
        if matches!(action, Action::Start { .. } | Action::Open)
            && let Some(reason) = app.shared.budget_warning(None)
        {
            bail!("{reason}. Check the monthly spending cap.");
        }
        if let Action::Start { name, source, tools } = &action {
            let name = name.trim();
            ensure!(data.draft.is_none(), "Finish or discard the open template first.");
            ensure!(
                !name.is_empty() && name.len() <= 64 && !name.contains(char::is_control),
                "Enter a template name of up to 64 characters."
            );
            let options = LaunchOptions { template: source.trim().into(), ..Default::default() };
            options.validate(provider.id())?;
            let tag = format!("{}-base-{}", crate::branding::APP_TAG, crate::app::random_tag());
            let draft = Draft {
                name: name.into(),
                tag: tag.clone(),
                tools: *tools,
                id: None,
                paused: false,
                prepared: false,
                cleanup: false,
                last_open: chrono::Utc::now().timestamp(),
                warning: false,
            };
            data.draft = Some(draft);
            self.commit(&data)?;
            let vm = NewInstance::vm(provision::BASE_TEMPLATE, Resources { cpu: 2, memory: 4, disk: 10 });
            let created = provider
                .create(&Launch { app: &app.shared.app_tag, tag: &tag, size: "small", options: &options, vm: &vm })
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
            ensure!(
                provider.capabilities().auto_sleep,
                "This provider cannot pause. Save or discard the template to stop compute."
            );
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
        let current =
            provider.instance(&id).await?.context("The setup VM no longer exists. Discard the draft to start again.")?;
        ensure!(current.id == id, "The provider returned a different setup machine.");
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
            provider.exec_ok(&id, &format!("bash -c {} -- seal", crate::agent37::shell_quote(BUILDER))).await?;
            self.disconnect();
            let name = format!("{}-{}", crate::branding::APP_TAG, crate::app::random_tag());
            let reference = provider.snapshot(&id, &name).await?;
            let source = (provider.id() == ProviderId::Sprites).then(|| id.clone());
            data.images.push(Image {
                name: draft.name.clone(),
                reference: reference.clone(),
                source,
                saved_at: chrono::Utc::now().timestamp(),
            });
            data.active = reference;
            draft.cleanup = true;
            data.draft = Some(draft);
            self.commit(&data)?;
            return self.cleanup(app, data, &id).await.context("Template saved. The setup machine still needs cleanup.");
        }
        if !draft.prepared {
            provider.upload(&id, provision::PORTABLE_SH.as_bytes(), "/root/.a3dock/portable.sh", 0o700).await?;
            provider.exec_ok(&id, "bash /root/.a3dock/portable.sh").await?;
            provider.upload(&id, provision::TOOLS_SH.as_bytes(), "/root/.a3dock/tools.sh", 0o700).await?;
            let args = if draft.tools { "install gh claude codex ssh-keygen" } else { "ensure-profile" };
            provider.exec_ok(&id, &format!("/root/.a3dock/tools.sh {args}")).await?;
            draft.prepared = true;
            data.draft = Some(draft);
            self.commit(&data)?;
        }
        self.disconnect();
        let key = random_token();
        provider.upload(&id, provision::GATEWAY_MJS.as_bytes(), "/root/.a3dock/template.mjs", 0o600).await?;
        provider
            .upload(&id, &serde_json::to_vec(&serde_json::json!({"secret":key}))?, "/root/.a3dock/template.json", 0o600)
            .await?;
        provider.exec_ok(&id, &format!("bash -c {} -- open", crate::agent37::shell_quote(BUILDER))).await?;
        provider.invalidate(&id);
        let edge = preview::terminal(provider, &id, &key).await?;
        let mut closed = self.terminal.subscribe();
        preview::serve(edge, None, async move {
            let _ = closed.changed().await;
        })
        .await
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
        self.commit(&data)
    }

    pub async fn pause_if_idle(&self, app: &App) {
        let Some(draft) = self.view().draft else {
            return;
        };
        if draft.id.is_none()
            || draft.cleanup
            || draft.paused
            || !app.provider().capabilities().auto_sleep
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
mod tests {
    use super::*;
    #[test]
    fn a_checkpoint_keeps_the_source_tracked_and_only_known_templates_can_be_selected() {
        let mut catalog = Catalog::default();
        assert!(catalog.select("other".into()).is_err());
        catalog.images.push(Image { name: "Rust".into(), reference: "a/v1".into(), source: Some("a".into()), saved_at: 0 });
        catalog.select("a/v1".into()).unwrap();
        assert!(catalog.owns("a", ""));
        assert!(!catalog.owns("b", ""));
        assert_eq!(catalog.active, "a/v1");
        catalog.select(String::new()).unwrap();
        assert_eq!(catalog.images.len(), 1);
    }
}
