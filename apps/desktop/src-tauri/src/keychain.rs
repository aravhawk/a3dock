//! Provider credentials, kept in the macOS Keychain (Windows: the Credential Manager) under the
//! service `dev.aravjain.a3dock`. Elsewhere, as on a Linux dev box with no secret service, a 0600 file
//! in the app data dir. The key is never logged, and errors never carry it.

use anyhow::{Context, Result};
use std::path::{Path, PathBuf};

pub use crate::branding::{KEY_ENV, SERVICE};
use crate::branding::LEGACY_ACCOUNT as FILE;
use crate::cloud::Profile;

/// Tauri's `app_data_dir()` for this app, for code that runs without Tauri (the `tunnel`
/// subcommand): the platform data dir plus the identifier.
pub fn app_data_dir() -> Result<PathBuf> {
    Ok(dirs::data_dir().context("this system has no data folder")?.join(SERVICE))
}

/// Where the key is stored. `dir` is the app data dir, used where there is no keychain.
#[derive(Clone, Debug)]
pub struct KeyStore {
    pub(crate) dir: PathBuf,
    account: String,
}

impl KeyStore {
    pub fn new(app_data_dir: &Path) -> Self {
        Self { dir: app_data_dir.to_owned(), account: FILE.into() }
    }

    pub fn for_profile(root: &Path, profile: &Profile) -> Result<Self> {
        Ok(Self { dir: profile.dir(root)?, account: profile.key_name()? })
    }

    pub(crate) fn developer(dir: &Path, account: &str) -> Self {
        Self { dir: dir.to_owned(), account: format!("{}-{account}", crate::branding::DEVELOPER_KEYS) }
    }

    /// The key `A3DOCK_AGENT37_KEY` holds, else the stored one; None when there is neither.
    pub fn key(&self) -> Result<Option<String>> {
        if self.account != FILE {
            return self.load();
        }
        match std::env::var(KEY_ENV) {
            Ok(key) if !key.trim().is_empty() => Ok(Some(key.trim().to_owned())),
            _ => self.load(),
        }
    }

    /// The stored key, if any.
    pub fn load(&self) -> Result<Option<String>> {
        imp::load(self).context("reading the provider credential")
    }

    /// Stores `key`, replacing any.
    pub fn save(&self, key: &str) -> Result<()> {
        imp::save(self, key.trim()).context("saving the provider credential")
    }

    /// Forgets the key; none stored counts as done.
    pub fn delete(&self) -> Result<()> {
        imp::delete(self).context("deleting the provider credential")
    }
}

// Exercise actual enrollment and revocation under the test directory without
// touching the signed-in user's OS keychain.
#[cfg(all(not(test), any(target_os = "macos", windows)))]
mod imp {
    use super::{KeyStore, SERVICE};
    use anyhow::Result;

    fn entry(store: &KeyStore) -> Result<keyring::Entry> {
        Ok(keyring::Entry::new(SERVICE, &store.account)?)
    }

    pub fn load(store: &KeyStore) -> Result<Option<String>> {
        match entry(store)?.get_password() {
            Ok(key) => Ok(Some(key)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    pub fn save(store: &KeyStore, key: &str) -> Result<()> {
        Ok(entry(store)?.set_password(key)?)
    }

    pub fn delete(store: &KeyStore) -> Result<()> {
        match entry(store)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(e.into()),
        }
    }
}

#[cfg(any(test, not(any(target_os = "macos", windows))))]
mod imp {
    use super::KeyStore;
    use anyhow::{Context, Result};

    pub fn load(store: &KeyStore) -> Result<Option<String>> {
        match std::fs::read_to_string(store.dir.join(&store.account)) {
            Ok(key) if key.trim().is_empty() => Ok(None),
            Ok(key) => Ok(Some(key.trim().to_owned())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    pub fn save(store: &KeyStore, key: &str) -> Result<()> {
        std::fs::create_dir_all(&store.dir).with_context(|| format!("creating {}", store.dir.display()))?;
        crate::store::write_private(&store.dir.join(&store.account), key.as_bytes())
    }

    pub fn delete(store: &KeyStore) -> Result<()> {
        match std::fs::remove_file(store.dir.join(&store.account)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::KeyStore;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn keeps_the_key_in_a_private_file() {
        let dir = std::env::temp_dir().join(format!("a3dock-keychain-{}", std::process::id()));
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
