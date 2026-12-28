//! Commands on an instance through the exec plane. A command runs as root in `/root` under the
//! image's `sh` (dash), wrapped in `timeout -k 5 900`; the server ignores `cwd`, `env`, `timeout`
//! and `stdin`, so this offers none of them: put `cd`, variables and input in the command. Use
//! `bash` for bash syntax. The whole command shows in `ps` on the instance while it runs.

use super::{Call, Client};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::json;

/// What a sync command did. A nonzero exit is still a successful call.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecResult {
    pub exit_code: Option<i32>,
    #[serde(default)]
    pub stdout: String,
    #[serde(default)]
    pub stderr: String,
    /// Output past 512 KB per stream was cut from the middle, keeping head and tail.
    #[serde(default)]
    pub truncated: bool,
}

impl ExecResult {
    pub fn success(&self) -> bool {
        self.exit_code == Some(0)
    }

    /// What a failed command said: the end of its stderr, else of its stdout.
    pub fn said(&self) -> String {
        let out = if self.stderr.trim().is_empty() { &self.stdout } else { &self.stderr };
        let lines: Vec<&str> = out.trim().lines().collect();
        let tail = lines[lines.len().saturating_sub(5)..].join("\n");
        match tail.char_indices().rev().nth(800) {
            Some((i, _)) => tail[i..].to_owned(),
            None => tail,
        }
    }
}

/// `s` as one word for a POSIX shell.
pub fn shell_quote(s: &str) -> String {
    if !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"%+,-./:=@_".contains(&b)) {
        return s.to_owned();
    }
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// Runs bash code where exec only gives `sh`: `bash -c '<script>'`.
pub fn bash(script: &str) -> String {
    format!("bash -c {}", shell_quote(script))
}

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

/// Stdout, or the failure with what the command said.
pub(crate) fn ok(r: ExecResult) -> Result<String> {
    if !r.success() {
        let code = r.exit_code.map_or_else(|| "no exit code".to_owned(), |c| format!("exit {c}"));
        bail!("command on the machine failed ({code}): {}", r.said());
    }
    Ok(r.stdout)
}

pub(crate) fn ok_unit(r: ExecResult) -> Result<()> {
    ok(r).map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quotes_for_sh() {
        assert_eq!(shell_quote("/root/.a3dock/x.log"), "/root/.a3dock/x.log");
        assert_eq!(shell_quote(""), "''");
        assert_eq!(shell_quote("it's $HOME"), r"'it'\''s $HOME'");
        assert_eq!(bash("echo ${x:0:2}"), "bash -c 'echo ${x:0:2}'");
    }

    #[test]
    fn quoting_round_trips_through_a_real_shell() {
        let nasty = "a'b\"c $d `e` \\f\ng ${h:0:1} * ;|&";
        let out = std::process::Command::new("sh").arg("-c").arg(format!("printf %s {}", shell_quote(nasty))).output().unwrap();
        assert_eq!(String::from_utf8(out.stdout).unwrap(), nasty);
    }

    #[test]
    fn a_failure_says_the_end_of_its_stderr() {
        let r = ExecResult { exit_code: Some(2), stdout: "out\n".into(), stderr: "1\n2\n3\n4\n5\n6\n".into(), truncated: false };
        assert_eq!(ok(r).unwrap_err().to_string(), "command on the machine failed (exit 2): 2\n3\n4\n5\n6");
        let r = ExecResult { exit_code: Some(1), stdout: "only stdout\n".into(), ..Default::default() };
        assert_eq!(r.said(), "only stdout");
    }
}
