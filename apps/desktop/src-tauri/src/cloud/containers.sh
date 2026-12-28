#!/usr/bin/env bash
# Run on the SSH host. Never pass through a raw container name, image ID,
# environment, host mount or host socket from the webview.
set -euo pipefail
if command -v docker >/dev/null; then engine=docker
elif command -v podman >/dev/null; then engine=podman
else echo "Install Docker or Podman on the SSH host to run isolated machines." >&2; exit 1
fi
owner="$1" action="$2" name="${3:-}"
[[ "$owner" =~ ^[a-f0-9]{16}$ ]] || exit 2
label="dev.a3dock.owner=$owner"
machine_name() { [[ "$1" =~ ^a3dock-(base-)?[0-9a-z]{16}$ ]]; }
# Inspect only owned records, and only the fields the desktop needs. Using the
# immutable ID below prevents a name reuse race with another host process.
lookup() {
  local row
  machine_name "$name" || exit 2
  row="$("$engine" ps -a --no-trunc --filter "label=$label" --format '{{.ID}} {{.Names}}')" || exit 1
  id="$(awk -v n="$name" '$2 == n {print $1}' <<<"$row")"
  if [ -z "$id" ]; then return 3; fi
  [[ "$id" =~ ^[a-f0-9]{64}$ ]] || exit 2
}
case "$action" in
  check) "$engine" info >/dev/null ;;
  list)
    ids="$("$engine" ps -a -q --no-trunc --filter "label=$label")"
    if [ -n "$ids" ]; then
      handles=()
      while IFS= read -r handle; do
        [[ "$handle" =~ ^[a-f0-9]{64}$ ]] || exit 2
        handles+=("$handle")
      done <<<"$ids"
      "$engine" inspect --format '{{.Name}} {{.State.Status}} {{.HostConfig.NanoCpus}} {{.HostConfig.Memory}}' "${handles[@]}"
    fi
    ;;
  create)
    machine_name "$name" || exit 2
    [[ "$4" =~ ^(2|4)$ && "$5" =~ ^(4|8)$ ]] || exit 2
    image="$6"
    if [ "$image" != "node:24-bookworm" ]; then
      [[ "$image" =~ ^sha256:[0-9a-f]{64}$ ]] || exit 2
      [ "$("$engine" image inspect --format '{{index .Config.Labels "dev.a3dock.owner"}}' "$image")" = "$owner" ] || exit 2
    fi
    "$engine" run -d --init --name "$name" --label "$label" --cpus "$4" --memory "${5}g" --memory-swap "${5}g" \
      --publish 127.0.0.1::3777 --user 0 --workdir /root --entrypoint /bin/sleep "$image" infinity
    ;;
  delete)
    if lookup; then "$engine" rm -f "$id"; else [ "$?" = 3 ]; fi
    ;;
  *)
    lookup
    case "$action" in
      start) "$engine" start "$id" ;;
      sleep) "$engine" stop --time 30 "$id" ;;
      snapshot) "$engine" commit --pause=true "$id" ;;
      port) "$engine" port "$id" 3777/tcp ;;
      resize)
        [[ "$4" =~ ^(2|4)$ && "$5" =~ ^(4|8)$ ]] || exit 2
        "$engine" update --cpus "$4" --memory "${5}g" --memory-swap "${5}g" "$id" >/dev/null
        "$engine" inspect --format '{{.HostConfig.NanoCpus}} {{.HostConfig.Memory}}' "$id"
        ;;
      exec) exec "$engine" exec -i --user 0 --workdir /root --env HOME=/root "$id" bash -s ;;
      *) exit 2 ;;
    esac
    ;;
esac
