//! Exercise the shared workflow without launching a VM or acquiring credentials.
//! Wire contracts for the real adapters live in cloud/tests.rs.
use super::*;
use crate::{
    app::Workspace,
    cloud::{self, Ack, CloudProvider, Edge, ExecResult, Instance, Profile, Provider, ProviderId},
    machine::tests::{desktop, temp_dir},
};
use async_trait::async_trait;
use serde_json::json;
use std::sync::Arc;

#[derive(Default)]
struct State {
    machine: Option<Instance>,
    starts: u32,
    snapshots: u32,
    sealed: bool,
    refuse_cleanup: bool,
    block_terminal: bool,
    ssh: bool,
}

struct Fixture(ProviderId, Arc<Mutex<State>>);

#[async_trait]
impl CloudProvider for Fixture {
    fn id(&self) -> ProviderId {
        self.0
    }

    async fn instances(&self) -> Result<Vec<Instance>> {
        Ok(self.1.lock().unwrap().machine.clone().into_iter().collect())
    }

    async fn instance(&self, id: &str) -> Result<Option<Instance>> {
        Ok(self.1.lock().unwrap().machine.clone().filter(|m| m.id == id))
    }

    async fn create(&self, request: &Launch<'_>) -> Result<Instance> {
        assert!(request.name.is_none());
        assert!(request.tag.starts_with("a3dock-base-"));
        let mut state = self.1.lock().unwrap();
        let vm = cloud::machine(request.tag, Status::Running, &json!({"app":request.app,"machine":request.tag}))?;
        state.machine = Some(vm.clone());
        state.sealed = false;
        Ok(vm)
    }

    async fn exec(&self, id: &str, command: &str) -> Result<ExecResult> {
        let mut state = self.1.lock().unwrap();
        let vm = state.machine.as_ref().unwrap();
        assert_eq!(vm.id, id);
        assert_eq!(vm.status, Status::Running);
        if command.ends_with("-- seal") {
            ensure!(!state.block_terminal, "A terminal is still open.");
            state.sealed = true;
        }
        if command.contains("tools.sh ssh-key ") {
            state.ssh = true;
        }
        let stdout = if command.ends_with("tools.sh status") {
            json!({"gh":{"signedIn":true,"account":"fixture"},
                "ssh":{"key":state.ssh,"onGitHub":state.ssh},
                "claude":{"signedIn":true},"codex":{"signedIn":true}})
            .to_string()
        } else {
            String::new()
        };
        Ok(ExecResult { stdout, stderr: String::new(), exit_code: Some(0), truncated: false })
    }

    async fn route(&self, _: &str) -> Result<Edge> {
        bail!("Inventory, setup and checklist refresh should never request a route.")
    }

    async fn start(&self, id: &str) -> Result<Ack> {
        let mut state = self.1.lock().unwrap();
        state.starts += 1;
        state.machine.as_mut().unwrap().status = Status::Running;
        Ok(Ack { id: id.into(), status: Status::Running, resources: None })
    }

    async fn sleep(&self, id: &str) -> Result<()> {
        let mut state = self.1.lock().unwrap();
        ensure!(!state.refuse_cleanup, "Pause failed.");
        let vm = state.machine.as_mut().unwrap();
        assert_eq!(vm.id, id);
        vm.status = Status::Stopped;
        Ok(())
    }

    async fn delete_instance(&self, id: &str) -> Result<()> {
        let mut state = self.1.lock().unwrap();
        ensure!(!state.refuse_cleanup, "Delete failed.");
        assert_eq!(state.machine.take().unwrap().id, id);
        Ok(())
    }

    fn retain_snapshot_source(&self) -> bool {
        self.0 == ProviderId::Sprites
    }

    async fn snapshot(&self, id: &str, name: &str) -> Result<String> {
        let mut state = self.1.lock().unwrap();
        assert!(state.sealed);
        assert_eq!(state.machine.as_ref().unwrap().id, id);
        state.snapshots += 1;
        Ok(name.into())
    }
}

struct Temp(PathBuf);
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[tokio::test]
async fn all_providers_share_setup_login_pause_save_and_cleanup_recovery() -> Result<()> {
    for &provider in ProviderId::ALL {
        let root = Temp(temp_dir(provider.as_str()));
        let state = Arc::new(Mutex::new(State::default()));
        let profile = Profile { provider, ..Profile::legacy() };
        let workspace = Workspace { profile, credential_id: "fixture".into(), ports: Default::default() };
        let app = App::with_provider(
            Provider::new(Fixture(provider, state.clone())),
            workspace,
            desktop(&root.0, "1.0"),
            root.0.clone(),
            tokio::sync::mpsc::unbounded_channel().0,
            "a3dock-test",
            None,
        )?;
        app.shutdown();
        let t = &app.templates;
        let start = |source, tools, package: &str| Action::Start {
            name: "Web".into(),
            source,
            tools,
            packages: vec![package.into()],
        };
        t.run(&app, start(String::new(), true, "jq")).await?;
        let draft = t.view().draft.unwrap();
        assert!(draft.prepared);
        assert_eq!(t.checklist().steps.len(), 4);
        assert_eq!(t.checklist().steps[1].done, Some(false));
        t.run(&app, Action::SignIn { step: StepId::Ssh }).await?;
        assert!(t.checklist().steps.iter().all(|s| s.done == Some(true)));
        t.run(&app, Action::Pause).await?;
        assert!(t.view().draft.unwrap().paused);
        t.run(&app, Action::Refresh).await?;
        assert_eq!(state.lock().unwrap().starts, 0, "refresh must never wake a draft");
        t.run(&app, Action::Resume).await?;
        assert_eq!(state.lock().unwrap().starts, 1);
        state.lock().unwrap().block_terminal = true;
        assert!(t.run(&app, Action::Save).await.is_err());
        assert_eq!(state.lock().unwrap().snapshots, 0);
        state.lock().unwrap().block_terminal = false;
        state.lock().unwrap().refuse_cleanup = true;
        assert!(t.run(&app, Action::Save).await.is_err());
        let recovery = Templates::load(&root.0)?;
        assert!(recovery.view().draft.unwrap().cleanup);
        state.lock().unwrap().refuse_cleanup = false;
        recovery.run(&app, Action::Save).await?;
        assert_eq!(state.lock().unwrap().snapshots, 1, "cleanup retry must not capture twice");
        let saved = recovery.view();
        assert!(saved.draft.is_none());
        assert_eq!(saved.images.len(), 1);
        assert_eq!(saved.active, saved.images[0].reference);
        assert_eq!(saved.images[0].source.is_some(), provider == ProviderId::Sprites);
        assert_eq!(saved.owns(draft.id.as_deref().unwrap(), &draft.tag), provider == ProviderId::Sprites);
        assert_eq!(state.lock().unwrap().machine.is_some(), provider == ProviderId::Sprites);
        assert!(recovery.checklist().steps.is_empty());
        recovery.run(&app, start(saved.active, false, "ripgrep")).await?;
        let child = recovery.view().draft.unwrap();
        assert!(child.tools);
        assert_eq!(child.packages, ["jq", "ripgrep"]);
        recovery.run(&app, Action::Discard).await?;
        assert!(recovery.view().draft.is_none());
        assert_eq!(state.lock().unwrap().snapshots, 1);
        recovery
            .run(
                &app,
                Action::SaveRecipe {
                    name: "Reusable".into(),
                    source: recovery.view().active,
                    tools: false,
                    packages: vec!["git".into()],
                },
            )
            .await?;
        let catalog = Templates::load(&root.0)?.view();
        assert!(catalog.active.starts_with("portable:"));
        let mut launch =
            LaunchOptions { template: catalog.active.clone(), base: "local-dev".into(), ..Default::default() };
        launch.validate(provider)?;
        let recipe = catalog.resolve(&mut launch)?.unwrap();
        assert_eq!(launch.template, "local-dev");
        assert!(launch.base.is_empty());
        assert!(recipe.tools);
        assert_eq!(recipe.packages, ["git", "jq"]);
        launch.base = "portable:nested".into();
        assert!(launch.validate(provider).is_err());
        assert_eq!(state.lock().unwrap().snapshots, 1);
        assert!(catalog.draft.is_none());
    }
    Ok(())
}

#[tokio::test]
async fn agent37_reconciles_external_deletions_without_losing_other_templates() {
    use crate::agent37::{Resources, fake::FakeAgent37};
    let root = Temp(temp_dir("external-delete"));
    let templates = Templates::load(&root.0).unwrap();
    let fake = FakeAgent37::start().await;
    let client = fake.client();
    let id = fake.add_instance("agent37-ubuntu", Resources { cpu: 2, memory: 4, disk: 10 }, json!({})).id;
    let mut data = Catalog::default();
    for name in ["t337-base", "a3dock-base", "portable:tools"] {
        let portable = name.starts_with("portable:");
        if !portable {
            client.snapshot(&id, name, None).await.unwrap();
        }
        data.images.push(Image {
            name: name.into(),
            reference: name.into(),
            saved_at: 0,
            source: None,
            meter: None,
            recipe: None,
            portable,
        });
    }
    data.select("a3dock-base".into()).unwrap();
    templates.commit(&data).unwrap();
    client.delete_template("t337-base").await.unwrap();
    fake.fail_next(axum::http::Method::GET, "/templates/t337-base", 403, "forbidden");
    assert!(templates.reconcile_agent37(&client).await.is_err());
    assert!(templates.view() == data);
    assert!(templates.reconcile_agent37(&client).await.unwrap());
    data.images.remove(0);
    assert!(Templates::load(&root.0).unwrap().view() == data);
    client.delete_template("a3dock-base").await.unwrap();
    assert!(templates.reconcile_agent37(&client).await.unwrap());
    let saved = Templates::load(&root.0).unwrap().view();
    assert!(saved.active.is_empty());
    assert_eq!(saved.images.len(), 1);
    assert!(saved.images[0].portable);
}
