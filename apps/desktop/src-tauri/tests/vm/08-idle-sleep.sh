#!/usr/bin/env bash
# The whole way to sleep with nobody around: no "Sleep now", no ack, no edge traffic. The watchdog
# drains after sleepAfterSecs idle, finishes the drain after the 45 s grace, stops its pings, and
# Agent37's auto-sleep takes the VM. Expect ~sleepAfterSecs + 45 + 300..360 s from the last use.
#   08-idle-sleep.sh NAME   (run right after the last request to the machine)
source "$(dirname "$0")/lib.sh"
name="${1:?name}"
id="$(cat "$STATE/$name")"
log "waiting with no traffic for the VM to sleep by itself"
took="$(wait_status "$id" sleeping 900)" || die "it did not sleep"
log "sleeping after ${took}s"
log "wake: $(wake "$id")s"
ax "$id" 'grep -E "draining|drained|resumed|active" /root/.a3dock/watchdog.log | tail -n 4'
