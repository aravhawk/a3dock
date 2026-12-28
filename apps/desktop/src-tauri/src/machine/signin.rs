//! Signing an agent, or GitHub, in on a machine with the vendor's own CLI login (`tools.sh
//! login`). The login runs on the machine: a device code shown here, or the browser's redirect
//! after "Authorize" relayed to the CLI there. No code to paste, and the credential is created
//! on the machine and stays there. This computer's own logins are never touched.

use super::login::{LoginStep, Timeouts};
use super::{MachineRuntime, Power};
use crate::proxy::cache::AgentProvider;
use crate::proxy::upstream;
use anyhow::{anyhow, Result};
use serde::Deserialize;
use std::time::Duration;

/// For the CLI to start its login and hand over the page.
const PAGE_TIMEOUT: Duration = Duration::from_secs(30);
/// Authorizing is a click, or a sign-in with a second factor, maybe after finding the tab later.
/// Cancel ends it sooner.
const APPROVE_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// The id GitHub's sign-in shows under, beside the agents'.
pub const GITHUB: &str = "github";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Agent {
    Claude,
    Codex,
}

impl Agent {
    /// By T3's provider instance id. The CLI login signs in only its default home, which is the
    /// default instance's: the one whose id is the driver kind.
    pub fn from_instance(instance_id: &str) -> Option<Self> {
        [Self::Claude, Self::Codex].into_iter().find(|a| a.instance_id() == instance_id)
    }

    /// Its default instance's id: the driver kind.
    fn instance_id(self) -> &'static str {
        match self {
            Self::Claude => "claudeAgent",
            Self::Codex => "codex",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Claude => "Claude",
            Self::Codex => "Codex",
        }
    }

    /// Its CLI, as `tools.sh` installs and signs it in.
    fn tool(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
        }
    }
}

/// No agent there is signed in, and A3Dock can sign one in: one is enough to work there, and one
/// whose status T3 can't tell may well be.
pub fn needs_sign_in(agents: &[AgentProvider]) -> bool {
    agents.iter().all(|a| a.status == "unauthenticated")
        && agents.iter().any(|a| Agent::from_instance(&a.instance_id).is_some())
}

/// `tools.sh status`: what is installed and signed in there.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Tools {
    gh: Gh,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Gh {
    signed_in: bool,
}

const TIMEOUTS: Timeouts = Timeouts { page: PAGE_TIMEOUT, approve: APPROVE_TIMEOUT };

impl MachineRuntime {
    pub async fn sign_in(&self, agent: Agent) -> Result<()> {
        // Shown by T3's name for it, as its row in details is.
        let name = self
            .cache
            .lock()
            .unwrap()
            .agents()
            .into_iter()
            .find(|a| a.instance_id == agent.instance_id())
            .map_or_else(|| agent.name().to_owned(), |a| a.name);
        self.run_login(Some(agent.instance_id()), &name, self.agent_login(agent, &name)).await
    }

    async fn agent_login(&self, agent: Agent, name: &str) -> Result<()> {
        self.run_login_job(agent.tool(), self.install(agent.tool()), name, TIMEOUTS).await?;
        self.set_login_step(LoginStep::Finishing);
        // T3 re-checks the provider and tells T3 Code; the sign-in nudge goes away with it, and
        // the recorded config learns it too.
        let refreshed = upstream::call(&self.upstream()?, "server.refreshProviders", serde_json::json!({})).await;
        if let Ok(result) = refreshed {
            self.cache.lock().unwrap().fold_providers(&result["providers"]);
            self.save_cache();
        }
        Ok(())
    }

    /// `gh auth login` there with a device code, then `gh auth setup-git`, so T3's clones and
    /// pushes use the user's GitHub account.
    pub async fn sign_in_github(&self) -> Result<()> {
        let login = async {
            self.run_login_job("gh", self.install("gh"), "GitHub", TIMEOUTS).await?;
            self.set_login_step(LoginStep::Finishing);
            self.refresh_github().await;
            match self.record().github {
                Some(true) => Ok(()),
                _ => Err(anyhow!("GitHub's sign-in finished, but gh on the machine still isn't signed in")),
            }
        };
        self.run_login(Some(GITHUB), "GitHub", login).await
    }

    /// A machine made from plain Ubuntu has none of the CLIs: installed first, quickly when there.
    async fn install(&self, tool: &str) -> Result<()> {
        self.shared.cloud.exec_ok(&self.id(), &format!("/root/.a3dock/tools.sh install {tool}")).await.map(drop)
    }

    /// Reads whether gh is signed in there. Only while it runs: an exec would wake it.
    pub(super) async fn refresh_github(&self) {
        if self.power() != Power::Running {
            return;
        }
        let status = self.shared.cloud.exec_ok(&self.id(), "/root/.a3dock/tools.sh status").await;
        let tools = status.and_then(|out| {
            let line = out.lines().rev().find(|l| l.starts_with('{')).ok_or_else(|| anyhow!("no status"))?;
            Ok(serde_json::from_str::<Tools>(line)?)
        });
        match tools {
            Ok(t) if self.record().github != Some(t.gh.signed_in) => self.update_record(|r| r.github = Some(t.gh.signed_in)),
            Ok(_) => {}
            Err(e) => tracing::warn!("reading the tools on {}: {e:#}", self.id()),
        }
    }

}

#[cfg(test)]
mod tests {
    use super::{needs_sign_in, Agent, AgentProvider, Tools};

    #[test]
    fn needs_a_sign_in_only_while_no_agent_is_signed_in() {
        let agents = |list: &[(&str, &str)]| -> Vec<AgentProvider> {
            list.iter()
                .map(|(id, status)| AgentProvider {
                    instance_id: id.to_string(),
                    name: format!("{id} name"),
                    status: status.to_string(),
                })
                .collect()
        };
        let needs = |list: &[(&str, &str)]| needs_sign_in(&agents(list));
        // Claude alone is enough: Codex is no nag.
        assert!(!needs(&[("claudeAgent", "authenticated"), ("codex", "unauthenticated")]));
        // An agent A3Dock can't sign in counts as signed in, and one T3 can't tell may be.
        assert!(!needs(&[("opencode", "authenticated"), ("codex", "unauthenticated")]));
        assert!(!needs(&[("claudeAgent", "unknown"), ("codex", "unauthenticated")]));
        // None signed in, and only an agent A3Dock can't sign in: nothing to offer.
        assert!(!needs(&[("claude_work", "unauthenticated")]));
        assert!(needs(&[("claudeAgent", "unauthenticated"), ("claude_work", "unauthenticated"), ("codex", "unauthenticated")]));
        assert!(!needs(&[]));
        // Only the default instances A3Dock signs in.
        assert_eq!(Agent::from_instance("claudeAgent"), Some(Agent::Claude));
        assert_eq!(Agent::from_instance("claude_work"), None);
    }

    #[test]
    fn reads_tools_status() {
        let line = r#"{"gh":{"installed":true,"signedIn":true,"account":"me","scopes":[]},"ssh":{"installed":false}}"#;
        assert!(serde_json::from_str::<Tools>(line).unwrap().gh.signed_in);
        assert!(!serde_json::from_str::<Tools>(r#"{"gh":{"installed":false}}"#).unwrap().gh.signed_in);
    }
}
