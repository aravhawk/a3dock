#!/usr/bin/env bash
# The base env flow up to the browser: a fresh agent37-ubuntu VM, tools.sh uploaded, each tool
# installed (timed), `status` before any sign-in, each login started as a job until it shows its
# page (timed), the callback relay reached through the edge, the jobs stopped. Then, with
# SNAPSHOT=<template>, saves the VM as a workspace template, as the app does when the user is done.
#   05-base-env.sh NAME
source "$(dirname "$0")/lib.sh"
name="${1:?name}"

t0="$(now)"
id="$(create_vm "$name")"
echo "$id" >"$STATE/$name"
log "created $id in $(since "$t0")s"
upload "$id" "$SCRIPTS/tools.sh" /root/.a3dock/tools.sh
ax "$id" 'chmod 700 /root/.a3dock /root/.a3dock/tools.sh'

for tool in gh claude codex ssh-keygen; do
  t="$(now)"
  out="$(ax "$id" "/root/.a3dock/tools.sh install $tool")" || die "install $tool: $out"
  log "install $tool: $(since "$t")s $out"
done
t="$(now)"
out="$(ax "$id" '/root/.a3dock/tools.sh install gh claude codex ssh-keygen')"
log "install all again (idempotent): $(since "$t")s"
t="$(now)"
log "status: $(ax "$id" '/root/.a3dock/tools.sh status') ($(since "$t")s)"

# job_url NAME LOGIN: starts the login as a job, prints the seconds until its A3DOCK_URL line.
job_url() {
  local job="$1" login="$2" t text
  t="$(now)"
  ax_bg "$id" "/root/.a3dock/tools.sh job $job login $login" >/dev/null
  for _ in $(seq 1 60); do
    text="$(ax "$id" "/root/.a3dock/tools.sh job-read $job 0" | jq -r .text)"
    if grep -q '^A3DOCK_URL ' <<<"$text" && { [ "$login" = claude ] || [ "$login" = codex ] || grep -q '^A3DOCK_CODE ' <<<"$text"; }; then
      log "login $login: page after $(since "$t")s: $(grep '^A3DOCK_' <<<"$text" | sed -E 's/(A3DOCK_URL https:[^?]*)\?.*/\1?.../' | tr '\n' ' ')"
      return 0
    fi
    sleep 1
  done
  die "login $login showed no page: $text"
}

for login in gh codex-device claude; do job_url "login-$login" "$login"; done
res="$(edge "$id" 3776 '/callback?code=x&state=x')"
log "claude's callback through the relay: HTTP ${res##*$'\n'} ${res%$'\n'*}"
ax "$id" '/root/.a3dock/tools.sh job-stop login-claude' || true
sleep 1
job_url login-codex codex
res="$(edge "$id" 3776 '/auth/callback?code=x&state=x')"
log "codex's callback through the relay: HTTP ${res##*$'\n'} $(head -c 120 <<<"${res%$'\n'*}")"
for login in gh codex-device codex; do ax "$id" "/root/.a3dock/tools.sh job-stop login-$login"; done
sleep 1
ax "$id" 'ps -eo pid,args | grep -E "gh auth|codex login|claude auth|node -e" | grep -v grep || echo "no login left running"'

if [ -n "${SNAPSHOT:-}" ]; then
  t="$(now)"
  a37 POST "/instances/$id/snapshot" "$(jq -cn --arg n "$SNAPSHOT" '{name: $n, description: "A3Dock dev test base env", mode: "filesystem"}')" >/dev/null
  echo "$SNAPSHOT" >>"$STATE/templates"
  until [ "$(a37 GET "/templates/$SNAPSHOT" | jq -r .status)" = ready ]; do sleep 2; done
  log "snapshot $SNAPSHOT ready in $(since "$t")s: $(a37 GET "/templates/$SNAPSHOT" | jq -c '[.revisions[] | {revision, size_bytes}]')"
fi
