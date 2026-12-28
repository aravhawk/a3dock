//! Reproducible setup shared between unrelated sandbox APIs. Provider images,
//! terminal histories, browser sessions and arbitrary files never cross a workspace.
use crate::cloud::Provider;
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};

#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Recipe {
    pub tools: bool,
    #[serde(default)]
    pub packages: Vec<String>,
}

impl Recipe {
    pub fn checked(tools: bool, mut packages: Vec<String>) -> Result<Self> {
        ensure!(packages.len() <= 64, "Choose up to 64 packages.");
        for p in &packages {
            ensure!(
                p.len() <= 80
                    && p.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
                    && p.bytes().all(|c| c.is_ascii_alphanumeric() || b".+-_".contains(&c)),
                "Use package names only, separated by spaces."
            );
        }
        packages.sort();
        packages.dedup();
        Ok(Self { tools, packages })
    }

    /// Validate again on load. Never paste unchecked catalog data into a command.
    pub async fn install(&self, provider: &Provider, id: &str) -> Result<()> {
        let checked = Self::checked(self.tools, self.packages.clone())?;
        if !checked.packages.is_empty() {
            let packages = checked.packages.join(" ");
            let command = format!(
                "if command -v apt-get >/dev/null; then apt-get update -qq && DEBIAN_FRONTEND=noninteractive apt-get install -y -qq --no-install-recommends {packages}; else dnf install -y -q {packages}; fi"
            );
            provider.exec_ok(id, &command).await?;
        }
        let args = if checked.tools { "install gh claude codex ssh-keygen" } else { "ensure-profile" };
        provider.exec_ok(id, &format!("/root/.a3dock/tools.sh {args}")).await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn package_list_is_reproducible_and_cannot_inject_commands_or_options() {
        for bad in ["", "-y", "--config=bad", "sh;rm", "a\nb", "foo/bar", "a b", "$(echo)", "x|y", "a*"] {
            assert!(Recipe::checked(true, vec![bad.into()]).is_err(), "{bad}");
        }
        let recipe = Recipe::checked(true, vec!["jq".into(), "g++".into(), "jq".into()]).unwrap();
        assert_eq!(recipe.packages, ["g++", "jq"]);
        assert!(Recipe::checked(false, vec!["git".into(); 65]).is_err());
    }
}
