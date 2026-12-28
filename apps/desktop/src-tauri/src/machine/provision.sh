#!/usr/bin/env bash
# Runs on an Agent37 VM, as root (HOME=/root). Idempotent; also used to upgrade a machine. A
# version of `-` upgrades a running machine live: T3 is left as it runs, neither installed nor
# restarted.
#   A3DOCK_SECRET=<watchdog-secret> A3DOCK_KEEPALIVE_URL=<public-port-url> \
#     provision.sh <t3-version|-> <sleep-after-secs> <mint-upstream-token:0|1> <name> <instance-id> <idle-timeout-secs>
# Expects boot.sh, watchdog.mjs and tools.sh next to it. Prints one JSON line:
# {"environmentId", "upstreamToken"?}. docs/vm-protocol.md is the contract.
set -euo pipefail

[ $# = 6 ] || { echo "usage: provision.sh <t3-version|-> <sleep-after-secs> <mint:0|1> <name> <instance-id> <idle-timeout-secs>" >&2; exit 2; }
version="$1" sleep_after="$2" mint_upstream="$3" name="$4" instance="$5" idle_timeout="$6"
secret="${A3DOCK_SECRET:?A3DOCK_SECRET is required}"
keepalive="${A3DOCK_KEEPALIVE_URL:-}"
provider="${A3DOCK_PROVIDER:-agent37}"
[ "$provider" != agent37 ] || [ -n "$keepalive" ] || { echo "Missing Agent37 keepalive" >&2; exit 1; }
[[ "$sleep_after" =~ ^[0-9]+$ && "$idle_timeout" =~ ^[0-9]+$ ]] || { echo "sleep and idle timeout must be seconds" >&2; exit 2; }

export HOME=/root
export PATH="/root/.local/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin"
here="$(cd "$(dirname "$0")" && pwd)"
t3="$HOME/.local/bin/t3"
dir="$HOME/.a3dock"
entrypoint=/usr/local/bin/agent37-entrypoint.sh
mkdir -p "$dir" "$HOME/.t3/userdata"
chmod 700 "$dir"
if [ "$provider" != agent37 ]; then
  bash "$here/portable.sh" >&2
  export PATH="$dir/node/bin:$PATH"
  printf '%s\n' "$provider" >"$dir/provider"
fi

# install_if_changed SRC DST MODE: installs by rename (a running bash keeps reading the old
# file); true if it changed.
install_if_changed() {
  if cmp -s "$1" "$2"; then return 1; fi
  install -m "$3" "$1" "$2.next"
  mv -f "$2.next" "$2"
}

# The image's entrypoint (`tini -- agent37-entrypoint.sh`, which ends in `exec dockerd`) is the
# only thing that runs at every boot: no systemd, and ~/.agent37/hooks don't run on this image.
# One line before its final exec starts the supervisor. Kept on the VM's overlay root, which
# survives reboots, snapshots and forks. Refuses an entrypoint it does not understand.
patch_entrypoint() {
  local marker='# a3dock-boot' line tmp
  line="[ ! -x /root/.a3dock/boot.sh ] || /root/.a3dock/boot.sh start || true $marker"
  [ -f "$entrypoint" ] || { echo "no $entrypoint: not an agent37-ubuntu VM?" >&2; return 1; }
  if [ "$(grep -cxF -- "$line" "$entrypoint")" = 1 ] && [ "$(grep -cF -- "$marker" "$entrypoint")" = 1 ] &&
    awk -v m="$marker" 'index($0, m) { p = 1; next } p && /^exec[[:space:]]/ { ok = 1 } p && NF && !/^#/ { exit } END { exit !ok }' "$entrypoint"; then
    return 0
  fi
  if [ "$(grep -cE '^exec[[:space:]]' "$entrypoint")" != 1 ]; then
    echo "cannot patch $entrypoint: expected exactly one top-level 'exec' line, found $(grep -cE '^exec[[:space:]]' "$entrypoint")" >&2
    return 1
  fi
  tmp="$(mktemp)"
  grep -vF -- "$marker" "$entrypoint" | awk -v l="$line" '/^exec[[:space:]]/ { print l } { print }' >"$tmp"
  # Written in place: keeps its mode and owner.
  cat "$tmp" >"$entrypoint"
  rm -f "$tmp"
  grep -qxF -- "$line" "$entrypoint" || { echo "patching $entrypoint failed" >&2; return 1; }
}

# T3 server pinned to the desktop app's version. It is restarted only when something it runs on
# changed: a restart drops every T3 Code connection, and most upgrades only touch the watchdog.
# Live, what it reads below takes effect at its next start.
live=0
[ "$version" != - ] || live=1
restart_t3=0
if [ "$live" = 0 ] && [ "$("$t3" --version 2>/dev/null || true)" != "t3 v$version" ]; then
  if ! curl -fsSL https://t3.codes/install.sh | T3CODE_VERSION="$version" sh >"$dir/install.log" 2>&1; then
    echo "T3 install failed" >&2
    tail -n 40 "$dir/install.log" >&2
    exit 1
  fi
  restart_t3=1
fi
[ -x "$t3" ] || { echo "T3 is not installed: provision with a version first" >&2; exit 1; }
# What was downloaded ahead (tools.sh stage-t3) is installed now, or passed over: its launcher
# would keep T3 from pruning it.
[ "$live" = 1 ] || rm -rf "$dir/staged"

settings="$HOME/.t3/userdata/settings.json"
before="$(cat "$settings" 2>/dev/null || true)"
node -e '
  const fs = require("fs"), f = process.argv[1];
  const s = fs.existsSync(f) ? JSON.parse(fs.readFileSync(f, "utf8")) : {};
  s.linkedEnvironmentsEnabled = true;
  fs.writeFileSync(f, JSON.stringify(s, null, 2));
' "$settings"
[ "$before" = "$(cat "$settings")" ] || restart_t3=1

# The machine's name, as other devices show it (T3 Connect, linked environments). T3 reads it
# from here as it starts; without it, they show the instance id.
machine_info="PRETTY_HOSTNAME=$name"
if [ "$provider" != ssh ] && [ "$(cat /etc/machine-info 2>/dev/null || true)" != "$machine_info" ]; then
  printf '%s\n' "$machine_info" >/etc/machine-info
  restart_t3=1
fi

# The scripts. The watchdog restarts when it or its config changed; the supervisor when it did
# (a new one adopts T3 and the watchdog as they run).
watchdog_changed=0
supervisor_changed=0
install_if_changed "$here/watchdog.mjs" "$dir/watchdog.mjs" 600 && watchdog_changed=1
install_if_changed "$here/boot.sh" "$dir/boot.sh" 700 && supervisor_changed=1
install_if_changed "$here/tools.sh" "$dir/tools.sh" 700 || true
bash "$dir/tools.sh" ensure-profile
gateway_changed=0
if [ "$provider" = agent37 ]; then
  patch_entrypoint
else
  install_if_changed "$here/gateway.mjs" "$dir/gateway.mjs" 600 && gateway_changed=1
fi

[ "$supervisor_changed" = 0 ] || "$dir/boot.sh" stop-supervisor
"$dir/boot.sh" start
if [ "$live" = 0 ] && [ "$restart_t3" = 1 ]; then
  "$dir/boot.sh" restart-t3
else
  # Started by the supervisor if it wasn't running; never restarted here.
  "$dir/boot.sh" wait-t3 120
fi

# Watchdog: its own read-only T3 token, kept across upgrades.
config="$dir/config.json"
watchdog_token="$(node -e 'try{process.stdout.write(require(process.argv[1]).t3Token||"")}catch{}' "$config")"
if [ -z "$watchdog_token" ]; then
  watchdog_token="$("$t3" auth session issue --token-only --ttl 3650d --label "A3Dock watchdog" --scope orchestration:read)"
fi
SECRET="$secret" TOKEN="$watchdog_token" SLEEP="$sleep_after" INSTANCE="$instance" KEEPALIVE="$keepalive" \
  PROVIDER="$provider" IDLE="$idle_timeout" node -e '
  const e = process.env;
  require("fs").writeFileSync(process.argv[1], JSON.stringify({
    secret: e.SECRET, t3Token: e.TOKEN, sleepAfterSecs: Number(e.SLEEP), instanceId: e.INSTANCE,
    keepaliveUrl: e.KEEPALIVE, idleTimeoutSecs: Number(e.IDLE),
    portable: e.PROVIDER !== "agent37", loopbackOnly: e.PROVIDER === "ssh", canSleep: e.A3DOCK_CAN_SLEEP !== "0"
  }, null, 2), { mode: 0o600 });
' "$dir/config.new"
install_if_changed "$dir/config.new" "$config" 600 && watchdog_changed=1
rm -f "$dir/config.new"
[ "$watchdog_changed" = 0 ] || "$dir/boot.sh" restart-watchdog

if [ "$provider" != agent37 ]; then
  if [ "$gateway_changed" = 1 ]; then "$dir/boot.sh" restart-gateway; fi
  # The supervisor consumes a restart request before the service is listening.
  # Wait for both local services so a one-time developer enrollment never races them.
  ready=0
  for _ in {1..150}; do
    if [ "$(curl -s --max-time 1 -o /dev/null -w '%{http_code}' http://127.0.0.1:3777/)" = 403 ] &&
       [ "$(curl -s --max-time 1 -o /dev/null -w '%{http_code}' http://127.0.0.1:3774/status)" = 401 ]; then
      ready=1
      break
    fi
    sleep .1
  done
  [ "$ready" = 1 ] || { echo "The local gateway or watchdog did not start." >&2; exit 1; }
fi

upstream_token=""
if [ "$mint_upstream" = 1 ]; then
  upstream_token="$("$t3" auth session issue --token-only --ttl 3650d --label A3Dock)"
fi
environment_id="$(curl -sf http://127.0.0.1:3773/.well-known/t3/environment | node -e 'let s="";process.stdin.on("data",d=>s+=d).on("end",()=>process.stdout.write(JSON.parse(s).environmentId))')"
ENV_ID="$environment_id" TOK="$upstream_token" node -e '
  const o = { environmentId: process.env.ENV_ID };
  if (process.env.TOK) o.upstreamToken = process.env.TOK;
  console.log(JSON.stringify(o));
'
