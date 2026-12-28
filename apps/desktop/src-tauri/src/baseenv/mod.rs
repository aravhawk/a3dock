//! The base env: a setup VM with no T3 on it, where the user signs in to their tools, saved as
//! the one template their machines are made from. See docs/baseenv.md.
//!
//! `BaseEnv` is a cheap-to-clone handle. Its operations run in tasks of their own, so a caller
//! that stops waiting never leaves one half done.

mod save;
mod signin;
#[cfg(test)]
pub(crate) mod tests;
mod types;

pub use types::*;

use crate::agent37::{self, bash, pricing, shell_quote, Client, Instance, NewInstance};
use crate::ssh::Ssh;
use anyhow::{anyhow, bail, Context, Result};
use base64::Engine;
use futures_util::future::BoxFuture;
use futures_util::FutureExt;
use rand::RngExt;
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tokio::sync::Notify;

/// The image a fresh base env is made from.
const IMAGE: &str = "agent37-ubuntu";
const DISK_GB: u32 = pricing::DEFAULT_DISK_GB;
/// `metadata.role` of the base env VM.
const ROLE: &str = "baseenv";
/// How long a sync command the user waits on may take.
const EXEC_LIMIT: Duration = Duration::from_secs(90);
/// What `tools.sh install` takes, one at a time so the UI can say which.
const TOOLS: [(&str, &str); 4] =
    [("gh", "GitHub CLI"), ("claude", "Claude Code"), ("codex", "Codex"), ("ssh-keygen", "SSH")];

/// Reaches the base env from this computer, for the sign-ins whose page redirects to
/// `localhost`. `Ssh` is the real one.
pub trait Forwarder: Send + Sync + 'static {
    /// Run before the VM is created, so it has what it needs at boot.
    fn prepare(&self) -> BoxFuture<'_, Result<()>>;
    /// Forwards this computer's loopback `port` to the same one on `instance`, until the
    /// returned value is dropped.
    fn forward<'a>(&'a self, instance: &'a str, port: u16) -> BoxFuture<'a, Result<Box<dyn Send>>>;
}

impl Forwarder for Ssh {
    fn prepare(&self) -> BoxFuture<'_, Result<()>> {
        async move { self.ensure_key().await.map(drop) }.boxed()
    }

    fn forward<'a>(&'a self, instance: &'a str, port: u16) -> BoxFuture<'a, Result<Box<dyn Send>>> {
        async move {
            self.ensure_key().await?;
            // A newly registered key takes about a minute to reach a running VM.
            self.wait_until_reachable(instance, Duration::from_secs(180)).await?;
            Ok(Box::new(self.forward_port(instance, port, port).await?) as Box<dyn Send>)
        }
        .boxed()
    }
}

/// Where things are and what they are called. The default is the app's; tests change it.
#[derive(Clone, Debug)]
pub struct Options {
    /// `metadata.app` of the VM.
    pub app: String,
    /// Names start with it: `<prefix>baseenv-…` for the VM, `<prefix>base-…` for templates.
    pub prefix: String,
    /// `$HOME` on the VM. `tools.sh` itself assumes `/root`.
    pub home: String,
    /// Prefixed to `/etc`, `/usr` and `/tmp` in the cleanup before a save. "" is the VM's own.
    pub system_root: String,
    /// The `tools.sh` put on the VM.
    pub tools: String,
    /// For a sign-in to show its page.
    pub url_timeout: Duration,
    /// For the user to approve it.
    pub login_timeout: Duration,
    /// For a VM whose create was never answered to show up, after which it is forgotten.
    pub create_grace: Duration,
    /// For a save's snapshot to be ready.
    pub snapshot_timeout: Duration,
    pub snapshot_poll: Duration,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            app: crate::branding::APP_TAG.into(),
            prefix: format!("{}-", crate::branding::APP_TAG),
            home: "/root".into(),
            system_root: String::new(),
            tools: include_str!("../machine/tools.sh").into(),
            url_timeout: Duration::from_secs(60),
            login_timeout: Duration::from_secs(15 * 60),
            create_grace: Duration::from_secs(5 * 60),
            snapshot_timeout: Duration::from_secs(10 * 60),
            snapshot_poll: Duration::from_secs(1),
        }
    }
}

type OnChange = Arc<dyn Fn() + Send + Sync>;
type OpenUrl = Arc<dyn Fn(&str) -> Result<()> + Send + Sync>;

/// Asks the running operation to stop.
#[derive(Default)]
struct Cancel {
    set: AtomicBool,
    notify: Notify,
}

impl Cancel {
    fn cancel(&self) {
        self.set.store(true, Ordering::SeqCst);
        self.notify.notify_waiters();
    }

    fn is_cancelled(&self) -> bool {
        self.set.load(Ordering::SeqCst)
    }

    async fn cancelled(&self) {
        let notified = self.notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if !self.is_cancelled() {
            notified.await;
        }
    }

    /// `f`'s output, or None once cancelled (`f` is then dropped).
    async fn or<T>(&self, f: impl Future<Output = T>) -> Option<T> {
        tokio::select! {
            biased;
            _ = self.cancelled() => None,
            v = f => Some(v),
        }
    }
}

/// What runs exclusively: one at a time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Op {
    Start,
    Step(StepId),
    Save,
    Discard,
    DeleteTemplate,
    Resume,
}

impl Op {
    fn busy(self) -> &'static str {
        match self {
            Op::Start => "your base env is still being set up",
            Op::Step(_) => "another sign-in is still open on the base env; finish or cancel it first",
            Op::Save => "your template is being saved; wait for it to finish",
            Op::Discard => "your base env is being deleted",
            Op::DeleteTemplate => "your template is being deleted",
            Op::Resume => "Your base env is still being checked. Try again in a moment.",
        }
    }
}

#[derive(Default)]
struct State {
    saved: Persisted,
    env: EnvState,
    detail: String,
    status: Option<Status>,
    login: Option<BaseEnvLogin>,
    busy: Option<(Op, Arc<Cancel>)>,
    /// The record was loaded from disk and not checked against Agent37 yet.
    needs_resume: bool,
    /// Numbers status checks, so a slow one never overwrites a newer one.
    status_started: u64,
    status_applied: u64,
}

struct Inner {
    client: Client,
    forwarder: Arc<dyn Forwarder>,
    persist: Arc<dyn Persist>,
    on_change: OnChange,
    open_url: OpenUrl,
    options: Options,
    state: Mutex<State>,
    /// Signalled when the exclusive operation ends.
    idle: Notify,
    /// Held while something writes to the VM in the background (`refresh`), and by a save, so
    /// nothing puts A3Dock's files back between its cleanup and its snapshot.
    vm: tokio::sync::Mutex<()>,
}

/// Releases the exclusive operation, also when its task panics.
struct Claim {
    env: BaseEnv,
    cancel: Arc<Cancel>,
}

impl Drop for Claim {
    fn drop(&mut self) {
        {
            let mut s = self.env.state();
            s.busy = None;
            s.login = None;
        }
        self.env.inner.idle.notify_waiters();
        self.env.changed();
    }
}

#[derive(Clone)]
pub struct BaseEnv {
    inner: Arc<Inner>,
}

impl BaseEnv {
    /// `on_change`: `view()` changed. `open_url`: show a sign-in's page in the browser here.
    /// Both may be called from any task and must not block.
    pub fn new(
        client: Client,
        ssh: Ssh,
        persist: Arc<dyn Persist>,
        on_change: impl Fn() + Send + Sync + 'static,
        open_url: impl Fn(&str) -> Result<()> + Send + Sync + 'static,
    ) -> Result<Self> {
        Self::with_options(client, Arc::new(ssh), persist, on_change, open_url, Options::default())
    }

    pub fn with_options(
        client: Client,
        forwarder: Arc<dyn Forwarder>,
        persist: Arc<dyn Persist>,
        on_change: impl Fn() + Send + Sync + 'static,
        open_url: impl Fn(&str) -> Result<()> + Send + Sync + 'static,
        options: Options,
    ) -> Result<Self> {
        let saved = persist.load()?;
        let resume = saved.base_env.is_some();
        let state = State {
            saved,
            needs_resume: resume,
            detail: if resume { "Checking your base env…".into() } else { String::new() },
            ..State::default()
        };
        Ok(Self {
            inner: Arc::new(Inner {
                client,
                forwarder,
                persist,
                on_change: Arc::new(on_change),
                open_url: Arc::new(open_url),
                options,
                state: Mutex::new(state),
                idle: Notify::new(),
                vm: tokio::sync::Mutex::new(()),
            }),
        })
    }

    // What the UI reads.

    pub fn view(&self) -> (Option<BaseEnvView>, Option<TemplateView>) {
        let s = self.state();
        let env = s.saved.base_env.as_ref().map(|record| BaseEnvView {
            id: record.instance_id.clone().unwrap_or_default(),
            state: s.env,
            detail: s.detail.clone(),
            from_template: record.from_template.is_some(),
            size: pricing::SMALL.id,
            steps: types::steps(s.status.as_ref()),
            login: s.login.clone(),
            hourly: pricing::SMALL.hourly(),
        });
        (env, s.saved.template.as_ref().map(TemplateView::from))
    }

    /// The base env VM's id, for "Open terminal".
    pub fn instance_id(&self) -> Option<String> {
        self.state().saved.base_env.as_ref()?.instance_id.clone()
    }

    /// The template new machines are made from: create with its name and `kind: None`, with a
    /// disk of at least `disk_gb`.
    pub fn template_record(&self) -> Option<TemplateRecord> {
        self.state().saved.template.clone()
    }

    // Commands.

    /// Creates the base env VM and installs the tools: from the user's template when `edit` and
    /// there is one. Returns once it is ready (or was discarded meanwhile).
    pub async fn start(&self, edit: bool) -> Result<()> {
        self.exclusive(Op::Start, move |env, cancel| async move { env.do_start(edit, &cancel).await }).await
    }

    /// Runs a checklist step. True when done, false when cancelled.
    pub async fn step(&self, step: StepId) -> Result<bool> {
        self.exclusive(Op::Step(step), move |env, cancel| async move { env.do_step(step, &cancel).await }).await
    }

    /// Ends the sign-in running on the base env, unless it is already finishing.
    pub fn cancel_login(&self) {
        let s = self.state();
        let finishing = s.login.as_ref().is_some_and(|l| l.phase == LoginPhase::Finishing);
        if let Some((Op::Step(_), cancel)) = &s.busy
            && !finishing
        {
            cancel.cancel();
        }
    }

    /// Saves the base env as the template, then deletes the previous template and the VM.
    pub async fn save(&self) -> Result<()> {
        self.exclusive(Op::Save, |env, _| async move { env.do_save().await }).await
    }

    /// Deletes the base env VM without saving, stopping whatever runs on it first. Refused
    /// while a save runs, also one that `resume_on_launch` is finishing.
    pub async fn discard(&self) -> Result<()> {
        let env = self.clone();
        tokio::spawn(async move {
            let claim = env.claim_over_others().await?;
            let done = env.do_discard().await;
            drop(claim);
            done
        })
        .await
        .context("discarding the base env")?
    }

    /// Deletes the template; machines made from it keep running.
    pub async fn delete_template(&self) -> Result<()> {
        self.exclusive_beside_sign_ins(Op::DeleteTemplate, |env| async move { env.do_delete_template().await }).await
    }

    /// Call once at launch: finds the base env VM again (by its metadata), forgets one that is
    /// gone, finishes an interrupted setup or save, and deletes templates left to delete.
    pub async fn resume_on_launch(&self) -> Result<()> {
        self.exclusive(Op::Resume, |env, cancel| async move { env.do_resume(&cancel).await }).await
    }

    /// Re-checks what is signed in. Call about every 20 s while the base env view is shown.
    /// Does nothing while a setup or save runs.
    pub async fn refresh(&self) -> Result<()> {
        let env = self.clone();
        tokio::spawn(async move { env.do_refresh().await }).await.context("checking the base env")?
    }

    // Shared pieces.

    fn state(&self) -> MutexGuard<'_, State> {
        self.inner.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn changed(&self) {
        (self.inner.on_change)();
    }

    /// Changes the state and shows it.
    fn set<T>(&self, f: impl FnOnce(&mut State) -> T) -> T {
        let out = f(&mut self.state());
        self.changed();
        out
    }

    fn show(&self, env: EnvState, detail: impl Into<String>) {
        let detail = detail.into();
        self.set(|s| (s.env, s.detail) = (env, detail));
    }

    /// Changes what is persisted, saves it and shows it. The change holds in memory even when
    /// saving fails.
    fn update(&self, f: impl FnOnce(&mut Persisted)) -> Result<()> {
        let saved = {
            let mut s = self.state();
            f(&mut s.saved);
            if s.saved.base_env.is_none() {
                s.env = EnvState::Creating;
                s.detail.clear();
                s.status = None;
                s.needs_resume = false;
            }
            self.inner.persist.save(&s.saved)
        };
        self.changed();
        saved.context("saving the base env state")
    }

    /// `update` where carrying on matters more than a failed write.
    fn note(&self, f: impl FnOnce(&mut Persisted)) {
        if let Err(e) = self.update(f) {
            tracing::warn!("{e:#}");
        }
    }

    fn update_record(&self, f: impl FnOnce(&mut BaseEnvRecord)) {
        self.note(|p| {
            if let Some(record) = &mut p.base_env {
                f(record);
            }
        });
    }

    fn record(&self) -> Option<BaseEnvRecord> {
        self.state().saved.base_env.clone()
    }

    fn claim(&self, op: Op) -> Result<Claim> {
        let cancel = Arc::new(Cancel::default());
        {
            let mut s = self.state();
            if let Some((running, _)) = &s.busy {
                bail!("{}", running.busy());
            }
            s.busy = Some((op, cancel.clone()));
            s.login = match op {
                Op::Step(step) if step != StepId::Ssh => {
                    Some(BaseEnvLogin { step, phase: LoginPhase::Starting, code: None, url: None })
                }
                _ => None,
            };
        }
        self.changed();
        Ok(Claim { env: self.clone(), cancel })
    }

    /// Cancels what runs and claims the VM for a discard. A save can't be cancelled, so one in
    /// progress refuses it.
    async fn claim_over_others(&self) -> Result<Claim> {
        loop {
            let idle = self.inner.idle.notified();
            tokio::pin!(idle);
            idle.as_mut().enable();
            let (running, resuming_save) = {
                let s = self.state();
                let saving = s.saved.base_env.as_ref().is_some_and(|r| r.saving.is_some());
                (s.busy.clone(), saving && matches!(s.busy, Some((Op::Resume, _))))
            };
            match running {
                Some((Op::Save, _)) => bail!("{}", Op::Save.busy()),
                Some(_) if resuming_save => bail!("{}", Op::Save.busy()),
                Some((_, cancel)) => cancel.cancel(),
                None => match self.claim(Op::Discard) {
                    Ok(claim) => return Ok(claim),
                    Err(_) => continue,
                },
            }
            idle.await;
        }
    }

    async fn exclusive<T, F>(&self, op: Op, f: impl FnOnce(BaseEnv, Arc<Cancel>) -> F) -> Result<T>
    where
        T: Send + 'static,
        F: Future<Output = Result<T>> + Send + 'static,
    {
        let claim = self.claim(op)?;
        let work = f(self.clone(), claim.cancel.clone());
        tokio::spawn(async move {
            let _claim = claim;
            work.await
        })
        .await
        .context("working on the base env")?
    }

    /// Like `exclusive`, but runs next to a sign-in, which doesn't touch what it changes.
    async fn exclusive_beside_sign_ins<F>(&self, op: Op, f: impl FnOnce(BaseEnv) -> F) -> Result<()>
    where
        F: Future<Output = Result<()>> + Send + 'static,
    {
        if matches!(self.state().busy, Some((Op::Step(_), _))) {
            let work = f(self.clone());
            return tokio::spawn(work).await.context("working on the template")?;
        }
        self.exclusive(op, |env, _| f(env)).await
    }

    fn tools_path(&self) -> String {
        format!("{}/.a3dock/tools.sh", self.inner.options.home)
    }

    /// In one exec: the script is small, and `Client::upload`'s borrowing stream can't be shown
    /// `Send` from inside a spawned task.
    async fn upload_tools(&self, id: &str) -> Result<()> {
        let path = self.tools_path();
        let dir = shell_quote(&format!("{}/.a3dock", self.inner.options.home));
        let (path, part) = (shell_quote(&path), shell_quote(&format!("{path}.{}", random(8))));
        let script = base64::engine::general_purpose::STANDARD.encode(&self.inner.options.tools);
        let command = format!(
            "umask 077; mkdir -p {dir} && printf %s {script} | base64 -d > {part} && chmod 700 {part} && mv -f {part} {path}"
        );
        let written = self.inner.client.exec_read(id, &command).await.and_then(|r| {
            if !r.success() {
                bail!("{}", r.said());
            }
            Ok(())
        });
        written.context("installing tools on the base env")
    }

    /// Puts `tools.sh` back if it is gone (a failed save removes it).
    async fn ensure_tools(&self, id: &str) -> Result<()> {
        let check = format!("[ -f {} ]", shell_quote(&self.tools_path()));
        if !self.inner.client.exec_read(id, &check).await?.success() {
            self.upload_tools(id).await?;
        }
        Ok(())
    }

    /// A `tools.sh` command line.
    fn tools(&self, args: &str) -> String {
        format!("bash {} {args}", shell_quote(&self.tools_path()))
    }

    async fn check_status(&self, id: &str) -> Result<Status> {
        let seq = {
            let mut s = self.state();
            s.status_started += 1;
            s.status_started
        };
        let path = shell_quote(&self.tools_path());
        let command = format!("[ -f {path} ] || exit 97; {}", self.tools("status"));
        let checked = async {
            let mut r = self.inner.client.exec_read(id, &command).await?;
            if r.exit_code == Some(97) {
                self.upload_tools(id).await?;
                r = self.inner.client.exec_read(id, &command).await?;
            }
            if !r.success() {
                bail!("checking what is signed in on the base env failed: {}", r.said());
            }
            Status::parse(&r.stdout)
        };
        let status = tokio::time::timeout(EXEC_LIMIT, checked).await.map_err(|_| anyhow!("the base env took too long to answer"))??;
        let changed = {
            let mut s = self.state();
            let current = s.saved.base_env.as_ref().and_then(|r| r.instance_id.as_deref()) == Some(id);
            let apply = current && seq > s.status_applied;
            if apply {
                s.status_applied = seq;
                s.status = Some(status.clone());
            }
            apply
        };
        if changed {
            self.changed();
        }
        Ok(status)
    }

    /// `check_status` whose failure only costs a stale checklist.
    async fn refresh_status(&self, id: &str) {
        if let Err(e) = self.check_status(id).await {
            tracing::warn!("{e:#}");
        }
    }

    /// Drops the record of a VM Agent37 no longer has. True if it did.
    async fn forget_if_gone(&self, id: &str) -> bool {
        let gone = match self.inner.client.instance(id).await {
            Ok(None) => true,
            Ok(Some(i)) => matches!(i.status, agent37::Status::Deleted | agent37::Status::Deleting),
            Err(_) => false,
        };
        if gone {
            self.note(|p| {
                if p.base_env.as_ref().is_some_and(|r| r.instance_id.as_deref() == Some(id)) {
                    p.base_env = None;
                }
            });
        }
        gone
    }

    /// Deletes templates that were replaced or half-made; what fails stays for next time.
    async fn sweep_stale(&self) {
        let (stale, current) = {
            let s = self.state();
            (s.saved.stale_templates.clone(), s.saved.template.as_ref().map(|t| t.name.clone()))
        };
        for name in stale {
            if current.as_deref() != Some(name.as_str())
                && let Err(e) = self.inner.client.delete_template(&name).await
            {
                tracing::warn!("deleting the old template {name}: {e:#}");
                continue;
            }
            self.note(|p| p.stale_templates.retain(|n| n != &name));
        }
    }

    // Start.

    async fn do_start(&self, edit: bool, cancel: &Cancel) -> Result<()> {
        // A lookup at launch that failed may have missed a VM: look again before making one.
        let unchecked = self.state().needs_resume;
        if unchecked && self.record().is_none() {
            self.do_resume(cancel).await?;
        }
        if self.record().is_some() {
            bail!("you already have a base env; save or discard it first");
        }
        let a37 = &self.inner.client;
        let options = &self.inner.options;
        let template = self.template_record().filter(|_| edit);
        if let Some(t) = &template {
            match a37.template(&t.name).await? {
                Some(found) if found.is_ready() => {}
                Some(_) => bail!("your template isn't ready on Agent37; try again in a moment"),
                None => {
                    let name = t.name.clone();
                    self.update(|p| p.template = p.template.take().filter(|t| t.name != name))?;
                    bail!("Agent37 no longer has your template. Set up your base env again to make a new one.");
                }
            }
        }
        let from = template.as_ref().map(|t| t.name.clone());
        let key = format!("{}baseenv-{}", options.prefix, random(12));
        {
            let mut s = self.state();
            (s.env, s.detail, s.status) = (EnvState::Creating, "Starting the VM…".into(), None);
        }
        let record =
            BaseEnvRecord { key: key.clone(), created_at_ms: now_ms(), from_template: from.clone(), ..Default::default() };
        if let Err(e) = self.update(|p| p.base_env = Some(record)) {
            self.note(|p| p.base_env = None);
            return Err(e);
        }
        // Without the key the VM is still usable; a forward tries again.
        if let Some(Err(e)) = cancel.or(self.inner.forwarder.prepare()).await {
            tracing::warn!("preparing SSH to the base env: {e:#}");
        }
        if cancel.is_cancelled() {
            return Ok(());
        }
        let disk = template.as_ref().map_or(DISK_GB, |t| t.disk_gb.max(DISK_GB));
        let mut new = NewInstance::vm(from.as_deref().unwrap_or(IMAGE), pricing::SMALL.resources(disk));
        if from.is_some() {
            new.kind = None;
        }
        new.name = Some(key.clone());
        new.metadata = Some(serde_json::json!({"app": options.app, "role": ROLE, "key": key, "from": from}));
        // Not cancellable: the VM's id must be known to delete it.
        let vm = match a37.create_instance(&new, &key).await {
            Ok(vm) => vm,
            Err(e) => {
                let e = e.context("creating the base env");
                self.show(EnvState::Failed, agent37::plain(&e));
                return Err(e);
            }
        };
        self.update_record(|r| r.instance_id = Some(vm.id.clone()));
        self.set_up(&vm.id, cancel).await
    }

    /// Installs the tools on a new VM and checks what is signed in.
    async fn set_up(&self, id: &str, cancel: &Cancel) -> Result<()> {
        let install = async {
            self.show(EnvState::Creating, "Preparing the VM…");
            self.upload_tools(id).await?;
            for (tool, label) in TOOLS {
                self.show(EnvState::Creating, format!("Installing {label}…"));
                let command = self.tools(&format!("install {tool}"));
                let installed = self.inner.client.exec_ok(id, &command).await;
                installed.with_context(|| format!("installing {label} on the base env"))?;
            }
            anyhow::Ok(())
        };
        match cancel.or(install).await {
            None => return Ok(()),
            Some(Err(e)) => {
                self.show(EnvState::Failed, agent37::plain(&e));
                return Err(e);
            }
            Some(Ok(())) => {}
        }
        self.update_record(|r| r.installed = true);
        self.show(EnvState::Ready, "");
        cancel.or(self.refresh_status(id)).await;
        Ok(())
    }

    // Steps.

    async fn do_step(&self, step: StepId, cancel: &Cancel) -> Result<bool> {
        let id = {
            let s = self.state();
            let record = s.saved.base_env.as_ref().context("there is no base env")?;
            match (&record.instance_id, s.env) {
                (Some(id), EnvState::Ready) => id.clone(),
                _ => bail!("the base env isn't ready yet"),
            }
        };
        let done = match step {
            StepId::Ssh => match cancel.or(self.add_ssh_key(&id)).await {
                Some(done) => done.map(|()| true),
                None => Ok(false),
            },
            _ => self.sign_in(&id, step, cancel).await,
        };
        match &done {
            Err(_) if self.forget_if_gone(&id).await => bail!("your base env no longer exists on Agent37"),
            _ => {
                cancel.or(self.refresh_status(&id)).await;
            }
        }
        done
    }

    async fn add_ssh_key(&self, id: &str) -> Result<()> {
        if !self.check_status(id).await?.github() {
            bail!("Sign in to GitHub first");
        }
        let title = shell_quote(&format!("{} base env", crate::branding::NAME));
        let added = self.inner.client.exec_ok(id, &self.tools(&format!("ssh-key {title}"))).await;
        added.context("adding an SSH key to GitHub").map(drop)
    }

    // Discard and delete.

    async fn do_discard(&self) -> Result<()> {
        let Some(record) = self.record() else { return Ok(()) };
        let a37 = &self.inner.client;
        let deleted = async {
            let mut ids: Vec<String> = record.instance_id.iter().cloned().collect();
            match self.find_instances().await {
                Ok(found) => ids.extend(
                    found.into_iter().filter(|i| i.meta("key") == Some(&record.key)).map(|i| i.id).filter(|id| Some(id) != record.instance_id.as_ref()),
                ),
                // With no id, the list is the only way to know there is nothing to delete.
                Err(e) if ids.is_empty() => return Err(e),
                Err(e) => tracing::warn!("listing the base env: {e:#}"),
            }
            for id in &ids {
                a37.delete_instance(id).await?;
            }
            anyhow::Ok(())
        };
        if let Err(e) = deleted.await {
            let e = e.context("deleting the base env");
            self.show(EnvState::Failed, agent37::plain(&e));
            return Err(e);
        }
        // A save that never finished may have left a template.
        self.update(|p| {
            if let Some(name) = p.base_env.take().and_then(|r| r.saving) {
                p.stale_templates.push(name);
            }
        })?;
        self.sweep_stale().await;
        Ok(())
    }

    async fn do_delete_template(&self) -> Result<()> {
        // Read before the sweep: this runs beside sign-ins, so a save can finish during it, and
        // the template it makes is not the one the user asked to delete.
        let template = self.template_record();
        self.sweep_stale().await;
        let Some(template) = template else { return Ok(()) };
        let deleted = self.inner.client.delete_template(&template.name).await;
        deleted.context("deleting your template")?;
        self.update(|p| p.template = p.template.take().filter(|t| t.name != template.name))
    }

    // Launch and refresh.

    async fn find_instances(&self) -> Result<Vec<Instance>> {
        let mut found = self.inner.client.instances_of(&self.inner.options.app).await?;
        found.retain(|i| i.meta("role") == Some(ROLE) && !matches!(i.status, agent37::Status::Deleted | agent37::Status::Deleting));
        Ok(found)
    }

    async fn do_resume(&self, cancel: &Cancel) -> Result<()> {
        // With no record a failed lookup has to be tried again too: the VM may exist.
        if self.record().is_none() {
            self.state().needs_resume = true;
        }
        let resumed = self.resume_inner(cancel).await;
        match &resumed {
            Ok(settled) => {
                if *settled {
                    self.set(|s| s.needs_resume = false);
                }
            }
            Err(e) if self.record().is_some() => {
                let detail = format!("Couldn't check on your base env: {}", agent37::plain(e));
                self.set(|s| {
                    // Keep what set_up or a save already said.
                    if s.needs_resume {
                        (s.env, s.detail) = (EnvState::Failed, detail);
                    }
                });
            }
            Err(_) => {}
        }
        self.sweep_stale().await;
        resumed.map(drop)
    }

    /// False when it has to be asked again later.
    async fn resume_inner(&self, cancel: &Cancel) -> Result<bool> {
        let found = self.find_instances().await.context("looking for your base env")?;
        // An interrupted save finishes whether or not the VM is still there.
        if let Some(name) = self.record().and_then(|r| r.saving)
            && self.resume_save(&name).await?
        {
            return Ok(true);
        }
        // Read after it: a save that didn't finish is cleared from the record.
        let record = self.record();
        let vm = found.iter().find(|i| match &record {
            Some(r) => r.instance_id.as_deref() == Some(i.id.as_str()) || i.meta("key") == Some(r.key.as_str()),
            None => true,
        });
        let Some(vm) = vm else {
            // A create still in flight when the app quit may not be listed yet.
            let grace = u64::try_from(self.inner.options.create_grace.as_millis()).unwrap_or(u64::MAX);
            if record.is_some_and(|r| r.instance_id.is_none() && now_ms().saturating_sub(r.created_at_ms) < grace) {
                self.set(|s| s.needs_resume = true);
                self.show(EnvState::Creating, "Checking your base env…");
                return Ok(false);
            }
            self.update(|p| p.base_env = None)?;
            return Ok(true);
        };
        let record = record.unwrap_or_else(|| BaseEnvRecord {
            key: vm.meta("key").unwrap_or_default().to_owned(),
            from_template: vm.meta("from").map(str::to_owned),
            ..Default::default()
        });
        let id = vm.id.clone();
        self.update(|p| p.base_env = Some(BaseEnvRecord { instance_id: Some(id.clone()), ..record.clone() }))?;
        if record.saved {
            self.delete_saved_vm(&id).await?;
            return Ok(true);
        }
        if vm.status == agent37::Status::Failed {
            let why = vm.status_reason.as_ref().and_then(|r| r.message.clone()).unwrap_or_default();
            self.show(EnvState::Failed, format!("Agent37 couldn't run the base env. {why}").trim().to_owned());
            return Ok(true);
        }
        if vm.status == agent37::Status::Stopped {
            self.inner.client.start(&id).await.context("starting the base env")?;
        }
        if let Some(job) = &record.login_job {
            self.stop_job(&id, job).await;
            self.update_record(|r| r.login_job = None);
        }
        if !record.installed {
            // Its own failure says more than "couldn't check", and isn't retried by `refresh`.
            self.set(|s| s.needs_resume = false);
            self.set_up(&id, cancel).await?;
            return Ok(true);
        }
        self.show(EnvState::Ready, "");
        self.refresh_status(&id).await;
        Ok(true)
    }

    async fn do_refresh(&self) -> Result<()> {
        if self.state().needs_resume {
            // Busy means a resume (or a discard) is already at it.
            if self.state().busy.is_some() {
                return Ok(());
            }
            return self.resume_on_launch().await;
        }
        let Ok(_vm) = self.inner.vm.try_lock() else { return Ok(()) };
        let (id, ready) = {
            let s = self.state();
            if matches!(s.busy, Some((Op::Start | Op::Save | Op::Discard | Op::Resume, _))) {
                return Ok(());
            }
            let id = s.saved.base_env.as_ref().and_then(|r| r.instance_id.clone());
            (id, s.env == EnvState::Ready)
        };
        let checked = match &id {
            Some(id) if ready => self.check_status(id).await.map(drop),
            _ => Ok(()),
        };
        // A failed base env may be one that was deleted elsewhere.
        if let Some(id) = &id
            && (checked.is_err() || !ready)
            && self.forget_if_gone(id).await
        {
            return Ok(());
        }
        self.sweep_stale().await;
        checked
    }

    /// Stops a command detached on the VM and everything under it. The sign-in CLIs run under
    /// `script`, in sessions of their own, so ending the job's process group isn't enough.
    async fn stop_tree(&self, id: &str, pid: u32) -> Result<()> {
        let script = format!(
            "kill -0 {pid} 2>/dev/null || exit 0\n\
             t=$(ps -A -o pid= -o ppid= | awk -v r={pid} '{{c[$2]=c[$2]\" \"$1}} END {{n=1; q[1]=r; \
             for(i=1;i<=n;i++){{m=split(c[q[i]],a,\" \"); for(k=1;k<=m;k++) q[++n]=a[k]}} for(i=1;i<=n;i++) printf \"%s \", q[i]}}')\n\
             kill -TERM $t 2>/dev/null\n\
             i=0; while [ $i -lt 10 ]; do a=0; for p in $t; do kill -0 $p 2>/dev/null && a=1; done; [ $a = 0 ] && break; sleep 0.2; i=$((i+1)); done\n\
             kill -KILL $t 2>/dev/null; exit 0"
        );
        let r = self.inner.client.exec_read(id, &bash(&script)).await?;
        if !r.success() {
            bail!("stopping the sign-in failed: {}", r.said());
        }
        Ok(())
    }
}

/// Milliseconds since the Unix epoch.
fn now_ms() -> u64 {
    u64::try_from(chrono::Utc::now().timestamp_millis()).unwrap_or_default()
}

fn random(len: usize) -> String {
    let mut rng = rand::rng();
    (0..len).map(|_| char::from(b"abcdefghijklmnopqrstuvwxyz0123456789"[rng.random_range(0..36)])).collect()
}
