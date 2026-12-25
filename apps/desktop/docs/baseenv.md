# The base env manager (`src-tauri/src/baseenv/`)

The base env is a setup VM with no T3 on it. The user signs in to GitHub, Claude Code and Codex on
it (and changes whatever else they like over "Open terminal"), then saves it as the one template
their machines are made from. `BaseEnv` runs that flow behind the commands in
[ui-contract.md](ui-contract.md). It depends on `agent37`, `ssh`, `store` and `machine/tools.sh`,
not on Tauri or `app.rs`.

## API

`BaseEnv` is a cheap-to-clone handle. All methods return `anyhow::Result`; show errors with
`agent37::plain`.

| Method | Command | Does |
| - | - | - |
| `new(client, ssh, persist, on_change, open_url)` | | Loads the persisted state. `with_options` takes a `Forwarder` and `Options` instead of `ssh` (tests, live smoke) |
| `view() -> (Option<BaseEnvView>, Option<TemplateView>)` | `get_state` | Sync. `UiState.baseEnv` and `UiState.template` |
| `start(edit)` | `start_base_env` | Creates the VM and installs the tools. Resolves once ready, or if discarded meanwhile |
| `step(StepId) -> bool` | `base_env_step` | Runs a checklist step. `false`: cancelled |
| `cancel_login()` | `cancel_base_env_login` | Stops the sign-in, unless it is already finishing |
| `save()` | `save_base_env` | Saves the template, deletes the old one and the VM |
| `discard()` | `discard_base_env` | Stops a running setup or sign-in and deletes the VM |
| `delete_template()` | `delete_template` | Deletes the template. Machines made from it keep running |
| `instance_id() -> Option<String>` | `open_terminal` | The VM's id |
| `template_record() -> Option<TemplateRecord>` | `create_machine` | The template's name and minimum disk |
| `resume_on_launch()` | | Once at launch |
| `refresh()` | | Re-checks `tools.sh status`; the caller decides when |

One operation runs at a time (start, step, save, delete, resume); another is refused with a plain
message. `discard` cancels a running start or step and waits for it, but is refused during a save,
including one that `resume_on_launch` is finishing.
`delete_template` also runs beside a sign-in. Operations run in tasks of their own, so dropping the
returned future (a closed window) doesn't abandon them half way.

## The VM

| | |
| - | - |
| Image | `agent37-ubuntu`; when editing, the current template (`type` left out) |
| Shape | small 2 vCPU / 4 GB, disk 10 GB or the template's if larger, region `us`, `auto_sleep: false` |
| Name | `t337-baseenv-<12 random>` |
| Metadata | `app: "t337"`, `role: "baseenv"`, `key` (the create's idempotency key), `from` (template name or null) |

**Anything that lists t337's machines must leave out `role == "baseenv"`.** The VM carries
`app: "t337"` like a machine.

`Ssh::ensure_key` runs before the create, so the VM has this computer's key at boot.

## States

```
          start                    tools installed           save
(none) ──────────► creating ─────────────────────► ready ───────────► saving ──► (none)
                      │ create or install fails      ▲  step fails:      │ snapshot fails
                      ▼                              └─ stays ready      └──► ready (old template kept)
                    failed ── discard ──► (none)
```

`failed` also covers a saved base env whose VM couldn't be deleted (Discard or Save deletes it)
and a launch that couldn't reach Agent37 about a recorded base env (the next `refresh` tries again).

## Steps

`tools.sh` is uploaded to `/root/.t337/tools.sh` and put back whenever it is missing.

| Step | Runs | `done` / `detail` |
| - | - | - |
| `github` | job `tools.sh login gh` (ends with `gh auth setup-git`) | `gh.signedIn` / account |
| `ssh` | `tools.sh ssh-key 't337 base env'`; refused with "Sign in to GitHub first" | key exists and is on GitHub / fingerprint |
| `claude` | job `tools.sh login claude` | `claude.signedIn` / account, else method |
| `codex` | job `tools.sh login codex` | `codex.signedIn` / method |

For `claude` and `codex` the page redirects to `localhost:<port>` on this computer. The port from
the page's `redirect_uri` (or `T337_CALLBACK`) is forwarded with `Ssh::forward_port` before the
page opens (the relay on port 3776 isn't used). Codex's port is always 1455, so it must be free
here. GitHub's page opens once its code is known.

A sign-in waits 60 s for its page and 15 min for approval. Ending any other way than done kills the
job's whole process tree (the CLIs run under `script`, outside the job's process group) and removes
its files, which hold sign-in addresses.

## Saving

1. Clean the VM (below). The save fails if any T3 file is left.
2. Snapshot to a new name, `t337-base-<6 random>`, persisted first.
3. Wait up to 10 min for `ready`. On failure, delete only the new name.
4. Record the new template, then delete the old one, then the VM.

A failed delete of an old template is kept in `staleTemplates` and retried by `refresh`,
`resume_on_launch` and the next save. A snapshot under a new name is used because Agent37 can't
delete a single revision (spike §8).

**Cleanup removes** `~/.t337` (tools.sh, job and install logs), `~/.t3`, `t3` launchers in
`~/.local/bin` and `/usr/local/bin`, `/tmp/t337-*`, shell, REPL, pager and editor history files, any
`# t337-boot` line in the entrypoint, and an `/etc/machine-info` that only sets `PRETTY_HOSTNAME`.
Sign-ins, `~/.ssh`, the `~/.profile` PATH line and the user's own files stay.

**No entrypoint patch in the template.** `vm-protocol.md` has `provision.sh` apply it on every
provision, so each machine gets it when it is provisioned, together with the `boot.sh` it starts.
A template `entrypoint` would be reset by every snapshot.

## Persistence

`Persist` loads and saves `Persisted`: `template` (`TemplateRecord {name, snapshotId, diskGb,
savedAtMs, sizeBytes}`), `baseEnv` (instance id, create key, progress of a setup or save, running
sign-in job) and `staleTemplates`. `JsonFile(path)` keeps it in a file of its own.

`resume_on_launch` looks for an instance with `app: t337`, `role: baseenv`:

- Found: adopts it, stops a leftover sign-in, finishes an unfinished install, starts it if stopped.
- Recorded but gone: forgets it.
- Recorded with no instance id (the create was never answered) and not listed: kept for 5 minutes
  from the create (`Options::create_grace`), shown as `creating`, and looked for again by
  `refresh`. Discarding it in that time forgets it, and a VM that appears afterwards is adopted at
  the next launch.
- A failed list call keeps the record, and `refresh` tries again, with or without a record. Until a
  lookup succeeds, `start` without a record looks first and creates nothing if it can't.
- A save was interrupted: finishes it if the snapshot exists, otherwise goes back to ready.

**One base env per workspace, on purpose.** Discovery goes by `app` and `role` alone, so that a lost
record still finds the VM. A second computer using the same Agent37 key therefore adopts a base env
started on the first, when it launches without a record of its own. It can then run sign-ins on it,
save it or discard it. The template record is local, so each computer keeps its own.

The base env and template belong to the workspace key. Keep one `BaseEnv` per key, and see
"Changing the key" below.

## Wiring (tray.rs)

```rust
use crate::agent37::{self, Client};
use crate::baseenv::{BaseEnv, BaseEnvView, JsonFile, StepId, TemplateView};
use crate::ssh::Ssh;

// In `Ui`:      base_env: Mutex<Option<BaseEnv>>,
//               base_env_tasks: Mutex<Vec<tauri::async_runtime::JoinHandle<()>>>,
// In `UiState`: template: Option<TemplateView>, base_env: Option<BaseEnvView>,
// In `Ui::state()`:
let (base_env, template) = self.base_env.lock().unwrap().as_ref().map(|b| b.view()).unwrap_or_default();

impl Ui {
    fn base_env(&self) -> Res<BaseEnv> {
        self.base_env.lock().unwrap().clone().ok_or_else(|| "t337 is still starting".to_owned())
    }
}

/// Call before dropping the key (sign-out, or a new key).
fn stop_base_env_manager(handle: &AppHandle) {
    let ui = handle.state::<Ui>();
    for task in ui.base_env_tasks.lock().unwrap().drain(..) {
        task.abort();
    }
    if let Some(env) = ui.base_env.lock().unwrap().take() {
        env.cancel_login();
    }
}

/// Call from `init`, once the key is known.
fn start_base_env_manager(handle: &AppHandle, client: Client) -> anyhow::Result<()> {
    stop_base_env_manager(handle);
    let data_dir = handle.path().app_data_dir()?;
    let changed = handle.clone();
    let env = BaseEnv::new(
        client.clone(),
        Ssh::new(client, &data_dir)?,
        std::sync::Arc::new(JsonFile(data_dir.join("baseenv.json"))),
        move || emit_state(&changed),
        crate::app::open_url,
    )?;
    *handle.state::<Ui>().base_env.lock().unwrap() = Some(env.clone());
    let resume = env.clone();
    let resuming = tauri::async_runtime::spawn(async move {
        if let Err(e) = resume.resume_on_launch().await {
            tracing::warn!("resuming the base env: {e:#}");
        }
    });
    let panel = handle.clone();
    let refreshing = tauri::async_runtime::spawn(async move {
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(20));
        loop {
            tick.tick().await;
            let shown = panel.get_webview_window(PANEL).is_some_and(|p| p.is_visible().unwrap_or(false));
            if shown && let Err(e) = env.refresh().await {
                tracing::debug!("checking the base env: {e:#}");
            }
        }
    });
    handle.state::<Ui>().base_env_tasks.lock().unwrap().extend([resuming, refreshing]);
    Ok(())
}

fn plain(e: anyhow::Error) -> String {
    tracing::info!("command failed: {e:#}");
    agent37::plain(&e)
}

#[tauri::command]
async fn start_base_env(ui: State<'_, Ui>, edit: bool) -> Res {
    ui.base_env()?.start(edit).await.map_err(plain)
}

#[tauri::command]
async fn base_env_step(ui: State<'_, Ui>, step: StepId) -> Res<bool> {
    ui.base_env()?.step(step).await.map_err(plain)
}

#[tauri::command]
fn cancel_base_env_login(ui: State<'_, Ui>) -> Res {
    ui.base_env()?.cancel_login();
    Ok(())
}

#[tauri::command]
async fn save_base_env(ui: State<'_, Ui>) -> Res {
    ui.base_env()?.save().await.map_err(plain)
}

#[tauri::command]
async fn discard_base_env(ui: State<'_, Ui>) -> Res {
    ui.base_env()?.discard().await.map_err(plain)
}

#[tauri::command]
async fn delete_template(ui: State<'_, Ui>) -> Res {
    ui.base_env()?.delete_template().await.map_err(plain)
}

/// A machine's or the base env's id.
#[tauri::command]
fn open_terminal(ui: State<'_, Ui>, id: String) -> Res {
    let title = if ui.base_env()?.instance_id().as_deref() == Some(id.as_str()) {
        "t337 · base env".to_owned()
    } else {
        format!("t337 · {}", ui.app()?.machine(&id).map_err(plain)?.name())
    };
    ssh.open_terminal(&id, &title).map_err(plain) // `ssh`: the app's `Ssh`
}

// Add all seven commands to `generate_handler!`.
```

`machine.name()` and `ssh` stand for whatever the ported `app.rs` offers.

**Changing the key.** Without `stop_base_env_manager`, the old refresh loop keeps the old manager
alive, and two managers overwrite each other's `baseenv.json`. Stopping it does not end an operation
already running: a start, sign-in step or save finishes on the old manager and can still write the
file. So refuse to change the key while the view's state is `creating` or `saving`, or a sign-in is
open. If the new key belongs to another workspace, delete `baseenv.json` after stopping, because its
records name things in the old one.

**Creating a machine from the template:** take `template_record()`, use
`NewInstance::vm(&t.name, size.resources(disk.max(t.disk_gb)))` with `kind = None`, then provision
as usual.

## Live check

`T337_AGENT37_KEY=... cargo run --example baseenv_smoke` runs the flow against real Agent37 with
no account signed in. It names things `t337-dev-p4-*` (`app: t337-dev`), deletes only what it made
and needs port 1455 free on the computer running it.

Two runs from Linux, both passing with nothing left behind (ranges cover both):

| | Seconds |
| - | - |
| Start fresh, to ready (tools.sh and the four installs included) | 27 to 32 |
| Sign-in page shown: GitHub / Claude Code / Codex | 1.6 / 5 to 7 / 5 to 7 |
| Cancel a sign-in | 2 to 5 |
| Resume on launch with a sign-in left running | 9 to 13 |
| Save, to VM deleted (first / replacing a template) | 16 / 7 |
| Start from the template | 6 to 15 |
| Discard during setup | 3 to 4 |
| Delete the template | 1 |

Also seen:

- The image has no Claude Code or Codex; both install under `/root`, which is a disk of its own
  and part of the snapshot.
- A saved template with only the tools is 918 to 920 MB, about $0.074 a month. Codex takes 493 MB
  of it and Claude Code 312 MB. The template saved after an edit was 1031 MB in one run and 919 MB
  in the other; the cause of the larger one is unknown.
- The Claude Code and Codex callback servers answered an HTTP request sent through the forwarded
  port. Claude Code's port differs each time; Codex's is 1455.
- The old template stayed until the new one was `ready`.

**Spend:** under $0.01 for both runs and the disk measurements (balance $4.9507 before, $4.9429
after, in a shared workspace; compute can settle for 2 h).

**Not verified:** approving any sign-in in a browser (so `finishing`, `done: true` and sign-ins
surviving the snapshot), `ssh-key` against GitHub, the tray wiring, and anything on macOS
(including "Open terminal" opening a window).
