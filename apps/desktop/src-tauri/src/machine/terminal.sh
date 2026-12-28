#!/usr/bin/env bash
# ttyd is only started for an explicit Open Terminal. Its socket stays in a private
# directory. No login service or externally reachable terminal port is installed.
set -euo pipefail
umask 077
cd /root
dir=/root/.a3dock
export PATH="$dir/node/bin:/root/.local/bin:$PATH"
exe="$dir/ttyd-1.7.7"
session="$1" mode="$2" arg="${3:-}"
[[ "$session" =~ ^[a-z0-9]{16}$ ]] || exit 2
socket="$dir/terminal-$session.sock"
# Shared while any terminal lives. A save or unattended pause takes this
# exclusively, so a live setup session can never be baked into an image.
exec 9>"$dir/terminal.lock"
flock -s -n 9 || { echo 'The template is being saved.' >&2; exit 1; }
if [ "$mode" = attach ] && ! command -v tmux >/dev/null; then
  if command -v apt-get >/dev/null; then
    apt-get update -qq
    DEBIAN_FRONTEND=noninteractive apt-get install -y -qq --no-install-recommends tmux
  else
    dnf install -y -q tmux
  fi
fi
case "$(uname -m)" in
  x86_64) arch=x86_64 digest=8a217c968aba172e0dbf3f34447218dc015bc4d5e59bf51db2f2cd12b7be4f55 ;;
  aarch64|arm64) arch=aarch64 digest=b38acadd89d1d396a0f5649aa52c539edbad07f4bc7348b27b4f4b7219dd4165 ;;
  *) echo 'A terminal needs an x86-64 or ARM64 Linux image.' >&2; exit 1 ;;
esac
if ! printf '%s  %s\n' "$digest" "$exe" | sha256sum -c --status 2>/dev/null; then
  tmp="$(mktemp "$dir/ttyd.XXXXXXXX")"
  trap 'rm -f "$tmp"' EXIT
  curl -fsSL --proto '=https' "https://github.com/tsl0922/ttyd/releases/download/1.7.7/ttyd.$arch" -o "$tmp"
  printf '%s  %s\n' "$digest" "$tmp" | sha256sum -c --status
  chmod 700 "$tmp"
  mv "$tmp" "$exe"
fi
# Pass the requested command to the terminal child as one argument. It runs
# only after an authenticated user connects, never during a status poll.
read -r -d '' launch <<'SHELL' || true
touch "$1.attached"
cd /root
case "$2" in
  shell) exec bash -l ;;
  attach) exec tmux new-session -A -s "$3" ;;
  command) bash -lc "$3"; printf '\nExit code %s\n' "$?" ;;
  logs) tail -n 120 -F -- "/root/.a3dock/$3.log" ;;
  diagnostics)
    /root/.a3dock/boot.sh status
    uname -sm
    df -h /root
    free -h
    /root/.local/bin/t3 --version
    ;;
  *) exit 2 ;;
esac
exec bash -l
SHELL
setsid bash -c '
  socket="$2"
  timeout 12h "$1" -i "$socket" -o -W -m 1 bash -c "$3" -- "$socket" "$4" "$5" &
  server=$!
  trap "kill -TERM $server 2>/dev/null || true" TERM INT
  trap "rm -f -- \"$socket\" \"$socket.attached\"" EXIT
  for _ in {1..120}; do
    if [ -f "$socket.attached" ]; then break; fi
    kill -0 "$server" 2>/dev/null || exit 0
    sleep 1
  done
  if [ ! -f "$socket.attached" ]; then kill -TERM "$server" 2>/dev/null || true; fi
  wait "$server"
' -- "$exe" "$socket" "$launch" "$mode" "$arg" </dev/null >/dev/null 2>&1 &
pid=$!
for _ in {1..100}; do
  if curl -fsS --unix-socket "$socket" http://localhost/ >/dev/null 2>&1; then exit 0; fi
  kill -0 "$pid" 2>/dev/null || break
  sleep .1
done
echo 'Could not open the private terminal socket.' >&2
exit 1
