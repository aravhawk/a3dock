//! The direct link: another device (a phone, a browser) pairs with T3 on the machine at a
//! permanent public address its provider gives it (an Agent37 public port), with no T3 account
//! and nothing to keep signed in. The address only makes T3 reachable: T3 authenticates every
//! request there itself, and each pairing is a fresh one-time T3 code that expires in 15 minutes.
//! A request to the address wakes a sleeping machine, so a paired phone reaches it asleep or not.

use super::{MachineRuntime, provision};
use anyhow::{Context, Result, anyhow, ensure};
use serde::Serialize;
use serde_json::Value;
use std::sync::Arc;

/// How long a pairing code works: time to pick up the phone, not to leave it lying around.
const PAIRING_TTL: &str = "15m";
/// What T3 lists the device's session as, in Settings → Sharing & access.
const PAIRING_LABEL: &str = "Direct link (A3Dock)";

/// A one-time pairing for another device.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DevicePairing {
    /// `https://<public address>/pair#token=<code>`: what the device opens or scans, as `t3 pair`
    /// shows it.
    pub pairing_url: String,
    /// T3's app link for the same pairing.
    pub app_link: String,
    /// When the code stops working, ISO 8601.
    pub expires_at: String,
    pub qr: Qr,
}

/// A QR code: `size` rows of `size` modules, row by row, '1' for dark.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Qr {
    pub size: usize,
    pub modules: String,
}

impl Qr {
    pub fn new(text: &str) -> Result<Self> {
        let code = qrcode::QrCode::with_error_correction_level(text.as_bytes(), qrcode::EcLevel::M)
            .context("making the QR code")?;
        let modules = code.to_colors().iter().map(|c| if *c == qrcode::Color::Dark { '1' } else { '0' }).collect();
        Ok(Self { size: code.width(), modules })
    }
}

impl MachineRuntime {
    /// Opens the direct link (once) and makes a new pairing code for it. Wakes the machine: the
    /// code is made there.
    pub async fn pair_device(self: &Arc<Self>) -> Result<DevicePairing> {
        let info = self.provider().info();
        ensure!(
            info.capabilities.public_url,
            "{} gives machines no public address. Use T3 Connect for other devices.",
            info.name
        );
        self.ensure_awake("pairing another device").await?;
        self.user_action();
        let id = self.id();
        // Asked every time: the address may have been removed in the provider's dashboard.
        let url = self
            .provider()
            .public_url(&id, provision::T3_PORT)
            .await?
            .ok_or_else(|| anyhow!("{} gave no public address for this machine", info.name))?;
        let url = public_origin(&url)?;
        if self.record().public_url.as_deref() != Some(url.as_str()) {
            self.update_record(|r| r.public_url = Some(url.clone()));
        }
        let out = self
            .provider()
            .exec_ok(&id, &pairing_command(&url))
            .await
            .context("making a pairing code on the machine")?;
        pairing(&out, &url)
    }

    /// Takes the public address down: devices paired through it no longer reach the machine
    /// (until it is opened again, at a new address). Needs no wake.
    pub async fn close_direct_link(&self) -> Result<()> {
        self.provider().close_public_url(&self.id(), provision::T3_PORT).await?;
        self.update_record(|r| r.public_url = None);
        Ok(())
    }
}

/// The address as an origin: `https://host`, nothing after it.
fn public_origin(url: &str) -> Result<String> {
    let parsed = url::Url::parse(url).context("the provider's public address is not a URL")?;
    ensure!(
        parsed.scheme() == "https" && parsed.host_str().is_some() && parsed.username().is_empty() && parsed.password().is_none(),
        "the provider's public address is not an https address"
    );
    Ok(parsed.origin().ascii_serialization())
}

/// T3's own one-time pairing code, made with its CLI on the machine (filesystem access is the
/// credential), its link pointing at the public address.
fn pairing_command(origin: &str) -> String {
    format!(
        "HOME=/root /root/.local/bin/t3 auth pairing create --json --ttl {PAIRING_TTL} --label {} --base-url {}",
        crate::cloud::shell_quote(PAIRING_LABEL),
        crate::cloud::shell_quote(origin),
    )
}

/// Reads what `t3 auth pairing create --json` printed.
fn pairing(out: &str, origin: &str) -> Result<DevicePairing> {
    let start = out.find('{').ok_or_else(|| anyhow!("T3 made no pairing code: {}", out.trim()))?;
    let v: Value = serde_json::from_str(out[start..].trim()).context("reading T3's pairing code")?;
    let pairing_url = v["pairUrl"].as_str().context("T3's pairing code has no link")?.to_owned();
    ensure!(
        pairing_url.starts_with(&format!("{origin}/pair#token=")),
        "T3's pairing link points somewhere else"
    );
    let expires_at = v["expiresAt"].as_str().context("T3's pairing code has no expiry")?.to_owned();
    Ok(DevicePairing {
        app_link: format!("t3code://pair?pairingUrl={}", urlencoding::encode(&pairing_url)),
        qr: Qr::new(&pairing_url)?,
        pairing_url,
        expires_at,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_public_address_is_an_https_origin() {
        assert_eq!(public_origin("https://abc.agent37.app").unwrap(), "https://abc.agent37.app");
        assert_eq!(public_origin("https://abc.agent37.app/").unwrap(), "https://abc.agent37.app");
        assert!(public_origin("http://abc.agent37.app").is_err());
        assert!(public_origin("https://user:pw@abc.agent37.app").is_err());
        assert!(public_origin("abc.agent37.app").is_err());
    }

    #[test]
    fn the_pairing_command_is_quoted() {
        assert_eq!(
            pairing_command("https://abc.agent37.app"),
            "HOME=/root /root/.local/bin/t3 auth pairing create --json --ttl 15m --label 'Direct link (A3Dock)' --base-url https://abc.agent37.app"
        );
    }

    /// As T3 0.1.18 prints it.
    #[test]
    fn reads_t3s_pairing_code() {
        let out = r#"{
  "id": "a2153ce4-5545-4fc8-900f-c32b0eacf878",
  "credential": "9DZ398BT6GYZ",
  "label": "Direct link (A3Dock)",
  "scopes": ["orchestration:read"],
  "expiresAt": "2026-12-31T00:22:49.785Z",
  "pairUrl": "https://abc.agent37.app/pair#token=9DZ398BT6GYZ"
}
"#;
        let p = pairing(out, "https://abc.agent37.app").unwrap();
        assert_eq!(p.pairing_url, "https://abc.agent37.app/pair#token=9DZ398BT6GYZ");
        assert_eq!(p.app_link, "t3code://pair?pairingUrl=https%3A%2F%2Fabc.agent37.app%2Fpair%23token%3D9DZ398BT6GYZ");
        assert_eq!(p.expires_at, "2026-12-31T00:22:49.785Z");
        assert_eq!(p.qr.modules.len(), p.qr.size * p.qr.size);
        assert!(p.qr.size >= 21);
        assert!(pairing(out, "https://other.agent37.app").is_err(), "a link to another address");
        assert!(pairing("error: no database", "https://abc.agent37.app").is_err());
    }
}
