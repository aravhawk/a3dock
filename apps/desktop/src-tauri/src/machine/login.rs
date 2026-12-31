//! A browser sign-in A3Dock runs on a machine (an agent's, GitHub's, or T3 Connect's): one at a
//! time, shown on the machine while it runs, kept awake meanwhile, and cancellable. Each is
//! `tools.sh login <what>` run as a job there (docs/vm-protocol.md); the job is stopped when it
//! ends any other way than done, and its files removed either way: they hold the sign-in page.

use super::MachineRuntime;
use super::relay::CallbackRelay;
use crate::cloud::{Job, bash};
use anyhow::{Context, Result, anyhow, bail};
use serde::Serialize;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Notify;

/// After the page's address, how long the job gets to say what goes with it (a device code, a
/// callback to relay): tools.sh prints them right after.
const PAGE_DETAILS: Duration = Duration::from_secs(3);

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LoginView {
    /// The agent's T3 instance id, "github", or none for T3 Connect.
    pub instance_id: Option<String>,
    /// The agent's name, "GitHub" or "T3 Connect".
    pub name: String,
    pub step: LoginStep,
    /// The device code to type into the page, when the tool shows one.
    pub code: Option<String>,
    /// The sign-in page, once it is open: to open it again when the browser tab was missed or
    /// closed.
    pub url: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum LoginStep {
    Waking,
    /// Starting the login on the machine, until its page opens.
    Starting,
    /// The page is open: the user approves it there.
    Browser,
    /// Signed in: putting it to use, no longer cancellable.
    Finishing,
}

pub(super) struct Login {
    view: LoginView,
    /// Holds a cancel until a cancellable step takes it: one that came during a step that isn't
    /// fires as the next starts.
    cancel: Arc<Notify>,
}

/// The user cancelled the sign-in.
#[derive(Debug)]
pub struct Cancelled;

impl std::fmt::Display for Cancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the sign-in was cancelled")
    }
}

impl std::error::Error for Cancelled {}

/// A line `tools.sh login` prints; anything else is ignored.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Said {
    /// The page to open in the browser here.
    Url(String),
    /// The code to show beside it.
    Code(String),
    /// The CLI's own server waits on this port of the machine's loopback for the browser.
    Callback(u16),
    /// ...and is reachable from the edge on this port while the job runs.
    Relay(u16),
    Done,
}

pub fn parse(line: &str) -> Option<Said> {
    let (word, rest) = line.trim().split_once(' ').unwrap_or((line.trim(), ""));
    let rest = rest.trim();
    Some(match word {
        "A3DOCK_URL" if rest.starts_with("https://") => Said::Url(rest.to_owned()),
        "A3DOCK_CODE" if !rest.is_empty() => Said::Code(rest.to_owned()),
        "A3DOCK_CALLBACK" => Said::Callback(rest.parse().ok()?),
        "A3DOCK_RELAY" => Said::Relay(rest.parse().ok()?),
        "A3DOCK_DONE" => Said::Done,
        _ => return None,
    })
}

/// How long a sign-in may take to reach its page, then to be approved.
pub(crate) struct Timeouts {
    pub page: Duration,
    pub approve: Duration,
}

impl MachineRuntime {
    /// Wakes the machine and runs `login` on it as its sign-in for `instance_id` (an agent's,
    /// "github", none for T3 Connect) named `name`, through to what puts the sign-in to use: it
    /// ends shown with its outcome.
    pub(super) async fn run_login(
        &self,
        instance_id: Option<&str>,
        name: &str,
        login: impl Future<Output = Result<()>>,
    ) -> Result<()> {
        {
            let mut current = self.login.lock().unwrap();
            if let Some(other) = &*current {
                bail!("the {} sign-in is still open there; finish or cancel it first", other.view.name);
            }
            *current = Some(Login {
                view: LoginView {
                    instance_id: instance_id.map(str::to_owned),
                    name: name.to_owned(),
                    step: LoginStep::Waking,
                    code: None,
                    url: None,
                },
                cancel: Arc::new(Notify::new()),
            });
        }
        self.shared.changed();
        let result = async {
            // A wake runs to the end even when cancelled meanwhile: halfway would leave it unsure.
            self.ensure_awake(&format!("the {name} sign-in")).await?;
            self.set_login_step(LoginStep::Starting);
            self.kept_awake(login).await
        }
        .await;
        self.login.lock().unwrap().take();
        self.shared.changed();
        result
    }

    /// Runs `tools.sh login <what>` there as a job and follows it to the end of the sign-in:
    /// its page opens here, with its code shown and its callback relayed. `prepare` (cancellable,
    /// as following is) runs first; starting can't be: a started job is always known, and
    /// stopped unless it was followed to its end.
    pub(super) async fn run_login_job(
        &self,
        what: &str,
        prepare: impl Future<Output = Result<()>>,
        name: &str,
        timeouts: Timeouts,
    ) -> Result<()> {
        self.cancellable(prepare).await?;
        let (cloud, id) = (&self.shared.cloud, self.id());
        let mut job = cloud.start_job(&id, &format!("exec /root/.a3dock/tools.sh login {what}")).await?;
        let followed = self
            .cancellable(follow_login(
                &mut job,
                name,
                &timeouts,
                |port| self.route(port),
                self.shared.http.clone(),
                |url, code| {
                    self.set_login_code(code);
                    self.open_login_page(url)
                },
            ))
            .await;
        finish_login(cloud, &id, what, &job, followed.is_err()).await;
        followed
    }
}

pub(crate) async fn finish_login(cloud: &crate::cloud::Provider, id: &str, what: &str, job: &Job, failed: bool) {
    // Not after a cold boot meanwhile: its pid may be any process's by then.
    if failed
        && let Err(e) =
            cloud.exec(id, &bash(&format!("{} || exit 0; {}", job.on_its_boot(), stop_tree(job.pid())))).await
    {
        tracing::warn!("stopping the sign-in on {id}: {e:#}");
    }
    if let Err(e) = job.remove().await {
        tracing::debug!("removing the sign-in's files on {id}: {e:#}");
    }
    // What the vendor's CLI printed (its sign-in address among it), and the browser hook:
    // `tools.sh` removes them as it ends, not when stopped.
    let leftovers = format!(
        "rm -f $HOME/.a3dock/jobs/{what}.raw $HOME/.a3dock/jobs/{what}.url $HOME/.a3dock/jobs/{what}.browser $HOME/.a3dock/jobs/{what}.in"
    );
    if crate::cloud::shell_quote(what) == what
        && let Err(e) = cloud.exec(id, &leftovers).await
    {
        tracing::debug!("removing the sign-in's output on {id}: {e:#}");
    }
}

/// Opens the job's page once it said what goes with it, and waits for the approval. A job
/// that needs no sign-in (still signed in) ends without a page.
pub(crate) async fn follow_login(
    job: &mut Job,
    name: &str,
    timeouts: &Timeouts,
    route: impl Fn(u16) -> Result<crate::cloud::Edge>,
    http: reqwest::Client,
    show: impl FnOnce(&str, Option<String>) -> Result<()>,
) -> Result<()> {
    let failed = || format!("the {name} sign-in failed");
    let mut url = None;
    let mut callback = None;
    let mut relay = None;
    let mut code = None;
    let page_by = tokio::time::Instant::now() + timeouts.page;
    loop {
        let complete = url.is_some() && (code.is_some() || (callback.is_some() && relay.is_some()));
        if complete {
            break;
        }
        // Its details come right after the page's address.
        let wait =
            if url.is_some() { PAGE_DETAILS } else { page_by.saturating_duration_since(tokio::time::Instant::now()) };
        let line = match tokio::time::timeout(wait, job.next_line()).await {
            Ok(line) => line?,
            Err(_) if url.is_some() => break,
            Err(_) => bail!("the {name} sign-in did not start on the machine"),
        };
        let Some(line) = line else {
            // Ended: done without a page (signed in already), or failed.
            job.finish().await.with_context(failed)?;
            if url.is_none() {
                return Ok(());
            }
            bail!("the {name} sign-in ended before it was approved");
        };
        match parse(&line) {
            Some(Said::Url(u)) => url = url.or(Some(u)),
            Some(Said::Code(c)) => code = Some(c),
            Some(Said::Callback(p)) => callback = Some(p),
            Some(Said::Relay(p)) => relay = Some(p),
            Some(Said::Done) => {
                job.finish().await.with_context(failed)?;
                return Ok(());
            }
            None => {}
        }
    }
    let url = url.ok_or_else(|| anyhow!("the {name} sign-in has no page"))?;
    // The browser's redirect to localhost lands here, and goes on to the machine.
    let _relay = match (callback, relay) {
        (Some(port), Some(remote)) => Some(
            CallbackRelay::open(http, route(remote)?, port)
                .await
                .with_context(|| format!("relaying the {name} sign-in's callback on port {port}"))?,
        ),
        (Some(port), None) => {
            bail!("the {name} sign-in waits on port {port} on the machine, which this computer can't reach")
        }
        _ => None,
    };
    show(&url, code)?;
    tokio::time::timeout(timeouts.approve, job.finish())
        .await
        .map_err(|_| anyhow!("the {name} sign-in was not finished in the browser"))?
        .with_context(failed)
}

impl MachineRuntime {
    /// Runs `f` until it ends or the running sign-in is cancelled.
    async fn cancellable<T>(&self, f: impl Future<Output = Result<T>>) -> Result<T> {
        let cancel = self.login.lock().unwrap().as_ref().map(|l| l.cancel.clone());
        let cancel = cancel.ok_or_else(|| anyhow!("no sign-in runs there"))?;
        tokio::select! {
            biased;
            _ = cancel.notified() => Err(Cancelled.into()),
            done = f => done,
        }
    }

    /// Opens the sign-in's page here: the user takes it from there. Kept on the sign-in, so a
    /// page the browser didn't show (or a tab closed too soon) can be opened again.
    fn open_login_page(&self, url: &str) -> Result<()> {
        if let Some(login) = self.login.lock().unwrap().as_mut() {
            login.view.url = Some(url.to_owned());
        }
        if let Err(e) = crate::app::open_web_page(url) {
            tracing::warn!("opening the sign-in page: {e:#}");
        }
        self.set_login_step(LoginStep::Browser);
        Ok(())
    }

    fn set_login_code(&self, code: Option<String>) {
        if let Some(login) = self.login.lock().unwrap().as_mut() {
            login.view.code = code;
        }
        self.shared.changed();
    }

    pub(super) fn set_login_step(&self, step: LoginStep) {
        if let Some(login) = self.login.lock().unwrap().as_mut() {
            login.view.step = step;
        }
        self.shared.changed();
    }

    /// Ends the running sign-in, if any: it fails with `Cancelled`.
    pub fn cancel_login(&self) {
        if let Some(login) = &*self.login.lock().unwrap() {
            login.cancel.notify_one();
        }
    }

    pub fn login_view(&self) -> Option<LoginView> {
        self.login.lock().unwrap().as_ref().map(|l| l.view.clone())
    }
}

/// Ends the job `pid` started and everything under it: a CLI under `script` runs in a session
/// of its own and may outlive a signal to the job's group, keeping its callback port.
fn stop_tree(pid: u32) -> String {
    format!(
        "d() {{ for c in $(ps -o pid= --ppid \"$1\" 2>/dev/null); do echo \"$c\"; d \"$c\"; done; }}; \
         t=\"$(d {pid}) {pid}\"; kill -TERM $t 2>/dev/null; \
         for _ in $(seq 1 20); do a=0; for p in $t; do kill -0 \"$p\" 2>/dev/null && a=1; done; [ $a = 1 ] || break; sleep 0.1; done; \
         kill -KILL $t 2>/dev/null; exit 0"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_what_a_sign_in_job_says() {
        assert_eq!(
            parse("A3DOCK_URL https://github.com/login/device"),
            Some(Said::Url("https://github.com/login/device".into()))
        );
        assert_eq!(parse("A3DOCK_CODE ABCD-1234\r"), Some(Said::Code("ABCD-1234".into())));
        assert_eq!(parse("A3DOCK_CALLBACK 1455"), Some(Said::Callback(1455)));
        assert_eq!(parse("A3DOCK_RELAY 3776"), Some(Said::Relay(3776)));
        assert_eq!(parse("A3DOCK_DONE"), Some(Said::Done));
        assert_eq!(parse("A3DOCK_URL http://insecure.example"), None);
        assert_eq!(parse("A3DOCK_CALLBACK later"), None);
        assert_eq!(parse("! First copy your one-time code: ABCD-1234"), None);
        assert_eq!(parse(""), None);
    }

    /// `ps --ppid` is procps', as on the VM.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn stops_a_whole_tree() {
        // A child in a session of its own, as `script` makes, survives a signal to the group.
        let mut parent = tokio::process::Command::new("bash")
            .arg("-c")
            .arg("setsid sleep 300 & echo $!; wait")
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut out = tokio::io::BufReader::new(parent.stdout.take().unwrap());
        let mut line = String::new();
        tokio::io::AsyncBufReadExt::read_line(&mut out, &mut line).await.unwrap();
        let child: i32 = line.trim().parse().unwrap();
        let pid = parent.id().unwrap();
        let status = std::process::Command::new("bash").arg("-c").arg(stop_tree(pid)).status().unwrap();
        assert!(status.success());
        let _ = parent.wait().await;
        // Gone, or a zombie waiting for init to reap it.
        let gone = (0..50).any(|_| {
            std::thread::sleep(std::time::Duration::from_millis(40));
            let stat = std::fs::read_to_string(format!("/proc/{child}/stat")).unwrap_or_default();
            let alive = unsafe { libc::kill(child, 0) } == 0;
            !alive || stat.contains(") Z ")
        });
        assert!(gone, "the detached child is gone too");
    }
}
