use super::{Profile, Provider};
use crate::{agent37, keychain::KeyStore};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::sync::LazyLock;

// A single registration declares the stable storage name, module and factory.
// The presentation and capability data live in providers.json, shared with browser previews.
macro_rules! registry {
    ($($id:ident => $name:ident),+ $(,)?) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
        #[serde(rename_all = "lowercase")]
        pub enum ProviderId { Agent37, $( $id, )+ }

        impl ProviderId {
            pub const ALL: &'static [Self] = &[Self::Agent37, $(Self::$id,)+];
            pub const fn as_str(self) -> &'static str {
                match self {
                    Self::Agent37 => "agent37",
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
                    ProviderId::Agent37 => Provider::from(agent37::Client::new(credential)?),
                    $(ProviderId::$id => Provider::new(super::$name::Client::new(profile, credential, keys)?),)+
                };
                Ok(provider)
            }
        }
    };
}

registry! {
    Boat => boat, Instabox => instabox, Daytona => daytona, E2b => e2b,
    Sprites => sprites, Blaxel => blaxel, Modal => modal, Vercel => vercel, Ssh => ssh,
}

impl Default for ProviderId {
    fn default() -> Self {
        Self::Agent37
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct ProviderCapabilities {
    pub auto_sleep: bool,
    pub instant_wake: bool,
    pub snapshots_or_base_env: bool,
    pub base_env: bool,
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
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProviderInfo {
    pub id: ProviderId,
    pub name: String,
    pub key_url: String,
    pub sleep: String,
    pub idle_cost: String,
    pub session: String,
    pub session_short: String,
    pub wake: String,
    pub transport: String,
    pub template: Option<String>,
    pub capabilities: ProviderCapabilities,
}

pub struct ProviderRegistry;

impl ProviderRegistry {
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
