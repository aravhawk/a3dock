//! Saving the base env as the template: clean it, snapshot it under a new name, and only once
//! that is ready delete the old template and the VM.

use super::{random, BaseEnv, EnvState, TemplateRecord};
use crate::agent37::{self, bash, shell_quote, TemplateStatus};
use anyhow::{anyhow, bail, Context, Result};

/// Removes what t337 and T3 keep on a VM, and shell histories, then fails if any T3 file is
/// left. Sign-ins, the SSH key and the `~/.profile` PATH line stay. `home` is the VM's `$HOME`;
/// `root` prefixes the system paths ("" on a VM).
pub(super) fn cleanup_script(home: &str, root: &str) -> String {
    format!(
        r##"set -u
H={home}
R={root}
[ -n "$H" ] || exit 2
rm -rf "$H/.t337" "$H/.t3" "$H/.local/bin/t3" "$R/usr/local/bin/t3" "$R"/tmp/t337-*
rm -f "$H/.bash_history" "$H/.zsh_history" "$H/.sh_history" "$H/.ash_history" "$H/.python_history" \
  "$H/.node_repl_history" "$H/.psql_history" "$H/.mysql_history" "$H/.sqlite_history" \
  "$H/.lesshst" "$H/.viminfo" "$H/.wget-hsts" "$H/.local/share/fish/fish_history"
e="$R/usr/local/bin/agent37-entrypoint.sh"
if [ -f "$e" ] && grep -qF '# t337-boot' "$e"; then
  t=$(mktemp) && {{ grep -vF '# t337-boot' "$e" >"$t"; cat "$t" >"$e"; rm -f "$t"; }}
fi
m="$R/etc/machine-info"
if [ -f "$m" ] && ! grep -qv '^PRETTY_HOSTNAME=' "$m"; then rm -f "$m"; fi
left=""
for p in "$H/.t337" "$H/.t3" "$H/.local/bin/t3" "$R/usr/local/bin/t3"; do
  if [ -e "$p" ] || [ -L "$p" ]; then left="$left $p"; fi
done
if [ -f "$e" ] && grep -qF '# t337-boot' "$e"; then left="$left $e"; fi
if [ -n "$left" ]; then echo "could not remove:$left" >&2; exit 1; fi
"##,
        home = shell_quote(home),
        root = shell_quote(root),
    )
}

impl BaseEnv {
    pub(super) async fn do_save(&self) -> Result<()> {
        // Waits out a refresh, and keeps the next ones off the VM.
        let _vm = self.inner.vm.lock().await;
        let (id, env, record) = {
            let s = self.state();
            let record = s.saved.base_env.clone().context("there is no base env to save")?;
            (record.instance_id.clone().context("the base env isn't ready yet")?, s.env, record)
        };
        if record.saved {
            return self.delete_saved_vm(&id).await;
        }
        if env != EnvState::Ready {
            bail!("the base env isn't ready yet");
        }
        self.show(EnvState::Saving, "Cleaning up…");
        let saved = self.snapshot(&id).await;
        if let Err(e) = saved {
            self.abandon_save().await;
            if self.forget_if_gone(&id).await {
                return Err(e.context("your base env no longer exists on Agent37"));
            }
            self.show(EnvState::Ready, "");
            return Err(e.context("saving your template"));
        }
        self.sweep_stale().await;
        self.delete_saved_vm(&id).await
    }

    /// Cleans the VM, snapshots it under a new name and records it once ready.
    async fn snapshot(&self, id: &str) -> Result<()> {
        let a37 = &self.inner.client;
        let options = &self.inner.options;
        let disk_gb = a37.instance(id).await?.context("Agent37 has no such machine")?.resources.disk;
        let cleanup = bash(&cleanup_script(&options.home, &options.system_root));
        a37.exec_ok(id, &cleanup).await.context("cleaning up the base env")?;
        let name = format!("{}base-{}", options.prefix, random(6));
        // Saved first: a quit from here on finds the template again.
        self.update(|p| {
            if let Some(r) = &mut p.base_env {
                (r.saving, r.saving_disk_gb) = (Some(name.clone()), disk_gb);
            }
        })?;
        self.show(EnvState::Saving, "Saving your template…");
        a37.snapshot(id, &name, Some("t337 base env")).await?;
        self.finish_snapshot(&name).await
    }

    /// Waits for template `name` to be ready and makes it the user's, the old one stale.
    async fn finish_snapshot(&self, name: &str) -> Result<()> {
        let options = &self.inner.options;
        let deadline = tokio::time::Instant::now() + options.snapshot_timeout;
        let template = loop {
            // A failed read is asked again until the deadline: the snapshot goes on regardless.
            let why = match self.inner.client.template(name).await {
                Ok(Some(t)) if t.is_ready() => break t,
                Ok(Some(t)) if t.status == Some(TemplateStatus::Failed) => bail!("Agent37 couldn't save the snapshot"),
                Ok(Some(_)) => anyhow!("the snapshot took too long"),
                Ok(None) => anyhow!("Agent37 lost the snapshot"),
                Err(e) => e,
            };
            if tokio::time::Instant::now() >= deadline {
                return Err(why);
            }
            tokio::time::sleep(options.snapshot_poll).await;
        };
        let record = TemplateRecord {
            name: name.to_owned(),
            snapshot_id: template.revisions.iter().find_map(|r| r.snapshot_id.clone()).unwrap_or_default(),
            disk_gb: self.record().map_or(super::DISK_GB, |r| r.saving_disk_gb),
            saved_at_ms: u64::try_from(chrono::Utc::now().timestamp_millis()).unwrap_or_default(),
            size_bytes: template.snapshot_bytes(),
        };
        self.note(|p| {
            if let Some(old) = p.template.replace(record)
                && old.name != name
            {
                p.stale_templates.push(old.name);
            }
            if let Some(r) = &mut p.base_env {
                (r.saving, r.saved) = (None, true);
            }
        });
        Ok(())
    }

    /// Deletes what a failed save made; the old template is untouched.
    async fn abandon_save(&self) {
        self.note(|p| {
            if let Some(name) = p.base_env.as_mut().and_then(|r| r.saving.take()) {
                p.stale_templates.push(name);
            }
        });
        self.sweep_stale().await;
    }

    /// The VM of a saved template goes.
    pub(super) async fn delete_saved_vm(&self, id: &str) -> Result<()> {
        match self.inner.client.delete_instance(id).await {
            Ok(()) => self.update(|p| p.base_env = None),
            Err(e) => {
                let e = e.context("your template is saved, but the setup VM couldn't be deleted (Discard deletes it)");
                self.show(EnvState::Failed, agent37::plain(&e));
                Err(e)
            }
        }
    }

    /// Picks up a save the app quit during. True when it finished, VM and all; false to carry on
    /// with the VM, its template not saved.
    pub(super) async fn resume_save(&self, name: &str) -> Result<bool> {
        if self.inner.client.template(name).await.context("checking on your template")?.is_none() {
            self.update_record(|r| r.saving = None);
            return Ok(false);
        }
        self.show(EnvState::Saving, "Saving your template…");
        self.set(|s| s.needs_resume = false);
        if let Err(e) = self.finish_snapshot(name).await {
            tracing::warn!("finishing the save of {name}: {e:#}");
            self.abandon_save().await;
            return Ok(false);
        }
        self.sweep_stale().await;
        if let Some(id) = self.record().and_then(|r| r.instance_id) {
            self.delete_saved_vm(&id).await?;
        } else {
            self.update(|p| p.base_env = None)?;
        }
        Ok(true)
    }
}
