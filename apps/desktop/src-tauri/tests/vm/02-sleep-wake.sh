#!/usr/bin/env bash
# Sleep and wake as the app does it with the laptop closed after the drain: "Sleep now" (drain),
# the proxy's ack, then nothing through the edge until Agent37's auto-sleep sleeps the VM. Then a
# wake for use: POST /start, /activity {resumed}. Checks T3 kept its pid and the VM's clock.
#   02-sleep-wake.sh NAME [laptop]   laptop: sleep it with the API once drained, as a running app does
source "$(dirname "$0")/lib.sh"
name="${1:?name}" mode="${2:-closed}"
id="$(cat "$STATE/$name")"

t3_pid() { ax "$id" 'cat /root/.a3dock/t3.pid'; }
pid_before="$(t3_pid)"

s="$(wd_ok "$id" POST /drain '{}')" || die "drain refused"
seq="$(jq -r .manifest.sequence <<<"$s")"
log "drain: phase $(jq -r .phase <<<"$s"), manifest sequence $seq"
s="$(wd_ok "$id" POST /sleep-ack "{\"sequence\":$seq}")"
# The next tick (≤ 5 s) finishes the drain.
for _ in $(seq 1 6); do
  sleep 2
  s="$(wd_ok "$id" GET /status)"
  [ "$(jq -r .phase <<<"$s")" = drained ] && break
done
[ "$(jq -r .phase <<<"$s")" = drained ] || die "not drained: $s"
log "drained: $(jq -c '{phase, drainedAt, manifest: .manifest.sequence, wakeCron}' <<<"$s")"
t_drained="$(now)"

if [ "$mode" = laptop ]; then
  s="$(wd_ok "$id" POST /sleep-check '{}')" || die "sleep-check refused"
  t1="$(now)"
  a37 POST "/instances/$id/sleep" >/dev/null
  log "slept by the API in $(since "$t1")s"
else
  # Nothing through the edge from here: only the control plane, which isn't the VM's traffic.
  log "waiting for auto-sleep (idle timeout 300 s + up to ~60 s)"
fi
took="$(wait_status "$id" sleeping 600)" || die "did not sleep"
log "sleeping $took s after the drain finished"

log "start: running in $(wake "$id")s"
s="$(wd_ok "$id" POST /activity '{"resumed":true}')"
log "after /activity: $(jq -c '{phase, resumedAt, keepalive}' <<<"$s")"
pid_after="$(t3_pid)"
clock="$(ax "$id" 'date +%s')"
log "T3 pid $pid_before -> $pid_after; VM clock off by $(( clock - $(date +%s) ))s"
[ "$pid_before" = "$pid_after" ] || die "T3 restarted across the sleep"
sleep 6
s="$(wd_ok "$id" GET /status)"
log "a tick later: $(jq -c '{phase, resumedAt, keepalive}' <<<"$s")"
ax "$id" 'tail -n 6 /root/.a3dock/watchdog.log'
