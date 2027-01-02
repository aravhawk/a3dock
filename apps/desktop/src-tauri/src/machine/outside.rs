//! Outside MCP clients (a remote MCP connector in another app) use T3 on the machine at a public
//! address, signing in with T3's own MCP OAuth. The provider only gives the address; the guest
//! gateway serves it (machine/gateway.mjs), telling T3 that address so its OAuth URLs and token
//! audience match. The same for every provider. docs/t3-protocol.md §10.

use super::{MachineRuntime, Power};
use crate::cloud::shell_quote;
use anyhow::{Context, Result, anyhow, ensure};
use serde::Serialize;
use serde_json::{Value, json};
use std::sync::Arc;

const ACCESS_FILE: &str = "/root/.a3dock/public-access.json";
const CODE_TTL: &str = "15m";
const CODE_LABEL: &str = "Outside MCP client";
/// What "Full access" on T3's consent page needs, and nothing that manages the server's access.
const CODE_SCOPES: [&str; 4] = ["orchestration:read", "orchestration:operate", "settings:write", "source-control:write"];

/// A one-time code for T3's consent page.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct McpSignIn {
    pub code: String,
    /// ISO 8601.
    pub expires_at: String,
}

impl MachineRuntime {
    /// Gives the machine's MCP server a public address. Wakes the machine.
    pub async fn enable_mcp(self: &Arc<Self>) -> Result<String> {
        let info = self.provider().info();
        ensure!(
            info.capabilities.mcp_access,
            "{} gives machines no public address. Use T3 Connect for outside access.",
            info.name
        );
        self.ensure_awake("turning on outside MCP access").await?;
        self.user_action();
        // A machine set up by an earlier version has a gateway that serves no public requests.
        self.upgrade(None).await?;
        let id = self.id();
        let port = self.provider().ingress_port();
        let origin = self.provider().public_origin(&id, port).await?;
        let url = format!("{origin}/mcp");
        let previous = self.record().mcp_url;
        self.update_record(|r| r.mcp_url = Some(url.clone()));
        if let Err(e) = self.check_ingress(&origin, port).await {
            self.update_record(|r| r.mcp_url = previous);
            let _ = self.sync_public_access().await;
            return Err(e);
        }
        Ok(url)
    }

    /// Writes the access file and asks T3 through the gateway what it now calls itself.
    async fn check_ingress(&self, origin: &str, port: u16) -> Result<()> {
        self.sync_public_access().await?;
        let command = format!(
            "curl -sf --retry 20 --retry-delay 1 --retry-all-errors --max-time 5 http://127.0.0.1:{port}/.well-known/oauth-authorization-server"
        );
        let out = self.provider().exec_ok(&self.id(), &command).await.context("checking the public address")?;
        let metadata: Value = serde_json::from_str(out.trim()).context("T3 on the machine sent no OAuth metadata")?;
        ensure!(metadata["issuer"] == origin, "T3 on the machine does not use the public address for sign-in");
        Ok(())
    }

    pub async fn disable_mcp(self: &Arc<Self>) -> Result<()> {
        let Some(url) = self.record().mcp_url else { return Ok(()) };
        self.update_record(|r| r.mcp_url = None);
        let port = self.provider().ingress_port();
        let shared = self.direct_link_uses_ingress();
        if let Err(e) = self.close_public(port, shared).await {
            self.update_record(|r| r.mcp_url = Some(url));
            return Err(e);
        }
        Ok(())
    }

    /// A new one-time code for the consent page. Wakes the machine.
    pub async fn mcp_sign_in(self: &Arc<Self>) -> Result<McpSignIn> {
        ensure!(self.record().mcp_url.is_some(), "Turn on outside MCP access first.");
        self.ensure_awake("signing an outside MCP client in").await?;
        self.user_action();
        // The client is about to use the address: one restarted outside this app may have moved.
        self.refresh_public_access().await?;
        let scopes: String = CODE_SCOPES.iter().map(|s| format!(" --scope {s}")).collect();
        let command = format!(
            "HOME=/root /root/.local/bin/t3 auth pairing create --json --ttl {CODE_TTL} --label {}{scopes}",
            shell_quote(CODE_LABEL)
        );
        let out = self.provider().exec_ok(&self.id(), &command).await.context("making a sign-in code on the machine")?;
        let start = out.find('{').ok_or_else(|| anyhow!("T3 made no sign-in code: {}", out.trim()))?;
        let v: Value = serde_json::from_str(out[start..].trim()).context("reading T3's sign-in code")?;
        Ok(McpSignIn {
            code: v["credential"].as_str().context("T3's sign-in code is missing")?.to_owned(),
            expires_at: v["expiresAt"].as_str().context("T3's sign-in code has no expiry")?.to_owned(),
        })
    }

    pub(super) fn direct_link_uses_ingress(&self) -> bool {
        self.record().public_url.is_some() && self.provider().direct_link_port() == self.provider().ingress_port()
    }

    /// Takes one use of a public address away. `shared`: another use of that port remains.
    pub(super) async fn close_public(self: &Arc<Self>, port: u16, shared: bool) -> Result<()> {
        let ingress = port == self.provider().ingress_port();
        // The guest has to hear of it where the address stays: wake it for that.
        if ingress && (shared || !self.provider().closes_public_url()) {
            self.ensure_awake("changing outside access").await?;
            self.sync_public_access().await?;
        }
        if !shared {
            self.provider().close_public_url(&self.id(), port).await?;
            if ingress && self.power() == Power::Running {
                self.sync_public_access().await?;
            }
        }
        Ok(())
    }

    /// Tells the gateway what the record says the public may reach.
    pub(super) async fn sync_public_access(&self) -> Result<()> {
        let record = self.record();
        let full = self.direct_link_uses_ingress();
        let origin = match (&record.mcp_url, &record.public_url) {
            (Some(url), _) => Some(url.trim_end_matches("/mcp").to_owned()),
            (None, Some(url)) if full => Some(url.clone()),
            _ => None,
        };
        let Some(origin) = origin else {
            self.provider().exec_ok(&record.id, &format!("rm -f {ACCESS_FILE}")).await?;
            return Ok(());
        };
        let access = json!({"instance": record.id, "origin": origin, "full": full}).to_string();
        self.provider()
            .upload(&record.id, access.as_bytes(), ACCESS_FILE, 0o600)
            .await
            .context("telling the machine its public address")?;
        Ok(())
    }

    /// After a wake or a resize, where the provider's address need not have lasted or the disk may be an
    /// older image: reads it again and tells the guest.
    pub(super) async fn refresh_public_access(&self) -> Result<()> {
        let record = self.record();
        if self.provider().capabilities().public_url || record.mcp_url.is_none() {
            return Ok(());
        }
        let origin = self.provider().public_origin(&record.id, self.provider().ingress_port()).await?;
        let url = format!("{origin}/mcp");
        if record.mcp_url.as_deref() != Some(url.as_str()) {
            tracing::info!("{}'s MCP address changed", record.id);
            self.update_record(|r| r.mcp_url = Some(url));
        }
        self.sync_public_access().await
    }
}
