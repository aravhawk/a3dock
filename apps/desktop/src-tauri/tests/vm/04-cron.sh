#!/usr/bin/env bash
# Scheduled work wakes a sleeping machine with the laptop gone: a due time injected through the
# watchdog's test hook, a drain (the watchdog makes its wake cron), the app's sleep, then nothing
# but the control plane until the cron wakes the VM; the watchdog must then hold it up for the work.
# Needs a machine made from a workspace template (agent37-ubuntu itself refuses crons).
#   04-cron.sh NAME [MINUTES_AHEAD=9]
source "$(dirname "$0")/lib.sh"
name="${1:?name}" ahead="${2:-9}"
id="$(cat "$STATE/$name")"

due=$(( ($(date +%s) + ahead * 60) * 1000 ))
ax "$id" "echo $due > /root/.a3dock/test-next-due-at"
sleep 6
s="$(wd_ok "$id" GET /status)"
log "due in $ahead min: $(jq -c '{phase, nextDueAt, workDue}' <<<"$s")"
s="$(wd_ok "$id" POST /drain '{}')" || die "drain refused"
s="$(wd_ok "$id" POST /sleep-ack "{\"sequence\":$(jq .manifest.sequence <<<"$s")}")"
for _ in $(seq 1 8); do
  sleep 2
  s="$(wd_ok "$id" GET /status)"
  [ "$(jq -r .phase <<<"$s")" = drained ] && break
done
log "drained: $(jq -c '{phase, nextDueAt, wakeCron}' <<<"$s")"
[ "$(jq -r .wakeCron.state <<<"$s")" = scheduled ] || die "no wake cron"
cron_at="$(jq -r .wakeCron.at <<<"$s")"
log "crons on the instance: $(a37 GET "/instances/$id/crons" | jq -c '[.data[] | {id, name, schedule, next_run}]')"
wd_ok "$id" POST /sleep-check '{}' >/dev/null || die "sleep-check refused"
a37 POST "/instances/$id/sleep" >/dev/null
wait_status "$id" sleeping 60 >/dev/null
log "asleep; the cron fires at $(date -u -d "@$((cron_at / 1000))" +%T)"
took="$(wait_status "$id" running $(( ahead * 60 + 120 )))" || die "the cron did not wake it"
log "running again at $(date -u +%T) ($(( $(date +%s) - cron_at / 1000 ))s after the cron's minute began)"
sleep 8
s="$(wd_ok "$id" GET /status)"
log "watchdog after the wake: $(jq -c '{phase, workDue, nextDueAt, resumedAt, wakeCron, keepalive}' <<<"$s")"
[ "$(jq -r .phase <<<"$s")" = active ] || die "not holding the machine up for the work due"
log "crons left: $(a37 GET "/instances/$id/crons" | jq -c '[.data[] | {id, name}]')"
log "cron runs: $(a37 GET "/instances/$id/crons" >/dev/null; ax "$id" 'grep -h "wake cron\|resumed\|active" /root/.a3dock/watchdog.log | tail -n 6')"
ax "$id" 'rm -f /root/.a3dock/test-next-due-at'
