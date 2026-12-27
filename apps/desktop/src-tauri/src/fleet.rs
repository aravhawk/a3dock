//! One application model per account. Changing the visible account never tears down a
//! proxy, watchdog, in-flight create, or cost monitor belonging to another account.
use crate::{app::App, cloud::{Profile, Profiles}, store::Store};
use anyhow::{ensure, Context, Result};
use std::{collections::{BTreeMap,HashSet}, path::Path, sync::{Arc,Mutex}};

#[derive(Default)]
pub struct Fleet {
    running: Mutex<Running>,
    ports: Arc<Mutex<HashSet<u16>>>,
}

#[derive(Default)]
struct Running {
    profiles: Profiles,
    apps: BTreeMap<String,Arc<App>>,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize)]
#[serde(rename_all="camelCase")]
pub struct AccountView {
    pub profile: Profile,
    pub machines: usize,
    pub awake: usize,
    pub warnings: usize,
    pub ready: bool,
}

impl Fleet {
    pub fn load(&self, root:&Path) -> Result<()> {
        let profiles=Profiles::load(root)?;
        // Ports ever paired with T3 cannot be reused, even after disconnecting an account.
        let mut reserved=HashSet::new();
        for profile in &profiles.accounts {
            let state=Store::new(&profile.dir(root)?).load()?;
            for port in state.retired_ports.into_iter().chain(state.machines.into_iter().map(|m|m.local_port)) {
                ensure!(reserved.insert(port),"Local port {port} is already assigned to another machine.");
            }
        }
        self.ports.lock().unwrap().extend(reserved);
        self.running.lock().unwrap().profiles=profiles;
        Ok(())
    }

    pub fn ports(&self) -> Arc<Mutex<HashSet<u16>>> {self.ports.clone()}

    pub fn profiles(&self) -> Profiles {self.running.lock().unwrap().profiles.clone()}

    pub fn active(&self) -> Option<Profile> {self.running.lock().unwrap().profiles.selected().cloned()}

    pub fn accounts(&self) -> Vec<AccountView> {
        let state=self.running.lock().unwrap();
        state.profiles.enabled().map(|profile| {
            let app=state.apps.get(&profile.id());
            let machines=app.map(|app|app.machines()).unwrap_or_default();
            let awake=machines.iter().filter(|m|matches!(m.power(),crate::machine::Power::Starting|crate::machine::Power::Running)).count();
            let warnings=machines.iter().filter(|m|m.sleep_warning().is_some() || m.budget_warning().is_some()).count();
            AccountView { profile:profile.clone(), machines:machines.len(), awake, warnings, ready:app.is_some() }
        }).collect()
    }

    pub fn app(&self, account:Option<&str>) -> Result<Arc<App>> {
        let state=self.running.lock().unwrap();
        let id=account.or(state.profiles.active.as_deref()).context("Choose a provider account first.")?;
        state.apps.get(id).cloned().context("Connect this provider account in Settings first.")
    }

    pub fn insert(&self, profile:&Profile, app:Arc<App>) {
        self.running.lock().unwrap().apps.insert(profile.id(),app);
    }

    pub fn stop(&self, id:&str) {
        if let Some(app)=self.running.lock().unwrap().apps.remove(id) {
            app.save();
            app.shutdown();
        }
    }

    pub fn commit(&self, root:&Path, profiles:Profiles) -> Result<()> {
        profiles.save(root)?;
        self.running.lock().unwrap().profiles=profiles;
        Ok(())
    }
}
