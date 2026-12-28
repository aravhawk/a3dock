//! Creating and upgrading machines: everything that runs on the VM goes through `provision.sh`,
//! which is idempotent. docs/vm-protocol.md is the contract.

use crate::agent37::{self, pricing, NewInstance};
use crate::cloud::{Instance, Launch, LaunchOptions, Provider};
use crate::baseenv::TemplateRecord;
use crate::proxy::auth::random_token;
use crate::store::Machine;
use anyhow::{anyhow, bail, Context, Result};
use base64::Engine;
use serde::Deserialize;

pub(crate) const PORTABLE_SH: &str = include_str!("portable.sh");
pub(crate) const GATEWAY_MJS: &str = include_str!("gateway.mjs");
const PROVISION_SH: &str = include_str!("provision.sh");
const WATCHDOG_MJS: &str = include_str!("watchdog.mjs");
pub const BOOT_SH: &str = include_str!("boot.sh");
pub const TOOLS_SH: &str = include_str!("tools.sh");
pub const T3_PORT: u16 = 3773;
pub const WATCHDOG_PORT: u16 = 3774;
/// The watchdog's keepalive: the one port with a public URL, serving nothing but `/keepalive`.
pub const KEEPALIVE_PORT: u16 = 3775;
/// Where a browser sign-in's callback is reachable from the edge while it runs.
pub const RELAY_PORT: u16 = 3776;
/// What machines start from without a template.
pub const BASE_TEMPLATE: &str = "agent37-ubuntu";
/// Agent37's minimum: the VM sleeps this long after the watchdog stops its keepalive pings.
pub const IDLE_TIMEOUT_SECS: u64 = 300;
/// Disks grow by this, while idle, up to `MAX_DISK_GB`.
pub const DISK_STEP_GB: u32 = 5;
pub const MAX_DISK_GB: u32 = 30;
/// A fresh install takes ~25 s; T3's download may be slow.
const PROVISION_TIMEOUT_SECS: u64 = 600;

/// Identifies the provisioning scripts; a machine provisioned with others gets them on wake, or
/// in place while it runs.
pub fn revision() -> String {
    static REVISION: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
        let scripts = [PROVISION_SH, BOOT_SH, WATCHDOG_MJS, TOOLS_SH, PORTABLE_SH, GATEWAY_MJS];
        let hash = fnv1a(scripts.iter().flat_map(|s| s.bytes()).chain(SLEEP_AFTER_SECS.to_string().bytes()));
        format!("{hash:016x}")
    });
    REVISION.clone()
}

/// FNV-1a: stable across builds, unlike std's hasher.
pub fn fnv1a(bytes: impl IntoIterator<Item = u8>) -> u64 {
    bytes.into_iter().fold(0xcbf29ce484222325, |h, b| (h ^ u64::from(b)).wrapping_mul(0x100000001b3))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Provisioned {
    pub environment_id: String,
    pub upstream_token: Option<String>,
}

/// A size A3Dock offers, as the UI lists it.
#[derive(Clone, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SizeInfo {
    pub id: &'static str,
    pub spec: &'static str,
    pub hourly: f64,
}

pub fn sizes() -> Vec<SizeInfo> {
    pricing::SIZES.iter().map(|s| SizeInfo { id: s.id, spec: s.spec, hourly: s.hourly() }).collect()
}

pub fn size(id: &str) -> Result<&'static pricing::Size> {
    pricing::size(id).ok_or_else(|| anyhow!("unknown size {id}; {} offers small and large", crate::branding::NAME))
}

/// How long a machine stays up after the last agent turn and the last action through A3Dock.
/// Long enough to read a result and type a follow-up without waiting for a wake, though a wake
/// takes about a second.
pub const SLEEP_AFTER_SECS: u64 = 180;

/// The machine's VM, as Agent37's dashboard lists it.
pub fn instance_name(name: &str) -> String {
    format!("{}: {name}", crate::branding::NAME)
}

/// What `provision.sh` needs to set a machine up or upgrade it.
pub struct Setup<'a> {
    pub instance: &'a str,
    pub name: &'a str,
    /// None: live, T3 is left as it runs, neither installed nor restarted.
    pub t3_version: Option<&'a str>,
    pub watchdog_secret: &'a str,
    pub keepalive_url: &'a str,
    pub mint_upstream_token: bool,
}

/// The one script `run` uploads: it writes the four scripts into a temp dir and runs
/// `provision.sh` with the secrets in its environment, never in a command line. It deletes
/// itself.
fn script(s: &Setup) -> Result<String> {
    let b64 = |s: &str| base64::engine::general_purpose::STANDARD.encode(s);
    Ok(format!(
        "set -e; d=$(mktemp -d); trap 'rm -rf \"$d\" \"$0\"' EXIT\n\
         echo {p} | base64 -d > \"$d/provision.sh\"\n\
         echo {b} | base64 -d > \"$d/boot.sh\"\n\
         echo {w} | base64 -d > \"$d/watchdog.mjs\"\n\
         echo {t} | base64 -d > \"$d/tools.sh\"\n\
         A3DOCK_SECRET={secret} A3DOCK_KEEPALIVE_URL={keepalive} bash \"$d/provision.sh\" {v} {sleep} {mint} {name} {instance} {idle}\n",
        p = b64(PROVISION_SH),
        b = b64(BOOT_SH),
        w = b64(WATCHDOG_MJS),
        t = b64(TOOLS_SH),
        secret = shell_word(s.watchdog_secret)?,
        keepalive = agent37::shell_quote(s.keepalive_url),
        v = shell_word(s.t3_version.unwrap_or("-"))?,
        sleep = SLEEP_AFTER_SECS,
        mint = u8::from(s.mint_upstream_token),
        name = shell_word(s.name)?,
        instance = shell_word(s.instance)?,
        idle = IDLE_TIMEOUT_SECS,
    ))
}

/// Uploads the scripts as a file (the watchdog secret must not appear in any command line) and
/// runs `provision.sh`, once: a retried exec returns the first run's result.
pub async fn run(cloud: &Provider, s: &Setup<'_>) -> Result<Provisioned> {
    let run = format!("a3dock-provision-{}", random_token());
    let remote = format!("/tmp/{run}.sh");
    let mut content = script(s)?;
    if cloud.agent37().is_none() {
        let b64 = |s: &str| base64::engine::general_purpose::STANDARD.encode(s);
        let extra = format!(
            "echo {} | base64 -d > \"$d/portable.sh\"\necho {} | base64 -d > \"$d/gateway.mjs\"\nexport A3DOCK_PROVIDER={} A3DOCK_CAN_SLEEP={}\n",
            b64(PORTABLE_SH),
            b64(GATEWAY_MJS),
            cloud.id().as_str(),
            u8::from(cloud.capabilities().auto_sleep)
        );
        content = content.replacen("A3DOCK_SECRET=", &(extra + "A3DOCK_SECRET="), 1);
    }
    cloud.upload(s.instance, content.as_bytes(), &remote, 0o600).await?;
    let out = tokio::time::timeout(
        std::time::Duration::from_secs(PROVISION_TIMEOUT_SECS),
        cloud.exec_named_ok(s.instance, &format!("bash {remote}"), &run),
    )
    .await
    .map_err(|_| anyhow!("provisioning the machine took over {} minutes", PROVISION_TIMEOUT_SECS / 60))??;
    let line = out
        .lines()
        .rev()
        .find(|l| l.starts_with('{'))
        .ok_or_else(|| anyhow!("provisioning printed no result"))?;
    Ok(serde_json::from_str(line)?)
}

/// Downloads T3 `t3_version` beside the running one, so the wake that moves the machine there
/// only switches and restarts T3. One per wake: T3 prunes old versions only as it starts.
pub async fn stage(cloud: &Provider, instance: &str, t3_version: &str) -> Result<()> {
    cloud.exec_ok(instance, &format!("/root/.a3dock/tools.sh stage-t3 {}", shell_word(t3_version)?)).await.map(drop)
}

/// Only `[A-Za-z0-9._-]` reaches the remote shell.
fn shell_word(s: &str) -> Result<&str> {
    if s.is_empty() || !s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')) {
        bail!("unsafe value for the remote shell: {s}");
    }
    Ok(s)
}

/// The keepalive port's public URL: made now, or read back when it exists already.
pub async fn keepalive_url(cloud: &Provider, instance: &str) -> Result<String> {
    let Some(a37) = cloud.agent37() else { return Ok(String::new()) };
    match a37.create_public_port(instance, KEEPALIVE_PORT, Some(&format!("{} keepalive", crate::branding::NAME))).await {
        Ok(port) => Ok(port.url),
        Err(e) if agent37::is_code(&e, "public_port_exists") => a37
            .public_ports(instance)
            .await?
            .into_iter()
            .find(|p| p.port == KEEPALIVE_PORT)
            .map(|p| p.url)
            .ok_or_else(|| anyhow!("Agent37 has a keepalive port for the machine but won't show it")),
        Err(e) => Err(e.context("opening the machine's keepalive port")),
    }
}

/// What a new machine is made of.
pub struct NewMachine<'a> {
    pub name: &'a str,
    pub size: &'a str,
    /// Its base env template; none: plain Ubuntu.
    pub template: Option<&'a TemplateRecord>,
    pub t3_version: &'a str,
    pub local_port: u16,
    /// `metadata.app`: how A3Dock knows its instances among the workspace's.
    pub app_tag: &'a str,
    /// `metadata.machine`, and the create's idempotency key: finds the instance of a create
    /// whose answer never came.
    pub machine_tag: &'a str,
}

/// The instance a new machine asks for.
pub fn new_instance(m: &NewMachine) -> Result<NewInstance> {
    let disk = m.template.map_or(pricing::DEFAULT_DISK_GB, |t| t.disk_gb.max(pricing::DEFAULT_DISK_GB));
    let template = m.template.map_or(BASE_TEMPLATE, |t| t.name.as_str());
    let mut new = NewInstance::vm(template, size(m.size)?.resources(disk));
    if m.template.is_some() {
        // A snapshot carries its own type.
        new.kind = None;
    }
    new.name = Some(instance_name(m.name));
    new.metadata = Some(serde_json::json!({ "app": m.app_tag, "machine": m.machine_tag }));
    new.auto_sleep = true;
    new.idle_timeout_seconds = Some(IDLE_TIMEOUT_SECS);
    new.auto_wake = Some(true);
    Ok(new)
}

/// Creates a new machine end to end: the VM, its keepalive URL, then T3 and the watchdog. About
/// half a minute, most of it T3's install. On failure after `created`, the caller deletes the
/// instance.
pub async fn create(
    cloud: &Provider,
    m: &NewMachine<'_>,
    options: &LaunchOptions,
    created: impl FnOnce(&Instance),
    progress: impl Fn(&str),
) -> Result<Machine> {
    let new = new_instance(m)?;
    let provider = &cloud.info().name;
    progress(&format!("Creating the machine on {provider}"));
    let request = Launch { app: m.app_tag, tag: m.machine_tag, size: m.size, options, vm: &new };
    let instance = cloud.create(&request).await.with_context(|| format!("creating the machine on {provider}"))?;
    created(&instance);
    let id = instance.id.as_str();
    cloud.wait_ready(&instance).await?;
    let keepalive = keepalive_url(cloud, id).await?;
    progress("Installing T3 Code");
    let secret = random_token();
    let setup = Setup {
        instance: id,
        name: m.name,
        t3_version: Some(m.t3_version),
        watchdog_secret: &secret,
        keepalive_url: &keepalive,
        mint_upstream_token: true,
    };
    let provisioned = run(cloud, &setup).await?;
    cloud.prepare(id).await?;
    Ok(Machine {
        id: id.to_owned(),
        name: m.name.to_owned(),
        size: m.size.to_owned(),
        upstream_token: provisioned.upstream_token.ok_or_else(|| anyhow!("provisioning issued no token"))?,
        watchdog_secret: secret,
        keepalive_url: keepalive,
        local_port: m.local_port,
        t3_version: m.t3_version.to_owned(),
        provision_revision: revision(),
        environment_id: provisioned.environment_id,
        client_tokens: Vec::new(),
        link_tokens: Vec::new(),
        created_at: chrono::Utc::now().timestamp(),
        next_due_at: None,
        connect: false,
        from_template: m.template.is_some() || !options.template.is_empty(),
        github: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn template() -> TemplateRecord {
        TemplateRecord { name: "a3dock-base-2".into(), snapshot_id: "snap".into(), disk_gb: 12, saved_at_ms: 0, size_bytes: 1 }
    }

    #[test]
    fn asks_for_an_auto_sleeping_vm() {
        let m = NewMachine {
            name: "dev",
            size: "large",
            template: None,
            t3_version: "0.1.17",
            local_port: 1,
            app_tag: "a3dock",
            machine_tag: "tag1",
        };
        let v = serde_json::to_value(new_instance(&m).unwrap()).unwrap();
        assert_eq!(
            v,
            serde_json::json!({"template":"agent37-ubuntu","type":"vm","resources":{"cpu":4,"memory":8,"disk":10},
                "region":"us","name":"A3Dock: dev","metadata":{"app":"a3dock","machine":"tag1"},
                "auto_sleep":true,"idle_timeout_seconds":300,"auto_wake":true})
        );
        // From the template: its disk floor, and no type (the snapshot has one).
        let t = template();
        let v = serde_json::to_value(new_instance(&NewMachine { template: Some(&t), size: "small", ..m }).unwrap()).unwrap();
        assert_eq!(v["template"], "a3dock-base-2");
        assert_eq!(v["resources"], serde_json::json!({"cpu":2,"memory":4,"disk":12}));
        assert!(v.get("type").is_none());
        assert!(new_instance(&NewMachine { size: "default", ..m }).is_err());
    }

    /// `tools.sh stage-t3` downloads a version once, and another version again (T3 Code updated
    /// twice between wakes), with a stand-in for T3's installer.
    #[cfg(unix)]
    #[test]
    fn stages_each_new_version_once() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("a3dock-stage-{}", random_token()));
        let (dir, bin) = (root.join("a3dock"), root.join("bin"));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::create_dir_all(&bin).unwrap();
        let tools = TOOLS_SH
            .replace("DIR=/root/.a3dock\n", &format!("DIR={}\n", dir.display()))
            .replace("export PATH=\"/root/.local/bin:", &format!("export PATH=\"{}:", bin.display()));
        std::fs::write(root.join("tools.sh"), tools).unwrap();
        // The installer: counts its runs, and writes the launcher where it is told.
        let curl = format!(
            "#!/bin/sh\necho x >> {}/downloads\nprintf 'mkdir -p \"$T3CODE_INSTALL_BIN_DIR\"; echo \"$T3CODE_VERSION\" > \"$T3CODE_INSTALL_BIN_DIR/t3\"\\n'\n",
            root.display()
        );
        std::fs::write(bin.join("curl"), curl).unwrap();
        std::fs::set_permissions(bin.join("curl"), std::fs::Permissions::from_mode(0o755)).unwrap();
        let stage = |v: &str| {
            let out = std::process::Command::new("bash").arg(root.join("tools.sh")).args(["stage-t3", v]).output().unwrap();
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        };
        let downloads = || std::fs::read_to_string(root.join("downloads")).unwrap_or_default().lines().count();
        stage("1.0");
        stage("1.0");
        assert_eq!(downloads(), 1);
        stage("2.0");
        assert_eq!(downloads(), 2, "a newer version replaces the staged one");
        assert_eq!(std::fs::read_to_string(dir.join("staged/t3")).unwrap().trim(), "2.0");
        stage("2.0");
        assert_eq!(downloads(), 2);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_script_keeps_secrets_out_of_argv() {
        let s = Setup {
            instance: "abc123",
            name: "dev",
            t3_version: None,
            watchdog_secret: "s3cret",
            keepalive_url: "https://slug.agent37.app",
            mint_upstream_token: false,
        };
        let text = script(&s).unwrap();
        let last = text.lines().last().unwrap();
        assert_eq!(
            last,
            "A3DOCK_SECRET=s3cret A3DOCK_KEEPALIVE_URL=https://slug.agent37.app bash \"$d/provision.sh\" - 180 0 dev abc123 300"
        );
        assert_eq!(text.matches("base64 -d").count(), 4);
        assert!(script(&Setup { name: "a b", ..s }).is_err());
        assert_eq!(sizes().len(), 2);
    }
}
