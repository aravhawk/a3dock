#!/usr/bin/env bash
# Cold boots (restart, resize) bring T3 and the watchdog back on their own, through the patched
# entrypoint and boot.sh. Times each from the API call to T3 answering through the edge, and to
# the watchdog answering. A keep-awake set before must not survive the boot.
#   03-cold-boot.sh NAME
source "$(dirname "$0")/lib.sh"
name="${1:?name}"
id="$(cat "$STATE/$name")"

# until_up PORT PATH: seconds until it answers 200 through the edge (every 0.5 s, 120 s at most).
until_up() {
  local t0="$1" port="$2" path="$3" code
  for _ in $(seq 1 240); do
    if [ "$port" = 3774 ]; then code="$(wd "$id" GET "$path" | tail -n1)"; else code="$(edge "$id" "$port" "$path" --max-time 5 | tail -n1)"; fi
    [ "$code" = 200 ] && { since "$t0"; return 0; }
    sleep 0.5
  done
  echo "never"
  return 1
}

# cold NAME METHOD PATH [json]: one cold boot through the API, then T3 and the watchdog timed.
cold() {
  local what="$1" t0 boot
  shift
  boot="$(ax "$id" 'cat /proc/sys/kernel/random/boot_id')"
  t0="$(now)"
  a37 "$@" >/dev/null
  local api; api="$(since "$t0")"
  local t3 wd; t3="$(until_up "$t0" 3773 /.well-known/t3/environment)"; wd="$(until_up "$t0" 3774 /status)"
  log "$what: API call ${api}s, T3 through the edge at ${t3}s, watchdog at ${wd}s after the call"
  [ "$(ax "$id" 'cat /proc/sys/kernel/random/boot_id')" != "$boot" ] || die "$what was no cold boot"
  log "  $(ax "$id" '/root/.a3dock/boot.sh status; nproc; free -g | awk "/Mem/ {print \$2}"' | tr '\n' ' ')"
  log "  $(wd_ok "$id" GET /status | jq -c '{phase, keepAwakeSecs, keepalive: .keepalive.lastOkAt}')"
}

wd_ok "$id" POST /keep-awake '{"minutes":30}' | jq -c '{keepAwakeSecs}'
cold restart POST "/instances/$id/restart"
cold "resize to 4/8" POST "/instances/$id/resize" '{"cpu":4,"memory":8}'
cold "resize to 2/4" POST "/instances/$id/resize" '{"cpu":2,"memory":4}'
ax "$id" 'tail -n 12 /root/.a3dock/boot.log'
