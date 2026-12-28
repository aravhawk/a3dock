#!/usr/bin/env bash
# A3Dock supervisor, installed as /root/.a3dock/boot.sh. Agent37 VMs have no systemd: the image's
# entrypoint starts this at every boot (provision.sh patches it in) and provision.sh starts it
# once after installing. It keeps two programs up, each in a respawn loop with backoff:
#   T3:       /root/.local/bin/t3 serve --no-browser --host 0.0.0.0 --port 3773
#   watchdog: node --no-warnings /root/.a3dock/watchdog.mjs (once config.json exists)
# 0.0.0.0, as Agent37's edge reaches the VM on its eth0 address, never loopback.
#
#   boot.sh start              start the supervisor in the background, unless it runs
#   boot.sh run                the supervisor itself (single instance)
#   boot.sh stop-supervisor    end the supervisor; T3 and the watchdog run on, the next one adopts them
#   boot.sh restart-t3         restart T3 now, then wait until it answers (exit 1 if it doesn't)
#   boot.sh restart-watchdog   restart the watchdog now
#   boot.sh status             one JSON line: what runs, and whether T3 answers
#
# Each program runs in its own session, apart from the supervisor's, so a new supervisor (an
# upgrade of this file) takes over the running ones by their pidfiles instead of restarting them.
set -euo pipefail

DIR=/root/.a3dock
T3=/root/.local/bin/t3
T3_PORT=3773
LOCK="$DIR/boot.lock"
export HOME=/root
export PATH="/root/.local/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin"
[ ! -x /root/.a3dock/node/bin/node ] || export PATH="/root/.a3dock/node/bin:$PATH"
# Programs' own logs are capped here, checked as they run; T3 keeps its real logs in its userdata.
LOG_CAP_BYTES=$((20 * 1024 * 1024))

log() { printf '%s %s\n' "$(date -u +%FT%TZ)" "$*"; }

# pid of a program from its pidfile, if that process still runs that program.
running_pid() {
  local name="$1" pattern="$2" pid
  pid="$(cat "$DIR/$name.pid" 2>/dev/null || true)"
  [ -n "$pid" ] && kill -0 "$pid" 2>/dev/null || return 1
  tr '\0' ' ' <"/proc/$pid/cmdline" 2>/dev/null | grep -q -- "$pattern" || return 1
  echo "$pid"
}

t3_answers() { curl -sf -o /dev/null --max-time 3 "http://127.0.0.1:$T3_PORT/.well-known/t3/environment"; }

cap_log() {
  local f="$1"
  if [ "$(stat -c %s "$f" 2>/dev/null || echo 0)" -gt "$LOG_CAP_BYTES" ]; then
    # Copy then truncate: the program keeps writing to the same (O_APPEND) file.
    cp -f "$f" "$f.1" && : >"$f"
  fi
}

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

# respawn NAME PATTERN READY CMD...: keeps CMD running. READY is a command that says whether it
# may start (its files exist). Backs off 2 s doubling to 60 s while it keeps dying early; a
# restart asked for (NAME.restart) skips the wait.
respawn() {
  local name="$1" pattern="$2" ready="$3"
  shift 3
  # Nothing may end this loop: a failed write (a full disk) is retried on the next round.
  set +e
  local backoff=2 pid started
  while :; do
    if pid="$(running_pid "$name" "$pattern")"; then
      log "$name: adopted pid $pid"
    else
      until $ready; do sleep 5; done
      rm -f "$DIR/$name.restart"
      cap_log "$DIR/$name.log"
      # Not fd 9: a program holding the supervisor's lock would keep the next one from starting.
      if [ "$name" = t3 ] && [ -r "$DIR/developer.env" ]; then
        (. "$DIR/developer.env"; exec setsid "$@") </dev/null >>"$DIR/$name.log" 2>&1 9>&- &
      else
        setsid "$@" </dev/null >>"$DIR/$name.log" 2>&1 9>&- &
      fi
      pid=$!
      echo "$pid" >"$DIR/$name.pid"
      log "$name: started pid $pid"
    fi
    started=$SECONDS
    while kill -0 "$pid" 2>/dev/null && [ ! -e "$DIR/$name.restart" ]; do
      sleep 1
      [ $((SECONDS % 60)) != 0 ] || cap_log "$DIR/$name.log"
    done
    if [ -e "$DIR/$name.restart" ]; then
      stop_pid "$pid"
      log "$name: restarted on request"
      backoff=2
      continue
    fi
    # Reap it if it was ours; an adopted one is no child of this shell.
    wait "$pid" 2>/dev/null || true
    log "$name: exited after $((SECONDS - started))s"
    if [ $((SECONDS - started)) -ge 60 ]; then backoff=2; fi
    sleep "$backoff"
    backoff=$((backoff * 2 > 60 ? 60 : backoff * 2))
  done
}

# TERM, then KILL after 10 s, of the program's whole session.
stop_pid() {
  local pid="$1"
  kill -TERM -- "-$pid" 2>/dev/null || kill -TERM "$pid" 2>/dev/null || true
  for _ in $(seq 1 100); do
    kill -0 "$pid" 2>/dev/null || return 0
    sleep 0.1
  done
  kill -KILL -- "-$pid" 2>/dev/null || kill -KILL "$pid" 2>/dev/null || true
}

t3_ready() { [ -x "$T3" ]; }
watchdog_ready() { [ -f "$DIR/config.json" ] && [ -f "$DIR/watchdog.mjs" ]; }

run() {
  mkdir -p "$DIR"
  exec 9>"$LOCK"
  if ! flock -n 9; then
    log "supervisor already running"
    exit 0
  fi
  echo $$ >"$DIR/boot.pid"
  local bind=0.0.0.0
  if [ -s "$DIR/provider" ]; then
    bind=127.0.0.1
    if [ "$(cat "$DIR/provider")" = instabox ] && [ -r /etc/profile.d/zz-instabox-secrets.sh ]; then
      . /etc/profile.d/zz-instabox-secrets.sh
    fi
    respawn gateway "gateway.mjs" watchdog_ready node --no-warnings "$DIR/gateway.mjs" &
  else
    save_agent37_env
  fi
  log "supervisor $$ up"
  cd /root
  respawn t3 "t3 serve" t3_ready "$T3" serve --no-browser --host "$bind" --port "$T3_PORT" &
  respawn watchdog "watchdog.mjs" watchdog_ready node --no-warnings "$DIR/watchdog.mjs" &
  wait
}

start() {
  mkdir -p "$DIR"
  chmod 700 "$DIR"
  if supervisor_pid >/dev/null; then return 0; fi
  # The loops are this script's children; their own programs are setsid'd apart from them.
  setsid "$DIR/boot.sh" run </dev/null >>"$DIR/boot.log" 2>&1 &
  for _ in $(seq 1 50); do
    supervisor_pid >/dev/null && return 0
    sleep 0.1
  done
  echo "the A3Dock supervisor did not start; see $DIR/boot.log" >&2
  return 1
}

# The supervisor holds the lock for its whole life.
supervisor_pid() {
  local pid
  pid="$(cat "$DIR/boot.pid" 2>/dev/null || true)"
  [ -n "$pid" ] && kill -0 "$pid" 2>/dev/null || return 1
  ! flock -n "$LOCK" true 2>/dev/null || return 1
  echo "$pid"
}

stop_supervisor() {
  local pid
  pid="$(supervisor_pid)" || return 0
  # Its session holds the loops, not the programs.
  kill -TERM -- "-$pid" 2>/dev/null || kill -TERM "$pid" 2>/dev/null || true
  for _ in $(seq 1 50); do
    flock -n "$LOCK" true 2>/dev/null && return 0
    sleep 0.1
  done
  echo "the A3Dock supervisor did not stop" >&2
  return 1
}

restart() {
  local name="$1"
  start
  touch "$DIR/$name.restart"
  # The loop sees it within a second, stops the program and starts it again.
  for _ in $(seq 1 300); do
    [ -e "$DIR/$name.restart" ] || break
    sleep 0.1
  done
  [ ! -e "$DIR/$name.restart" ] || { echo "the $name loop did not restart it" >&2; return 1; }
}

restart_t3() {
  restart t3
  wait_t3 120
}

wait_t3() {
  for _ in $(seq 1 $(($1 * 2))); do
    t3_answers && return 0
    sleep 0.5
  done
  echo "T3 did not answer on port $T3_PORT; last lines of $DIR/t3.log:" >&2
  tail -n 30 "$DIR/t3.log" >&2 || true
  return 1
}

status() {
  local sup t3 wd up=false
  sup="$(supervisor_pid || echo null)"
  t3="$(running_pid t3 "t3 serve" || echo null)"
  wd="$(running_pid watchdog "watchdog.mjs" || echo null)"
  ! t3_answers || up=true
  printf '{"supervisor":%s,"t3":%s,"t3Answers":%s,"watchdog":%s}\n' "$sup" "$t3" "$up" "$wd"
}

case "${1:-}" in
  start) start ;;
  run) run ;;
  stop-supervisor) stop_supervisor ;;
  restart-t3) restart_t3 ;;
  restart-watchdog) restart watchdog ;;
  restart-gateway) restart gateway ;;
  wait-t3) wait_t3 "${2:-120}" ;;
  status) status ;;
  *)
    echo "usage: boot.sh start|run|stop-supervisor|restart-t3|restart-watchdog|wait-t3 [secs]|status" >&2
    exit 2
    ;;
esac
