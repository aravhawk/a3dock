//! Verify with the same key and signature format the installed app will use.
use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use minisign_verify::{PublicKey, Signature};
use std::{env, fs, path::PathBuf};

fn decode(encoded: &str) -> Result<String> {
    Ok(String::from_utf8(STANDARD.decode(encoded.trim())?)?)
}

fn main() -> Result<()> {
    let archive = PathBuf::from(env::args_os().nth(1).context("expected .app.tar.gz path")?);
    let config: serde_json::Value = serde_json::from_str(include_str!(
        "../../../apps/desktop/src-tauri/tauri.conf.json"
    ))?;
    let key = config["plugins"]["updater"]["pubkey"]
        .as_str()
        .context("missing updater key")?;
    let public = PublicKey::decode(&decode(key)?)?;
    let signature = Signature::decode(&decode(&fs::read_to_string(
        archive.with_extension("gz.sig"),
    )?)?)?;
    public.verify(&fs::read(archive)?, &signature, true)?;
    let version = format!(
        "version:{}",
        config["version"].as_str().context("missing app version")?
    );
    ensure!(
        signature
            .trusted_comment()
            .split('\t')
            .any(|field| field == version),
        "signed version does not match app version"
    );
    Ok(())
}
