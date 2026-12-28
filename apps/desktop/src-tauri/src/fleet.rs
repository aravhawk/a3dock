//! One application model per account. Changing the visible account never tears down a
//! proxy, watchdog, in-flight create, or cost monitor belonging to another account.
use crate::{
    app::App,
    cloud::{Profile, Profiles},
    store::Store,
};
use anyhow::{Context, Result, ensure};
use std::{
    collections::{BTreeMap, HashSet},
    path::Path,
    sync::{Arc, Mutex},
};

#[derive(Default)]
pub struct Fleet {
    running: Mutex<Running>,
    ports: Arc<Mutex<HashSet<u16>>>,
}

#[derive(Default)]
struct Running {
    profiles: Profiles,
    apps: BTreeMap<String, Arc<App>>,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountView {
    pub profile: Profile,
    pub machines: usize,
    pub awake: usize,
    pub warnings: usize,
    pub ready: bool,
}

impl Fleet {
    pub fn load(&self, root: &Path) -> Result<()> {
        let mut profiles = Profiles::load(root)?;
        // Ports ever paired with T3 cannot be reused, even after disconnecting an account.
        let mut reserved = HashSet::new();
        for profile in &profiles.accounts {
            let state = Store::new(&profile.dir(root)?).load()?;
            if profile == &Profile::legacy() && profiles.start_at_login.is_none() {
                profiles.start_at_login = Some(state.settings.start_at_login);
            }
            for port in state.retired_ports.into_iter().chain(state.machines.into_iter().map(|m| m.local_port)) {
                ensure!(reserved.insert(port), "Local port {port} is already assigned to another machine.");
            }
        }
        self.ports.lock().unwrap().extend(reserved);
        self.running.lock().unwrap().profiles = profiles;
        Ok(())
    }

    pub fn ports(&self) -> Arc<Mutex<HashSet<u16>>> {
        self.ports.clone()
    }

    pub fn profiles(&self) -> Profiles {
        self.running.lock().unwrap().profiles.clone()
    }

    pub fn start_at_login(&self) -> bool {
        self.running.lock().unwrap().profiles.start_at_login.unwrap_or(true)
    }

    pub fn active(&self) -> Option<Profile> {
        self.running.lock().unwrap().profiles.selected().cloned()
    }

    pub fn accounts(&self) -> Vec<AccountView> {
        let state = self.running.lock().unwrap();
        state
            .profiles
            .enabled()
            .map(|profile| {
                let app = state.apps.get(&profile.id());
                let machines = app.map(|app| app.machines()).unwrap_or_default();
                let (draft_awake, draft_warning) = app.map(|app| app.templates.billing_status()).unwrap_or_default();
                let awake = usize::from(draft_awake)
                    + machines
                        .iter()
                        .filter(|m| {
                            matches!(
                                m.power(),
                                crate::machine::Power::Starting
                                    | crate::machine::Power::Running
                                    | crate::machine::Power::Stopping
                            )
                        })
                        .count();
                let warnings = usize::from(draft_warning)
                    + machines.iter().filter(|m| m.sleep_warning().is_some() || m.budget_warning().is_some()).count();
                AccountView { profile: profile.clone(), machines: machines.len(), awake, warnings, ready: app.is_some() }
            })
            .collect()
    }

    pub fn app(&self, account: Option<&str>) -> Result<Arc<App>> {
        let state = self.running.lock().unwrap();
        let id = account.or(state.profiles.active.as_deref()).context("Choose a provider account first.")?;
        state.apps.get(id).cloned().context("Connect this provider account in Settings first.")
    }

    /// Reject delayed actions from a previous selection or a replaced credential,
    /// even when both providers use the same machine ID.
    pub fn connected(&self, connection: &str) -> Result<Arc<App>> {
        let app = self.app(None)?;
        ensure!(app.connection == connection, "The connection changed. Choose the machine or template again.");
        Ok(app)
    }

    pub fn insert(&self, profile: &Profile, app: Arc<App>) {
        self.running.lock().unwrap().apps.insert(profile.id(), app);
    }

    pub fn stop(&self, id: &str) {
        if let Some(app) = self.running.lock().unwrap().apps.remove(id) {
            app.save();
            app.shutdown();
        }
    }

    pub fn commit(&self, root: &Path, profiles: Profiles) -> Result<()> {
        profiles.save(root)?;
        self.running.lock().unwrap().profiles = profiles;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{cloud::ProviderId, store::State};

    #[test]
    fn old_and_disconnected_accounts_keep_their_ports_across_restarts() {
        struct Root(std::path::PathBuf);
        impl Drop for Root {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let root = Root(crate::machine::tests::temp_dir("fleet-ports"));
        let legacy = Profile::legacy();
        let boat = Profile { provider: ProviderId::Boat, ..Profile::legacy() };
        let fleet = Fleet::default();
        let original = br#"{"settings":{"startAtLogin":false},"retiredPorts":[47731]}"#;
        std::fs::create_dir_all(&root.0).unwrap();
        std::fs::write(root.0.join("state.json"), original).unwrap();
        fleet.load(&root.0).unwrap();
        assert_eq!(fleet.active().unwrap(), legacy);
        let old = Store::new(&root.0).load().unwrap();
        assert!(!old.settings.start_at_login);
        assert_eq!(old.settings.idle_minutes, 3);
        assert!(old.settings.sleep_on_limit && !old.settings.limited());
        let mut profiles = fleet.profiles();
        profiles.select(boat.clone()).unwrap();
        profiles.disconnect(&legacy.id());
        let store = Store::new(&boat.dir(&root.0).unwrap());
        store.save(&State { retired_ports: vec![47732], ..Default::default() }).unwrap();
        fleet.commit(&root.0, profiles).unwrap();

        let next = Fleet::default();
        next.load(&root.0).unwrap();
        assert_eq!(next.active(), Some(boat));
        assert!(!next.start_at_login());
        assert_eq!(next.accounts().len(), 1);
        assert_eq!(*next.ports().lock().unwrap(), HashSet::from([47731, 47732]));
        assert_eq!(std::fs::read(root.0.join("state.json")).unwrap(), original);
        // Refuse a conflicting import before it could serve one account on another's origin.
        store.save(&State { retired_ports: vec![47731], ..Default::default() }).unwrap();
        assert!(Fleet::default().load(&root.0).is_err());
    }
}
