#!/usr/bin/env bash
set -euo pipefail
entrypoint=/usr/local/bin/agent37-entrypoint.sh
# The image's entrypoint (`tini -- agent37-entrypoint.sh`, which ends in `exec dockerd`) is the
# only thing that runs at every boot: no systemd, and ~/.agent37/hooks don't run on this image.
# One line before its final exec starts the supervisor. Kept on the VM's overlay root, which
# survives reboots, snapshots and forks. Refuses an entrypoint it does not understand.
patch_entrypoint() {
  local marker='# a3dock-boot' line tmp
  line="[ ! -x /root/.a3dock/boot.sh ] || /root/.a3dock/boot.sh start || true $marker"
  [ -f "$entrypoint" ] || { echo "no $entrypoint: not an agent37-ubuntu VM?" >&2; return 1; }
  if [ "$(grep -cxF -- "$line" "$entrypoint")" = 1 ] && [ "$(grep -cF -- "$marker" "$entrypoint")" = 1 ] &&
    awk -v m="$marker" 'index($0, m) { p = 1; next } p && /^exec[[:space:]]/ { ok = 1 } p && NF && !/^#/ { exit } END { exit !ok }' "$entrypoint"; then
    return 0
  fi
  if [ "$(grep -cE '^exec[[:space:]]' "$entrypoint")" != 1 ]; then
    echo "cannot patch $entrypoint: expected exactly one top-level 'exec' line, found $(grep -cE '^exec[[:space:]]' "$entrypoint")" >&2
    return 1
  fi
  tmp="$(mktemp)"
  grep -vF -- "$marker" "$entrypoint" | awk -v l="$line" '/^exec[[:space:]]/ { print l } { print }' >"$tmp"
  # Written in place: keeps its mode and owner.
  cat "$tmp" >"$entrypoint"
  rm -f "$tmp"
  grep -qxF -- "$line" "$entrypoint" || { echo "patching $entrypoint failed" >&2; return 1; }
}

patch_entrypoint
