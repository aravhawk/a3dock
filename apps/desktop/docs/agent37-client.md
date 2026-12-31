# The Agent37 platform layer

`cloud/agent.rs` implements `CloudProvider` directly on `agent37::Client`. Agent37 retains its private edge, clock correction, named command deduplication, SSH registration, wallet and original base env. The shared job and upload helpers dispatch through `cloud::Provider`. The portable upload path reduces chunk size for smaller command limits.

The default profile reads the original Keychain item and state files in place. Additional profiles get their own credential names, local roots and SSH tunnel selectors. See [architecture.md](architecture.md#accounts-and-provider-boundary).

This document covers the Agent37-specific modules.

- `agent37`: an async client for Agent37's control plane, exec plane and instance URLs, plus a fake
  Agent37 server for tests.
- `keychain`: the user's Agent37 API key.
- `ssh`: this computer's SSH key, the `a3dock tunnel` ProxyCommand, ssh commands, port forwards and a
  terminal window.

The “Verified live” results below come from real API runs before the rename.
Commands and examples use the current A3Dock names.

## Where the app uses what

| App | Agent37 | Notes |
| - | - | - |
| Setup (`app::check_setup`, `set_api_key`) | `KeyStore::key()`, `Client::new(&key)`, `check_key()` | `check_key` returns `Valid(Billing)`, `Rejected(reason)` or `Unreachable(reason)`. Then `Ssh::ensure_key()` |
| The wallet (`tray.rs`) | `billing()` | `balance_usd`, `auto_top_up` |
| Create (`provision::create`) | `create_instance(&NewInstance, key)`, `create_public_port(id, 3775, …)`, `upload` + `exec_named_ok` | The key is the create's tag, also in `metadata.machine`, so a retry never makes a second VM |
| Power (`App::poll_power`) | `instances_of(tag)`, `instance(id)` | `None` only on 404, never on a failed call |
| Wake / sleep (`machine/mod.rs`) | `start(id)` / `sleep(id)` | A wake takes about 1 s; `memory_lost()` says it booted fresh |
| Resize, disk growth (`machine/resize.rs`) | `resize(id, &Resize{..})` | Needs an awake VM; a cold boot. `still_updating` means poll |
| Delete (the reaper) | `delete_instance(id)`, then `instance(id)` until `None` | A 404 counts as deleted |
| Provision, upgrades, tools (`provision.rs`, `signin.rs`) | `upload`, `exec_named_ok`, `exec_ok` | Errors read `command on the machine failed (exit N): <end of stderr>` |
| Sign-ins (`login.rs`) | `start_job` → `Job` (`next_line`, `finish`, `remove`) | Stopped by its process tree, not `job.kill()`: a CLI under `script` runs in a session of its own |
| T3 and the watchdog (`machine/mod.rs`, `proxy/*`) | `edge_url(id, port)` with `KEY_HEADER` | Through the app's own `reqwest::Client` (no overall timeout, no redirects), and `upstream::Endpoint` for WebSockets |
| Costs (`App::refresh_costs`) | `usage(today, today)`, `usage(month start, today)` → `Usage.row(id)` | UTC days, lagging up to 2 h. Snapshot storage is billed in a row keyed by `snapshot_id` |
| Terminals (`App::open_terminal`) | `Ssh::open_terminal(id, title)` | |
| Errors shown to the user | `agent37::plain(&e)` | Context first, then Agent37's refusal in plain words |

## Client

```rust
use a3dock_lib::agent37::{self, Client, NewInstance, Resources, pricing};
let a37 = Client::new(&key)?;                         // or Client::with_endpoints(&key, Endpoints{..})
```

`Client` is cheap to clone (it wraps a `reqwest::Client` and two `Arc`s); share one per key. `Debug`
never shows the key, and errors never include it or a request body. `client.key()` exists only for
handing the key to the tunnel.

**Timeouts.** These count from the start of the call to the end of the answer. The connect timeout
is 15 s, and TCP keepalive is set to 15 s because a quiet long exec would otherwise be reset at
about 108 s.

| Call | Timeout |
| - | - |
| Control-plane reads and writes | 30 s |
| `start`, `restart`, `stop`, `resize`, `exec_background`, edge requests | 240 s (a wake can take up to Agent37's 3 minutes) |
| `create_instance` | 300 s |
| `sleep`, `snapshot` | 120 s (the first sleep after a boot took 15 s) |
| Sync exec | 1140 s (900 s plus a wake) |

**Retries.** A call is tried at most 4 times, with backoff 0.5 s, 1 s, 2 s and jitter, or the
server's `Retry-After` (capped at 30 s). What gets retried:

- Any call that gets `try_again`, `wake_failed`, `wake_timeout`, `upstream_unreachable`,
  `host_mesh_not_ready` or `instance_saturated`. The platform refused before acting.
- Calls that may run twice, when the answer was lost on the way (a transport error or a code-less
  Cloudflare 502–504). These are GET, PATCH, DELETE, lifecycle actions, `exec_named`, the job and
  upload internals, and create with an `Idempotency-Key`.
- Every call, when the connection was never made.
- Never: a plain `exec` whose answer was lost, because it may have run. Use `exec_named` (a repeat
  returns the first run's result) when a command must be retried.

Lifecycle actions (`start`, `sleep`, ...) give up after 5 minutes over all their tries: a caller
holds the machine's wake lock meanwhile. The client follows no redirects: reqwest would carry
`X-Agent37-Key` along to another host.

All calls are cancellation-safe: dropping one mid-flight changes nothing on this side.

### API by area

- **Billing**: `billing() -> Billing {balance_usd, tier, memory_limit_gb, instance_limit, auto_top_up, past_due}`,
  `check_key() -> KeyCheck`, `usage(from, to) -> Usage {total_micros, days[], instances[]}` (`UsageRow`
  has the `*_micros` fields and `awake_minutes`).
- **Instances**: `create_instance`, `instance`, `instances`, `instances_of(app)`,
  `patch_instance(id, &InstancePatch{name, metadata, auto_sleep, idle_timeout_seconds, auto_wake})`,
  `sleep`, `start`, `restart`, `stop` (each returns `Ack {id, status, resources?}`),
  `resize(id, &Resize{cpu, memory, disk}) -> Resized {ack, still_updating}`, `delete_instance`.
  - `still_updating` means Agent37 answered 202: it is moving the VM to another host. Poll
    `instance()` until it reads `running`.
  - `NewInstance::vm(template, resources)` fills in `type: vm`, `region: us` and `auto_sleep: false`.
    Set `name`, `metadata`, `auto_sleep`, `idle_timeout_seconds` (300–259200) and `auto_wake`
    yourself. Set `kind = None` for a snapshot template, which carries its own type.
  - `Instance` fields: `status: Status` (unknown values become `Status::Other(String)`),
    `status_reason: Option<StatusReason {code, message, detail, operation, at}>`, `slept_at`,
    `resources`, `created`, `template`, `template_revision`, `kind`, `region`, `public_ports`, `name`,
    `metadata`, `auto_sleep`, `auto_wake`, `idle_timeout_seconds` and `past_due`.
  - `Instance` helpers: `meta(key)`, `belongs_to(app)`, and `memory_lost()` (the last wake booted
    fresh; treat it as a cold boot). `Status::is_transition()` tells when to poll soon.
- **Exec**: `exec`, `exec_named`, `exec_ok`, `exec_named_ok`, `exec_background -> pid`, plus the
  helpers `bash(script)` and `shell_quote(s)`. Commands run under `sh` (dash) as root in `/root`.
  The server ignores `cwd`, `env`, `timeout` and `stdin`, so the client offers none of them: put
  `cd`, variables and input in the command, and use `bash(…)` for bash syntax. There's no login
  shell: `~/.local/bin` isn't on PATH unless you add it.
- **Jobs**: see below.
- **Upload**: `upload(id, &bytes, "/abs/path", mode)`, described below.
- **Templates**: `snapshot(id, name, description) -> Template` (`filesystem` mode, reads `saving`
  until it's ready, about 4–7 s), `template(name) -> Option<Template>` (with `revisions`),
  `templates()` (the workspace's own), `patch_template(name, &TemplatePatch{entrypoint, default_port, description})`,
  `delete_template` (deletes every revision). `Template::snapshot_bytes()` is what the storage
  bill counts. **A new snapshot under the same name resets `entrypoint` and `default_port`**, so
  patch the boot entrypoint after every snapshot. A single revision can't be deleted, so update a
  base env by snapshotting to a new name and deleting the old one.
- **Public ports**: `create_public_port(id, port, label)`, `public_ports(id)`,
  `delete_public_port(id, port)`. These give unauthenticated URLs, such as the watchdog's keepalive.
- **Crons**: `create_cron(id, &NewCron{prompt, schedule, timezone, name, enabled})`, `crons(id)`,
  `delete_cron(id, cron_id)`. `agent37-ubuntu` itself refuses them (`400`); instances made from a
  workspace snapshot accept them.
- **SSH keys**: `ssh_keys()`, `add_ssh_key(line, name)` (a duplicate fails with `ssh_key_exists`),
  `ssh_key_by_fingerprint(fp)`, `delete_ssh_key(id)`.
- **Edge URLs**:
  - `edge_url(id, port)` gives `https://{id}-{port}.agent37.app`, and `edge_ws_url` the `wss://` form.
  - `edge_request(method, id, port, path)` returns a `reqwest::RequestBuilder` carrying
    `X-Agent37-Key`.
  - `edge_ws_request(id, port, "/ws?…", &[("authorization", "Bearer <t3 token>")])` returns a
    tungstenite `Request` for `tokio_tungstenite::connect_async`, carrying the key plus your
    headers.
  - Also exported: `KEY_HEADER`, `instance_host(id)` and `instance_id_from_host(host)`.
  - A service must bind 0.0.0.0 to be reachable through the edge.
- **Pricing** (`agent37::pricing`):
  - Sizes: `SMALL` (2 vCPU / 4 GB) and `LARGE` (4 vCPU / 8 GB), both in `SIZES`. Look them up with
    `size(id)` or `Size::of(&resources)`; each has `.hourly()` and `.resources(disk)`.
  - `compute_hourly(cpu, mem) = (cpu*0.80 + mem*0.70) * 2.5 / 730`. That's $11.00 a month for small
    and $22.00 for large, awake around the clock.
  - Storage: `disk_monthly(gb)` and `disk_hourly(gb)` at $0.08/GB-month, and
    `snapshot_monthly(bytes)` at the same rate.
  - `usd(micros)` converts usage figures to dollars. Each size has `disk_gb` (small 10, large 20) and
    `max_disk_gb` (30, 60). `DEFAULT_DISK_GB = 10`, the small size's.

### Errors

Every non-2xx answer is an `Agent37Error {op, status, code, message}`, whatever the shape:
`{"error":{"code","message"}}`, `{"error":"code","message"}`, or a Cloudflare HTML page (then `code`
is `None` and `message` is the page title).

- **Helpers**: `is_code(&e, "try_again")`, `is_not_found(&e)`, `status(&e)`, `is_network(&e)`
  (no answer at all), and `refusal(&e) -> Option<&Agent37Error>`.
- **`plain(&e)`**: the context around the error, followed by Agent37's code in plain words. For
  example, `insufficient_balance` becomes "Your Agent37 wallet is too low for this. Top up your
  Agent37 wallet, then try again." There are plain words for `instance_limit_reached`,
  `invalid_api_key`, `try_again`/`wake_*`, capacity, `not_found` (naming the machine, base
  environment, SSH key, …) and network failures. For `invalid_request`, Agent37's own message is
  shown, which Agent37 says is safe to show.
- **Logs**: `{e:#}` keeps Agent37's own words.

## Jobs (replacing `exec_detached` + `Attached`)

```rust
let mut job = a37.start_job(id, &login_script).await?;   // bash script, in $HOME, no stdin
let url = job.next_url().await?;                          // first https:// in stdout
job.wait().await?;                                        // Err(last stderr line, else last stdout line)
job.finish().await?;                                      // wait() that keeps the job, to remove it after
job.kill().await?;                                        // SIGTERM to the group, SIGKILL after 2 s
job.remove().await?;                                      // delete its files (they can hold sign-in URLs)
```

**Files on the VM.** `$HOME/.a3dock/jobs/<job-id>.log` (stdout), `.err` (stderr), `.exit` (the
exit code, written by rename as the job ends) and `.boot` (the kernel's boot id as it started).
After a cold boot the job's pid may be any process's: a poll counts it alive, and `kill` (or
`Job::on_its_boot` before any other signal) touches it, only in the boot it started in.

**Polling.**
- `Job` polls with one sync exec: liveness, then the exit code, then output from its byte offsets,
  as base64. It reads at most 192 KiB of stdout and 48 KiB of stderr per poll, and reads again at
  once when a poll comes back full.
- The interval is 0.4 s while the job writes, slowing to 1.5 s while it's quiet. Polls count as
  activity, so they keep an auto-sleep VM awake while you follow.
- Every method is cancellation-safe: it's fine inside `select!` with a cancel `Notify` or under
  `timeout`, as `login.rs` uses it. The next poll is a deadline, not a sleep, so short repeated
  timeouts still make progress.

**Differences from `Attached`.**
- `next_line` yields stdout lines only, with stderr kept for `wait`'s message, as before.
- Carriage returns are folded, so a redrawn terminal line yields what's left after the last `\r`.
- A job killed, or lost to a cold boot (resize or restart), ends without an exit code.
  `exit_code()` and `wait()` then fail with "stopped before it finished".
- `Job::resume(&client, instance, job_id, pid)` follows a job again from the start of its output,
  for example after the app restarts with the id and pid saved.

## Upload

`upload(id, &bytes, path, mode)`:

1. Sends 512 KiB chunks as base64 in exec bodies, in groups of 4 (not a buffered stream: the
   compiler won't call one of borrowing futures `Send`, rust-lang/rust#102211). That's about 700 KB per call against
   the 1 MB body limit: a 990 KiB command ran and 1100 KiB was refused, verified.
2. Writes each chunk to a part file of its own, so a retried chunk is harmless.
3. A final named exec joins the parts, checks the SHA-256, sets `mode` and moves the file into
   place (`mv -f`, atomic).
4. On failure it removes its temp files and leaves the old file alone. A failed chunk waits for
   the rest of its group first, so no write lands after the cleanup.

The base64 shows briefly in `ps` on the VM, which only root can see there. It never appears in this
computer's process list. `provision.rs` uploads its script (which holds the watchdog secret)
this way and then runs it once with `exec_named_ok("bash /path", name)`. Expect about 2.5 s for
1.5 MB. Over 100 MB, use ssh instead (`ssh.command(id)` with stdin piped: 10.5 MB in 2.3 s,
verified).

## Keychain

```rust
let store = KeyStore::new(&app_data_dir);   // tray: handle.path().app_data_dir()
store.save(&pasted)?;  store.key()?;  store.delete()?;
```

- **Where the key lives.** On macOS it's a Keychain item (service `dev.aravjain.a3dock`, account
  `agent37-api-key`) via the `keyring` crate. Windows uses the Credential Manager. Elsewhere it's
  `<app data dir>/agent37-api-key`, mode 0600 (this Linux box has no secret service).
- **`key()`.** Checks `A3DOCK_AGENT37_KEY` first, for tests and dev, then the store. `load()` reads
  the store only.
- **`keychain::app_data_dir()`** equals Tauri's `app_data_dir()` (`dirs::data_dir()/dev.aravjain.a3dock`),
  for code that runs without Tauri.

## SSH

```rust
let ssh = Ssh::new(a37.clone(), &app_data_dir)?;   // tunnels through current_exe()
ssh.ensure_key().await?;                           // at setup; idempotent
ssh.wait_until_reachable(id, Duration::from_secs(300)).await?;
ssh.run_ok(id, "echo ok").await?;                  // or ssh.command(id).arg("--").arg(cmd)
let fwd = ssh.forward_port(id, port, port).await?; // OAuth callback; drop closes it
ssh.open_terminal(id, "A3Dock · my machine")?;
```

- **Keypair.** `<app data dir>/ssh/id_ed25519` is created on first use with the system
  `ssh-keygen`. It's registered as `"<hostname> (A3Dock)"`, and an existing registration with the same
  fingerprint is reused. **A new key reached an already-running VM 31–66 s after registering**
  (the spike saw about 2 min); new VMs have it at boot. So call `ensure_key()` at setup, before
  creating machines.
- **`command(id)`** runs `ssh -F none -o BatchMode=yes -o ConnectTimeout=60` with these options:
  - `ProxyCommand='<exe>' tunnel %h` (`%` escaped, path quoted for macOS bundles with spaces)
  - `IdentityFile`, `IdentitiesOnly yes`, `User root`
  - `StrictHostKeyChecking no`, `UserKnownHostsFile /dev/null`
  - `ServerAliveInterval 30`, `LogLevel ERROR`
  - host `<id>.agent37.app`

  It hands the tunnel the key in `A3DOCK_AGENT37_KEY` (in the environment, never in argv), so the
  tunnel never touches the Keychain, which would prompt unsigned dev builds. `command_line(id)` is
  the same for a person to paste. It carries no key and lets the tunnel read the keychain.
- **`a3dock tunnel <host>`** (`main.rs`, before Tauri starts, no GUI) follows FINDINGS §11:
  - TLS with webpki roots, SNI and ALPN `http/1.1`.
  - A WebSocket upgrade with `X-Agent37-Key`.
  - Each stdin read goes out as a masked binary frame, and incoming data frames go to stdout.
  - Pings are answered and close ends it. stdin EOF sends a close.
  - Backpressure holds both ways.
  - Errors print `a3dock tunnel: <plain words>` to stderr (ssh shows them) and exit 1.
  - Connecting wakes a sleeping VM, unless `auto_wake` is off.
- **`forward` / `forward_port`.**
  - Runs `ssh -N -L 127.0.0.1:L:127.0.0.1:R -o ExitOnForwardFailure=yes` in its own process group.
  - It's ready once the local port accepts and a test connection stays open, meaning ssh opened the
    channel to the remote port. A connection ssh can't open there is closed at once.
  - It gives up after 90 s ("nothing answers on port R on the machine"), or as soon as ssh exits,
    with ssh's stderr.
  - Dropping it sends SIGTERM to the group.
- **`open_terminal`.** On macOS it writes `<app data dir>/terminal/<id>.command`, which sets the
  title and runs `exec ssh …`, and runs `open -a Terminal`, falling back to `open`. On Linux it tries
  x-terminal-emulator, gnome-terminal, konsole, xfce4-terminal and xterm. Otherwise the error says
  "… Run this in a terminal instead: <command_line>".
- **Session hygiene.** An open SSH session keeps an auto-sleep VM awake (keepalives are bytes).
  Close sessions and forwards promptly.

## Testing with the fake (`agent37::fake`)

`FakeAgent37::start().await` serves both planes on a loopback port. It's in `#[cfg(test)]` builds
and behind the `test-util` feature, so it's never in release builds.

```rust
let fake = FakeAgent37::start().await;
let a37 = fake.client();                                   // key FAKE_KEY; others get 401
let vm = fake.add_instance("agent37-ubuntu", Resources{cpu:2,memory:4,disk:10}, json!({"app":"a3dock"}));
fake.set_status(&vm.id, Status::Sleeping);
fake.fail_next(Method::POST, "/sleep", 409, "try_again");  // or fail(method, path_part, status, body, times)
fake.on_exec(|instance, cmd, background| cmd.contains("t3 --version").then(|| ExecReply::Done(…)));
fake.calls();                                              // ["POST /v1/instances/abc/sleep", "POST /exec/v1/…"]
```

- **Status transitions.** They behave as on Agent37:
  - Create answers `running`, and a repeated `Idempotency-Key` returns the same instance.
  - Sleep goes to `sleeping` with `slept_at`. Start or restart goes to `running`, and stop to
    `stopped`.
  - Resize answers 200 and the next `GET` reads `updating` once, then `running`. With
    `set_resize_moves(true)` it answers 202 and stays `updating`. Resizing a sleeper gets a 400, and
    shrinking a disk a 400.
  - Exec wakes a sleeper. A deleted instance is a 404.
- **Exec.** Commands without a scripted answer run in a real local `sh`, with `$HOME` and the
  working directory set to `fake.home()` (a temp dir removed on drop). So `start_job`, `Job`,
  `kill` and `upload` work end to end: upload to paths under `fake.home()`. Background execs get
  their own process group and are reaped. `name` dedups. `on_exec` handlers added later are asked
  first.
- **Templates.**
  - A snapshot reads `saving` once, then `ready`, with a revision holding `snapshot_id` and
    `size_bytes`.
  - Patching the entrypoint adds a revision that reuses the snapshot.
  - A new snapshot resets `entrypoint` and `default_port`.
- **Other endpoints.** Public ports give 409 `public_port_exists`. Crons are refused on
  `agent37-ubuntu`. SSH keys get real fingerprints, 409 `ssh_key_exists` and a limit of 20.
  `set_billing`/`set_usage` control the wallet and spend. Create is refused with 402
  `insufficient_balance` under one day of running rate, and 409 `instance_limit_reached` past
  `memory_limit_gb`.
- **`ExecReply::Run(command)`** runs another command in the local shell, sync or background as the
  call asked: for commands that name VM paths (`/root/.a3dock/tools.sh login gh` → a stand-in script).
- **Not faked.** The fake's `edge` endpoint is a placeholder (`http://<addr>/edge/{id}/{port}`).
  For proxy tests, build a `Client::with_endpoints` whose `edge` pattern points at your own local
  T3 stand-in, for example `http://127.0.0.1:<port>`, with `{id}`/`{port}` in a path if you need
  them.

## Verified live

`cargo run --example a37_smoke` with `A3DOCK_AGENT37_KEY` set. It creates `a3dock-dev-p1-*` with
metadata `app: a3dock-dev` and deletes only what it created, even on failure. Set
`A37_SMOKE_TUNNEL_EXE=target/debug/a3dock` to tunnel through the app binary.

On 2026-12-25 it passed twice, the second time through the app's tunnel command. Times are wall
clock from this Linux box:

| Step | Time |
| - | - |
| create 2/4/10 VM | 0.8–2.6 s |
| exec (bash via `sh`) | 0.4 s |
| job: follow to its URL / kill and see it end / failure says its stderr | 1.4 s / 1.1 s / 0.7 s |
| upload 1.5 MB, SHA-256 and mode checked on the VM | 3.4 s with 90 KiB chunks, 2.5 s with 512 KiB |
| sleep (first after boot) / wake with `start`, a background process survived | 4.1–4.7 s / 1.2–1.4 s |
| resize disk 10 → 12 GB, `df` shows 12G | 2.8–3.7 s |
| snapshot → ready (27.8 MB) → deleted | 3.9–4.1 s |
| register this computer's key → ssh gets into the running VM | 0.5 s → 31–66 s |
| `ssh <id> 'echo ok'` through the Rust tunnel | 1.5–1.6 s |
| 20 MB down / 10.5 MB up the tunnel (SHA-256 matched) | 2.5–2.8 s / 2.2–2.3 s |
| `forward` a VM loopback HTTP server and GET through it | 3.9–4.2 s |
| exec body limit: 990 KiB command ran, 1100 KiB refused `413 invalid_request` | |

Total spend across all runs was under $0.005. Nothing was left behind: instances, templates and SSH
keys were checked afterwards.

### The app, end to end

`cargo run --example live_e2e` with `A3DOCK_AGENT37_KEY` set drives `App` itself (no tray, a
stand-in `t3` for the desktop app's version) on one small VM `a3dock-dev-p3-*` with metadata
`app: a3dock-dev`, and deletes only what it made. It passed twice in full on 2026-12-25 (three
earlier runs found the bugs fixed in the commit that added it):

| Step | Time |
| - | - |
| create: VM, keepalive port, provision.sh (T3 0.1.17 installed), T3 answering | 19.0 / 25.5 s |
| T3 through the proxy on localhost: descriptor, pairing, shell over HTTP / `server.getConfig` on a WebSocket | 1.2 s / 0.8–1.0 s |
| "Sleep now" → drain, capture, ack, drained, `/sleep-check`, sleep API → `sleeping` | 9.8 / 10.5 s (the sleep call itself 0.7–2.0 s) |
| asleep: the shell served from the capture, VM still `sleeping` after | 0.17 s |
| still `sleeping` 40 s later with T3 Code's socket open | |
| a request through the proxy wakes it (start, T3 answering, `/activity`, session) and is answered; T3 kept its pid | 2.4 / 4.0 s (wake alone 2.1–4.2 s over four runs) |
| GitHub sign-in: gh installed, `tools.sh login gh` as a job to its device code, cancelled, no `gh` left | 4.0–5.8 s |
| resize small → large: cold boot, T3 answering again | 7.5 / 11.5 s |
| /root filled to 86% while idle → disk grown 10 → 15 GB (`df` 15G) | 24.9 / 37.9 s from the fill |
| delete: refused while the boot's CPU still counted as busy, then deleted and confirmed gone | 21.7 s |

All five runs together spent $0.0037 by the wallet (compute settles within 2 h). Nothing was left:
`instances_of("a3dock-dev")` held none of the run's instances after each.
