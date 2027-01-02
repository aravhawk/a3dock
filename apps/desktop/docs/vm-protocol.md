# Guest protocol

The contract between the laptop app (Rust) and the scripts in `src-tauri/src/machine/` that run on
a machine's VM: `provision.sh`, `boot.sh`, `watchdog.mjs`, `tools.sh`. Verified live on
`agent37-ubuntu` (`ghcr.io/agent37-platform/ubuntu:2026.11.17a`) on 2026-12-25 with
`tests/vm/` (timings in [Measured](#measured)); anything not verified is marked **UNVERIFIED**.
Agent37 API facts are in the spike's `FINDINGS.md`.

## Portable guests

All ten adapters share the T3, watchdog, login, preview and terminal contracts. The measurements and the detailed host integration below document the original VM test environment. See [providers.md](providers.md) for the current transport and lifecycle matrix.

1. The provider supplies a private exec plane. `portable.sh` installs guest dependencies and a checksum-verified Node 24 runtime if the existing runtime lacks SQLite or WebSocket support. `provision.sh` pins the T3 version to the desktop and generates independent guest credentials. `boot.sh start` is idempotent on memory resume and restarts the supervisor on disk restore.
2. `gateway.mjs` listens on 3777, and on 3779 for public requests only ([outside MCP clients](t3-protocol.md#outside-mcp-clients)). SSH routes bind the host publishing port to loopback. The gateway authenticates `x-a3dock-key` (a request without one is public, and refused until the machine is published), accepts a desktop-selected internal port and strips transport credentials before forwarding HTTP or WebSocket upgrades. A private loopback listener exchanges a one-use URL for a scoped browser cookie.
3. Port 3773 is T3, 3774 the watchdog, 3776 the login relay and 3778 selects a per-session ttyd Unix socket. `terminal.sh` verifies the pinned ttyd binary. Shell, tmux attach, command, log and diagnostic sessions each hold a shared lock. Unused launches expire. The setup gateway allows only terminal and login traffic. `template.sh seal` needs the exclusive lock and removes temporary gateway credentials before capture.
4. The authenticated watchdog accepts `POST /policy` with `sleepAfterSecs` (60–86400), `sleepOnLimit` and `budgetHold`. It reports idle, rate-limit and next-work deadlines plus any guest work profile. The desktop checks observed power after every sleep and wakes for scheduled work. `cloud/agent/` supplies the optional independent alarm and host-specific boot and environment hooks. The Modal adapter saves a filesystem checkpoint before ending a session. The SSH adapter stops its managed container.
5. `POST /developer` delivers an explicitly selected developer profile over the authenticated machine connection on launch or by user request while idle. The guest reads it on stdin and restricts file permissions. Values never return to the webview in state or appear in provider exec commands.
6. The authenticated `POST /handoff/<nonce>/<offset>/<length>` endpoint takes ordered binary chunks up to 1 MiB each and 32 MiB total. Only the next offset of the same transfer can be written. The private temporary Git bundle is verified and removed by the checkout command. An interrupted upload expires after ten minutes.

## On the Agent37 VM

Everything runs as `root`, `HOME=/root` (the billed disk). There is no systemd, no `~/.profile`
until we write one, and exec runs `sh` (dash) with no TTY, stdin, cwd or env, killed at 900 s.

| Path | What |
| - | - |
| `/root/.a3dock/` (700) | A3Dock's directory |
| `boot.sh` | the supervisor: keeps T3 and the watchdog running |
| `watchdog.mjs`, `config.json` (600) | the watchdog and its config, written by `provision.sh` |
| `tools.sh` | base env tools, sign-ins, jobs, T3 staging. Also on base env VMs |
| `boot.log`, `t3.log`, `watchdog.log` | the supervisor's log, and its programs' stdout/stderr (capped at 20 MB, one `.1` kept) |
| `boot.pid`, `t3.pid`, `watchdog.pid`, `boot.lock` | supervisor state |
| `agent37.env` (600) | the `AGENT37_*` variables boot.sh was started with (the watchdog's cron token) |
| `keep-awake-until`, `cron.json` | watchdog state |
| `jobs/` | `tools.sh job` output |
| `staged/t3`, `staged/version` | a T3 version downloaded ahead (`tools.sh stage-t3`), and which; staging another version replaces it |
| `/root/.local/bin/t3` | T3's launcher (T3's installer) |
| `/usr/local/bin/agent37-entrypoint.sh` | the image's entrypoint, patched to start `boot.sh` at every boot |
| `/etc/machine-info` | `PRETTY_HOSTNAME=<name>`: T3's environment label |
| `/root/.profile` | `export PATH="$HOME/.local/bin:$PATH" # a3dock` (login shells: SSH) |

| Port (0.0.0.0) | Server | Reached as | Auth |
| - | - | - | - |
| 3773 | T3 (`t3 serve --no-browser --host 0.0.0.0 --port 3773`) | `https://{id}-3773.agent37.app` | `X-Agent37-Key` (edge) + T3's `Authorization: Bearer <session token>` |
| 3774 | watchdog API | `https://{id}-3774.agent37.app` | `X-Agent37-Key` (edge) + `Authorization: Bearer <watchdog secret>` |
| 3775 | watchdog keepalive: `GET /keepalive` → 204, anything else → 404, empty bodies | the public port URL (no credentials) | none: it serves nothing else |
| 3776 | callback relay, only while a browser sign-in runs (`tools.sh login claude\|codex`) | `https://{id}-3776.agent37.app` | `X-Agent37-Key` (edge) |

Everything must bind 0.0.0.0: the edge connects to the VM's eth0 address, never loopback.
The edge strips `X-Agent37-*` and passes `Authorization`, so the laptop sends both headers.

## Creating a machine

1. `POST /v1/instances` with `auto_sleep: true`, `idle_timeout_seconds: 300` (the minimum),
   `auto_wake: true`, `template` = the user's base env template (or `agent37-ubuntu`), sizes
   small `{cpu:2,memory:4}` / large `{cpu:4,memory:8}`, `disk` ≥ the template's.
2. `POST /v1/instances/{id}/public-ports {"port":3775,"label":"A3Dock keepalive"}` → `{"url":
   "https://<slug>.agent37.app", ...}`. That `url` (no path) is the **keepalive URL**. Keep it in the
   machine's record: re-provisioning needs it. To rotate it, delete and re-create the port, then
   provision again. A `409 public_port_exists` means it exists: read it from the instance's
   `public_ports`.
3. Provision (below), with `mint = 1`.

## provision.sh

Idempotent; the same call creates and upgrades a machine. Never restarts T3 in live mode.

```
A3DOCK_SECRET=<watchdog secret> A3DOCK_KEEPALIVE_URL=<keepalive url> \
  bash provision.sh <t3-version|-> <sleep-after-secs> <mint:0|1> <name> <instance-id> <idle-timeout-secs>
```

| Arg | Meaning |
| - | - |
| `t3-version` | e.g. `0.1.17`: installed if `t3 --version` isn't `t3 v<version>`, then T3 restarted. `-` = live: T3 is neither installed nor restarted (it must already be installed) |
| `sleep-after-secs` | `SLEEP_AFTER_SECS` (180): idle time before the watchdog drains |
| `mint` | `1`: also issue a long-lived T3 session token for the laptop (`upstreamToken`) |
| `name` | the machine's name, for `/etc/machine-info`. Must be one shell word as provision.rs's `shell_word` allows (`[A-Za-z0-9._-]`) or be single-quoted by the caller |
| `instance-id` | the Agent37 instance id (`config.json` `instanceId`) |
| `idle-timeout-secs` | the instance's `idle_timeout_seconds` (300), for the status |

Env (never argv, so neither appears in `ps`): `A3DOCK_SECRET` (watchdog API secret) and
`A3DOCK_KEEPALIVE_URL`, both required. `boot.sh`, `watchdog.mjs` and `tools.sh` must sit next to
`provision.sh`.

How to run it (as provision.rs does): build one bash
script that writes the four files into a temp dir and runs provision.sh, upload it as a file
(`echo <base64> | base64 -d > /tmp/a3dock-provision-<random>.sh` through exec; the whole body is
~100 KB, under exec's 1 MB), then exec `bash /tmp/a3dock-provision-<random>.sh` synchronously
(allow 600 s; a fresh install takes ~25 s). The script deletes itself and the temp dir:

```bash
set -e; d=$(mktemp -d); trap 'rm -rf "$d" "$0"' EXIT
echo <b64 provision.sh> | base64 -d > "$d/provision.sh"
echo <b64 boot.sh>      | base64 -d > "$d/boot.sh"
echo <b64 watchdog.mjs> | base64 -d > "$d/watchdog.mjs"
echo <b64 tools.sh>     | base64 -d > "$d/tools.sh"
A3DOCK_SECRET='<secret>' A3DOCK_KEEPALIVE_URL='<url>' bash "$d/provision.sh" 0.1.17 180 1 'name' 'abc123' 300
```

(`tests/vm/lib.sh` `provision()` is exactly this.) Exec responses are
`{"exit_code","stdout","stderr","truncated"}`. Exit 0: the last stdout line starting with `{` is
`{"environmentId":"…","upstreamToken":"…"}` (`upstreamToken` only with `mint = 1`). Non-zero:
stderr says why (T3 install failed with the installer's last lines, `T3 did not answer on port
3773` with `t3.log`'s last lines, `cannot patch /usr/local/bin/agent37-entrypoint.sh: …`).

What it does, in order: `~/.profile` line; T3 install if the version differs (not live); drops
`staged/` (not live); `linkedEnvironmentsEnabled: true` in T3's `settings.json`;
`/etc/machine-info`; installs the scripts by rename; patches the entrypoint; restarts the
supervisor if `boot.sh` changed (the new one adopts T3 and the watchdog as they run); starts the
supervisor; restarts T3 if its version, settings or name changed (not live), else waits for T3
to answer (it may be starting); writes `config.json` (keeping the watchdog's T3 token across
upgrades), restarting the watchdog if it or its config changed; mints the upstream token.

The script revision (`provision::revision()`) should hash all four scripts.

**Entrypoint patch.** One line before the entrypoint's only top-level `exec` line (`exec dockerd`):
`[ ! -x /root/.a3dock/boot.sh ] || /root/.a3dock/boot.sh start || true # a3dock-boot`. Re-applied
in place on every provision, so a changed line replaces the old one. If the entrypoint has no or
several top-level `exec` lines (a new image shape), provision.sh fails loudly instead of
guessing. It lives on the VM's overlay root: it survives reboots, resizes, snapshots and forks,
and is lost only by Agent37's `update` (re-provision after one). A template's `entrypoint`
(`PATCH /v1/templates`) also works but is reset by every new snapshot, so it isn't used.

**Staging** a T3 version ahead (was `provision::stage`): exec
`/root/.a3dock/tools.sh stage-t3 <version>` (sync, allow 600 s; ~7 s). Downloads it beside the
running one with its launcher in `~/.a3dock/staged`; the next non-live provision with that version
switches to it (a restart, ~7 s) and drops `staged/`.

## boot.sh, the supervisor

Started at every boot by the entrypoint, and by provision.sh. Two respawn loops, each with its
program in its own session: T3, and the watchdog (once `config.json` exists). A program that
dies is restarted after 2 s, doubling to 60 s while it keeps dying within a minute. Single
instance (`flock` on `boot.lock`). PATH has `/root/.local/bin`; the `AGENT37_*` variables reach
the watchdog (and are saved to `agent37.env` for a supervisor started without them).

| Command (exec, sync) | Does | Output |
| - | - | - |
| `/root/.a3dock/boot.sh status` | | `{"supervisor":pid\|null,"t3":pid\|null,"t3Answers":bool,"watchdog":pid\|null}`; `t3Answers` = `GET 127.0.0.1:3773/.well-known/t3/environment` answered |
| `/root/.a3dock/boot.sh restart-t3` | kills T3's session (TERM, KILL after 10 s), the loop starts it at once; waits ≤ 120 s for it to answer | exit 1 with `t3.log`'s tail if it doesn't |
| `/root/.a3dock/boot.sh restart-watchdog` | same for the watchdog, no wait | |
| `/root/.a3dock/boot.sh start` | starts the supervisor if it isn't running | |
| `/root/.a3dock/boot.sh wait-t3 [secs]` | waits for T3 to answer | |
| `/root/.a3dock/boot.sh stop-supervisor` | ends the supervisor only; programs run on | |

## The watchdog

Decides when the machine may sleep, as before: idle = no agent run in flight (subagents and
background work from T3's database included; a run waiting only on a person is not), no
sustained CPU use (≤ 30 min after the last use), no keep-awake, no work due within 5 min, no
person event in T3's log, for `sleepAfterSecs`; T3 not answering counts as busy for ≤ 30 min.
What changed is how the machine sleeps.

**Keepalive.** Agent37 sleeps the VM after `idle_timeout_seconds` (300) without traffic through
its edge; work on the VM is not traffic. While the machine must stay up (phase `active` or
`draining`) the watchdog requests `<keepalive url>/keepalive` every 60 s (and at once when it
returns to active). To sleep, it stops. Verified: a drained VM with no traffic slept 318 s after
the pings stopped; a kept-awake VM with nothing but the pings stayed up past 7 min.

**Phases.** `active` → (idle for `sleepAfterSecs`, or `POST /drain`) → `draining` (manifest
published, pings go on) → (the laptop's `/sleep-ack` at the manifest's sequence, or 45 s) →
`drained` (pings stopped; the manifest still published). From `draining` or `drained`, anything
that holds the machine up (an agent working, a person's event, a keep-awake, CPU, work due soon,
`/activity`, any new orchestration event since the manifest) returns it to `active` and pings
at once. A `drained` VM sleeps on its own 300–420 s later (367 s and 411 s seen) unless the laptop sleeps it first.

**Wake.** Memory survives a sleep: T3 and the watchdog keep their pids, and the VM clock is right
after a wake (verified). A tick more than 30 s after the last one means the VM slept: a
keep-awake ends, an `active` watchdog restarts its countdown, a `drained` one stays drained: whoever
woke it says why (the laptop with `/activity {resumed:true}`, a wake cron by the work now due,
which holds the machine up). A stray request lets it sleep again after the idle timeout. A sleep shorter than 30 s goes
unnoticed, which costs nothing: nothing it would do differs. Cold
boots (restart, resize, `memory_not_restored`) start a fresh watchdog, `active`, keep-awake
cleared (boot id).

**Wake cron.** While not `active` with work due (`nextDueAt`), the watchdog keeps one Agent37 cron
for the UTC minute `nextDueAt − 2 min` (floored): `POST https://www.agent37.com/api/starter/crons`
with `Authorization: Bearer $AGENT37_MANAGED_TOKEN`, body
`{"schedule":"M H D Mon *","prompt":"A3Dock wake","name":"a3dock-wake"}`. It is made before the phase
becomes `drained`, replaced when the due time changes, and deleted (`DELETE …/crons/{id}`) when the
machine goes active, when its minute has passed, and at watchdog start (every `a3dock-wake` cron on
the instance). A cron firing on the sleeping VM wakes it with memory intact (Agent37 records the
run as `skipped`/`wake_failed`; harmless). Instances made from `agent37-ubuntu` itself refuse
crons (`400`): `wakeCron.state` is then `unsupported` (asked again every 6 h).

### Config (`/root/.a3dock/config.json`, written by provision.sh)

`{"secret","t3Token","sleepAfterSecs","instanceId","keepaliveUrl","idleTimeoutSecs"}`. `t3Token`
is the watchdog's own read-only T3 session (`orchestration:read`), kept across upgrades.

### HTTP API (port 3774)

Every request: `X-Agent37-Key: <workspace key>` (edge) and `Authorization: Bearer <secret>`
(else `401 {"error":"unauthorized"}`). Bodies are JSON. Every 200 (and 409) carries the status.

| Request | Does | Answers |
| - | - | - |
| `GET /status` | | 200 status, as of the last tick (≤ 5 s old) |
| `GET /status?fresh` | checks T3's agents now (≤ 10 s) | 200 status: the delete / upgrade / T3 Connect guard |
| `POST /activity {"resumed"?:bool}` | someone uses the machine: `active`, countdown restarted, pings at once. `resumed: true` = the laptop just woke it (ends a keep-awake, sets `resumedAt`) | 200 status. Never refused now (no `stopping` phase) |
| `POST /drain {}` | "Sleep now": checks agents now; ends a keep-awake; `active` → `draining`; CPU load no longer holds it | 200 status; 409 `{"error":"an agent is working"\|"could not check agents",...status}` |
| `POST /keep-awake {"minutes": null\|0..1440}` | `null` until stopped, `0` ends it; any other counts as use | 200 status; 400 on a bad value |
| `POST /sleep-ack {"sequence": n}` | the laptop captured the drain at `n`: `draining` → `drained` on the next tick (≤ 5 s) after its checks | 200 status (acked only when `n` is the manifest's sequence) |
| `POST /sleep-check {}` | new: the laptop is about to call Agent37's sleep. Checks now, as a tick would; also makes sure the wake cron is in place | 200 status = go; 409 `{"error":"not drained",...status}` = don't (it may have just gone active) |

### Status

```json
{"phase":"drained","busy":false,"cpuBusy":false,"agentsUnknown":false,"workingThreads":0,
 "workingSubagents":0,"waitingThreads":0,"keepAwakeForever":false,"keepAwakeSecs":0,"idleSecs":64,
 "sleepAfterSecs":180,"idleTimeoutSecs":300,"nextDueAt":1798178733000,"workDue":false,
 "manifest":{"sequence":42,"threads":{"<threadId>":41}},"drainedAt":1798177746310,"resumedAt":null,
 "keepalive":{"lastPingAt":1798177696068,"lastOkAt":1798177696208,"failures":0,"lastError":null},
 "wakeCron":{"state":"scheduled","at":1798178580000,"error":null},
 "disk":{"usedBytes":2371457024,"availBytes":7613071360,"sizeBytes":10464022528},"sshSessions":0}
```

| Field | Meaning (as before the port to Agent37 unless marked) |
| - | - |
| `phase` | `active` \| `draining` \| **`drained`** (new). `saving` and `stopping` are gone |
| `busy` | agents working (or unknown) or CPU busy |
| `cpuBusy`, `agentsUnknown`, `workingThreads`, `workingSubagents`, `waitingThreads` | unchanged |
| `keepAwakeForever`, `keepAwakeSecs`, `idleSecs`, `sleepAfterSecs` | unchanged |
| `nextDueAt`, `workDue` | unchanged (ms since epoch; due within 5 min) |
| `manifest` | `{sequence, threads}` while `draining` or `drained`, else null; may be null if T3's database was unreadable |
| `drainedAt` | **new**: ms when it became `drained`, else null |
| `resumedAt` | **new**: ms of the last wake it saw (a tick gap, or `/activity {resumed}`) |
| `idleTimeoutSecs` | **new**: the instance's `idle_timeout_seconds` |
| `keepalive` | **new**: `lastPingAt`, `lastOkAt` (ms), `failures` in a row, `lastError`. `failures` > 2 while active: the VM may be slept under a running agent (keepalive URL wrong or port deleted: re-create it and re-provision) |
| `wakeCron` | **new**: `state` `none` \| `scheduled` \| `unsupported` \| `failed`, `at` (ms the cron fires) or null, `error` |
| `disk` | **new**: `/root` (the billed disk) from `statfs`: `usedBytes`, `availBytes` (to a non-root user, as `df` counts), `sizeBytes`; null if unreadable. The app grows the disk once `used / (used + avail)` is over 80%, only on an unattended machine (see architecture.md, Disk) |
| `sshSessions` | **new**: SSH sessions open on the VM (processes named `sshd: user@tty` or `sshd-session: ...`), null if `/proc` is unreadable. The app grows the disk only at 0 |
| `sleepBroken`, `saving` | **removed** (serde defaults keep old Rust parsing working) |

### What the laptop does

- **Poll** `GET /status` as today (every few seconds while it runs), and ack drains as today:
  capture at `manifest.sequence`, then `POST /sleep-ack`.
- **When `phase == "drained"`**: `POST /sleep-check`; on 200, `POST /v1/instances/{id}/sleep`
  at once (verified: sleeping in ~2 s). On 409, carry on polling. Then **stop polling the
  watchdog and close every upstream socket to T3** (and SSH sessions): any byte through the
  edge (a poll, the proxy's 10 s WS pings) keeps the VM awake, and with the laptop closed
  nothing else would ever sleep it. Follow the VM with the control plane
  (`GET /v1/instances`, not edge traffic) instead. A drained VM the laptop doesn't sleep sleeps
  by itself 300–420 s later. One still `running` ~450 s after `drainedAt` is held up by
  something: outside traffic, or the watchdog went `active` again (an automation, a phone through
  T3 Connect): look at the watchdog once, and resume polling if it is active.
- **Never send anything through the edge to a sleeping VM** (watchdog, T3, exec, SSH) unless you
  mean to wake it: with `auto_wake` every request wakes it. Check the control plane first.
- **Waking for use**: `POST /v1/instances/{id}/start` (retry `409`/`503`: right after a sleep
  Agent37 may still be writing the checkpoint; the first `start` 0.3 s after `sleeping` got 409
  `try_again`, the next one worked), then `POST /activity {"resumed":true}` before T3 Code
  reconnects. Without that `/activity` a woken drained machine goes back to sleep.
- **Work due**: unchanged rule (wake 2 min before `nextDueAt` for work due after it slept), but
  only needed when the last status said `wakeCron.state != "scheduled"`; doing it anyway is
  harmless. After a cron wake the watchdog is `active` (`workDue: true`).
- **Delete, upgrades, T3 Connect**: guard with `GET /status?fresh` as today.
- **Resize** (a cold boot): wake, resize, T3 answers through the edge ~10 s after the call.
- `memory_not_restored` / cold boots need nothing from the laptop: the entrypoint starts
  everything; the watchdog starts `active` and counts down from scratch.

### Removed, and what replaced it

| Before the port to Agent37 | A3Dock on Agent37 |
| - | - |
| the watchdog stopping the VM at the end of a drain | stop the keepalive pings (`drained`); the laptop's sleep API call, or auto-sleep |
| a snapshot at every sleep, the `saving` phase | nothing: Agent37 keeps the disk (and memory) while asleep |
| overdue stop (`/overdue-stop`, `sleepBroken`) for a stop that failed | `/sleep-check` + the laptop's sleep call. A watchdog can't fail to stop pinging; what can keep a drained VM up is outside traffic, which only the laptop can see and stop (`drainedAt` tells how long) |
| `stopping` phase refusing `/activity` and `/keep-awake` | none: a drained VM is still fully usable until it sleeps |
| trial lifetime renewals, 14-day keep-alive wakes, Claude launcher and its routing | gone |

## tools.sh: base env tools and sign-ins

Installed to `/root/.a3dock/tools.sh` (mode 700) on base env VMs by the app (upload it as for
provision), and on machines by provision.sh. All commands are exec calls; long ones run as jobs.

| Command (exec, sync) | Output |
| - | - |
| `/root/.a3dock/tools.sh install gh claude codex ssh-keygen` (any subset) | `{"gh":"2.108.0","claude":"2.1.358","codex":"0.180.0","ssh-keygen":"1:10.2p1-2ubuntu3.8"}`; idempotent (0.7 s when all are there) |
| `/root/.a3dock/tools.sh status` | one JSON line, below (~0.6 s; one GitHub API call when signed in with a key) |
| `/root/.a3dock/tools.sh ssh-key ['A3Dock base env']` | `{"publicKey":"ssh-ed25519 AAAA…","added":bool}` |

Sources: gh from its GitHub release tarball into `/usr/local/bin` (1.8 s); Claude Code's native
installer (`curl -fsSL https://claude.ai/install.sh | bash` → `~/.local/bin/claude`, 4.6 s);
Codex's standalone installer (`curl -fsSL https://chatgpt.com/codex/install.sh | sh` →
`~/.local/bin/codex`, 4.3 s; it also adds a PATH block to `~/.profile`); `openssh-client` from
Ubuntu's apt (7.2 s; apt lists dropped after). The snapshot of a base env with all four is ~0.9 GB.

`status`:

```json
{"gh":{"installed":true,"signedIn":false,"account":null,"scopes":[]},
 "ssh":{"installed":true,"key":false,"publicKey":null,"onGitHub":null},
 "claude":{"installed":true,"signedIn":false,"account":null,"method":null},
 "codex":{"installed":true,"signedIn":false,"method":null}}
```

- gh: `gh auth status --hostname github.com --json hosts`, the active account: `signedIn`
  (`state == "success"`), `account` (`login`), `scopes`. `ssh-key` needs `admin:public_key`.
- ssh: `key` = `~/.ssh/id_ed25519.pub` exists; `onGitHub` = that key is in `gh api user/keys`
  (null when unknown).
- claude: `claude auth status --json` → `loggedIn`, `authMethod`; `account` from `email` if
  present (**UNVERIFIED**: the signed-in shape wasn't seen).
- codex: `codex login status` exits 0 only when signed in ("Logged in using ChatGPT" / "… an
  API key" → `method`).
- On machines T3 decides by itself whether an agent is signed in (the provider status
  signin.rs reads); these are the same CLI checks.

`ssh-key`: makes `~/.ssh/id_ed25519` if missing (comment = title), adds it with
`gh ssh-key add --title <title>` unless GitHub has it, and writes GitHub's host keys to
`known_hosts` from `gh api meta` (HTTPS, not trust-on-first-use). Fails if gh isn't signed in or
lacks the scope.

### Jobs

No streaming exec exists, so anything long runs as a job:

- Start: exec `{"command":"/root/.a3dock/tools.sh job <name> <tools.sh command…>","background":true}`
  → `{"pid"}`. `<name>`: `[A-Za-z0-9._-]+`; a new job of the same name stops the old one. Output
  (stdout+stderr) goes to `/root/.a3dock/jobs/<name>.log`, the exit code to `<name>.exit`.
- Read: exec `/root/.a3dock/tools.sh job-read <name> <offset>` (start at 0, then `next`) →
  `{"next":int,"text":"…","exit":null|int}`. While running, `text` holds whole lines only; once
  `exit` is set, everything. Poll every ~1 s.
- Stop: exec `/root/.a3dock/tools.sh job-stop <name>`: TERM, then KILL after 2 s, to the job and
  every process under it (a CLI under `script` survives a TERM otherwise). Its `exit` is then
  `143`.

### Sign-ins: `tools.sh job <name> login <what>`

The job's output is only these lines (the vendor's own output is in
`/root/.a3dock/jobs/<what>.raw`, removed with the browser hook and fifos as the login ends, is
stopped, or is cancelled from the app):

| Line | Meaning |
| - | - |
| `A3DOCK_URL <url>` | open it in the browser here |
| `A3DOCK_CODE <code>` | show it beside the page (device sign-ins) |
| `A3DOCK_CALLBACK <port>` | the CLI's own server waits on VM `127.0.0.1:<port>` for the browser's redirect to `http://localhost:<port>/…` |
| `A3DOCK_RELAY 3776` | …and is reachable from the edge at `https://{id}-3776.agent37.app` while the job runs |
| `A3DOCK_DONE` | signed in; then exit 0 |

On failure the job exits non-zero; its log's last lines (the vendor's last 5 lines) say why.

| `<what>` | Runs | Shows | Verified up to |
| - | - | - | - |
| `gh` | `gh auth login --hostname github.com --git-protocol ssh --web --scopes admin:public_key` (no TTY: with one it waits for Enter), then `gh auth setup-git` | `A3DOCK_URL https://github.com/login/device`, `A3DOCK_CODE XXXX-XXXX` (vendor lines: `! First copy your one-time code: XXXX-XXXX`, `Open this URL to continue in your web browser: https://github.com/login/device`) | URL + code in 1.0 s |
| `claude` | `claude auth login` under `script` with `BROWSER` set to a hook | `A3DOCK_URL https://claude.com/cai/oauth/authorize?…redirect_uri=http%3A%2F%2Flocalhost%3A<random>%2Fcallback…`, `A3DOCK_CALLBACK <random>`, `A3DOCK_RELAY 3776` | URL in 1.0 s; a request through the relay reached Claude's callback server (`400 Invalid state parameter` for a fake code, which also ends Claude's login) |
| `codex` | `codex login` the same way | `A3DOCK_URL https://auth.openai.com/oauth/authorize?…redirect_uri=http%3A%2F%2F127.0.0.1%3A1455%2Fauth%2Fcallback…`, `A3DOCK_CALLBACK 1455`, `A3DOCK_RELAY 3776` | URL in 1.0 s; relay reached Codex's server (`400 State mismatch`) |
| `codex-device` | `codex login --device-auth` (no callback) | `A3DOCK_URL https://auth.openai.com/codex/device`, `A3DOCK_CODE XXXX-XXXXX` | URL + code in 0.9 s. **UNVERIFIED** whether every ChatGPT account may use device codes (OpenAI may require enabling it) |
| `connect` | `t3 connect link --headless` (see T3 Connect) | `A3DOCK_URL https://accounts.t3.codes/device?user_code=XXXX-XXXX`, `A3DOCK_CODE XXXX-XXXX` | URL + code |

Completing any of them in a browser is **UNVERIFIED** (no accounts in the test).

**Callbacks** (claude, codex). The browser is redirected to `http://localhost:<port>/…` on the
laptop, which must reach the CLI on the VM. Two ways:
1. The relay (no SSH): on `A3DOCK_RELAY`, the app listens on laptop `127.0.0.1:<A3DOCK_CALLBACK port>`
   and forwards each HTTP request (method, path+query, headers less `Host`) to
   `https://{id}-3776.agent37.app<path>` with `X-Agent37-Key`, relaying the response back. The
   relay lives only as long as the job. Verified through the edge with curl; the laptop side is
   to be written.
2. SSH `-L <port>:127.0.0.1:<port>` over Agent37's SSH tunnel (verified in the spike).

The app uses the relay (`machine/relay.rs`): it needs no SSH key on the VM, which a new key reaches
only a minute or two after it is registered. Tested against a stand-in callback server
(`machine/tests.rs`); a real vendor's callback through it is **UNVERIFIED** (no accounts). Live,
`examples/live_e2e.rs` follows `tools.sh login gh` to its device code and cancels it.

The app starts sign-ins with its own job (`agent37::Job` running `exec /root/.a3dock/tools.sh login
<what>`, the same lines on its stdout) rather than `tools.sh job`, and stops one by its process
tree (`ps --ppid`, TERM then KILL), as `job-stop` does.

Either way the laptop port must be free (Codex's is always 1455). One browser sign-in at a
time: the relay port is shared. The sign-in for a base env
(gh, then `tools.sh ssh-key`, then claude, codex) is the same commands; a machine made from the
base env template inherits all of it.

## T3 Connect without systemd

`t3 up --connect --headless --yes` installs T3's relay client, signs in, and then installs a
systemd user service, which fails here (`spawn loginctl ENOENT`). T3's own pieces work without it:
`t3 connect link` signs in (device code, unless already signed in) and records that the environment
wants T3 Connect "on next start"; the T3 server, as it starts, reconciles that link and runs the
tunnel itself (it spawns `~/.t3/tools/cloudflared/<v>/…/cloudflared tunnel … run` as its own child,
so the supervisor's T3 session covers it). So boot.sh needs nothing for it: no flag file.

Flow for connect.rs:
1. Guard: `GET /status?fresh` not busy and `waitingThreads == 0` (the restart ends turns).
2. Job `tools.sh job connect login connect` → `A3DOCK_URL` / `A3DOCK_CODE` → open the page; wait for
   `exit` (≤ 11 min; the code expires in 10). The first time, `t3 connect link` asks
   `The T3 relay client is required for T3 Connect. Download and install version 2026.10.4? (y/N)`
   on its terminal; tools.sh runs it under `script` and answers yes (verified: it downloads
   cloudflared, then shows the sign-in).
3. Guard again, then exec `/root/.a3dock/boot.sh restart-t3` (sync, ≤ 2 min).
4. Poll `GET /api/connect/link-state` (T3 API, as connect.rs does) until `linked` and
   `managedTunnelActive`, then set `holdWebhooksWhileOffline` as today.
5. Off: exec `/root/.local/bin/t3 connect unlink` then `boot.sh restart-t3`.

`t3 connect status --json` on the VM shows `desired`, `linked`, `relayClient`, `reachability`.
**UNVERIFIED** (needs a T3 account): that `t3 connect link` completes after approval without
another prompt, that `t3 serve` (not only the service launcher) starts the tunnel on restart,
and `unlink`'s effect without a restart. Verified: relay client install, the sign-in URL and code,
cancelling (job-stop), and that the server code reconciles a desired link at start (read in T3
0.1.17's bundle: `managedTunnelStartupAction` → `reconcile_link`).

## Measured

All on 2/4 VMs in `us`, T3 0.1.17, 2026-12-25 (see the test scripts for exactly what each does):

| What | Time |
| - | - |
| Create VM (agent37-ubuntu / from base env template) | 0.9–2.2 s / 0.9 s |
| Public port create | 0.4–0.5 s |
| provision.sh, fresh agent37-ubuntu VM (T3 download + install + first start) | 21.5–25.1 s |
| provision.sh, VM from a base env template (T3 not in the template) | 11.0 s |
| Re-provision, same version (no restart) | 2.6 s |
| Live provision with new scripts (supervisor + watchdog restart, T3 untouched) | 3.4 s |
| `stage-t3`, then provision onto it (T3 restart) | 6.9 s + 6.9 s |
| Drained → `sleeping` by auto-sleep, no traffic | 318 s |
| Nobody around: last use → draining (idle 180 s) → drained (no ack, 45 s grace) → `sleeping` | 177 s + 45 s + ~298 s = 512 s after the last request |
| Drained → `/sleep-check` + sleep API → `sleeping` (first sleep after a boot) | 6.0 s |
| Wake (`start`) → T3 same pid, VM clock right | 1.0 s (once right after `sleeping`: one `409` first) |
| Keep-awake, nothing but the pings | still up after 424 s (> 300 + 60) |
| Wake cron: VM `running` again (5 s polls) | 33 s into the cron's minute; watchdog active ("work due"), cron deleted |
| `kill -9` of T3 and the watchdog → T3 answering again | 5.1 s (2 s backoff + start) |
| Restart / resize 2→4 vCPU / 4→2: T3 answering through the edge, from the API call | 8.9 s / 9.5 s / 9.9 s (the call itself ~3 s); watchdog +0.4–0.6 s |
| Base env installs: gh / claude / codex / ssh-keygen | 1.8 / 4.6 / 4.3 / 7.2 s |
| Sign-in job start → page shown (all five) | ~1 s |
| Base env snapshot ready | 10.5 s (917 MB) |
