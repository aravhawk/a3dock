//! Check out the selected project's current commit in a fresh T3 clone. Usually
//! the clone already has it. Send unpushed commits in an incremental Git bundle
//! directly to the user's machine without pushing a branch to a shared origin.
use crate::{agent37::shell_quote, process::command, proxy::auth::random_token};
use anyhow::{Context, Result, ensure};
use std::process::Stdio;
use tokio::io::AsyncReadExt;

const MAX_BUNDLE: u64 = 32 * 1024 * 1024;
const CHUNK: usize = 1024 * 1024;

fn git(dir: &str) -> tokio::process::Command {
    let mut git = command("git");
    git.args(["-C", dir]).env("GIT_TERMINAL_PROMPT", "0").env("GIT_NO_LAZY_FETCH", "1").kill_on_drop(true);
    git
}

async fn read(dir: &str, args: &[&str]) -> Option<String> {
    let out = git(dir).args(args).output().await.ok()?;
    out.status.success().then(|| String::from_utf8(out.stdout).ok().map(|s| s.trim().to_owned())).flatten()
}

fn commit(id: &str) -> bool {
    matches!(id.len(), 40 | 64) && id.bytes().all(|b| b.is_ascii_hexdigit())
}

pub(super) struct Head {
    local: String,
    branch: Option<String>,
    id: String,
}

impl Head {
    async fn upload(m: &super::MachineRuntime, bytes: Vec<u8>, nonce: &str) -> Result<()> {
        let bytes = bytes::Bytes::from(bytes);
        for offset in (0..bytes.len()).step_by(CHUNK) {
            let path = format!("/handoff/{nonce}/{offset}/{}", bytes.len());
            let response = m
                .edge(reqwest::Method::POST, super::provision::WATCHDOG_PORT, &path)?
                .header(m.auth_header(), format!("Bearer {}", m.record().watchdog_secret))
                .header("content-type", "application/octet-stream")
                .timeout(std::time::Duration::from_secs(60))
                .body(bytes.slice(offset..(offset + CHUNK).min(bytes.len())))
                .send()
                .await
                .map_err(reqwest::Error::without_url)?;
            ensure!(
                response.status() == reqwest::StatusCode::NO_CONTENT,
                "The guest could not receive the local branch (HTTP {}). Update the guest or push the branch first.",
                response.status().as_u16()
            );
        }
        Ok(())
    }

    pub(super) async fn current(local: &str) -> Option<Self> {
        let id = read(local, &["rev-parse", "--verify", "HEAD"]).await?;
        if !commit(&id) {
            return None;
        }
        let branch = read(local, &["symbolic-ref", "-q", "--short", "HEAD"]).await;
        Some(Self { local: local.into(), branch, id })
    }

    async fn bundle(&self, remote: &str) -> Result<Vec<u8>> {
        let mut git = git(&self.local);
        git.args(["bundle", "create", "-", "HEAD"]);
        // Only exclude a base we know the receiver has.
        if commit(remote)
            && let Some(base) = read(&self.local, &["merge-base", &self.id, remote]).await
            && commit(&base)
        {
            git.arg(format!("^{base}"));
        }
        let mut child = git.stdout(Stdio::piped()).stderr(Stdio::null()).spawn()?;
        let mut bytes = Vec::new();
        child.stdout.take().context("No Git output.")?.take(MAX_BUNDLE + 1).read_to_end(&mut bytes).await?;
        ensure!(
            bytes.len() as u64 <= MAX_BUNDLE,
            "Unpushed changes exceed 32 MiB. Push the branch before adding this project."
        );
        ensure!(
            child.wait().await?.success() && !bytes.is_empty(),
            "Git could not prepare the local branch. Check its history."
        );
        ensure!(
            read(&self.local, &["rev-parse", "--verify", "HEAD"]).await.as_deref() == Some(&self.id),
            "The local branch moved during transfer. Check the checkout before continuing."
        );
        Ok(bytes)
    }

    fn checkout(&self, dir: &str, bundle: Option<&str>) -> String {
        let branch = self.branch.as_deref().unwrap_or_default();
        let import = bundle.map(|path| format!(
            "bundle={}; trap 'rm -f \"$bundle\"' EXIT; git bundle verify \"$bundle\"; git bundle unbundle \"$bundle\";",
            shell_quote(path)
        )).unwrap_or_default();
        format!(
            r#"set -eu
cd {dir}
{import}
branch={branch}
target={id}
git cat-file -e "$target^{{commit}}"
changes=$(git status --porcelain --untracked-files=normal --ignore-submodules=none)
test -z "$changes"
if [ -z "$branch" ]; then
  git switch --no-overwrite-ignore --detach "$target"
elif git show-ref --verify --quiet "refs/heads/$branch"; then
  # A fresh clone starts at origin's tip, which may be ahead of or diverged
  # from the selected commit. Move the local branch only if checkout succeeds.
  git switch --no-overwrite-ignore -C "$branch" "$target"
else
  git switch --no-overwrite-ignore -c "$branch" "$target"
  if git show-ref --verify --quiet "refs/remotes/origin/$branch"; then
    git branch --set-upstream-to="origin/$branch" -- "$branch"
  fi
fi
test "$(git rev-parse HEAD)" = "$target""#,
            dir = shell_quote(dir),
            branch = shell_quote(branch),
            id = self.id
        )
    }

    pub(super) async fn transfer(&self, m: &super::MachineRuntime, dir: &str) -> Result<()> {
        ensure!(dir.starts_with('/'), "T3 did not return an absolute clone directory.");
        let provider = m.provider();
        let id = m.id();
        let probe = format!(
            "cd {} && git rev-parse HEAD && (git cat-file -e '{}^{{commit}}' 2>/dev/null && echo present || echo absent)",
            shell_quote(dir),
            self.id
        );
        let result = provider.exec_ok(&id, &probe).await?;
        let mut lines = result.lines().rev();
        let present = lines.next().context("Missing Git status.")?;
        let remote = lines.next().context("Missing remote HEAD.")?;
        ensure!(commit(remote) && matches!(present, "present" | "absent"), "Unexpected Git status on the new machine.");
        let bundle = if present == "absent" {
            let bytes = self.bundle(remote).await?;
            let nonce = random_token();
            let path = format!("/root/.a3dock/handoff-{nonce}.bundle");
            if let Err(e) = Self::upload(m, bytes, &nonce).await {
                let _ = provider.exec(&id, &format!("rm -f {}", shell_quote(&path))).await;
                return Err(e);
            }
            Some(path)
        } else {
            None
        };
        let check = provider.exec(&id, &self.checkout(dir, bundle.as_deref())).await;
        if let Some(path) = bundle.as_deref()
            && !check.as_ref().is_ok_and(|out| out.success())
        {
            let _ = provider.exec(&id, &format!("rm -f {}", shell_quote(path))).await;
        }
        ensure!(
            check?.success(),
            "The project was cloned but Git could not safely switch to the local commit. Check the branch in T3 Code."
        );
        Ok(())
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    struct Fixture(std::path::PathBuf);

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    impl Fixture {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!("branch-{}", random_token()));
            std::fs::create_dir(&root).unwrap();
            Self(root)
        }

        async fn run(&self, program: &str) -> std::io::Result<std::process::Output> {
            let mut cmd = command("bash");
            cmd.current_dir(&self.0)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .args(["-ec", program])
                .output()
                .await
        }
    }

    #[tokio::test]
    async fn transfers_unpushed_commit_without_overwriting_remote_changes() {
        let fixture = Fixture::new();
        let root = &fixture.0;
        let setup = fixture
            .run(
                r#"git init --initial-branch=main local
cd local
git config user.name "Sample"
git config user.email "dev@example.invalid"
echo start > data
git add data
git commit -m initial
git clone . "../guest's repo"
git switch -c "work/it's-time"
echo new > data
git commit -am feature"#,
            )
            .await
            .unwrap();
        assert!(setup.status.success(), "{}", String::from_utf8_lossy(&setup.stderr));
        let guest = root.join("guest's repo");
        let dir = guest.to_str().unwrap();
        let head = Head::current(root.join("local").to_str().unwrap()).await.unwrap();
        let guest_head = Head::current(dir).await.unwrap();
        let bundle = root.join("branch.bundle");
        let bytes = head.bundle(&guest_head.id).await.unwrap();
        std::fs::write(&bundle, bytes).unwrap();
        let moved = fixture.run(&head.checkout(dir, bundle.to_str())).await.unwrap();
        assert!(moved.status.success(), "{}", String::from_utf8_lossy(&moved.stderr));
        assert!(!bundle.exists());
        assert_eq!(Head::current(dir).await.unwrap().branch, head.branch);
        assert_eq!(Head::current(dir).await.unwrap().id, head.id);
        std::fs::write(guest.join("data"), "user work").unwrap();
        assert!(!fixture.run(&guest_head.checkout(dir, None)).await.unwrap().status.success());
        assert_eq!(std::fs::read_to_string(guest.join("data")).unwrap(), "user work");
    }

    #[tokio::test]
    async fn fresh_default_branch_can_be_behind_or_diverged_without_moving_origin() {
        let fixture = Fixture::new();
        let root = &fixture.0;
        let setup = fixture
            .run(
                r#"git init --initial-branch=main origin
cd origin
git config user.name Sample
git config user.email dev@example.invalid
echo base > data
echo '*.tmp' > .gitignore
git add data .gitignore
git commit -m base
git clone . ../local
echo remote > data
git commit -am remote
git clone . ../behind
git clone . ../diverged
git clone . ../dirty"#,
            )
            .await
            .unwrap();
        assert!(setup.status.success(), "{}", String::from_utf8_lossy(&setup.stderr));
        let clones = ["local", "behind", "diverged", "dirty"].map(|name| root.join(name));
        let [local, behind, diverged, dirty] = clones.each_ref().map(|path| path.to_str().unwrap());
        let tip = Head::current(behind).await.unwrap();
        let base = Head::current(local).await.unwrap();
        assert_ne!(tip.id, base.id);
        let moved = fixture.run(&base.checkout(behind, None)).await.unwrap();
        assert!(moved.status.success(), "{}", String::from_utf8_lossy(&moved.stderr));
        let head = Head::current(behind).await.unwrap();
        assert_eq!(head.branch.as_deref(), Some("main"));
        assert_eq!(head.id, base.id);
        assert_eq!(read(behind, &["rev-parse", "@{u}"]).await.as_deref(), Some(tip.id.as_str()));
        assert_eq!(std::fs::read_to_string(root.join("behind/data")).unwrap(), "base\n");

        let changed = fixture
            .run(
                r#"cd local
git fetch origin
echo unpublished > data
echo tracked > kept.tmp
git add -f data kept.tmp
git -c user.name=Sample -c user.email=dev@example.invalid commit -m local"#,
            )
            .await
            .unwrap();
        assert!(changed.status.success(), "{}", String::from_utf8_lossy(&changed.stderr));
        let target = Head::current(local).await.unwrap();
        let bytes = target.bundle(&tip.id).await.unwrap();
        let bundle = root.join("local.bundle");
        std::fs::write(&bundle, &bytes).unwrap();
        let moved = fixture.run(&target.checkout(diverged, bundle.to_str())).await.unwrap();
        assert!(moved.status.success(), "{}", String::from_utf8_lossy(&moved.stderr));
        assert!(!bundle.exists());
        let head = Head::current(diverged).await.unwrap();
        assert_eq!(head.branch.as_deref(), Some("main"));
        assert_eq!(head.id, target.id);
        assert_eq!(read(diverged, &["rev-parse", "@{u}"]).await.as_deref(), Some(tip.id.as_str()));
        assert_eq!(std::fs::read_to_string(root.join("diverged/data")).unwrap(), "unpublished\n");

        // Even an ignored file must survive if the incoming commit would overwrite it.
        let kept = root.join("dirty/kept.tmp");
        std::fs::write(&kept, "guest work").unwrap();
        std::fs::write(&bundle, bytes).unwrap();
        assert!(!fixture.run(&target.checkout(dirty, bundle.to_str())).await.unwrap().status.success());
        assert!(!bundle.exists());
        assert_eq!(Head::current(dirty).await.unwrap().id, tip.id);
        assert_eq!(std::fs::read_to_string(kept).unwrap(), "guest work");

        // Reject non-conflicting guest work as well, both before and after staging.
        let note = root.join("dirty/note");
        std::fs::write(&note, "local note").unwrap();
        assert!(!fixture.run(&base.checkout(dirty, None)).await.unwrap().status.success());
        assert!(fixture.run("git -C dirty add note").await.unwrap().status.success());
        assert!(!fixture.run(&base.checkout(dirty, None)).await.unwrap().status.success());
        assert_eq!(read(dirty, &["show", ":note"]).await.as_deref(), Some("local note"));
        assert_eq!(std::fs::read_to_string(note).unwrap(), "local note");
        assert_eq!(Head::current(dirty).await.unwrap().id, tip.id);
    }
}
