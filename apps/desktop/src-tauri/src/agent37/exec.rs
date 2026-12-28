//! Commands on an instance through the exec plane. A command runs as root in `/root` under the
//! image's `sh` (dash), wrapped in `timeout -k 5 900`; the server ignores `cwd`, `env`, `timeout`
//! and `stdin`, so this offers none of them: put `cd`, variables and input in the command. Use
//! `bash` for bash syntax. The whole command shows in `ps` on the instance while it runs.

use super::{Call, Client};
use crate::cloud::{Job, Provider, upload::CHUNK};
use anyhow::{Context, Result};
use crate::cloud::exec::ok;
pub use crate::cloud::{bash, shell_quote, ExecResult};
use serde::Deserialize;
use serde_json::json;

impl Client {
    fn exec_path(id: &str) -> String {
        format!("/instances/{}/exec", super::seg(id))
    }

    /// Runs `command` (an `sh` command line) and waits for it, up to 900 s. Wakes a sleeping
    /// instance first. Not retried once sent: it may have run.
    pub async fn exec(&self, id: &str, command: &str) -> Result<ExecResult> {
        self.json(Call::exec(Self::exec_path(id), json!({"command": command}))).await
    }

    /// `exec` that runs at most once per `name`: a repeat returns the first run's result, so it
    /// is retried freely. Use a fresh name for each distinct run.
    pub async fn exec_named(&self, id: &str, command: &str, name: &str) -> Result<ExecResult> {
        self.json(Call::exec(Self::exec_path(id), json!({"command": command, "name": name})).idempotent()).await
    }

    /// `exec` of a command that only reads, so a lost answer can be asked again.
    pub(crate) async fn exec_read(&self, id: &str, command: &str) -> Result<ExecResult> {
        self.json(Call::exec(Self::exec_path(id), json!({"command": command})).idempotent()).await
    }

    /// Runs `command` and fails unless it exits 0, with the end of what it said. Returns stdout.
    pub async fn exec_ok(&self, id: &str, command: &str) -> Result<String> {
        let r = self.exec(id, command).await?;
        ok(r)
    }

    /// `exec_ok` that runs at most once per `name`.
    pub async fn exec_named_ok(&self, id: &str, command: &str, name: &str) -> Result<String> {
        ok(self.exec_named(id, command, name).await?)
    }

    /// Starts `command` detached and returns at once with its pid: a session leader with no time
    /// limit, which survives sleep and wake (not a cold boot). Its output is dropped unless the
    /// command redirects it; `start_job` does that for you. `kill -- -<pid>` ends it all.
    pub async fn exec_background(&self, id: &str, command: &str) -> Result<u32> {
        #[derive(Deserialize)]
        struct Started {
            pid: u32,
        }
        let call = Call::exec(Self::exec_path(id), json!({"command": command, "background": true}))
            .timeout(std::time::Duration::from_secs(240));
        let started: Started = self.json(call).await.context("starting a background command")?;
        Ok(started.pid)
    }
}

impl Client {
    /// Starts bash `script` as a job on the instance, in `$HOME`, with no stdin.
    pub async fn start_job(&self, instance: &str, script: &str) -> Result<Job> {
        Provider::from(self.clone()).start_job(instance, script).await
    }
}

impl Client {
    /// Writes `bytes` to the absolute `path` on the instance with `mode` (as 0o600), replacing
    /// any file there atomically, and creating its folder. Fails, leaving nothing behind, unless
    /// the instance ends up with exactly these bytes.
    pub async fn upload(&self, id: &str, bytes: &[u8], path: &str, mode: u32) -> Result<()> {
        self.upload_in_chunks(id, bytes, path, mode, CHUNK).await
    }

    pub(crate) async fn upload_in_chunks(&self, id: &str, bytes: &[u8], path: &str, mode: u32, chunk: usize) -> Result<()> {
        Provider::from(self.clone()).upload_in_chunks(id, bytes, path, mode, chunk).await
    }
}
