#!/usr/bin/env bash
# The AGENT37_* variables the entrypoint and exec give us, for the watchdog's crons: kept on disk
# so a supervisor started from a shell without them still passes them on.
save_agent37_env() {
  local vars
  vars="$(env | grep '^AGENT37_' || true)"
  if [ -n "$vars" ]; then
    (umask 077 && printf '%s\n' "$vars" >"$DIR/agent37.env.next" && mv -f "$DIR/agent37.env.next" "$DIR/agent37.env")
  elif [ -f "$DIR/agent37.env" ]; then
    set -a
    # shellcheck disable=SC1091
    . "$DIR/agent37.env"
    set +a
  fi
}

save_agent37_env
