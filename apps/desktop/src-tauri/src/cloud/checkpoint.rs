//! Disk-backed sessions for a provider whose sandbox ID changes on cold boot.
//! The original ID remains the machine's identity (pairings, proxy, costs and drafts).
//! Commit an independently usable image *before* ending any session. A failed
//! write or snapshot leaves the running sandbox alone.
use super::*;
use crate::store::write_private;
use std::path::{Path, PathBuf};

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub(super) struct Session {
    pub tag: String,
    pub app: String,
    pub cpu: u32,
    pub memory: u32,
    pub gpu: String,
    pub current: Option<String>,
    pub image: Option<String>,
    // Only snapshots taken for sleep. Never collect a launch image or a saved template.
    #[serde(default)]
    pub retired: Vec<String>,
    pub slept_at: Option<i64>,
    #[serde(default)]
    pub restoring: bool,
}

impl Session {
    pub fn new(request: &Launch<'_>, id: &str) -> Self {
        Self {
            tag: request.tag.into(),
            app: request.app.into(),
            cpu: request.resources.cpu,
            memory: request.resources.memory,
            gpu: request.options.gpu.clone(),
            current: Some(id.into()),
            image: None,
            retired: vec![],
            slept_at: None,
            restoring: false,
        }
    }

    pub fn labels(&self) -> Value {
        json!({"app":self.app, "machine":self.tag})
    }

    pub fn owns(&self, vm: &Instance) -> bool {
        vm.belongs_to(&self.app) && vm.meta("machine") == Some(&self.tag)
    }

    pub fn describe(&self, id: &str, observed: Option<Instance>) -> Result<Option<Instance>> {
        let mut vm = if let Some(mut vm) = observed {
            ensure!(
                self.current.as_ref() == Some(&vm.id) && self.owns(&vm),
                "The session does not belong to this machine."
            );
            vm.id = id.into();
            vm
        } else if self.current.is_none() && self.image.is_none() && !self.retired.is_empty() {
            // A deletion is only complete once the provider confirms image cleanup.
            bail!("Waiting for Modal to remove the sleep snapshots.");
        } else if self.image.is_some() {
            let mut vm = machine(id, Status::Stopped, &self.labels())?;
            vm.slept_at = self.slept_at;
            vm
        } else {
            return Ok(None);
        };
        vm.resources.cpu = self.cpu;
        vm.resources.memory = self.memory;
        Ok(Some(vm))
    }
}

pub(super) struct Sessions {
    path: PathBuf,
    data: RwLock<HashMap<String, Session>>,
    // Changes to one machine must never block another machine's status or exec.
    locks: std::sync::Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

impl Sessions {
    pub fn load(dir: &Path) -> Result<Self> {
        let path = dir.join("sessions.json");
        let data = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).context("Reading saved sandbox sessions")?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => HashMap::new(),
            Err(e) => return Err(e.into()),
        };
        Ok(Self { path, data: RwLock::new(data), locks: Default::default() })
    }

    pub async fn lock(&self, id: &str) -> tokio::sync::OwnedMutexGuard<()> {
        let lock = self.locks.lock().unwrap().entry(id.into()).or_default().clone();
        lock.lock_owned().await
    }

    pub fn get(&self, id: &str) -> Option<Session> {
        self.data.read().unwrap().get(id).cloned()
    }

    pub fn list(&self) -> HashMap<String, Session> {
        self.data.read().unwrap().clone()
    }

    pub fn physical(&self, id: &str) -> Result<String> {
        match self.get(id) {
            Some(session) => session.current.context("Wake this machine before opening its session."),
            None => Ok(id.to_owned()),
        }
    }

    /// A poll may race a stop, restore or delete. Publish a newly observed ID
    /// only if it still corresponds to the same outstanding request.
    pub fn observe(&self, id: &str, session: &Session, vm: Instance) -> Result<Option<Instance>> {
        if !session.restoring {
            return session.describe(id, Some(vm));
        }
        ensure!(
            session.owns(&vm) && session.current.as_ref().is_none_or(|s| s == &vm.id),
            "The restored session belongs to another machine."
        );
        let mut next = session.clone();
        next.current = Some(vm.id.clone());
        if vm.status == Status::Running {
            next.restoring = false;
            // The new session still uses this image. Release it once that session ends.
            next.retired.extend(next.image.take());
            next.slept_at = None;
        }
        if &next != session {
            let mut data = self.data.write().unwrap();
            ensure!(data.get(id) == Some(session), "The sandbox session changed. Refresh its status.");
            self.commit(&mut data, id, Some(&next))?;
        }
        next.describe(id, Some(vm))
    }

    pub fn save(&self, id: &str, session: Option<&Session>) -> Result<()> {
        self.commit(&mut self.data.write().unwrap(), id, session)
    }

    fn commit(&self, data: &mut HashMap<String, Session>, id: &str, session: Option<&Session>) -> Result<()> {
        let mut next = data.clone();
        match session {
            Some(row) => {
                next.insert(id.into(), row.clone());
            }
            None => {
                next.remove(id);
            }
        }
        std::fs::create_dir_all(self.path.parent().unwrap())?;
        write_private(&self.path, &serde_json::to_vec(&next)?)?;
        *data = next;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn restore_preserves_identity_and_refuses_someone_elses_session() {
        let mut session = Session {
            tag: "tag".into(),
            app: "app".into(),
            cpu: 2,
            memory: 4,
            gpu: String::new(),
            current: Some("sb-first".into()),
            image: None,
            retired: vec![],
            slept_at: None,
            restoring: false,
        };
        assert!(session.describe("sb-first", None).unwrap().is_none());
        session.image = Some("image:im-saved".into());
        session.slept_at = Some(123);
        let vm = session.describe("sb-first", None).unwrap().unwrap();
        assert_eq!(vm.status, Status::Stopped);
        assert_eq!(vm.slept_at, Some(123));
        session.current = Some("sb-second".into());
        let vm = machine("sb-second", Status::Running, &session.labels()).unwrap();
        assert_eq!(session.describe("sb-first", Some(vm)).unwrap().unwrap().id, "sb-first");
        for vm in [
            machine("sb-other", Status::Running, &session.labels()).unwrap(),
            machine("sb-second", Status::Running, &json!({"machine":"other"})).unwrap(),
        ] {
            assert!(session.describe("sb-first", Some(vm)).is_err());
        }
    }
}
