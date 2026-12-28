#!/usr/bin/env bash
# ttyd is only started for an explicit Open Terminal. Its socket stays in a private
# directory. No login service or externally reachable terminal port is installed.
set -euo pipefail
umask 077
cd /root
dir=/root/.a3dock
export PATH="$dir/node/bin:/root/.local/bin:$PATH"
exe="$dir/ttyd-1.7.7"
socket="$dir/terminal.sock"
case "$(uname -m)" in
  x86_64) arch=x86_64 digest=8a217c968aba172e0dbf3f34447218dc015bc4d5e59bf51db2f2cd12b7be4f55 ;;
  aarch64|arm64) arch=aarch64 digest=b38acadd89d1d396a0f5649aa52c539edbad07f4bc7348b27b4f4b7219dd4165 ;;
  *) echo 'A terminal needs an x86-64 or ARM64 Linux image.' >&2; exit 1 ;;
esac
exec 9>"$dir/terminal.lock"
if ! flock -n 9; then
  if curl -fsS --unix-socket "$socket" http://localhost/ >/dev/null 2>&1; then exit 0; fi
  echo 'A terminal is starting. Try again in a moment.' >&2
  exit 1
fi
if ! printf '%s  %s\n' "$digest" "$exe" | sha256sum -c --status 2>/dev/null; then
  tmp="$(mktemp "$dir/ttyd.XXXXXXXX")"
  trap 'rm -f "$tmp"' EXIT
  curl -fsSL --proto '=https' "https://github.com/tsl0922/ttyd/releases/download/1.7.7/ttyd.$arch" -o "$tmp"
  printf '%s  %s\n' "$digest" "$tmp" | sha256sum -c --status
  chmod 700 "$tmp"
  mv "$tmp" "$exe"
fi
rm -f "$socket" "$dir/terminal.attached"
# ttyd --once exits when its client disconnects, but can wait indefinitely if
# the browser never opens. Bound that wait so it cannot keep a draft billing.
setsid bash -c '
  cd "$1"
  timeout 12h "$2" -i "$3" -o -W -m 1 bash -c "touch /root/.a3dock/terminal.attached; cd /root; exec bash -l" &
  server=$!
  trap "kill -TERM $server 2>/dev/null || true" TERM INT
  for _ in {1..120}; do
    if [ -f terminal.attached ]; then break; fi
    kill -0 "$server" 2>/dev/null || exit 0
    sleep 1
  done
  if [ ! -f terminal.attached ]; then kill -TERM "$server" 2>/dev/null || true; fi
  wait "$server"
' -- "$dir" "$exe" "$socket" </dev/null >/dev/null 2>&1 &
pid=$!
for _ in {1..100}; do
  if curl -fsS --unix-socket "$socket" http://localhost/ >/dev/null 2>&1; then exit 0; fi
  kill -0 "$pid" 2>/dev/null || break
  sleep .1
done
echo 'Could not open the private terminal socket.' >&2
exit 1
