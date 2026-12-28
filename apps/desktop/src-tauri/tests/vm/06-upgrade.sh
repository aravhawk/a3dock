#!/usr/bin/env bash
# Upgrades as the app runs them: provision.sh again with the same T3 version (no T3 restart), live
# (`-`) with new scripts (the supervisor and the watchdog restart, T3 doesn't), then a new T3
# version downloaded ahead with `tools.sh stage-t3` and switched to (T3 restarts on it).
#   06-upgrade.sh NAME FROM_VERSION TO_VERSION
source "$(dirname "$0")/lib.sh"
name="${1:?name}" from="${2:?from}" to="${3:?to}"
id="$(cat "$STATE/$name")"

pids() { ax "$id" '/root/.a3dock/boot.sh status'; }
before="$(pids)"

t="$(now)"
out="$(provision "$id" "$name" "$from" 0)" || die "same-version provision: $out"
after="$(pids)"
log "same version: $(since "$t")s, $out; before $before after $after"
[ "$(jq .t3 <<<"$before")" = "$(jq .t3 <<<"$after")" ] || die "T3 restarted on a same-version provision"

# New scripts: a comment more in boot.sh and watchdog.mjs.
tmp="$(mktemp -d)"
cp "$SCRIPTS"/{provision.sh,boot.sh,watchdog.mjs,tools.sh,gateway.mjs} "$tmp/"
echo "# upgraded $(date +%s)" >>"$tmp/boot.sh"
echo "// upgraded $(date +%s)" >>"$tmp/watchdog.mjs"
before="$after"
t="$(now)"
out="$(SCRIPTS="$tmp" provision "$id" "$name" - 0)" || die "live provision: $out"
after="$(pids)"
rm -rf "$tmp"
log "live, new scripts: $(since "$t")s, $out; before $before after $after"
[ "$(jq .t3 <<<"$before")" = "$(jq .t3 <<<"$after")" ] || die "T3 restarted on a live provision"
[ "$(jq .supervisor <<<"$before")" != "$(jq .supervisor <<<"$after")" ] || die "the supervisor kept running old code"
[ "$(jq .watchdog <<<"$before")" != "$(jq .watchdog <<<"$after")" ] || die "the watchdog kept running old code"
ax "$id" 'grep adopted /root/.a3dock/boot.log | tail -n 2'

t="$(now)"
ax "$id" "/root/.a3dock/tools.sh stage-t3 $to && ls /root/.a3dock/staged" || die "stage failed"
log "staged $to in $(since "$t")s"
before="$after"
t="$(now)"
out="$(provision "$id" "$name" "$to" 0)" || die "upgrade provision: $out"
after="$(pids)"
log "to $to: $(since "$t")s, $out; before $before after $after"
[ "$(jq .t3 <<<"$before")" != "$(jq .t3 <<<"$after")" ] || die "T3 not restarted on a new version"
log "T3 now: $(edge "$id" 3773 /.well-known/t3/environment | head -n1 | jq -c '{serverVersion}')"
ax "$id" 'ls /root/.a3dock/staged 2>&1 | head -1; ls /root/.t3/runtime/versions'
