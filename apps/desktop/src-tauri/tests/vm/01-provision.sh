#!/usr/bin/env bash
# Creates a machine VM and provisions it as the app will: a fresh agent37-ubuntu VM (or, with
# TEMPLATE=<name>, one from a base env template), its keepalive public port, provision.sh. Then
# checks T3 and the watchdog through the edge, the keepalive URL without credentials, the
# supervisor and the entrypoint patch. Prints timings.
#   01-provision.sh NAME [T3_VERSION]   -> the instance id in $STATE/NAME
source "$(dirname "$0")/lib.sh"
name="${1:?name}" version="${2:-0.1.17}"

t0="$(now)"
if [ -n "${TEMPLATE:-}" ]; then
  id="$(create_vm "$name" "$(jq -cn --arg t "$TEMPLATE" '{template: $t}')")"
else
  id="$(create_vm "$name")"
fi
echo "$id" >"$STATE/$name"
log "created $id in $(since "$t0")s"

keepalive_port "$id" >/dev/null
log "keepalive port in $(since "$t0")s"

t1="$(now)"
out="$(provision "$id" "$name" "$version" 1)" || die "provision failed: $out"
log "provisioned in $(since "$t1")s (total $(since "$t0")s): $(jq -c '{environmentId, upstreamToken: (.upstreamToken != null)}' <<<"$out")"
jq -r .upstreamToken <<<"$out" >"$STATE/upstream-$id"

res="$(edge "$id" 3773 /.well-known/t3/environment)"
[ "${res##*$'\n'}" = 200 ] || die "T3 through the edge: $res"
log "T3 through the edge: $(jq -c '{environmentId, label: .label, serverVersion}' <<<"${res%$'\n'*}" 2>/dev/null || echo "${res%$'\n'*}" | head -c 300)"

status="$(wd_ok "$id" GET /status)" || die "watchdog status"
log "watchdog: $(jq -c '{phase, idleSecs, sleepAfterSecs, idleTimeoutSecs, keepalive, wakeCron}' <<<"$status")"
code="$(wd "$id" GET /status | tail -n1)"
noauth="$(edge "$id" 3774 /status | tail -n1)"
log "watchdog without its secret: $noauth (with: $code)"
[ "$noauth" = 401 ] || die "watchdog answered without its secret"

ka="$(cat "$STATE/keepalive-$id")"
k1="$(curl -s -o /dev/null -w '%{http_code}' "$ka/keepalive")"
k2="$(curl -s -o /dev/null -w '%{http_code}' "$ka/status")"
k3="$(curl -s -o /dev/null -w '%{http_code}' -X POST "$ka/keepalive")"
log "keepalive URL, no credentials: GET /keepalive $k1, GET /status $k2, POST /keepalive $k3"
[ "$k1/$k2/$k3" = 204/404/404 ] || die "keepalive port serves more than GET /keepalive"

ax "$id" '/root/.a3dock/boot.sh status; grep -n "a3dock-boot" -A1 /usr/local/bin/agent37-entrypoint.sh; cat /etc/machine-info; grep a3dock /root/.profile; ls -la /root/.a3dock'
