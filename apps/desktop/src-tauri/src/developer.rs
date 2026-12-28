//! Opt-in developer settings for future machines. Each selection is bound to the
//! exact provider account, credential identity, and image the user approved. Keys
//! never go into image layers, launch options, UI state, MCP, argv, or log fields.
use crate::{
    app::App,
    fleet::Fleet,
    keychain::KeyStore,
    machine::{MachineRuntime, provision},
    store::write_private,
};
use anyhow::{Context, Result, ensure};
use base64::Engine;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    time::Duration,
};

const INSTALLER: &str = include_str!("machine/developer.mjs");

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Enrollment {
    identity: String,
    settings: Settings,
}

/// Deliberately no Debug, no general path input, and no arbitrary env names.
#[derive(Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct Settings {
    claude_key: String,
    codex_key: String,
    github_token: String,
    git_name: String,
    git_email: String,
    public_key: String,
    sign_commits: bool,
}

fn public_key(text: &str) -> Result<String> {
    let mut parts = text.split_ascii_whitespace();
    let kind = parts.next().unwrap_or_default();
    let data = parts.next().unwrap_or_default();
    ensure!(
        matches!(kind, "ssh-ed25519" | "ssh-rsa" | "ecdsa-sha2-nistp256" | "ecdsa-sha2-nistp384" | "ecdsa-sha2-nistp521")
            && data.len() <= 8192
            && !text.trim().contains(['\r', '\n']),
        "Paste one OpenSSH public key from a .pub file."
    );
    let binary = base64::engine::general_purpose::STANDARD.decode(data).context("The public key is malformed.")?;
    ensure!(
        binary.len() >= kind.len() + 4 + 32
            && binary[..4] == (kind.len() as u32).to_be_bytes()
            && &binary[4..4 + kind.len()] == kind.as_bytes(),
        "The public key does not match its type."
    );
    Ok(format!("{kind} {data}"))
}

impl Settings {
    fn validate(&mut self) -> Result<()> {
        for value in [&self.claude_key, &self.codex_key, &self.github_token] {
            ensure!(
                value.len() <= 4096 && value.bytes().all(|b| b.is_ascii_graphic()),
                "Paste each API key on a single line without spaces."
            );
        }
        for value in [&self.git_name, &self.git_email] {
            ensure!(value.len() <= 256 && !value.contains(char::is_control), "Enter a valid Git name and email.");
        }
        ensure!(self.git_name.is_empty() == self.git_email.is_empty(), "Enter both your Git name and email.");
        if !self.public_key.is_empty() {
            self.public_key = public_key(&self.public_key)?;
        }
        ensure!(
            !self.tools().is_empty() || !self.git_name.is_empty() || !self.public_key.is_empty(),
            "Choose at least one setting to sync."
        );
        Ok(())
    }

    fn tools(&self) -> Vec<&'static str> {
        let mut tools = vec![];
        if !self.claude_key.is_empty() {
            tools.push("claude");
        }
        if !self.codex_key.is_empty() {
            tools.push("codex");
        }
        if !self.github_token.is_empty() {
            tools.push("gh");
        }
        if self.sign_commits {
            tools.push("ssh-keygen");
        }
        tools
    }

    pub async fn apply(&self, m: &MachineRuntime) -> Result<()> {
        let id = m.id();
        let cloud = m.provider();
        let tools = self.tools();
        if !tools.is_empty() {
            let result = cloud.exec(&id, &format!("/root/.a3dock/tools.sh install {}", tools.join(" "))).await?;
            ensure!(result.success(), "Could not install the selected developer tools on this image.");
        }
        // Redirection is disabled by Shared::edge_http. Only an authenticated edge
        // or an owned OpenSSH tunnel can receive a profile.
        let route = m.route(provision::WATCHDOG_PORT)?;
        let origin = url::Url::parse(&route.url)?;
        ensure!(
            origin.scheme() == "https"
                || (cloud.id() == crate::cloud::ProviderId::Ssh && origin.host_str() == Some("127.0.0.1")),
            "Developer settings require HTTPS or the private SSH tunnel."
        );
        cloud.upload(&id, INSTALLER.as_bytes(), "/root/.a3dock/developer.mjs", 0o600).await?;
        let request = m
            .edge(reqwest::Method::POST, provision::WATCHDOG_PORT, "/developer")?
            .header(m.auth_header(), format!("Bearer {}", m.record().watchdog_secret))
            .timeout(Duration::from_secs(110))
            .json(self);
        ensure!(
            request.send().await.is_ok_and(|response| response.status() == reqwest::StatusCode::NO_CONTENT),
            "Could not apply the selected developer settings. Check the API keys and permissions for this template."
        );
        if !self.claude_key.is_empty() || !self.codex_key.is_empty() || !self.github_token.is_empty() {
            ensure!(
                cloud.exec(&id, "/root/.a3dock/boot.sh restart-t3").await?.success(),
                "T3 could not load the new developer settings."
            );
        }
        Ok(())
    }
}

#[derive(PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Target {
    account: String,
    reference: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Choice {
    target: Target,
    name: String,
    enabled: bool,
}

struct Binding {
    marker: PathBuf,
    key: KeyStore,
}

impl Binding {
    fn new(dir: &Path, account: &str, reference: &str) -> Self {
        let id = crate::app::key_id(&format!("developer\0{account}\0{reference}"));
        let dir = dir.join("developer");
        Self { marker: dir.join(format!("{id}.selected")), key: KeyStore::developer(&dir, &id) }
    }

    fn enabled(&self, identity: &str) -> bool {
        std::fs::read_to_string(&self.marker).is_ok_and(|v| v == identity)
    }

    fn load(&self, identity: &str) -> Result<Option<Settings>> {
        if !self.enabled(identity) {
            return Ok(None);
        }
        let raw = self.key.load()?.context("The selected developer profile is missing. Sync this template again.")?;
        let mut enrollment: Enrollment =
            serde_json::from_str(&raw).map_err(|_| anyhow::anyhow!("Sync your developer settings again."))?;
        ensure!(enrollment.identity == identity, "The credential changed. Reconnect this template in Settings.");
        enrollment.settings.validate()?;
        Ok(Some(enrollment.settings))
    }

    fn set(&self, identity: &str, settings: Option<&Settings>) -> Result<()> {
        if let Some(settings) = settings {
            let value = serde_json::to_string(&serde_json::json!({"identity":identity,"settings":settings}))?;
            self.key.save(&value)?;
            write_private(&self.marker, identity.as_bytes())?;
        } else {
            self.key.delete()?;
            if self.marker.try_exists()? {
                std::fs::remove_file(&self.marker)?;
            }
        }
        Ok(())
    }
}

pub fn clear(dir: &Path) -> Result<()> {
    let dir = dir.join("developer");
    if !dir.try_exists()? {
        return Ok(());
    }
    for entry in std::fs::read_dir(&dir)? {
        let marker = entry?.path();
        if marker.extension().is_some_and(|s| s == "selected")
            && let Some(id) = marker.file_stem().and_then(|s| s.to_str())
            && id.len() == 16
            && id.bytes().all(|b| b.is_ascii_hexdigit())
        {
            KeyStore::developer(&dir, id).delete()?;
            std::fs::remove_file(marker)?;
        }
    }
    Ok(())
}

impl App {
    fn binding(&self, reference: &str) -> Binding {
        Binding::new(&self.data_dir, &self.profile.id(), reference)
    }

    pub(crate) fn developer_settings(&self, reference: &str) -> Result<Option<Settings>> {
        self.binding(reference).load(&self.credential_id)
    }

    fn choices(&self) -> Vec<Choice> {
        let choice = |reference: String, name: String| Choice {
            enabled: self.binding(&reference).enabled(&self.credential_id),
            target: Target { account: self.profile.id(), reference },
            name,
        };
        let mut choices = Vec::new();
        if let Some(template) = self.template() {
            choices.push(choice(template.snapshot_id, "Base environment".into()));
        }
        choices.extend(self.templates.view().images.into_iter().map(|i| choice(i.reference, i.name)));
        choices.push(choice(
            String::new(),
            if self.provider().id() == crate::cloud::ProviderId::Ssh {
                "Dedicated SSH host".into()
            } else {
                "Default image".into()
            },
        ));
        choices
    }
}

impl Fleet {
    pub fn developer_targets(&self) -> Vec<Choice> {
        self.accounts()
            .into_iter()
            .filter_map(|a| self.app(Some(&a.profile.id())).ok())
            .flat_map(|app| app.choices())
            .collect()
    }

    pub fn sync_developer(&self, targets: Vec<Target>, mut settings: Option<Settings>) -> Result<usize> {
        if let Some(config) = &mut settings {
            config.validate()?;
        }
        let choices: HashSet<_> = self.developer_targets().into_iter().map(|c| c.target).collect();
        let targets: HashSet<_> = targets.into_iter().collect();
        ensure!(!targets.is_empty() && targets.is_subset(&choices), "Choose a connected account and a saved template.");
        let mut success = 0;
        for target in targets {
            let app = self.app(Some(&target.account))?;
            app.binding(&target.reference).set(&app.credential_id, settings.as_ref()).with_context(|| {
                format!("Updated {success} destinations. Check Keychain access for {} and retry.", target.account)
            })?;
            success += 1;
        }
        Ok(success)
    }
}

/// Only the two identity fields the user chose to import. Never read signing
/// secrets, credentials, helper commands or the contents of CLI config folders.
pub async fn git_identity() -> [String; 2] {
    async fn read(field: &str) -> String {
        crate::process::command("git")
            .args(["config", "--global", "--get", field])
            .output()
            .await
            .ok()
            .filter(|output| output.status.success())
            .map(|output| String::from_utf8_lossy(&output.stdout).trim().into())
            .unwrap_or_default()
    }
    [read("user.name").await, read("user.email").await]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allowlist_rejects_unselected_paths_and_non_public_keys() {
        assert!(serde_json::from_str::<Settings>(r#"{"path":"/tmp/credentials"}"#).is_err());
        assert!(public_key("-----BEGIN OPENSSH PRIVATE KEY-----").is_err());
        assert!(public_key("command=\"example\" ssh-ed25519 AAA").is_err());
        assert!(Settings { github_token: "a\nb".into(), ..Default::default() }.validate().is_err());
        assert!(Settings { git_name: "Name".into(), ..Default::default() }.validate().is_err());
        let mut settings = Settings { codex_key: "example".into(), sign_commits: true, ..Default::default() };
        settings.validate().unwrap();
        assert_eq!(settings.tools(), ["codex", "ssh-keygen"]);
    }

    #[cfg(not(any(target_os = "macos", windows)))]
    #[test]
    fn opt_in_is_bound_to_image_provider_and_account_and_revocable() {
        let root = std::env::temp_dir().join(format!("developer-{}", crate::proxy::auth::random_token()));
        struct Cleanup(PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = Cleanup(root.clone());
        let binding = Binding::new(&root, "boat/main", "base");
        let profile = Settings { github_token: "example".into(), ..Default::default() };
        assert!(!binding.enabled("a"));
        binding.set("a", Some(&profile)).unwrap();
        assert!(binding.load("new-key").unwrap().is_none());
        assert!(Binding::new(&root, "boat/main", "").load("a").unwrap().is_none());
        assert!(Binding::new(&root, "boat/other", "base").load("a").unwrap().is_none());
        assert_eq!(binding.load("a").unwrap().unwrap().github_token, "example");
        assert_eq!(std::fs::read_to_string(&binding.marker).unwrap(), "a");
        clear(&root).unwrap();
        assert!(binding.load("a").unwrap().is_none());
        assert!(binding.key.load().unwrap().is_none());
    }
}
