//! Writing a file on an instance through exec: base64 in the command, in chunks each well under
//! the request body limit (1 MB) and the kernel's limit on one argument (128 KiB, as the command
//! reaches the instance as `sh -c <command>`). Each chunk lands in a part file of its own, so a
//! retried chunk can't corrupt the result; the last call joins the parts, checks the SHA-256,
//! sets the mode and moves the file into place. The base64 of each chunk shows briefly in `ps` on
//! the instance (root-only there), never in this computer's process list.

use super::exec::shell_quote;
use super::Client;
use anyhow::{bail, Context, Result};
use base64::Engine;
use futures_util::{stream, StreamExt, TryStreamExt};
use sha2::{Digest, Sha256};

/// Bytes per chunk: 120 KB of base64 plus the command around it stays under 128 KiB.
pub(crate) const CHUNK: usize = 90 * 1024;
/// Chunks in flight at once; Agent37 runs up to 48 commands per instance.
const PARALLEL: usize = 4;

impl Client {
    /// Writes `bytes` to the absolute `path` on the instance with `mode` (as 0o600), replacing
    /// any file there atomically, and creating its folder. Fails, leaving nothing behind, unless
    /// the instance ends up with exactly these bytes.
    pub async fn upload(&self, id: &str, bytes: &[u8], path: &str, mode: u32) -> Result<()> {
        self.upload_in_chunks(id, bytes, path, mode, CHUNK).await
    }

    pub(crate) async fn upload_in_chunks(&self, id: &str, bytes: &[u8], path: &str, mode: u32, chunk: usize) -> Result<()> {
        if !path.starts_with('/') || path.ends_with('/') {
            bail!("upload needs an absolute file path, not {path}");
        }
        let tmp = format!("{path}.t337-{}", super::job::random_id());
        let result = self.upload_parts(id, bytes, path, &tmp, mode, chunk).await;
        if result.is_err() {
            let cleanup = format!("rm -f {t} {t}.*", t = shell_quote(&tmp));
            if let Err(e) = self.exec_read(id, &cleanup).await {
                tracing::warn!("cleaning up a failed upload to {path}: {e:#}");
            }
        }
        result.with_context(|| format!("uploading {path}"))
    }

    async fn upload_parts(&self, id: &str, bytes: &[u8], path: &str, tmp: &str, mode: u32, chunk: usize) -> Result<()> {
        let dir = match path.rfind('/') {
            Some(0) | None => "/",
            Some(i) => &path[..i],
        };
        let t = shell_quote(tmp);
        let parts: Vec<&[u8]> = bytes.chunks(chunk.max(1)).collect();
        let count = parts.len();
        self.exec_read(id, &format!("umask 077; mkdir -p {}", shell_quote(dir))).await.and_then(super::exec::ok_unit)?;
        stream::iter(parts.into_iter().enumerate())
            .map(|(n, part)| {
                let b64 = base64::engine::general_purpose::STANDARD.encode(part);
                let cmd = format!("umask 077; printf %s {b64} | base64 -d > {t}.{n}");
                async move { self.exec_read(id, &cmd).await.and_then(super::exec::ok_unit) }
            })
            .buffer_unordered(PARALLEL)
            .try_collect::<Vec<()>>()
            .await?;
        let sha = hex(&Sha256::digest(bytes));
        let finish = format!(
            "set -e; umask 077; t={t}; i=0; while [ $i -lt {count} ]; do cat \"$t.$i\"; i=$((i+1)); done > \"$t\"; \
             rm -f \"$t\".*; h=$( (sha256sum 2>/dev/null || shasum -a 256) < \"$t\" | cut -d' ' -f1); \
             if [ \"$h\" != {sha} ]; then rm -f \"$t\"; echo 'the file arrived damaged' >&2; exit 1; fi; \
             chmod {mode:o} \"$t\"; mv -f \"$t\" {p}",
            p = shell_quote(path),
        );
        // Named: a repeat after a lost answer reports the first run instead of joining parts
        // that are gone.
        let name = format!("t337-upload-{}", super::job::random_id());
        self.exec_named(id, &finish, &name).await.and_then(super::exec::ok_unit)
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn hex_is_lowercase_and_padded() {
        assert_eq!(super::hex(&[0, 15, 255]), "000fff");
    }
}
