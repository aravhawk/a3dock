# Earlier base environment manager (`src-tauri/src/baseenv/`)

This document records the earlier setup format used when resuming existing installations. New setups on every provider use [Templates and sign-in](providers.md#templates-and-sign-in), implemented in `templates.rs`. The live results below describe the original implementation.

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
| Name | `a3dock-baseenv-<12 random>` |
| Metadata | `app: "a3dock"`, `role: "baseenv"`, `key` (the create's idempotency key), `from` (template name or null) |

**Anything that lists A3Dock's machines must leave out `role == "baseenv"`.** The VM carries
`app: "a3dock"` like a machine.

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

`tools.sh` is uploaded to `/root/.a3dock/tools.sh` and put back whenever it is missing.

| Step | Runs | `done` / `detail` |
| - | - | - |
| `github` | job `tools.sh login gh` (ends with `gh auth setup-git`) | `gh.signedIn` / account |
| `ssh` | `tools.sh ssh-key 'A3Dock base env'`; refused with "Sign in to GitHub first" | key exists and is on GitHub / fingerprint |
| `claude` | job `tools.sh login claude` | `claude.signedIn` / account, else method |
| `codex` | job `tools.sh login codex` | `codex.signedIn` / method |

For `claude` and `codex` the page redirects to `localhost:<port>` on this computer. The port from
the page's `redirect_uri` (or `A3DOCK_CALLBACK`) is forwarded with `Ssh::forward_port` before the
page opens (the relay on port 3776 isn't used). Codex's port is always 1455, so it must be free
here. GitHub's page opens once its code is known.

A sign-in waits 60 s for its page and 15 min for approval. Ending any other way than done kills the
job's whole process tree (the CLIs run under `script`, outside the job's process group) and removes
its files, which hold sign-in addresses.

## Saving

1. Clean the VM (below). The save fails if any T3 file is left.
2. Snapshot to a new name, `a3dock-base-<6 random>`, persisted first.
3. Wait up to 10 min for `ready`. On failure, delete only the new name.
4. Record the new template, then delete the old one, then the VM.

A failed delete of an old template is kept in `staleTemplates` and retried by `refresh`,
`resume_on_launch` and the next save. A snapshot under a new name is used because Agent37 can't
delete a single revision (spike §8).

**Cleanup removes** `~/.a3dock` (tools.sh, job and install logs), `~/.t3`, `t3` launchers in
`~/.local/bin` and `/usr/local/bin`, `/tmp/a3dock-*`, shell, REPL, pager and editor history files, any
`# a3dock-boot` line in the entrypoint, and an `/etc/machine-info` that only sets `PRETTY_HOSTNAME`.
Sign-ins, `~/.ssh`, the `~/.profile` PATH line and the user's own files stay.

**No entrypoint patch in the template.** `vm-protocol.md` has `provision.sh` apply it on every
provision, so each machine gets it when it is provisioned, together with the `boot.sh` it starts.
A template `entrypoint` would be reset by every snapshot.

## Persistence

`Persist` loads and saves `Persisted`: `template` (`TemplateRecord {name, snapshotId, diskGb,
savedAtMs, sizeBytes}`), `baseEnv` (instance id, create key, progress of a setup or save, running
sign-in job) and `staleTemplates`. `JsonFile(path)` keeps it in a file of its own.

`resume_on_launch` looks for an instance with `app: a3dock`, `role: baseenv`:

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

## Wiring

`App` (`app.rs`) owns one `BaseEnv` for its key. `App::new` makes it with `JsonFile(<app data
dir>/baseenv.json)`, the app's `Ssh` as the forwarder, the app's tag as `Options::app`,
`on_change` sending `Event::Changed` (the panel gets the new state) and `app::open_web_page`
for sign-in pages (https only; `A3DOCK_NO_BROWSER` opens nothing). `App::with_base_env` takes
another forwarder and `Options` (tests, the live check); `Options::app` is always the app's tag.

| Where | What |
| - | - |
| `App::base_env()` | The handle the commands use |
| `App::template()` | `BaseEnv::template_record()`: `baseenv.json` is the only record of the template |
| `App::create_machine(.., template: true, ..)` | `provision::new_instance`: `NewInstance::vm(&t.name, size.resources(size.disk_gb.max(t.disk_gb)))`, `kind = None`, then `provision.sh` as for any machine, which applies the entrypoint patch |
| `App::open_terminal(id)` | A machine by id or name, else the base env's id ("A3Dock · base env") |
| `App::refresh_costs` | Counts the base env VM's and the template snapshot's usage rows |
| `App::note_untracked` | Skips `role == "baseenv"` and the base env's id; the power poll follows only tracked machines |
| `App::check_key_change()` | Refuses while `view()` says `creating` or `saving`, or a sign-in is open |
| `App::shutdown()` | Also `cancel_login()` |
| `app::set_aside_other_workspaces_base_env` | After a key change, see below |
| tray `start` | Spawns `resume_on_launch` and a loop calling `refresh` every 20 s while the panel is shown; `stop` aborts both |
| tray commands | `start_base_env`, `base_env_step`, `cancel_base_env_login`, `save_base_env`, `discard_base_env`, `delete_template` call the handle; errors in `agent37::plain` words |
| `UiState` | `template` and `baseEnv` are `view()` |
| MCP `list_machines` | Also returns `template` and `baseEnv` |

**Changing the key.** Without stopping the old app, its refresh loop would keep the old manager
alive, and two managers would overwrite each other's `baseenv.json`. Stopping it does not end an
operation already running: a start, sign-in step or save finishes on the old manager and can
still write the file. So `set_api_key` and `clear_api_key` call `App::check_key_change` first,
and `set_api_key` again right before it keeps the new key. After the app stopped,
`set_aside_other_workspaces_base_env` looks up what `baseenv.json` names (template, stale
templates, the VM) with the new key. None found, with every lookup answered: the file is
another workspace's and is moved to `baseenv.other-workspace-<ms>.json` (kept, not deleted), and
a notification names the template, which bills in the other workspace until deleted there.
Anything found, or a lookup failing: the file stays.

## Live check

`A3DOCK_AGENT37_KEY=... cargo run --example baseenv_smoke` runs the flow against real Agent37 with
no account signed in. It names things `a3dock-dev-p4-*` (`app: a3dock-dev`), deletes only what it made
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

**Through the app** (`A3DOCK_AGENT37_KEY=... cargo run --example live_e2e -- --template-flow`, names
`a3dock-dev-p5-*`, `app: a3dock-dev`): the base env and a machine made from its template, driven
through `App` as the tray does. One run passed end to end on Linux (an earlier one stopped at a
check of the example itself, which read the watchdog's status after the app had dropped it, and
cleaned up):

| | Seconds |
| - | - |
| `start_base_env` to ready (two runs) | 17.6 / 25.6 |
| GitHub step to its device code / cancel to `false`, `gh` gone | 1.5 to 1.8 / 1.8 to 2.4 |
| `save_base_env` to the VM deleted (918 MB, $0.0734 a month, no entrypoint) | 13.6 / 21.3 |
| `create_machine {template: true}` to provisioned (template name, disk 10, `type: vm`) | 19.9 / 17.1 |
| T3 through the proxy on localhost: descriptor, pairing, a WebSocket | 1.1 |
| Sleep now: drain, capture, sleep | 5.3 |
| A request through the proxy wakes it (VM awake in 2.6 s; the request answered in 9.3 s), same T3 pid | 9.9 |
| Asleep with work due 8 min out → running again by the wake cron | 367 after the sleep, 32 s into the cron's minute |
| Delete the machine / the template | 0.6 / 1.2 |

On the machine: the marker written in `/root` on the base env, Claude Code, Codex and gh on a login
PATH; none of a planted `~/.t3` file, a job log in `~/.a3dock/jobs` or `~/.bash_history`. The base env
VM was neither a machine nor untracked, and a key change was refused during the sign-in. The
example checks `untracked` only for the base env's own id: the workspace may hold other
`a3dock-dev` VMs. Spend: $0.0005 and $0.0009 by the balance (before settling); nothing of either
run left, the run's SSH key included.

**Not verified:** approving any sign-in in a browser (so `finishing`, `done: true` and sign-ins
surviving the snapshot), `ssh-key` against GitHub, the Tauri app itself (the tray commands and
panel; the run goes through `App`, not `tray.rs`), the set-aside of another workspace's
`baseenv.json` against real Agent37 (tested on the fake), and anything on macOS (including "Open
terminal" opening a window).
