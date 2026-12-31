//! T3 Connect: T3's own way for other devices (a phone, a browser) to reach a machine with the
//! user's T3 account, through a tunnel the machine dials out. With no systemd on the VM, T3's
//! own pieces do it: `t3 connect link` signs in and marks T3 Connect wanted (`tools.sh login
//! connect`, whose page opens here), then a restart of T3 under the supervisor starts the tunnel.
//! Once it is on, A3Dock turns on the one setting a sleeping machine needs.
//!
//! "On" is never taken on T3's word that a tunnel is configured: T3 Connect itself is asked
//! whether other devices reach the machine (`/api/connect/reachability`). A tunnel that did not
//! come back after a wake is repaired the way T3's troubleshooting guide says, by restarting T3,
//! once per wake and only while no agent works or waits there. Devices T3 holds for approval are
//! shown with their code, to approve here.

use super::login::{LoginStep, Timeouts};
use super::{MachineRuntime, Power};
use anyhow::{Context, Result, bail, ensure};
use reqwest::Method;
use serde::Serialize;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

/// What the user sees its sign-in as.
const CONNECT: &str = "T3 Connect";
/// The first time, `t3 connect link` downloads T3's relay client before its sign-in.
const PAGE_TIMEOUT: Duration = Duration::from_secs(120);
/// T3's device sign-in lasts 10 minutes, then `t3 connect link` fails by itself.
const SIGN_IN_TIMEOUT: Duration = Duration::from_secs(11 * 60);
/// T3 checks the first tunnel connection for up to a minute after it starts.
const TUNNEL_TIMEOUT: Duration = Duration::from_secs(5 * 60);
/// After a wake the tunnel reconnects by itself, usually within seconds: how long it gets before
/// it counts as down.
const RECONNECT_GRACE: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 90 });
const T3: &str = "HOME=/root /root/.local/bin/t3";

/// T3 Connect as it is on a running machine.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectStatus {
    pub on: bool,
    /// Other devices reach the machine through T3 Connect right now; None while off, or when
    /// this T3 can't tell.
    pub reachable: Option<bool>,
    /// Why they don't, in T3's words.
    pub problem: Option<String>,
    /// Devices T3 Connect holds until someone approves them.
    pub waiting: Vec<WaitingDevice>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WaitingDevice {
    /// The code the device shows.
    pub code: String,
    /// What it says it is ("iPhone | iOS | Safari"), if anything.
    pub client: String,
}

/// What T3 Connect's reachability check said.
#[derive(Clone, Debug, PartialEq)]
enum Reach {
    Reachable,
    /// `cause` is T3's code (`connector_not_running`, ...), `reason` its words.
    Unreachable { cause: String, reason: String },
    /// This T3 has no reachability check.
    Unknown,
}

impl Reach {
    fn read(v: &Value) -> Self {
        match v["status"].as_str() {
            Some("reachable") => Self::Reachable,
            Some("unreachable") => Self::Unreachable {
                cause: v["cause"].as_str().unwrap_or_default().to_owned(),
                reason: v["reason"].as_str().unwrap_or("T3 Connect can't reach the machine").to_owned(),
            },
            _ => Self::Unknown,
        }
    }

    /// The machine's own tunnel is down: restarting T3 brings it back. Not for what a restart
    /// can't change (DNS, a blocked port, the account).
    fn tunnel_down(&self) -> bool {
        matches!(self, Self::Unreachable { cause, .. }
            if matches!(cause.as_str(), "connector_not_running" | "connector_not_ready" | "no_connector" | "origin_unreachable"))
    }

    fn problem(&self) -> Option<String> {
        match self {
            Self::Unreachable { reason, .. } => Some(reason.clone()),
            _ => None,
        }
    }
}

/// Linked, with a tunnel configured: what T3 itself calls on.
fn linked(state: &Value) -> bool {
    state["linked"] == true && state["managedTunnelActive"] == true && state["linkRevoked"] != true
}

impl MachineRuntime {
    /// Resolves once other devices can reach the machine through T3 Connect, after the user
    /// signed in to their T3 account in the browser. Signed in already (a sign-in finished
    /// before a sleep or an error), it goes straight to starting the tunnel.
    pub async fn turn_on_connect(&self) -> Result<()> {
        self.run_login(None, CONNECT, self.connect_setup()).await
    }

    /// Restarts T3 to bring its tunnel back, and waits until other devices reach the machine.
    pub async fn repair_connect(&self) -> Result<()> {
        self.ensure_awake("repairing T3 Connect").await?;
        self.note_user_action();
        self.kept_awake(async {
            self.ensure_no_turn().await?;
            self.restart_for_tunnel().await.map(drop)
        })
        .await
    }

    /// Turns T3 Connect off there; its sign-in stays saved, so turning it on again needs no
    /// browser.
    pub async fn turn_off_connect(&self) -> Result<()> {
        self.ensure_awake("turning T3 Connect off").await?;
        self.note_user_action();
        self.connect_api(Method::POST, "unlink", None).await?;
        self.set_connect(false, None);
        Ok(())
    }

    /// T3 Connect on the machine, checked now. Never wakes it.
    pub async fn connect_status(&self) -> Result<ConnectStatus> {
        ensure!(self.power() == Power::Running && !self.is_quiet(), "Wake the machine to check T3 Connect.");
        let state = self.connect_api(Method::GET, "link-state", None).await?;
        if !linked(&state) {
            self.set_connect(false, None);
            return Ok(ConnectStatus::default());
        }
        let reach = self.reachability().await;
        let waiting = match self.waiting_devices().await {
            Ok(waiting) => waiting,
            Err(e) => {
                tracing::warn!("listing T3 Connect devices on {}: {e:#}", self.id());
                Vec::new()
            }
        };
        self.set_connect(true, reach.problem());
        Ok(ConnectStatus {
            on: true,
            reachable: match reach {
                Reach::Reachable => Some(true),
                Reach::Unreachable { .. } => Some(false),
                Reach::Unknown => None,
            },
            problem: reach.problem(),
            waiting,
        })
    }

    /// Lets the waiting device that shows `code` in.
    pub async fn approve_connect_device(&self, code: &str) -> Result<()> {
        ensure!(valid_code(code), "That is not a device code.");
        ensure!(self.power() == Power::Running, "Wake the machine to approve a device.");
        self.note_user_action();
        let out = self.provider().exec_ok(&self.id(), &format!("{T3} auth connect-device approve {code}")).await?;
        ensure!(out.contains("Approved"), "No device waiting for approval shows {code}.");
        Ok(())
    }

    /// Reads whether T3 Connect is on, for a machine that just woke (it can be turned on or off
    /// on the machine too), and whether its tunnel came back with it: if not, restarts T3 to
    /// bring it back, unless that would stop an agent.
    pub(super) async fn refresh_connect(&self) {
        let state = match self.connect_api(Method::GET, "link-state", None).await {
            Ok(state) => state,
            Err(e) => return tracing::warn!("reading T3 Connect state of {}: {e:#}", self.id()),
        };
        if !linked(&state) {
            return self.set_connect(false, None);
        }
        let reach = self.until_reachable(RECONNECT_GRACE).await;
        if !reach.tunnel_down() {
            return self.set_connect(true, reach.problem());
        }
        self.set_connect(true, reach.problem());
        if let Err(e) = self.ensure_no_turn().await {
            return tracing::info!("T3 Connect on {} is down; not restarting T3: {e:#}", self.id());
        }
        tracing::warn!("T3 Connect's tunnel on {} did not come back ({reach:?}): restarting T3", self.id());
        if let Err(e) = self.restart_for_tunnel().await {
            tracing::warn!("repairing T3 Connect on {}: {e:#}", self.id());
        }
    }

    async fn connect_setup(&self) -> Result<()> {
        // A sign-in that finished before (then a sleep, an error, a closed panel) is still saved
        // on the machine: `t3 connect link` ends at once, with no page.
        let timeouts = Timeouts { page: PAGE_TIMEOUT, approve: SIGN_IN_TIMEOUT };
        self.run_login_job("connect", self.ensure_no_turn(), CONNECT, timeouts).await?;
        self.set_login_step(LoginStep::Finishing);
        // A turn may have started while the user was in the browser; a retry then needs no
        // browser, the sign-in is saved.
        self.ensure_no_turn().await?;
        let state = self.restart_for_tunnel().await?;
        // A webhook sent while the machine sleeps is then held by T3 Connect's relay and run as
        // it wakes, instead of failing.
        let preferences = json!({
            "publishAgentActivity": state["publishAgentActivity"].as_bool().unwrap_or(false),
            "holdWebhooksWhileOffline": true,
        });
        self.connect_api(Method::POST, "preferences", Some(preferences)).await?;
        Ok(())
    }

    /// T3, restarted, reconciles the link and starts its tunnel; done once the tunnel is up
    /// (T3 Connect reaches the machine, or fails for a reason outside it). Returns the link state.
    async fn restart_for_tunnel(&self) -> Result<Value> {
        self.shared.cloud.exec_ok(&self.id(), "/root/.a3dock/boot.sh restart-t3").await?;
        let started = Instant::now();
        loop {
            if let Ok(state) = self.connect_api(Method::GET, "link-state", None).await
                && linked(&state)
            {
                match self.reachability().await {
                    // What a restart can't change (a new address still reaching DNS, say) is
                    // shown, not waited out.
                    reach if !reach.tunnel_down() => {
                        self.set_connect(true, reach.problem());
                        return Ok(state);
                    }
                    reach if started.elapsed() > TUNNEL_TIMEOUT => {
                        self.set_connect(true, reach.problem());
                        bail!(
                            "T3 Connect is signed in on the machine, but other devices can't reach it: {}",
                            reach.problem().unwrap_or_default()
                        );
                    }
                    _ => {}
                }
            }
            if started.elapsed() > TUNNEL_TIMEOUT {
                bail!("T3 Connect is signed in on the machine, but its tunnel didn't start");
            }
            tokio::time::sleep(Duration::from_secs(3)).await;
        }
    }

    /// Reachability, asked again until it says reachable or `within` runs out.
    async fn until_reachable(&self, within: Duration) -> Reach {
        let started = Instant::now();
        loop {
            let reach = self.reachability().await;
            if !reach.tunnel_down() || started.elapsed() > within {
                return reach;
            }
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
    }

    async fn reachability(&self) -> Reach {
        match self.connect_api(Method::POST, "reachability", None).await {
            Ok(v) => Reach::read(&v),
            Err(e) => {
                tracing::debug!("T3 Connect reachability on {}: {e:#}", self.id());
                Reach::Unknown
            }
        }
    }

    async fn waiting_devices(&self) -> Result<Vec<WaitingDevice>> {
        let out = self.provider().exec_ok(&self.id(), &format!("{T3} auth connect-device list --json")).await?;
        waiting(&out)
    }

    fn set_connect(&self, on: bool, problem: Option<String>) {
        if self.record().connect != on {
            self.update_record(|r| r.connect = on);
        }
        let mut current = self.connect_problem.lock().unwrap();
        if *current != problem {
            *current = problem;
            drop(current);
            self.shared.changed();
        }
    }

    /// Why other devices can't reach it through T3 Connect, as last checked.
    pub fn connect_problem(&self) -> Option<String> {
        self.connect_problem.lock().unwrap().clone()
    }

    /// Restarting T3 stops running agent turns and expires the approvals they wait on.
    async fn ensure_no_turn(&self) -> Result<()> {
        let s = self.watchdog_get("/status?fresh").await?;
        if s.busy {
            bail!("an agent is working; try T3 Connect again once it finishes");
        }
        if s.waiting_threads > 0 {
            bail!("an agent is waiting on you there; answer it, then try T3 Connect again");
        }
        Ok(())
    }

    /// T3's `/api/connect/*` routes on the machine.
    async fn connect_api(&self, method: Method, route: &str, body: Option<Value>) -> Result<Value> {
        let mut req = self.t3(method, &format!("/api/connect/{route}"))?.timeout(Duration::from_secs(30));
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

/// A device code as T3 shows one (`K7QM-2XFD`): it goes on a command line.
fn valid_code(code: &str) -> bool {
    (4..=32).contains(&code.len()) && code.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'-')
}

/// What `t3 auth connect-device list --json` printed: the waiting devices.
fn waiting(out: &str) -> Result<Vec<WaitingDevice>> {
    let start = out.find('{').context("T3 listed no devices")?;
    let v: Value = serde_json::from_str(out[start..].trim()).context("reading T3's device list")?;
    Ok(v["waiting"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|d| {
            let code = d["verificationCode"].as_str().filter(|c| valid_code(c))?.to_owned();
            let c = &d["client"];
            let device = c["deviceType"].as_str().filter(|t| *t != "unknown");
            let parts: Vec<&str> =
                [c["label"].as_str(), device, c["os"].as_str(), c["browser"].as_str()].into_iter().flatten().collect();
            Some(WaitingDevice { code, client: parts.join(" · ") })
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_t3_connect_reachability() {
        assert_eq!(Reach::read(&json!({"status": "reachable", "checkedAt": "x"})), Reach::Reachable);
        let down = Reach::read(&json!({"status": "unreachable", "cause": "connector_not_running", "reason": "The tunnel is offline"}));
        assert!(down.tunnel_down());
        assert_eq!(down.problem().as_deref(), Some("The tunnel is offline"));
        let dns = Reach::read(&json!({"status": "unreachable", "cause": "dns_failed", "reason": "No DNS"}));
        assert!(!dns.tunnel_down(), "a restart doesn't fix DNS");
        assert_eq!(Reach::read(&json!({})), Reach::Unknown);
        assert!(!Reach::Unknown.tunnel_down());
    }

    #[test]
    fn on_means_linked_with_a_tunnel() {
        assert!(linked(&json!({"linked": true, "managedTunnelActive": true})));
        assert!(!linked(&json!({"linked": true, "managedTunnelActive": true, "linkRevoked": true})));
        assert!(!linked(&json!({"linked": true})));
        assert!(!linked(&json!({"linked": false, "managedTunnelActive": true})));
    }

    #[test]
    fn reads_waiting_devices() {
        let out = r#"{"waiting":[{"verificationCode":"K7QM-2XFD","client":{"label":"Arav's iPhone","deviceType":"mobile","os":"iOS"}},
            {"verificationCode":"bad code; rm","client":{}},{"verificationCode":"AB12-CD34","client":{"deviceType":"unknown"}}],"trusted":[]}"#;
        assert_eq!(
            waiting(out).unwrap(),
            [
                WaitingDevice { code: "K7QM-2XFD".into(), client: "Arav's iPhone · mobile · iOS".into() },
                WaitingDevice { code: "AB12-CD34".into(), client: String::new() },
            ]
        );
        assert!(waiting("no").is_err());
        assert!(valid_code("K7QM-2XFD"));
        assert!(!valid_code("k7qm; reboot"));
    }
}
