//! The machine's T3 projects, and adding one the way T3 Code's "Add to another machine" does:
//! `projectClone.start` on the machine's server, which clones and registers the project and
//! shows its progress in T3 Code, then the env files written in with `projects.writeFile`.

use super::{MachineRuntime, Power};
use crate::projects::{self, Project};
use crate::proxy::upstream;
use anyhow::{bail, Result};
use serde::Serialize;
use serde_json::{json, Value};
use std::time::Duration;

/// Long enough for a large repository on a slow link.
const CLONE_TIMEOUT: Duration = Duration::from_secs(60 * 60);

#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct MachineProject {
    /// T3's project id on the machine; while A3Dock adds it, the local project's id.
    pub id: String,
    pub title: String,
    pub repo_key: Option<String>,
    /// Set while A3Dock adds it: how far that is, as T3 Code words clone progress.
    pub status: Option<String>,
}

impl MachineRuntime {
    /// Its projects as last seen: on the machine when it last ran or slept. Never wakes it.
    pub fn projects(&self) -> Vec<MachineProject> {
        let adding = self.adding.lock().unwrap().clone();
        let mut out: Vec<MachineProject> = self
            .projects
            .lock()
            .unwrap()
            .iter()
            .filter(|p| !adding.iter().any(|a| a.repo_key.is_some() && a.repo_key == p.repo_key))
            .cloned()
            .collect();
        out.extend(adding);
        out
    }

    pub(super) fn set_projects_from(&self, shell: &Value) {
        let scratch = self.cache.lock().unwrap().scratch_root();
        let projects = projects::live(shell)
            // T3 Code lists its scratch folder as "No project", not as a project.
            .filter(|p| scratch.is_none() || p["workspaceRoot"].as_str() != scratch.as_deref())
            .map(|p| MachineProject {
                id: p["id"].as_str().unwrap_or_default().to_owned(),
                title: p["title"].as_str().unwrap_or_default().to_owned(),
                repo_key: projects::repo_key(p),
                status: None,
            })
            .collect();
        *self.projects.lock().unwrap() = projects;
        self.shared.changed();
    }

    /// Reads the projects from the machine if it runs.
    pub async fn refresh_projects(&self) {
        if self.power() != Power::Running {
            return;
        }
        match self.shell_snapshot().await {
            Ok(shell) => self.set_projects_from(&shell),
            Err(e) => tracing::warn!("reading projects on {}: {e:#}", self.id()),
        }
    }

    /// Clones `project` from this computer's T3 Code onto the machine and copies `files` (path,
    /// contents) into it. Resolves when the clone is done; the project shows in T3 Code, with
    /// the clone's progress, as soon as it starts.
    pub async fn add_project(&self, project: &Project, files: Vec<(String, String)>) -> Result<Vec<String>> {
        if self.projects.lock().unwrap().iter().any(|p| p.repo_key.as_deref() == Some(&project.repo_key)) {
            bail!("{} is already on {}", project.title, self.record().name);
        }
        {
            let mut adding = self.adding.lock().unwrap();
            if adding.iter().any(|a| a.repo_key.as_deref() == Some(&project.repo_key)) {
                bail!("{} is already being added", project.title);
            }
            adding.push(MachineProject {
                id: project.id.clone(),
                title: project.title.clone(),
                repo_key: Some(project.repo_key.clone()),
                status: Some("Waking the machine".into()),
            });
        }
        self.shared.changed();
        let result = async {
            self.ensure_awake(&format!("adding {}", project.title)).await?;
            self.kept_awake(self.clone_project(project, files)).await
        }
        .await;
        self.adding.lock().unwrap().retain(|a| a.repo_key.as_deref() != Some(&project.repo_key));
        self.refresh_projects().await;
        self.shared.changed();
        result
    }

    /// Returns the files that could not be copied, with their reason.
    async fn clone_project(&self, project: &Project, files: Vec<(String, String)>) -> Result<Vec<String>> {
        let up = self.upstream()?;
        let config = upstream::call(&up, "server.getConfig", json!({})).await?;
        let head = super::handoff::Head::current(&project.path).await;
        let requested = uuid();
        let remote = projects::https_clone_url(&project.remote_url);
        if let Ok(url) = url::Url::parse(&remote)
            && (!url.username().is_empty() || url.password().is_some() || url.query().is_some())
        {
            bail!("Use a Git remote URL without embedded credentials or query parameters.");
        }
        let started = upstream::call(
            &up,
            "projectClone.start",
            json!({
                "projectId": requested,
                "title": project.title,
                "createdAt": chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
                "remoteUrl": remote,
                "destinationPath": projects::clone_destination(&config["settings"], project),
            }),
        )
        .await
        .map_err(|e| self.explain_clone_failure(e))?;
        // The server clones for the existing project when one already owns the destination.
        let project_id = started["projectId"].as_str().unwrap_or_default().to_owned();
        let cwd = started["cwd"].as_str().unwrap_or_default().to_owned();
        self.set_adding_status(&project.repo_key, "Connecting");

        let (outcome, _) = upstream::subscribe_until(&up, "subscribeProjectClones", json!({}), CLONE_TIMEOUT, |clones| {
            let clone = clones.as_array()?.iter().find(|c| c["projectId"] == project_id.as_str())?;
            match clone["phase"].as_str()? {
                "done" => Some(Ok(())),
                "failed" => Some(Err(clone["error"].as_str().unwrap_or("the clone failed").to_owned())),
                "cancelled" => Some(Err("the clone was cancelled in T3 Code".to_owned())),
                _ => {
                    self.set_adding_status(&project.repo_key, &progress(clone));
                    None
                }
            }
        })
        .await?;
        match outcome {
            Some(Ok(())) => {}
            Some(Err(e)) => return Err(self.explain_clone_failure(anyhow::anyhow!(e))),
            None => bail!("T3 Code stopped reporting the clone"),
        }

        // A reused T3 project can already hold work. Only switch a new clone.
        if project_id == requested
            && let Some(head) = head
        {
            self.set_adding_status(&project.repo_key, "Checking out your local branch");
            head.transfer(self, &cwd).await?;
        }
        let mut failed = Vec::new();
        for (path, contents) in files {
            let relative = if project.subdirectory.is_empty() { path.clone() } else { format!("{}/{path}", project.subdirectory) };
            let written = upstream::call(
                &up,
                "projects.writeFile",
                json!({ "cwd": cwd, "relativePath": relative, "contents": contents }),
            )
            .await;
            if let Err(e) = written {
                failed.push(format!("{path}: {e:#}"));
            }
        }
        Ok(failed)
    }

    fn set_adding_status(&self, repo_key: &str, status: &str) {
        if let Some(a) = self.adding.lock().unwrap().iter_mut().find(|a| a.repo_key.as_deref() == Some(repo_key)) {
            a.status = Some(status.to_owned());
        }
        self.shared.changed();
    }
}

/// T3's `projectCloneProgressSummary`: "Receiving objects · 42% · 1.2 MiB/s".
fn progress(clone: &Value) -> String {
    let stage = match clone["stage"].as_str().unwrap_or_default() {
        "counting" => "Counting objects",
        "receiving" => "Receiving objects",
        "resolving" => "Resolving deltas",
        "checkout" => "Checking out files",
        _ => "Connecting",
    };
    let mut parts = vec![stage.to_owned()];
    if let Some(percent) = clone["percent"].as_u64() {
        parts.push(format!("{percent}%"));
    }
    if clone["stalled"] == true {
        parts.push("Stalled".into());
    } else if let Some(detail) = clone["detail"].as_str().filter(|d| !d.is_empty()) {
        parts.push(detail.to_owned());
    }
    parts.join(" · ")
}

/// A clone the git host turned away: the machine's git uses the GitHub login made on it
/// (`gh auth setup-git`), which is missing or has no access to the repo.
fn refused_by_host(text: &str) -> bool {
    ["Authentication failed", "could not read Username", "Permission denied", "Repository not found", "terminal prompts disabled"]
        .iter()
        .any(|s| text.contains(s))
}

impl MachineRuntime {
    fn explain_clone_failure(&self, e: anyhow::Error) -> anyhow::Error {
        let text = format!("{e:#}");
        if !refused_by_host(&text) {
            return e;
        }
        let r = self.record();
        let advice = match r.github {
            Some(false) => format!("{} isn't signed in to GitHub: sign in there (its details, GitHub · Sign in), then add the project again.", r.name),
            _ => format!(
                "The GitHub account {} is signed in to has no access to this repo: sign in there with one that has (its details, GitHub), then add the project again.",
                r.name
            ),
        };
        anyhow::anyhow!("{text}\n{advice}")
    }
}

/// A random v4 UUID, the form of T3's project ids.
fn uuid() -> String {
    let b: [u8; 16] = rand::random();
    let hex = |r: std::ops::Range<usize>| b[r].iter().map(|x| format!("{x:02x}")).collect::<String>();
    format!(
        "{}-{}-4{}-{:x}{}-{}",
        hex(0..4),
        hex(4..6),
        &hex(6..8)[1..],
        8 | (b[8] & 0x3),
        &hex(8..10)[1..],
        hex(10..16)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uuids_are_v4() {
        let id = uuid();
        assert_eq!(id.len(), 36);
        let parts: Vec<&str> = id.split('-').collect();
        assert_eq!(parts.iter().map(|p| p.len()).collect::<Vec<_>>(), [8, 4, 4, 4, 12]);
        assert!(parts[2].starts_with('4'));
        assert!(matches!(parts[3].chars().next(), Some('8' | '9' | 'a' | 'b')));
    }

    #[test]
    fn tells_a_refused_clone() {
        assert!(refused_by_host("fatal: Authentication failed for 'https://github.com/a/b.git/'"));
        assert!(refused_by_host("remote: Repository not found."));
        assert!(!refused_by_host("fatal: destination path exists"));
    }

    #[test]
    fn words_progress_like_t3() {
        let c = serde_json::json!({"stage": "receiving", "percent": 42, "detail": "1.2 MiB/s", "stalled": false});
        assert_eq!(progress(&c), "Receiving objects · 42% · 1.2 MiB/s");
    }
}
