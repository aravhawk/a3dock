#!/usr/bin/env bash
# "Keep awake" holds the VM up past Agent37's idle timeout with nothing but the watchdog's own
# keepalive pings: no edge traffic from here for WAIT seconds (default 420, > 300 + 60).
#   07-keep-awake.sh NAME [WAIT]
source "$(dirname "$0")/lib.sh"
name="${1:?name}" wait="${2:-420}"
id="$(cat "$STATE/$name")"

s="$(wd_ok "$id" POST /keep-awake '{"minutes":15}')"
log "keep awake: $(jq -c '{phase, keepAwakeSecs, keepalive}' <<<"$s")"
t0="$(now)"
while awk -v a="$t0" -v b="$(now)" -v w="$wait" 'BEGIN { exit !(b - a < w) }'; do
  st="$(status_of "$id")"
  [ "$st" = running ] || die "VM went $st after $(since "$t0")s"
  sleep 20
done
log "still running after $(since "$t0")s with no traffic but the pings"
s="$(wd_ok "$id" GET /status)"
log "watchdog: $(jq -c '{phase, keepAwakeSecs, idleSecs, keepalive}' <<<"$s")"
s="$(wd_ok "$id" POST /keep-awake '{"minutes":0}')"
log "keep awake off: $(jq -c '{phase, keepAwakeSecs}' <<<"$s")"
