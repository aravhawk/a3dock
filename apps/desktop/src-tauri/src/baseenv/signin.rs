//! A sign-in on the base env: `tools.sh login …` as a job, its page opened here.

use super::{BaseEnv, Cancel, LoginJob, LoginPhase, StepId};
use crate::agent37::Job;
use anyhow::{anyhow, bail, Context, Result};
use tokio::time::Instant;

impl BaseEnv {
    /// True once signed in, false when cancelled.
    pub(super) async fn sign_in(&self, id: &str, step: StepId, cancel: &Cancel) -> Result<bool> {
        let (what, name) = match step {
            StepId::Github => ("gh", "GitHub"),
            StepId::Claude => ("claude", "Claude Code"),
            StepId::Codex => ("codex", "Codex"),
            StepId::Ssh => bail!("the SSH key step has no sign-in"),
        };
        match cancel.or(self.ensure_tools(id)).await {
            Some(ready) => ready?,
            None => return Ok(false),
        }
        if cancel.is_cancelled() {
            return Ok(false);
        }
        // Not cancellable: a started job must be known to be stopped.
        let command = self.tools(&format!("login {what}"));
        let mut job = self.inner.client.start_job(id, &command).await.with_context(|| format!("starting the {name} sign-in"))?;
        let saved = LoginJob { id: job.id().to_owned(), pid: job.pid() };
        self.update_record(|r| r.login_job = Some(saved.clone()));
        let followed = self.follow(id, step, &mut job, cancel).await;
        let done = match followed {
            Ok(true) => {
                let _ = job.remove().await;
                self.remove_login_files(id).await;
                // `wait` for the failure message; the job is over and read.
                job.wait().await.map(|()| true)
            }
            other => {
                self.stop_job(id, &saved).await;
                other
            }
        };
        self.update_record(|r| r.login_job = None);
        done.with_context(|| format!("signing in to {name}"))
    }

    /// Stops a sign-in job, its whole process tree, and removes its files.
    pub(super) async fn stop_job(&self, id: &str, job: &LoginJob) {
        if let Err(e) = self.stop_tree(id, job.pid).await {
            tracing::warn!("{e:#}");
        }
        let job = Job::resume(&self.inner.client, id, &job.id, job.pid);
        if let Err(e) = job.kill().await {
            tracing::warn!("{e:#}");
        }
        let _ = job.remove().await;
        self.remove_login_files(id).await;
    }

    /// `tools.sh` keeps the vendor's own output, with the sign-in address, beside the job's.
    async fn remove_login_files(&self, id: &str) {
        let files = r#"rm -f "$HOME"/.a3dock/jobs/*.raw "$HOME"/.a3dock/jobs/*.url "$HOME"/.a3dock/jobs/*.browser"#;
        let _ = self.inner.client.exec_read(id, files).await;
    }

    /// Follows the job to its end (true) or a cancel (false), opening its page on the way.
    async fn follow(&self, id: &str, step: StepId, job: &mut Job, cancel: &Cancel) -> Result<bool> {
        let options = &self.inner.options;
        let mut deadline = Instant::now() + options.url_timeout;
        let (mut url, mut code): (Option<String>, Option<String>) = (None, None);
        let (mut opened, mut finishing) = (false, false);
        // Closes the callback port when the sign-in ends.
        let mut forward: Option<Box<dyn Send>> = None;
        loop {
            let next = tokio::time::timeout_at(deadline, job.next_line());
            let next = if finishing {
                next.await
            } else {
                match cancel.or(next).await {
                    Some(next) => next,
                    None => return Ok(false),
                }
            };
            let line = next.map_err(|_| {
                if opened {
                    anyhow!("the sign-in wasn't approved in time")
                } else {
                    anyhow!("the sign-in showed no page in time")
                }
            })??;
            let Some(line) = line else { return Ok(true) };
            let (word, rest) = line.trim().split_once(' ').unwrap_or((line.trim(), ""));
            let mut callback = None;
            match word {
                // Only ever a web page: this is opened on this computer.
                "A3DOCK_URL" if rest.starts_with("https://") && url::Url::parse(rest).is_ok() => url = Some(rest.to_owned()),
                "A3DOCK_CODE" => code = Some(rest.to_owned()),
                "A3DOCK_CALLBACK" => callback = rest.parse::<u16>().ok(),
                "A3DOCK_DONE" => {
                    finishing = true;
                    self.set_login(|l| l.phase = LoginPhase::Finishing);
                }
                _ => {}
            }
            self.set_login(|l| (l.url, l.code) = (url.clone(), code.clone()));
            // GitHub's page is of no use before its code is shown.
            let page = url.as_deref().filter(|_| !opened && !finishing && (step != StepId::Github || code.is_some()));
            if step != StepId::Github && forward.is_none() {
                let port = callback.or_else(|| page.and_then(callback_port));
                if let Some(port) = port {
                    // The port is forwarded before the browser can be redirected to it.
                    let forwarding = self.inner.forwarder.forward(id, port);
                    match cancel.or(forwarding).await {
                        Some(made) => forward = Some(made.context("connecting the sign-in back to this computer")?),
                        None => return Ok(false),
                    }
                }
            }
            if let Some(page) = page {
                if let Err(e) = (self.inner.open_url)(page) {
                    // The view still shows the address.
                    tracing::warn!("opening the sign-in page: {e:#}");
                }
                opened = true;
                deadline = Instant::now() + options.login_timeout;
                self.set_login(|l| l.phase = LoginPhase::Browser);
            }
        }
    }

    fn set_login(&self, f: impl FnOnce(&mut super::BaseEnvLogin)) {
        let changed = {
            let mut s = self.state();
            s.login.as_mut().is_some_and(|login| {
                let before = login.clone();
                f(login);
                *login != before
            })
        };
        if changed {
            self.changed();
        }
    }
}

/// The port of a `redirect_uri=http://localhost:<port>/...` (or 127.0.0.1) parameter.
pub(super) fn callback_port(url: &str) -> Option<u16> {
    let url = url::Url::parse(url).ok()?;
    let redirect = url.query_pairs().find(|(k, _)| k == "redirect_uri")?.1;
    let redirect = url::Url::parse(&redirect).ok()?;
    matches!(redirect.host_str()?, "localhost" | "127.0.0.1").then_some(())?;
    redirect.port()
}
