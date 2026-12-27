//! Names used outside the process. Storage and protocol identifiers stay stable across renames.
//! The visible product name and bundle identifier come from tauri.conf.json at build time.
pub const NAME: &str = env!("DESKTOP_NAME");
pub const SERVICE: &str = env!("DESKTOP_IDENTIFIER");
pub const LEGACY_ACCOUNT: &str = "agent37-api-key";
pub const KEY_ENV: &str = "T337_AGENT37_KEY";
pub const APP_TAG: &str = "t337";
pub const OTHER_WORKSPACE: &str =
    concat!("None of your ", env!("DESKTOP_NAME"), " machines are in this key's Agent37 workspace");
pub const PROFILE_FILE: &str = "profiles.json";
pub const DEVELOPER_KEYS: &str = "developer";
