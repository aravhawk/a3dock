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
        matches!(
            kind,
            "ssh-ed25519" | "ssh-rsa" | "ecdsa-sha2-nistp256" | "ecdsa-sha2-nistp384" | "ecdsa-sha2-nistp521"
        ) && data.len() <= 8192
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

#[derive(Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Target {
    account: String,
    reference: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    machine: Option<String>,
    /// Bound to this connection. Prevent a stale selection from addressing a
    /// reconnected account with an identical display name and image reference.
    connection: String,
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

    pub(crate) fn forget_developer(&self, reference: &str) -> Result<()> {
        let binding = self.binding(reference);
        if binding.marker.try_exists()? {
            binding.set(&self.credential_id, None)?;
        }
        Ok(())
    }

    pub(crate) fn developer_settings(&self, reference: &str) -> Result<Option<Settings>> {
        self.binding(reference).load(&self.credential_id)
    }

    fn choices(&self, include_machines: bool) -> Vec<Choice> {
        let choice = |reference: String, name: String| Choice {
            enabled: self.binding(&reference).enabled(&self.credential_id),
            target: Target {
                account: self.profile.id(),
                reference,
                machine: None,
                connection: self.connection.clone(),
            },
            name,
        };
        let mut choices = Vec::new();
        if let Some(template) = self.template() {
            choices.push(choice(template.snapshot_id, "Base environment".into()));
        }
        choices.extend(self.templates.view().images.into_iter().map(|i| choice(i.reference, i.name)));
        choices.push(choice(String::new(), "Default image".into()));
        if include_machines {
            for machine in self.machines() {
                if matches!(machine.power(), crate::machine::Power::Missing) {
                    continue;
                }
                let mut row = choice(String::new(), format!("Machine · {}", machine.record().name));
                row.enabled = false;
                row.target.machine = Some(machine.id());
                choices.push(row);
            }
        }
        choices
    }
}

impl Fleet {
    pub fn developer_targets(&self, include_machines: bool) -> Vec<Choice> {
        self.accounts()
            .into_iter()
            .filter_map(|a| self.app(Some(&a.profile.id())).ok())
            .flat_map(|app| app.choices(include_machines))
            .collect()
    }

    /// Transfer only the user's declared tools and, if explicitly selected, the
    /// existing Keychain enrollment. Native image IDs never leave their account.
    pub fn sync_template(&self, source: Target, targets: Vec<Target>, credentials: bool) -> Result<usize> {
        let choices: HashSet<_> = self.developer_targets(false).into_iter().map(|c| c.target).collect();
        let targets: HashSet<_> = targets.into_iter().collect();
        ensure!(
            choices.contains(&source)
                && !source.reference.is_empty()
                && !targets.is_empty()
                && targets.is_subset(&choices)
                && targets.iter().all(|t| t.account != source.account && t.reference.is_empty()),
            "The selection changed. Choose the source and destination accounts again."
        );
        let from = self.app(Some(&source.account))?;
        let mut image = from
            .templates
            .view()
            .images
            .into_iter()
            .find(|i| i.reference == source.reference)
            .context("Choose a saved template.")?;
        let recipe = image.recipe.as_ref().context("Save this older template again to record a setup recipe.")?;
        crate::recipe::Recipe::checked(recipe.tools, recipe.packages.clone())?;
        let enrollment = if credentials {
            Some(from.developer_settings(&source.reference)?.context("Set up developer sync on this template first.")?)
        } else {
            None
        };
        if !image.portable {
            let key = crate::app::key_id(&format!("template\0{}\0{}", source.account, source.reference));
            image.reference = format!("portable:{key}");
        }
        image.portable = true;
        image.source = None;
        image.meter = None;
        image.saved_at = chrono::Utc::now().timestamp();
        let mut failures = Vec::new();
        let mut count = 0;
        for target in targets {
            let app = self.app(Some(&target.account))?;
            let result = app.templates.import(image.clone()).and_then(|()| {
                if let Some(settings) = &enrollment {
                    app.binding(&image.reference).set(&app.credential_id, Some(settings))?;
                }
                Ok(())
            });
            app.shared.changed();
            if result.is_ok() {
                count += 1;
            } else {
                failures.push(target.account);
            }
        }
        ensure!(
            failures.is_empty(),
            "Synced {count} accounts. Check template and Keychain access on {} and retry.",
            failures.join(", ")
        );
        Ok(count)
    }

    /// The caller holds the connection-change lock. Provider credentials, CLI
    /// browser sessions and private SSH keys are never eligible as sources.
    pub async fn sync_developer(
        &self,
        targets: Vec<Target>,
        mut settings: Option<Settings>,
        source: Option<Target>,
    ) -> Result<usize> {
        let choices: HashSet<_> = self.developer_targets(true).into_iter().map(|c| c.target).collect();
        let mut seen = HashSet::new();
        let targets: Vec<_> = targets.into_iter().filter(|t| seen.insert(t.clone())).collect();
        ensure!(
            !targets.is_empty() && seen.is_subset(&choices),
            "The selection changed. Choose connected destinations again."
        );
        if let Some(source) = source {
            ensure!(
                settings.is_none() && source.machine.is_none() && choices.contains(&source),
                "Choose one saved profile."
            );
            let app = self.app(Some(&source.account))?;
            settings = Some(app.developer_settings(&source.reference)?.context("This profile is no longer enabled.")?);
        }
        if let Some(config) = &mut settings {
            config.validate()?;
        } else {
            ensure!(targets.iter().all(|t| t.machine.is_none()), "Disable sync only for saved profiles.");
        }
        let mut failures = Vec::new();
        let mut success = 0;
        for target in targets {
            let app = self.app(Some(&target.account))?;
            let result = if let Some(id) = &target.machine {
                let m = app.machines().into_iter().find(|m| m.id() == *id).context("Machine was removed.")?;
                let config = settings.as_ref().context("Choose a profile to apply.")?;
                m.apply_developer(config).await
            } else {
                app.binding(&target.reference).set(&app.credential_id, settings.as_ref())
            };
            if result.is_ok() {
                success += 1;
            } else {
                // Provider and keychain errors can include arbitrary remote text.
                failures.push(format!("{} · {}", target.account, target.machine.as_deref().unwrap_or("profile")));
            }
        }
        ensure!(
            failures.is_empty(),
            "Updated {success} destinations. Check Keychain access and wait for idle machines before retrying {}.",
            failures.join(", ")
        );
        Ok(success)
    }
}

impl MachineRuntime {
    async fn apply_developer(&self, config: &Settings) -> Result<()> {
        self.ensure_awake("applying selected developer settings").await?;
        let _guard = self.waking.lock().await;
        ensure!(self.power() == crate::machine::Power::Running && !self.is_stopping(), "Machine is stopping.");
        let status = self.watchdog_get("/status?fresh").await?;
        ensure!(
            crate::machine::resize::idle_for_resize(&status) && self.login_view().is_none(),
            "Wait for current work to finish before syncing."
        );
        self.kept_awake(config.apply(self)).await?;
        self.shared.changed();
        Ok(())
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

#[cfg(test)]
mod fleet_tests {
    use super::*;
    use crate::{
        app::Workspace,
        cloud::{LaunchOptions, Profile, ProviderId, ProviderRegistry},
        machine::tests::{desktop, temp_dir},
        templates::Action,
    };

    struct Root(PathBuf);
    impl Drop for Root {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn all_accounts_sync_replay_and_revoke_without_crossing_connections() {
        let root = Root(temp_dir("all-providers"));
        let fleet = Fleet::default();
        let mut profiles = fleet.profiles();
        for &provider in ProviderId::ALL {
            let workspace = match provider {
                ProviderId::Ssh => "fixture-host",
                ProviderId::Blaxel | ProviderId::Vercel => "fixture",
                _ => "",
            };
            let profile =
                Profile { provider, account: "work".into(), workspace: workspace.into(), endpoint: String::new() };
            let dir = profile.dir(&root.0).unwrap();
            std::fs::create_dir_all(&dir).unwrap();
            if provider == ProviderId::Modal {
                let catalog = serde_json::json!({
                    "active":"image:im-native","draft":null,
                    "images":[{"name":"Tools","savedAt":1,"reference":"image:im-native","meter":"source-only",
                        "recipe":{"tools":true,"packages":["jq"]}}]
                });
                write_private(&dir.join("templates.json"), &serde_json::to_vec(&catalog).unwrap()).unwrap();
            }
            let key = "example:fixture";
            let api =
                ProviderRegistry::connect(&profile, key, &KeyStore::for_profile(&root.0, &profile).unwrap()).unwrap();
            let workspace =
                Workspace { profile: profile.clone(), credential_id: profile.credential_id(key), ports: fleet.ports() };
            let app = App::with_provider(
                api,
                workspace,
                desktop(&dir, "1.0"),
                dir,
                tokio::sync::mpsc::unbounded_channel().0,
                "a3dock-test",
                None,
            )
            .unwrap();
            // This current-thread executor has not yielded. Cancel the polling
            // tasks before their first poll, so no external API is contacted.
            app.shutdown();
            assert!(app.base_env().is_none() && app.ssh().is_none());
            fleet.insert(&profile, app);
            profiles.select(profile).unwrap();
        }
        fleet.commit(&root.0, profiles).unwrap();
        let choices = fleet.developer_targets(false);
        assert_eq!(choices.len(), 11);
        let source = choices.iter().find(|c| !c.target.reference.is_empty()).unwrap().target.clone();
        let targets: Vec<_> =
            choices.iter().filter(|c| c.target.account != source.account).map(|c| c.target.clone()).collect();
        assert_eq!(targets.len(), 9);
        let selected = fleet.app(None).unwrap();
        assert!(fleet.connected(&selected.connection).is_ok());
        assert!(fleet.connected(&source.connection).is_err());
        let mut stale = targets.clone();
        stale[0].connection = "disconnected".into();
        assert!(fleet.sync_template(source.clone(), stale.clone(), false).is_err());
        let settings = Settings { github_token: "fixture-token".into(), sign_commits: true, ..Default::default() };
        assert_eq!(fleet.sync_developer(vec![source.clone()], Some(settings), None).await.unwrap(), 1);
        assert!(fleet.sync_developer(stale, None, Some(source.clone())).await.is_err());
        for _ in 0..2 {
            assert_eq!(fleet.sync_template(source.clone(), targets.clone(), true).unwrap(), 9);
        }
        assert_eq!(fleet.developer_targets(false).iter().filter(|c| c.enabled).count(), 10);
        assert_eq!(fleet.sync_developer(targets.clone(), None, Some(source.clone())).await.unwrap(), 9);
        for target in targets {
            let app = fleet.app(Some(&target.account)).unwrap();
            let catalog = app.templates.view();
            assert!(catalog.active.is_empty());
            assert_eq!(catalog.images.len(), 1);
            let image = &catalog.images[0];
            assert!(image.portable && image.source.is_none() && image.reference.starts_with("portable:"));
            assert!(image.meter.is_none());
            let json = serde_json::to_string(&catalog).unwrap();
            assert!(!json.contains("im-native") && !json.contains("fixture-token"));
            let mut options = LaunchOptions { template: image.reference.clone(), ..Default::default() };
            let recipe = catalog.resolve(&mut options).unwrap().unwrap();
            assert!(recipe.tools && recipe.packages == ["jq"]);
            assert!(options.template.is_empty());
            for reference in ["", &image.reference] {
                let enrolled = app.developer_settings(reference).unwrap().unwrap();
                assert!(enrolled.sign_commits && enrolled.github_token == "fixture-token");
            }
            let reference = image.reference.clone();
            app.templates.run(&app, Action::Forget { reference: reference.clone() }).await.unwrap();
            assert!(app.developer_settings(&reference).unwrap().is_none());
            assert!(app.developer_settings("").unwrap().is_some());
            options.template = reference;
            assert!(app.templates.view().resolve(&mut options).is_err());
        }
        assert_eq!(fleet.app(Some(&source.account)).unwrap().templates.view().active, "image:im-native");
        assert!(fleet.connected(&selected.connection).is_ok());
    }
}
