//! Long-running commands followed as they write, in place of a streaming exec, which Agent37
//! doesn't have. A job runs detached with its stdout in `$HOME/.a3dock/jobs/<id>.log`, its stderr
//! in `<id>.err`, and its exit code written to `<id>.exit` as it ends; `Job` polls those files
//! with sync exec from the offsets it has read up to.

use super::exec::{shell_quote, ExecResult};
use super::Client;
use crate::cloud::Provider;
use anyhow::{anyhow, bail, Context, Result};
use base64::Engine;
use std::collections::VecDeque;
use std::time::Duration;

/// On the instance; `$HOME` is `/root` there.
const JOBS_DIR: &str = "$HOME/.a3dock/jobs";
/// Most bytes of stdout and of stderr one poll reads. As base64 both fit exec's 512 KB of output.
const OUT_PER_POLL: u64 = 192 * 1024;
const ERR_PER_POLL: u64 = 48 * 1024;
/// Polling slows from `FAST` to `SLOW` while the job is quiet, and speeds up as it writes.
const FAST: Duration = Duration::from_millis(400);
const SLOW: Duration = Duration::from_millis(1500);
/// What `Job` keeps of stderr for its failure message.
const STDERR_KEPT: usize = 8 * 1024;

/// A random lowercase name part.
pub(crate) fn random_id() -> String {
    use rand::RngExt;
    let mut rng = rand::rng();
    (0..12).map(|_| char::from(b"abcdefghijklmnopqrstuvwxyz0123456789"[rng.random_range(0..36)])).collect()
}

/// A command running detached on an instance, followed as it writes its output. Dropping it
/// stops following, not the command; `kill` stops the command. Every method is
/// cancellation-safe: a call dropped mid-poll loses nothing, the next call reads it again.
pub struct Job {
    client: Provider,
    instance: String,
    id: String,
    pid: u32,
    out_offset: u64,
    err_offset: u64,
    /// Stdout not yet split into lines: a poll can end mid-line.
    pending: Vec<u8>,
    lines: VecDeque<String>,
    /// Its last non-empty line, and the end of its stderr: what went wrong.
    last: String,
    stderr: String,
    exit: Option<i32>,
    /// It ended without writing its exit code: killed, or the instance booted afresh.
    vanished: bool,
    interval: Duration,
    /// When the next poll is due; none before the first. A deadline rather than a sleep, so a
    /// caller that keeps timing out short still gets polls through.
    next_poll: Option<tokio::time::Instant>,
}

impl Client {
    /// Starts bash `script` as a job on the instance, in `$HOME`, with no stdin.
    pub async fn start_job(&self, instance: &str, script: &str) -> Result<Job> {
        Provider::from(self.clone()).start_job(instance, script).await
    }
}

impl Provider {
    pub async fn start_job(&self, instance: &str, script: &str) -> Result<Job> {
        let id = random_id();
        let pid = self.exec_background(instance, &job_command(&id, script)).await.context("starting a job on the machine")?;
        Ok(Job::follow(self.clone(), instance, &id, pid))
    }
}

/// The kernel's id of the running boot: after a cold boot a job's pid may be any process's.
const BOOT_ID: &str = "/proc/sys/kernel/random/boot_id";

/// Runs `script` with its output in the job's files, then writes its exit code; the code file
/// appears whole, by rename. First it notes the boot it runs in.
fn job_command(id: &str, script: &str) -> String {
    format!(
        "d={JOBS_DIR}; mkdir -p \"$d\" && cd \"$HOME\" && cat {BOOT_ID} > \"$d/{id}.boot\" 2>/dev/null; \
         {{ bash -c {script} > \"$d/{id}.log\" 2> \"$d/{id}.err\" < /dev/null; \
         echo $? > \"$d/{id}.exit.tmp\"; mv \"$d/{id}.exit.tmp\" \"$d/{id}.exit\"; }}",
        script = shell_quote(script),
    )
}

/// A shell test, true while the instance runs the boot job `id` started in (or that can't be
/// told): only then is its pid its own.
fn same_boot(id: &str) -> String {
    format!("{{ b=$(cat {JOBS_DIR}/{id}.boot 2>/dev/null); [ -z \"$b\" ] || [ \"$b\" = \"$(cat {BOOT_ID} 2>/dev/null)\" ]; }}")
}

/// One poll: whether the job runs, then its exit code, then its output from the offsets. In that
/// order: an exit code read means the output read after it is complete.
fn poll_command(id: &str, pid: u32, out: u64, err: u64) -> String {
    format!(
        "d={JOBS_DIR}/{id}; a=0; {same} && kill -0 {pid} 2>/dev/null && a=1; x=$(cat \"$d.exit\" 2>/dev/null); \
         printf 'a=%s\\nx=%s\\no=' \"$a\" \"$x\"; tail -c +{o} \"$d.log\" 2>/dev/null | head -c {OUT_PER_POLL} | base64 | tr -d '\\n'; \
         printf '\\ne='; tail -c +{e} \"$d.err\" 2>/dev/null | head -c {ERR_PER_POLL} | base64 | tr -d '\\n'; echo",
        o = out + 1,
        e = err + 1,
        same = same_boot(id),
    )
}

/// What one poll found.
#[derive(Debug, Default, PartialEq)]
struct Polled {
    alive: bool,
    exit: Option<i32>,
    out: Vec<u8>,
    err: Vec<u8>,
}

fn parse_poll(r: &ExecResult) -> Result<Polled> {
    if !r.success() {
        bail!("reading the job's output failed: {}", r.said());
    }
    let mut polled = Polled::default();
    let b64 = |v: &str| base64::engine::general_purpose::STANDARD.decode(v.trim()).context("reading the job's output");
    for line in r.stdout.lines() {
        match line.split_once('=') {
            Some(("a", v)) => polled.alive = v.trim() == "1",
            Some(("x", v)) => polled.exit = v.trim().parse().ok(),
            Some(("o", v)) => polled.out = b64(v)?,
            Some(("e", v)) => polled.err = b64(v)?,
            _ => {}
        }
    }
    Ok(polled)
}

impl Job {
    /// Follows a job `start_job` started earlier, from the start of its output, e.g. after the
    /// app restarted with its id and pid saved.
    pub fn resume(client: &Client, instance: &str, id: &str, pid: u32) -> Self {
        Self::follow(client.clone().into(), instance, id, pid)
    }

    fn follow(client: Provider, instance: &str, id: &str, pid: u32) -> Self {
        Self {
            client,
            instance: instance.to_owned(),
            id: id.to_owned(),
            pid,
            out_offset: 0,
            err_offset: 0,
            pending: Vec::new(),
            lines: VecDeque::new(),
            last: String::new(),
            stderr: String::new(),
            exit: None,
            vanished: false,
            interval: FAST,
            next_poll: None,
        }
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    /// The detached session leader's pid on the instance. Only its own in the boot it started
    /// in: signal it behind `on_its_boot`.
    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// A shell test, true while the instance still runs the boot this job started in (after a
    /// cold boot its pid may be any process's, `boot.sh run` itself among them).
    pub fn on_its_boot(&self) -> String {
        same_boot(&self.id)
    }

    /// Ended, and all of its output read.
    fn finished(&self) -> bool {
        self.exit.is_some() || self.vanished
    }

    /// Reads what's new. Changes nothing until the exec answered, so a dropped poll is harmless.
    async fn poll(&mut self) -> Result<()> {
        let cmd = poll_command(&self.id, self.pid, self.out_offset, self.err_offset);
        let polled = parse_poll(&self.client.exec_read(&self.instance, &cmd).await?)?;
        let full = polled.out.len() as u64 == OUT_PER_POLL || polled.err.len() as u64 == ERR_PER_POLL;
        let wrote = !polled.out.is_empty() || !polled.err.is_empty();
        self.out_offset += polled.out.len() as u64;
        self.err_offset += polled.err.len() as u64;
        self.pending.extend_from_slice(&polled.out);
        self.keep_stderr(&polled.err);
        while let Some(i) = self.pending.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = self.pending.drain(..=i).collect();
            let line = self.seen(&line);
            self.lines.push_back(line);
        }
        // More may be waiting past what one poll reads: the exit code isn't final for us yet.
        if !full {
            self.exit = polled.exit;
            self.vanished = polled.exit.is_none() && !polled.alive;
        }
        self.interval = if full {
            Duration::ZERO
        } else if wrote {
            FAST
        } else {
            (self.interval.max(FAST) * 3 / 2).min(SLOW)
        };
        Ok(())
    }

    fn keep_stderr(&mut self, err: &[u8]) {
        self.stderr.push_str(&String::from_utf8_lossy(err));
        if self.stderr.len() > STDERR_KEPT {
            let mut cut = self.stderr.len() - STDERR_KEPT;
            while !self.stderr.is_char_boundary(cut) {
                cut += 1;
            }
            self.stderr.drain(..cut);
        }
    }

    fn seen(&mut self, line: &[u8]) -> String {
        let line = String::from_utf8_lossy(line);
        // A terminal's carriage returns redraw a line: what's after the last one is what shows.
        let shown = line.trim_end().rsplit('\r').next().unwrap_or_default().trim_end().to_owned();
        if !shown.trim().is_empty() {
            self.last = shown.trim().to_owned();
        }
        shown
    }

    /// Its next line of stdout; none once it ended and all was read.
    pub async fn next_line(&mut self) -> Result<Option<String>> {
        loop {
            if let Some(line) = self.lines.pop_front() {
                return Ok(Some(line));
            }
            if self.finished() {
                if self.pending.is_empty() {
                    return Ok(None);
                }
                let rest = std::mem::take(&mut self.pending);
                return Ok(Some(self.seen(&rest)));
            }
            if let Some(at) = self.next_poll {
                tokio::time::sleep_until(at).await;
            }
            self.poll().await?;
            self.next_poll = Some(tokio::time::Instant::now() + self.interval);
        }
    }

    /// The next `https://` address in its stdout; none once it ended without one.
    pub async fn next_url(&mut self) -> Result<Option<String>> {
        while let Some(line) = self.next_line().await? {
            if let Some(url) = find_url(&line) {
                return Ok(Some(url));
            }
        }
        Ok(None)
    }

    /// Waits for it to end, reading the rest of its output; its exit code.
    pub async fn exit_code(&mut self) -> Result<i32> {
        while self.next_line().await?.is_some() {}
        self.exit.ok_or_else(|| anyhow!("the job on the machine stopped before it finished (killed, or the machine restarted)"))
    }

    /// Waits for it to end; fails unless it exited 0, with its last line of stderr, else of stdout.
    pub async fn wait(mut self) -> Result<()> {
        self.finish().await
    }

    /// `wait`, keeping the job: to `kill` or `remove` it after.
    pub async fn finish(&mut self) -> Result<()> {
        if self.exit_code().await? == 0 {
            return Ok(());
        }
        let stderr = self.stderr.lines().rev().map(str::trim).find(|l| !l.is_empty());
        match stderr.unwrap_or(&self.last) {
            "" => bail!("it failed with no output"),
            said => bail!("{said}"),
        }
    }

    /// Stops it and everything it started: SIGTERM to its process group, SIGKILL after 2 s.
    /// Done already counts as stopped.
    pub async fn kill(&self) -> Result<()> {
        let cmd = format!(
            "{same} || exit 0; kill -- -{p} 2>/dev/null || exit 0; i=0; while kill -0 -- -{p} 2>/dev/null && [ $i -lt 10 ]; do sleep 0.2; i=$((i+1)); done; \
             kill -9 -- -{p} 2>/dev/null; exit 0",
            p = self.pid,
            same = self.on_its_boot(),
        );
        self.client.exec_read(&self.instance, &cmd).await.and_then(super::exec::ok_unit).context("stopping the job on the machine")
    }

    /// Deletes its files on the instance. Its output can hold sign-in addresses.
    pub async fn remove(&self) -> Result<()> {
        let cmd = format!(
            "rm -f {JOBS_DIR}/{id}.log {JOBS_DIR}/{id}.err {JOBS_DIR}/{id}.exit {JOBS_DIR}/{id}.exit.tmp {JOBS_DIR}/{id}.boot",
            id = self.id
        );
        self.client.exec_read(&self.instance, &cmd).await.and_then(super::exec::ok_unit)
    }
}

/// The first `https://` address in a line, without the punctuation around it.
fn find_url(line: &str) -> Option<String> {
    let start = line.find("https://")?;
    let url: String = line[start..]
        .chars()
        .take_while(|c| !c.is_whitespace() && !matches!(c, '"' | '\'' | '<' | '>' | '`'))
        .collect();
    let url = url.trim_end_matches(['.', ',', ')', ']', ';', ':']);
    (url.len() > "https://".len()).then(|| url.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_addresses_in_lines() {
        assert_eq!(find_url("  https://t3.example/device?code=AB").as_deref(), Some("https://t3.example/device?code=AB"));
        assert_eq!(find_url("Open (https://a.example/x). now").as_deref(), Some("https://a.example/x"));
        assert_eq!(find_url("go to \"https://a.example/y\"").as_deref(), Some("https://a.example/y"));
        assert_eq!(find_url("http://insecure.example"), None);
        assert_eq!(find_url("https:// nothing"), None);
    }

    #[test]
    fn reads_a_poll() {
        let r = ExecResult { exit_code: Some(0), stdout: "a=0\nx=3\no=aGkK\ne=\n".into(), ..Default::default() };
        assert_eq!(parse_poll(&r).unwrap(), Polled { alive: false, exit: Some(3), out: b"hi\n".to_vec(), err: vec![] });
        let r = ExecResult { exit_code: Some(0), stdout: "a=1\nx=\no=\ne=\n".into(), ..Default::default() };
        assert_eq!(parse_poll(&r).unwrap(), Polled { alive: true, ..Default::default() });
    }

    #[tokio::test]
    async fn poll_and_job_commands_work_in_a_real_shell() {
        let home = std::env::temp_dir().join(format!("a3dock-job-{}", random_id()));
        std::fs::create_dir_all(&home).unwrap();
        let sh = |cmd: &str| {
            let out = std::process::Command::new("sh").arg("-c").arg(cmd).env("HOME", &home).output().unwrap();
            ExecResult { exit_code: out.status.code(), stdout: String::from_utf8_lossy(&out.stdout).into(), ..Default::default() }
        };
        sh(&job_command("j1", "echo 'it'\\''s'; echo err >&2; exit 4"));
        let polled = parse_poll(&sh(&poll_command("j1", 999_999, 0, 0))).unwrap();
        assert_eq!(polled, Polled { alive: false, exit: Some(4), out: b"it's\n".to_vec(), err: b"err\n".to_vec() });
        let polled = parse_poll(&sh(&poll_command("j1", 999_999, 3, 4))).unwrap();
        assert_eq!((polled.out, polled.err), (b"s\n".to_vec(), vec![]));
        let _ = std::fs::remove_dir_all(&home);
    }

    /// After a cold boot a job's pid may be another process's: polled, it isn't taken for the
    /// job, and killed, nothing is signalled.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_pid_from_another_boot_is_not_the_jobs() {
        let home = std::env::temp_dir().join(format!("a3dock-job-boot-{}", random_id()));
        std::fs::create_dir_all(&home).unwrap();
        let sh = |cmd: &str| {
            let out = std::process::Command::new("sh").arg("-c").arg(cmd).env("HOME", &home).output().unwrap();
            ExecResult { exit_code: out.status.code(), stdout: String::from_utf8_lossy(&out.stdout).into(), ..Default::default() }
        };
        sh(&job_command("j2", "true"));
        let boot = home.join(".a3dock/jobs/j2.boot");
        assert_eq!(std::fs::read_to_string(&boot).unwrap(), std::fs::read_to_string(BOOT_ID).unwrap());
        // A live process with the job's pid, in this boot: alive.
        let mut other = std::process::Command::new("sleep").arg("30").spawn().unwrap();
        let pid = other.id();
        assert!(parse_poll(&sh(&poll_command("j2", pid, 0, 0))).unwrap().alive);
        // The job ran in another boot.
        std::fs::write(&boot, "00000000-another-boot\n").unwrap();
        assert!(!parse_poll(&sh(&poll_command("j2", pid, 0, 0))).unwrap().alive);
        let fake = super::super::fake::FakeAgent37::start().await;
        let job = Job::resume(&fake.client(), "x", "j2", pid);
        let kill = sh(&format!("{} || exit 0; kill {pid}", job.on_its_boot()));
        assert_eq!(kill.exit_code, Some(0));
        assert!(other.try_wait().unwrap().is_none(), "not signalled");
        let _ = other.kill();
        let _ = std::fs::remove_dir_all(&home);
    }
}
