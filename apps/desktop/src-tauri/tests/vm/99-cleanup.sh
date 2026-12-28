#!/usr/bin/env bash
# Deletes every instance and template these tests made, and only those: instances named with
# $PREFIX and tagged {app: "a3dock-dev"}, templates named with $PREFIX. Then checks none is left.
source "$(dirname "$0")/lib.sh"

ours='.data[] | select((.name // "") | startswith($p)) | select(.metadata.app == "a3dock-dev") | .id'
for id in $(a37 GET /instances | jq -r --arg p "$PREFIX" "$ours"); do
  log "deleting instance $id: $(A37_OK_ANY=1 a37 DELETE "/instances/$id" | jq -c .)"
done
for t in $(a37 GET /templates | jq -r --arg p "$PREFIX" '.data[] | select(.scope == "workspace") | select(.name | startswith($p)) | .name'); do
  log "deleting template $t: $(A37_OK_ANY=1 a37 DELETE "/templates/$t" | jq -c .)"
done
sleep 5
left="$(a37 GET /instances | jq -r --arg p "$PREFIX" "[$ours] | length")"
left_t="$(a37 GET /templates | jq -r --arg p "$PREFIX" '[.data[] | select(.scope == "workspace") | select(.name | startswith($p))] | length')"
log "left: $left instances, $left_t templates; balance $(billing)"
[ "$left" = 0 ] && [ "$left_t" = 0 ] || die "something is left"
rm -f "$STATE"/secret-* "$STATE"/keepalive-* "$STATE"/upstream-*
