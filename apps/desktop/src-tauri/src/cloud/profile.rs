//! Only routing information lives here. A profile never carries credentials in UI or disk JSON.
use super::ProviderId;
use crate::{branding, store::write_private};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Profile {
    pub provider: ProviderId,
    #[serde(default = "default_account")]
    pub account: String,
    /// An E2B-compatible control plane. Never reuse a stored key for a changed origin.
    #[serde(default)]
    pub endpoint: String,
    /// Vercel project id, Blaxel workspace, or the user's trusted SSH host alias.
    #[serde(default)]
    pub workspace: String,
}

fn default_account() -> String {
    "default".into()
}

impl Profile {
    pub fn legacy() -> Self {
        Self {
            provider: ProviderId::Agent37,
            account: default_account(),
            endpoint: String::new(),
            workspace: String::new(),
        }
    }

    pub fn validate(&self) -> Result<()> {
        let slug = |s: &str| {
            !s.is_empty() && s.len() <= 64 && s.bytes().all(|c| c.is_ascii_alphanumeric() || b"_-".contains(&c))
        };
        ensure!(
            slug(&self.account) && self.account == self.account.to_ascii_lowercase(),
            "Use lowercase letters, numbers, _ or - for the account name."
        );
        ensure!(
            self.endpoint.is_empty() || self.provider == ProviderId::E2b,
            "This provider has a fixed API endpoint."
        );
        if !self.endpoint.is_empty() {
            super::http::origin(&self.endpoint)?;
        }
        match self.provider {
            ProviderId::Ssh => ensure!(
                self.workspace.len() <= 253
                    && self.workspace.starts_with(|c: char| c.is_ascii_alphanumeric())
                    && self.workspace.bytes().all(|c| c.is_ascii_alphanumeric() || b".-_".contains(&c)),
                "Enter a host alias from your SSH config, without flags or a username."
            ),
            ProviderId::Blaxel | ProviderId::Vercel => {
                ensure!(slug(&self.workspace), "Enter the provider workspace or project ID.")
            }
            _ => ensure!(self.workspace.is_empty(), "Unexpected workspace."),
        }
        Ok(())
    }

    /// A refresh of the same OAuth login preserves template enrollment. For
    /// host aliases no provider key ever enters the app.
    pub fn credential_id(&self, credential: &str) -> String {
        let identity = match self.provider {
            ProviderId::Ssh => self.workspace.clone(),
            ProviderId::Instabox => super::oauth::identity(credential),
            _ => credential.to_owned(),
        };
        crate::app::key_id(&identity)
    }

    pub fn id(&self) -> String {
        format!("{}/{}", self.provider.as_str(), self.account)
    }

    pub fn dir(&self, root: &Path) -> Result<PathBuf> {
        self.validate()?;
        if self == &Self::legacy() { Ok(root.to_owned()) } else { Ok(root.join("accounts").join(self.id())) }
    }

    pub fn key_name(&self) -> Result<String> {
        self.validate()?;
        if self == &Self::legacy() {
            Ok(branding::LEGACY_ACCOUNT.to_owned())
        } else {
            Ok(format!("{}-{}-credential", self.provider.as_str(), self.account))
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Profiles {
    /// A single login item serves every account. Older state stored this setting
    /// directly in the original Agent37 workspace.
    #[serde(default)]
    pub start_at_login: Option<bool>,
    pub active: Option<String>,
    pub accounts: Vec<Profile>,
    #[serde(default)]
    pub disconnected: std::collections::BTreeSet<String>,
}

impl Profiles {
    pub fn load(root: &Path) -> Result<Self> {
        let bytes = match std::fs::read(root.join(branding::PROFILE_FILE)) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                // Version zero used the root directory and a single Keychain item.
                let profile = Profile::legacy();
                return Ok(Self { active: Some(profile.id()), accounts: vec![profile], ..Self::default() });
            }
            Err(e) => return Err(e.into()),
        };
        let profiles: Self = serde_json::from_slice(&bytes).context("reading provider accounts")?;
        let mut ids = std::collections::HashSet::new();
        for p in &profiles.accounts {
            p.validate()?;
            ensure!(ids.insert(p.id()), "Duplicate account.");
        }
        ensure!(profiles.active.as_ref().is_none_or(|id| ids.contains(id)), "Missing active account.");
        Ok(profiles)
    }

    pub fn enabled(&self) -> impl Iterator<Item = &Profile> {
        self.accounts.iter().filter(|p| !self.disconnected.contains(&p.id()))
    }

    pub fn disconnect(&mut self, id: &str) {
        self.disconnected.insert(id.into());
        if self.active.as_deref() == Some(id) {
            let first = self.enabled().next().map(Profile::id);
            self.active = first;
        }
    }

    pub fn selected(&self) -> Option<&Profile> {
        self.enabled().find(|p| Some(p.id()) == self.active)
    }

    pub fn select(&mut self, p: Profile) -> Result<()> {
        p.validate()?;
        if let Some(old) = self.accounts.iter().find(|a| a.id() == p.id()) {
            ensure!(old == &p, "Use a new account name when changing the API endpoint, workspace or SSH host.");
        } else {
            self.accounts.push(p.clone());
        }
        self.disconnected.remove(&p.id());
        self.active = Some(p.id());
        Ok(())
    }

    pub fn save(&self, root: &Path) -> Result<()> {
        std::fs::create_dir_all(root)?;
        write_private(&root.join(branding::PROFILE_FILE), &serde_json::to_vec_pretty(self)?)
    }
}
