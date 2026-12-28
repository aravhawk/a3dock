//! T3 Connect: T3's own way for other devices (a phone, a browser) to reach a machine with the
//! user's T3 account, through a tunnel the machine dials out. With no systemd on the VM, T3's
//! own pieces do it: `t3 connect link` signs in and marks T3 Connect wanted (`tools.sh login
//! connect`, whose page opens here), then a restart of T3 under the supervisor starts the tunnel.
//! Once it is on, A3Dock turns on the one setting a sleeping machine needs.

use super::login::{LoginStep, Timeouts};
use super::MachineRuntime;
use anyhow::{bail, Result};
use reqwest::Method;
use serde_json::{json, Value};
use std::time::{Duration, Instant};

/// What the user sees its sign-in as.
const CONNECT: &str = "T3 Connect";
/// The first time, `t3 connect link` downloads T3's relay client before its sign-in.
const PAGE_TIMEOUT: Duration = Duration::from_secs(120);
/// T3's device sign-in lasts 10 minutes, then `t3 connect link` fails by itself.
const SIGN_IN_TIMEOUT: Duration = Duration::from_secs(11 * 60);
/// T3 checks the first tunnel connection for up to a minute after it starts.
const TUNNEL_TIMEOUT: Duration = Duration::from_secs(5 * 60);

impl MachineRuntime {
    /// Resolves once other devices can reach the machine through T3 Connect, after the user
    /// signed in to their T3 account in the browser.
    pub async fn turn_on_connect(&self) -> Result<()> {
        self.run_login(None, CONNECT, self.connect_setup()).await
    }

    /// Reads whether T3 Connect is on, for a machine that just woke: it can be turned on or off
    /// on the machine too.
    pub(super) async fn refresh_connect(&self) {
        match self.connect_api(Method::GET, "link-state", None).await {
            Ok(state) => {
                let on = state["linked"] == true && state["managedTunnelActive"] == true;
                if self.record().connect != on {
                    self.update_record(|r| r.connect = on);
                }
            }
            Err(e) => tracing::warn!("reading T3 Connect state of {}: {e:#}", self.id()),
        }
    }

    async fn connect_setup(&self) -> Result<()> {
        // Signed in first, cancellable; the restart after is not.
        let timeouts = Timeouts { page: PAGE_TIMEOUT, approve: SIGN_IN_TIMEOUT };
        self.run_login_job("connect", self.ensure_no_turn(), CONNECT, timeouts).await?;
        self.set_login_step(LoginStep::Finishing);
        // A turn may have started while the user was in the browser; a retry then needs no
        // browser, the sign-in is saved.
        self.ensure_no_turn().await?;
        self.shared.cloud.exec_ok(&self.id(), "/root/.a3dock/boot.sh restart-t3").await?;
        let state = self.until_tunnel().await?;
        // A webhook sent while the machine sleeps is then held by T3 Connect's relay and run as
        // it wakes, instead of failing.
        let preferences = json!({
            "publishAgentActivity": state["publishAgentActivity"].as_bool().unwrap_or(false),
            "holdWebhooksWhileOffline": true,
        });
        self.connect_api(Method::POST, "preferences", Some(preferences)).await?;
        self.update_record(|r| r.connect = true);
        Ok(())
    }

    /// T3, restarted, reconciles the link and starts its tunnel.
    async fn until_tunnel(&self) -> Result<Value> {
        let started = Instant::now();
        loop {
            if let Ok(state) = self.connect_api(Method::GET, "link-state", None).await
                && state["linked"] == true
                && state["managedTunnelActive"] == true
            {
                return Ok(state);
            }
            if started.elapsed() > TUNNEL_TIMEOUT {
                bail!("T3 Connect is signed in on the machine, but its tunnel didn't start");
            }
            tokio::time::sleep(Duration::from_secs(3)).await;
        }
    }

    /// Restarting T3 stops running agent turns and expires the approvals they wait on.
    async fn ensure_no_turn(&self) -> Result<()> {
        let s = self.watchdog_get("/status?fresh").await?;
        if s.busy {
            bail!("an agent is working; turn T3 Connect on once it finishes");
        }
        if s.waiting_threads > 0 {
            bail!("an agent is waiting on you there; answer it, then turn T3 Connect on");
        }
        Ok(())
    }

    /// T3's `/api/connect/*` routes on the machine.
    async fn connect_api(&self, method: Method, route: &str, body: Option<Value>) -> Result<Value> {
        let mut req = self.t3(method, &format!("/api/connect/{route}"))?.timeout(Duration::from_secs(15));
        if let Some(body) = body {
            req = req.json(&body);
        }
        let res = req.send().await?;
        if !res.status().is_success() {
            bail!("T3 Connect {route}: HTTP {}", res.status());
        }
        Ok(res.json().await?)
    }
}
