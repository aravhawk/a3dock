use super::{Profile, Provider};
use crate::keychain::KeyStore;
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::sync::LazyLock;

// A single registration declares the stable storage name, module and factory.
// The presentation and capability data live in providers.json, shared with browser previews.
macro_rules! registry {
    ($($id:ident => $name:ident: $factory:path),+ $(,)?) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
        #[serde(rename_all = "lowercase")]
        pub enum ProviderId { $( $id, )+ }

        impl ProviderId {
            pub const ALL: &'static [Self] = &[$(Self::$id,)+];
            pub const fn as_str(self) -> &'static str {
                match self {
                    $(Self::$id => stringify!($name),)+
                }
            }
        }

        impl ProviderRegistry {
            pub fn connect(profile: &Profile, credential: &str, keys: &KeyStore) -> Result<Provider> {
                profile.validate()?;
                let id = profile.provider;
                if id.capabilities().api_key_auth {
                    ensure!(!credential.trim().is_empty(), "Enter a credential for {}.", id.info().name);
                }
                let provider = match id {
                    $(ProviderId::$id => Provider::new($factory(profile, credential, keys)?),)+
                };
                Ok(provider)
            }
        }
    };
}

registry! {
    Agent37 => agent37: super::agent::connect,
    Boat => boat: super::boat::Client::new,
    Instabox => instabox: super::instabox::Client::new,
    Daytona => daytona: super::daytona::Client::new,
    E2b => e2b: super::e2b::Client::new,
    Sprites => sprites: super::sprites::Client::new,
    Blaxel => blaxel: super::blaxel::Client::new,
    Modal => modal: super::modal::Client::new,
    Vercel => vercel: super::vercel::Client::new,
    Ssh => ssh: super::ssh::Client::new,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct ProviderCapabilities {
    pub auto_sleep: bool,
    pub instant_wake: bool,
    pub snapshots_or_base_env: bool,
    pub template_builder: bool,
    pub disk_resize: bool,
    pub online_disk_growth: bool,
    pub resize: bool,
    pub billing_and_cost: bool,
    pub estimated_cost: bool,
    pub native_spend_limit: bool,
    pub wallet: bool,
    pub oauth_auth: bool,
    pub api_key_auth: bool,
    pub ssh_exec_transport: bool,
    pub previews: bool,
    pub secret_proxy: bool,
    pub gpu: bool,
    /// A permanent, credential-free HTTPS address for a machine: another device pairs with T3
    /// there directly (`CloudProvider::public_url`).
    pub public_url: bool,
    /// A credential-free HTTPS address outside MCP clients can use, permanent or not.
    pub mcp_access: bool,
    /// A request to the public address wakes a sleeping machine.
    pub wake_on_request: bool,
    /// The public address must be chosen when the machine is created (`LaunchOptions::public`).
    pub public_at_creation: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProviderInfo {
    pub id: ProviderId,
    pub name: String,
    pub key_url: String,
    pub billing_url: Option<String>,
    pub sleep: String,
    pub idle_cost: String,
    pub session: String,
    pub session_short: String,
    pub wake: String,
    pub transport: String,
    pub template: Option<String>,
    pub sizing: Sizing,
    pub capabilities: ProviderCapabilities,
}

/// How the selected work profile maps to the host's control plane.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Sizing {
    Vm,
    Session,
    Container,
    Workload,
}

pub struct ProviderRegistry;

impl ProviderRegistry {
    /// A cached connection must still open offline. An adapter with a cheap
    /// credential probe can reject an explicitly revoked credential here.
    pub async fn restore(profile: &Profile, keys: &KeyStore) -> Result<Option<(Provider, String)>> {
        let credential = if profile.provider.capabilities().api_key_auth {
            let Some(key) = keys.key()? else { return Ok(None) };
            key
        } else {
            String::new()
        };
        let provider = Self::connect(profile, &credential, keys)?;
        provider.restore_access().await?;
        Ok(Some((provider, profile.credential_id(&credential))))
    }

    pub fn all() -> &'static [ProviderInfo] {
        static CATALOG: LazyLock<Vec<ProviderInfo>> = LazyLock::new(|| {
            serde_json::from_str(include_str!("../../../src/providers.json")).expect("checked provider catalog")
        });
        &CATALOG
    }
}

impl ProviderId {
    pub fn info(self) -> &'static ProviderInfo {
        ProviderRegistry::all().iter().find(|v| v.id == self).expect("registered provider")
    }

    pub fn capabilities(self) -> &'static ProviderCapabilities {
        &self.info().capabilities
    }
}
