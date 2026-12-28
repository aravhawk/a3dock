#!/usr/bin/env bash
# Setup machines have no T3 server, pairing state, or project. Stop the private
# terminal gateway before taking a snapshot, including memory-preserving forks.
set -euo pipefail
export HOME=/root
dir=/root/.a3dock
cd "$dir"
export PATH="$dir/node/bin:/root/.local/bin:$PATH"

stop_gateway() {
  local pid
  pid="$(cat template.pid 2>/dev/null || true)"
  if [[ "$pid" =~ ^[0-9]+$ ]] && grep -aFq '/root/.a3dock/template.mjs' "/proc/$pid/cmdline" 2>/dev/null; then
    kill "$pid"
    for _ in {1..100}; do
      grep -aFq '/root/.a3dock/template.mjs' "/proc/$pid/cmdline" 2>/dev/null || break
      sleep .05
    done
    if grep -aFq '/root/.a3dock/template.mjs' "/proc/$pid/cmdline" 2>/dev/null; then
      echo 'The template terminal is still closing. Retry in a moment.' >&2
      return 1
    fi
  fi
  rm -f template.pid
}

case "$1" in
  open)
    stop_gateway
    setsid node "$dir/template.mjs" --template </dev/null >/dev/null 2>&1 &
    echo $! >template.pid
    for _ in {1..100}; do
      if [ "$(curl -s -o /dev/null -w '%{http_code}' http://127.0.0.1:3777/)" = 403 ]; then exit 0; fi
      sleep .1
    done
    echo 'The private template gateway did not start.' >&2
    exit 1
    ;;
  seal)
    exec 9>terminal.lock
    flock -w 2 9 || { echo 'Close the template terminal tab, then save again.' >&2; exit 1; }
    stop_gateway
    rm -f template.json template.mjs template.sh terminal.sock terminal.attached
    rm -rf -- "$dir/jobs"
    rm -f -- /root/.bash_history /root/.zsh_history /root/.sh_history /root/.node_repl_history /root/.python_history
    [ ! -e /root/.t3 ] && [ ! -e "$dir/config.json" ] || {
      echo 'A setup machine must not contain a paired T3 installation.' >&2
      exit 1
    }
    ;;
  *) exit 2 ;;
esac
