# Shared helpers for the live VM tests: they call Agent37 the way the Rust app will. Source it.
# Needs bash, curl, jq, base64. The workspace key is read from $A37_KEY_FILE into a variable
# only: it is never printed, and every response is scrubbed of anything shaped like a key.
set -euo pipefail

A37_KEY_FILE="${A37_KEY_FILE:-$HOME/.config/a3dock-dev/agent37_key}"
A37_KEY="$(tr -d '\n\r ' <"$A37_KEY_FILE")"
A37_API=https://api.agent37.com/v1
A37_EXEC=https://sandbox.agent37.app/v1/instances
VM_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
SCRIPTS="$(cd "$VM_DIR/../../src/machine" && pwd)"
# Every resource a test makes carries this prefix and metadata, so cleanup finds only ours.
PREFIX="${PREFIX:-a3dock-dev-p2-}"
STATE="${STATE:-$VM_DIR/.state}"
mkdir -p "$STATE"

scrub() { sed -E 's/sk_live_[A-Za-z0-9_]+/sk_live_REDACTED/g'; }
log() { printf '%s %s\n' "$(date -u +%H:%M:%S)" "$*" >&2; }
die() { log "FAIL: $*"; exit 1; }
now() { date +%s.%N; }
since() { awk -v a="$1" -v b="$(now)" 'BEGIN { printf "%.1f", b - a }'; }

# a37 METHOD PATH [json]: control plane. Prints the body; fails on HTTP >= 400 unless A37_OK_ANY=1.
a37() {
  local method="$1" path="$2" body="${3:-}" out code
  local args=(-sS -X "$method" "$A37_API$path" -H @- -w '\n%{http_code}')
  [ -z "$body" ] || args+=(-H 'Content-Type: application/json' --data-binary "$body")
  # Headers on stdin: the key never reaches a command line.
  out="$(curl "${args[@]}" <<<"Authorization: Bearer $A37_KEY" | scrub)"
  code="${out##*$'\n'}"
  out="${out%$'\n'*}"
  printf '%s\n' "$out"
  [ "${A37_OK_ANY:-0}" = 1 ] || [ "$code" -lt 400 ] || { log "a37 $method $path -> HTTP $code"; return 1; }
}

# ax ID COMMAND: exec as the Rust app does, synchronously. Prints the JSON response.
ax_json() {
  local id="$1" cmd="$2" extra="${3:-{\}}"
  local body
  body="$(jq -cn --arg c "$cmd" --argjson x "$extra" '{command: $c} + $x')"
  curl -sS --max-time 960 -X POST "$A37_EXEC/$id/exec" -H @- \
    -H 'Content-Type: application/json' --data-binary "$body" <<<"X-Agent37-Key: $A37_KEY" | scrub
}

# ax ID COMMAND: runs it, prints its stdout (stderr to ours), returns its exit code.
ax() {
  local res code
  res="$(ax_json "$1" "$2")"
  if ! code="$(jq -er '.exit_code' <<<"$res" 2>/dev/null)"; then
    log "exec failed: $res"
    return 99
  fi
  jq -j '.stdout' <<<"$res"
  jq -j '.stderr' <<<"$res" >&2
  return "$code"
}

# ax_bg ID COMMAND: detached, as the Rust app starts jobs. Prints the session leader's pid.
ax_bg() { ax_json "$1" "$2" '{"background":true}' | jq -er .pid; }

# edge ID PORT PATH [curl args...]: an authenticated edge request; prints body then the status.
# EDGE_AUTH, if set, is sent as the Authorization header (also kept off the command line).
edge() {
  local id="$1" port="$2" path="$3"
  shift 3
  local headers="X-Agent37-Key: $A37_KEY"
  [ -z "${EDGE_AUTH:-}" ] || headers+=$'\n'"Authorization: $EDGE_AUTH"
  curl -sS --max-time 200 -H @- -w '\n%{http_code}' "https://$id-$port.agent37.app$path" "$@" <<<"$headers" | scrub
}

instance() { a37 GET "/instances/$1"; }
status_of() { instance "$1" | jq -r .status; }

# wait_status ID STATUS TIMEOUT: polls every 5 s; prints the seconds it took.
wait_status() {
  local id="$1" want="$2" timeout="$3" t0 s
  t0="$(now)"
  while :; do
    s="$(status_of "$id")"
    [ "$s" = "$want" ] && { since "$t0"; echo; return 0; }
    awk -v a="$t0" -v b="$(now)" -v t="$timeout" 'BEGIN { exit !(b - a > t) }' && { log "$id still $s after ${timeout}s"; return 1; }
    sleep 5
  done
}

# create_vm NAME_SUFFIX [json-extra]: a 2/4/10 auto-sleep VM; prints its id and remembers it.
create_vm() {
  local name="$PREFIX$1" extra="${2:-{\}}" body id
  body="$(jq -cn --arg n "$name" --argjson x "$extra" '{template: "agent37-ubuntu", type: "vm",
    resources: {cpu: 2, memory: 4, disk: 10}, region: "us", name: $n, metadata: {app: "a3dock-dev"},
    auto_sleep: true, idle_timeout_seconds: 300} + $x')"
  id="$(a37 POST /instances "$body" | jq -er .id)"
  echo "$id" >>"$STATE/instances"
  echo "$id"
}

# upload ID LOCAL REMOTE: base64 through exec, as provision.rs does (≤ ~700 KB).
upload() {
  local id="$1" src="$2" dst="$3"
  ax "$1" "mkdir -p \"\$(dirname '$dst')\" && echo $(base64 -w0 <"$src") | base64 -d > '$dst'" >/dev/null
}

# provision ID NAME VERSION MINT: what provision.rs will do (docs/vm-protocol.md): one script,
# uploaded as a file so the secret is in no command line, that writes the four scripts to a temp
# dir and runs provision.sh. SLEEP_AFTER (default 180) and IDLE_TIMEOUT (300) override.
# Prints provision.sh's output; returns its exit code.
provision() {
  local id="$1" name="$2" version="$3" mint="$4" f remote
  local keepalive
  keepalive="$(cat "$STATE/keepalive-$id")"
  f="$STATE/prov-$id.sh"
  {
    echo 'set -e; d=$(mktemp -d); trap '"'"'rm -rf "$d" "$0"'"'"' EXIT'
    for s in host-boot.sh host-env.sh host-wake.mjs; do
      echo "echo $(base64 -w0 <"$VM_DIR/../../src/cloud/agent/$s") | base64 -d > \"\$d/$s\""
    done
    for s in provision.sh boot.sh watchdog.mjs tools.sh gateway.mjs; do
      echo "echo $(base64 -w0 <"$SCRIPTS/$s") | base64 -d > \"\$d/$s\""
    done
    echo "A3DOCK_SECRET='$(secret_for "$id")' A3DOCK_KEEPALIVE_URL='$keepalive' bash \"\$d/provision.sh\" '$version' ${SLEEP_AFTER:-180} $mint '$name' '$id' ${IDLE_TIMEOUT:-300}"
  } >"$f"
  remote="/tmp/a3dock-provision-$RANDOM$RANDOM.sh"
  upload "$id" "$f" "$remote"
  rm -f "$f"
  ax "$id" "bash $remote"
}

# keepalive_port ID: the public port the watchdog pings (POST /instances/{id}/public-ports).
keepalive_port() {
  local id="$1" url
  url="$(a37 POST "/instances/$id/public-ports" '{"port":3775,"label":"A3Dock keepalive"}' | jq -er .url)"
  echo "$url" >"$STATE/keepalive-$id"
  echo "$url"
}

secret_for() {
  local f="$STATE/secret-$1"
  [ -s "$f" ] || head -c 24 /dev/urandom | base64 | tr -dc 'A-Za-z0-9' >"$f"
  cat "$f"
}

# wd ID METHOD PATH [json]: the watchdog's HTTP API through the edge, with its secret.
wd() {
  local id="$1" method="$2" path="$3" body="${4:-}"
  local args=(-X "$method")
  [ -z "$body" ] || args+=(-H 'Content-Type: application/json' --data-binary "$body")
  EDGE_AUTH="Bearer $(secret_for "$id")" edge "$id" 3774 "$path" "${args[@]}"
}
# wd_ok: the body alone, failing on HTTP >= 400.
wd_ok() {
  local out code
  out="$(wd "$@")"
  code="${out##*$'\n'}"
  [ "$code" -lt 400 ] || { log "watchdog $2 $3 -> $code: ${out%$'\n'*}"; return 1; }
  printf '%s\n' "${out%$'\n'*}"
}

billing() { a37 GET /billing | jq -c '{balance_usd}'; }

# wake ID: POST /start, retried while Agent37 is still writing the sleep's checkpoint (409) or
# busy (503), as the app must. Prints the seconds until the API said running.
wake() {
  local id="$1" t0 out
  t0="$(now)"
  for _ in $(seq 1 60); do
    out="$(A37_OK_ANY=1 a37 POST "/instances/$id/start")"
    [ "$(jq -r '.status // empty' <<<"$out" 2>/dev/null)" = running ] && { since "$t0"; echo; return 0; }
    log "start: $out"
    sleep 2
  done
  return 1
}
