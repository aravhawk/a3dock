//! The Agent37 API key, kept in the macOS Keychain (Windows: the Credential Manager) under the
//! service `dev.t337.app`. Elsewhere, as on a Linux dev box with no secret service, a 0600 file
//! in the app data dir. The key is never logged, and errors never carry it.

use anyhow::{Context, Result};
use std::path::{Path, PathBuf};

/// The app's identifier: the Keychain service, and the app data dir's name.
pub const SERVICE: &str = "dev.t337.app";
#[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
const ACCOUNT: &str = "agent37-api-key";
/// The fallback file's name in the app data dir.
#[cfg_attr(any(target_os = "macos", windows), allow(dead_code))]
const FILE: &str = "agent37-api-key";
/// Overrides the stored key, for tests and the `tunnel` subcommand run by hand.
pub const KEY_ENV: &str = "T337_AGENT37_KEY";

/// Tauri's `app_data_dir()` for this app, for code that runs without Tauri (the `tunnel`
/// subcommand): the platform data dir plus the identifier.
pub fn app_data_dir() -> Result<PathBuf> {
    Ok(dirs::data_dir().context("this system has no data folder")?.join(SERVICE))
}

/// Where the key is stored. `dir` is the app data dir, used where there is no keychain.
#[derive(Clone, Debug)]
pub struct KeyStore {
    #[cfg_attr(any(target_os = "macos", windows), allow(dead_code))]
    dir: PathBuf,
}

impl KeyStore {
    pub fn new(app_data_dir: &Path) -> Self {
        Self { dir: app_data_dir.to_owned() }
    }

    /// The key `T337_AGENT37_KEY` holds, else the stored one; None when there is neither.
    pub fn key(&self) -> Result<Option<String>> {
        match std::env::var(KEY_ENV) {
            Ok(key) if !key.trim().is_empty() => Ok(Some(key.trim().to_owned())),
            _ => self.load(),
        }
    }

    /// The stored key, if any.
    pub fn load(&self) -> Result<Option<String>> {
        imp::load(self).context("reading the Agent37 key")
    }

    /// Stores `key`, replacing any.
    pub fn save(&self, key: &str) -> Result<()> {
        imp::save(self, key.trim()).context("saving the Agent37 key")
    }

    /// Forgets the key; none stored counts as done.
    pub fn delete(&self) -> Result<()> {
        imp::delete(self).context("deleting the Agent37 key")
    }
}

#[cfg(any(target_os = "macos", windows))]
mod imp {
    use super::{KeyStore, ACCOUNT, SERVICE};
    use anyhow::Result;

    fn entry() -> Result<keyring::Entry> {
        Ok(keyring::Entry::new(SERVICE, ACCOUNT)?)
    }

    pub fn load(_: &KeyStore) -> Result<Option<String>> {
        match entry()?.get_password() {
            Ok(key) => Ok(Some(key)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    pub fn save(_: &KeyStore, key: &str) -> Result<()> {
        Ok(entry()?.set_password(key)?)
    }

    pub fn delete(_: &KeyStore) -> Result<()> {
        match entry()?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(e.into()),
        }
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
mod imp {
    use super::{KeyStore, FILE};
    use anyhow::{Context, Result};

    pub fn load(store: &KeyStore) -> Result<Option<String>> {
        match std::fs::read_to_string(store.dir.join(FILE)) {
            Ok(key) if key.trim().is_empty() => Ok(None),
            Ok(key) => Ok(Some(key.trim().to_owned())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    pub fn save(store: &KeyStore, key: &str) -> Result<()> {
        std::fs::create_dir_all(&store.dir).with_context(|| format!("creating {}", store.dir.display()))?;
        crate::store::write_private(&store.dir.join(FILE), key.as_bytes())
    }

    pub fn delete(store: &KeyStore) -> Result<()> {
        match std::fs::remove_file(store.dir.join(FILE)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        }
    }
}

#[cfg(all(test, not(any(target_os = "macos", windows))))]
mod tests {
    use super::KeyStore;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn keeps_the_key_in_a_private_file() {
        let dir = std::env::temp_dir().join(format!("t337-keychain-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = KeyStore::new(&dir);
        assert_eq!(store.load().unwrap(), None);
        store.save(" sk_live_abc\n").unwrap();
        assert_eq!(store.load().unwrap().as_deref(), Some("sk_live_abc"));
        let mode = std::fs::metadata(dir.join(super::FILE)).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        store.save("sk_live_new").unwrap();
        assert_eq!(store.load().unwrap().as_deref(), Some("sk_live_new"));
        store.delete().unwrap();
        store.delete().unwrap();
        assert_eq!(store.load().unwrap(), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
