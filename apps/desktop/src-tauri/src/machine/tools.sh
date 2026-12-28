#!/usr/bin/env bash
# A3Dock tools, installed as /root/.a3dock/tools.sh on base env VMs and machines. The laptop app runs
# these over Agent37's exec, which runs `sh` with no TTY, no stdin and a 900 s limit: anything
# long or interactive runs as a job (see `job`). docs/vm-protocol.md is the contract.
#
#   tools.sh install gh|claude|codex|ssh-keygen...   idempotent; prints {"<tool>":"<version>",...}
#   tools.sh status                                   one JSON line: what is installed and signed in
#   tools.sh ssh-key [title]                          ~/.ssh/id_ed25519, added to GitHub; one JSON line
#   tools.sh login gh|claude|codex|codex-device|connect   a vendor sign-in, as a job (A3DOCK_* lines)
#   tools.sh job NAME CMD...                          runs `tools.sh CMD...` as job NAME (background exec)
#   tools.sh job-read NAME OFFSET                     one JSON line: the job's output from OFFSET, and its exit
#   tools.sh job-stop NAME                            ends the job and everything it started
#   tools.sh stage-t3 VERSION                         downloads T3 VERSION beside the running one
#   tools.sh ensure-profile                           ~/.local/bin on login shells' PATH
set -euo pipefail

export HOME=/root
export PATH="/root/.local/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin"
[ ! -x /root/.a3dock/node/bin/node ] || export PATH="/root/.a3dock/node/bin:$PATH"
DIR=/root/.a3dock
if [ "${1:-}" != install ] && [ -r "$DIR/developer.env" ]; then . "$DIR/developer.env"; fi
JOBS="$DIR/jobs"
# Where a login's localhost callback is reachable from Agent37's edge while it runs.
RELAY_PORT=3776

die() { echo "$*" >&2; exit 1; }
json() { node -e 'process.stdout.write(JSON.stringify(JSON.parse(process.argv[1])) + "\n")' "$1"; }

# --- install --------------------------------------------------------------------------------

# GitHub CLI from its release tarball: no apt repo to add, ~1 s. /usr/local/bin is on every PATH,
# exec's `sh` included, and persists across boots and snapshots (the VM's overlay root).
install_gh() {
  command -v gh >/dev/null && return
  local tag d arch
  case "$(uname -m)" in
    x86_64) arch=amd64 ;;
    aarch64|arm64) arch=arm64 ;;
    *) die "GitHub CLI needs x86-64 or ARM64" ;;
  esac
  tag="$(curl -fsSI https://github.com/cli/cli/releases/latest | tr -d '\r' | sed -n 's|^location: .*/tag/v\([0-9.]*\)$|\1|ip')"
  [ -n "$tag" ] || die "could not find the latest GitHub CLI release"
  d="$(mktemp -d)"
  curl -fsSL "https://github.com/cli/cli/releases/download/v$tag/gh_${tag}_linux_$arch.tar.gz" | tar -xz -C "$d"
  install -m 755 "$d/gh_${tag}_linux_$arch/bin/gh" /usr/local/bin/gh
  rm -rf "$d"
}

# Claude Code's native installer: ~/.local/bin/claude, which updates itself.
install_claude() {
  command -v claude >/dev/null && return
  curl -fsSL https://claude.ai/install.sh | bash >"$DIR/install-claude.log" 2>&1 ||
    { tail -n 20 "$DIR/install-claude.log" >&2; die "Claude Code install failed"; }
}

# Codex's standalone installer (its README's first choice; no npm): ~/.local/bin/codex.
install_codex() {
  command -v codex >/dev/null && return
  curl -fsSL https://chatgpt.com/codex/install.sh | sh >"$DIR/install-codex.log" 2>&1 ||
    { tail -n 20 "$DIR/install-codex.log" >&2; die "Codex install failed"; }
}

# openssh-client, from Ubuntu: the image has none (sshd is Agent37's own). The package lists are
# dropped after, so a snapshot of the base env doesn't carry 50 MB of them.
install_ssh_keygen() {
  command -v ssh-keygen >/dev/null && return
  if command -v dnf >/dev/null; then
    dnf install -y -q openssh-clients >"$DIR/install-ssh.log" 2>&1 || die "openssh-clients install failed"
    return
  fi
  apt-get update -qq >"$DIR/install-ssh.log" 2>&1 &&
    DEBIAN_FRONTEND=noninteractive apt-get install -y -qq --no-install-recommends openssh-client >>"$DIR/install-ssh.log" 2>&1 ||
    { tail -n 20 "$DIR/install-ssh.log" >&2; die "openssh-client install failed"; }
  rm -rf /var/lib/apt/lists/*
}

version_of() {
  case "$1" in
    gh) gh --version 2>/dev/null | sed -n '1s/^gh version \([^ ]*\).*/\1/p' ;;
    claude) claude --version 2>/dev/null | sed -n '1s/^\([^ ]*\).*/\1/p' ;;
    codex) codex --version 2>/dev/null | sed -n '1s/^codex-cli \(.*\)$/\1/p' ;;
    ssh-keygen) dpkg-query -W -f '${Version}' openssh-client 2>/dev/null || rpm -q openssh-clients 2>/dev/null || printf 'installed' ;;
  esac
}

cmd_install() {
  [ $# -gt 0 ] || die "usage: tools.sh install gh|claude|codex|ssh-keygen..."
  mkdir -p "$DIR"
  ensure_profile
  local tool out="{"
  for tool in "$@"; do
    case "$tool" in
      gh) install_gh ;;
      claude) install_claude ;;
      codex) install_codex ;;
      ssh-keygen) install_ssh_keygen ;;
      *) die "unknown tool: $tool" ;;
    esac
    out+="\"$tool\":\"$(version_of "$tool")\","
  done
  json "${out%,}}"
}

# Login shells (SSH) get ~/.local/bin, where claude and codex live. Codex's installer adds its own
# block too; this one is A3Dock's, kept once.
ensure_profile() {
  local line='export PATH="$HOME/.local/bin:$PATH" # a3dock'
  grep -qxF "$line" /root/.profile 2>/dev/null || printf '%s\n' "$line" >>/root/.profile
}

# --- status ---------------------------------------------------------------------------------

# Each check is local and quick, except GitHub's (one API call for the account's SSH keys).
cmd_status() {
  local gh_json='null' claude_json='null' codex_out='' codex_code=1 keys='null' pub=''
  if command -v gh >/dev/null; then
    gh_json="$(gh auth status --hostname github.com --json hosts 2>/dev/null || echo null)"
  fi
  [ -f /root/.ssh/id_ed25519.pub ] && pub="$(cat /root/.ssh/id_ed25519.pub)"
  if [ -n "$pub" ] && gh auth status --hostname github.com >/dev/null 2>&1; then
    keys="$(gh api user/keys 2>/dev/null || echo null)"
  fi
  if command -v claude >/dev/null; then
    claude_json="$(claude auth status --json 2>/dev/null || true)"
    [ -n "$claude_json" ] || claude_json=null
  fi
  if command -v codex >/dev/null; then
    codex_out="$(codex login status 2>&1)" && codex_code=0 || codex_code=$?
  fi
  GH="$gh_json" CLAUDE="$claude_json" CODEX_OUT="$codex_out" CODEX_CODE="$codex_code" KEYS="$keys" PUB="$pub" \
    INSTALLED="$(for t in gh claude codex ssh-keygen; do command -v "$t" >/dev/null && echo "$t"; done)" node -e '
    const e = process.env, parse = (s) => { try { return JSON.parse(s); } catch { return null; } };
    const installed = new Set(e.INSTALLED.split("\n"));
    const gh = parse(e.GH)?.hosts?.["github.com"]?.find((h) => h.active) ?? null;
    const claude = parse(e.CLAUDE);
    const pub = e.PUB.trim().split(/\s+/);
    const keys = parse(e.KEYS);
    console.log(JSON.stringify({
      gh: {
        installed: installed.has("gh"),
        signedIn: gh?.state === "success",
        account: gh?.login ?? null,
        // gh ssh-key add needs admin:public_key (or write:public_key).
        scopes: gh?.scopes ? gh.scopes.split(",").map((s) => s.replace(/\x27/g, "").trim()).filter(Boolean) : [],
      },
      ssh: {
        installed: installed.has("ssh-keygen"),
        key: pub.length >= 2,
        publicKey: pub.length >= 2 ? pub.slice(0, 2).join(" ") : null,
        // null: unknown (no key, gh signed out, or GitHub did not answer).
        onGitHub: Array.isArray(keys) && pub.length >= 2 ? keys.some((k) => k.key?.split(/\s+/)[1] === pub[1]) : null,
      },
      claude: {
        installed: installed.has("claude"),
        signedIn: claude?.loggedIn === true,
        account: claude?.email ?? claude?.account?.email ?? null,
        method: claude?.loggedIn ? claude.authMethod ?? null : null,
      },
      codex: {
        installed: installed.has("codex"),
        // `codex login status` exits 0 only when signed in: "Logged in using ChatGPT", "... an API key".
        signedIn: installed.has("codex") && e.CODEX_CODE === "0",
        method: e.CODEX_CODE === "0" ? (e.CODEX_OUT.match(/Logged in using (.+)/)?.[1]?.trim() ?? null) : null,
      },
    }));
  '
}

# --- ssh-key --------------------------------------------------------------------------------

# A key for git over SSH, added to the signed-in GitHub account, and GitHub's host keys from its
# API (over HTTPS, so not trusted on first use). Idempotent.
cmd_ssh_key() {
  local title="${1:-A3Dock base env}" added=false pub
  command -v ssh-keygen >/dev/null || die "ssh-keygen is not installed: run tools.sh install ssh-keygen"
  gh auth status --hostname github.com >/dev/null 2>&1 || die "GitHub CLI is not signed in"
  mkdir -p /root/.ssh
  chmod 700 /root/.ssh
  [ -f /root/.ssh/id_ed25519 ] || ssh-keygen -q -t ed25519 -N '' -C "$title" -f /root/.ssh/id_ed25519
  pub="$(cut -d' ' -f1,2 /root/.ssh/id_ed25519.pub)"
  if ! gh api user/keys --jq '.[].key' | cut -d' ' -f1,2 | grep -qxF "$pub"; then
    gh ssh-key add /root/.ssh/id_ed25519.pub --title "$title" >/dev/null ||
      die "adding the key to GitHub failed (the GitHub sign-in needs the admin:public_key scope)"
    added=true
  fi
  local hosts
  hosts="$(gh api meta --jq '.ssh_keys[]' | sed 's/^/github.com /')"
  [ -n "$hosts" ] || die "GitHub sent no host keys"
  touch /root/.ssh/known_hosts
  while IFS= read -r line; do
    grep -qxF "$line" /root/.ssh/known_hosts || printf '%s\n' "$line" >>/root/.ssh/known_hosts
  done <<<"$hosts"
  json "{\"publicKey\":\"$pub\",\"added\":$added}"
}

# --- login ----------------------------------------------------------------------------------

# Prints, as the login goes, lines the app parses (anything else is the vendor's own output, in
# the job log only):
#   A3DOCK_URL <url>         the page to open in the browser
#   A3DOCK_CODE <code>       a code to show beside it (device logins)
#   A3DOCK_CALLBACK <port>   the login's own server on 127.0.0.1:<port> waits for the browser's redirect
#   A3DOCK_RELAY <port>      ... and is reachable from the edge on 0.0.0.0:<port> while the login runs
#   A3DOCK_DONE              signed in (exit 0)
# The vendor's terminal output is in $JOBS/<login>.raw.
cmd_login() {
  local what="${1:-}"
  mkdir -p "$JOBS"
  valid_name "$what"
  # The vendor's output holds its sign-in address: gone when the login ends, or is stopped.
  # shellcheck disable=SC2064
  trap "rm -f '$JOBS/$what.raw' '$JOBS/$what.url' '$JOBS/$what.browser' '$JOBS/$what.in'" EXIT
  trap 'exit 143' TERM INT HUP
  case "$what" in
    gh) login_gh ;;
    claude) login_browser claude "claude auth login" ;;
    codex) login_browser codex "codex login" ;;
    codex-device) login_device codex-device "codex login --device-auth" 'https://auth\.openai\.com/codex/device' '^ *[A-Z0-9]{4}-[A-Z0-9]{4,6} *$' ;;
    connect) login_connect ;;
    *) die "usage: tools.sh login gh|claude|codex|codex-device|connect" ;;
  esac
  echo A3DOCK_DONE
}

strip_ansi() { sed -E 's/\x1b\][^\x07\x1b]*(\x07|\x1b\\)//g; s/\x1b\[[0-9;?]*[A-Za-z]//g; s/\r//g'; }

# GitHub's device flow: no callback. gh uses SSH for git (`tools.sh ssh-key` adds the key, so
# admin:public_key); `setup-git` still makes gh git's credential helper for HTTPS remotes.
login_gh() {
  command -v gh >/dev/null || die "GitHub CLI is not installed"
  login_device gh "gh auth login --hostname github.com --git-protocol ssh --web --scopes admin:public_key" \
    'https://github\.com/login/device' 'one-time code: [A-Z0-9]{4}-[A-Z0-9]{4}'
  gh auth setup-git --hostname github.com
}

# login_device NAME COMMAND URL_RE CODE_RE: runs COMMAND, prints the first URL and code its output
# shows, then waits for it.
login_device() {
  local name="$1" command="$2" url_re="$3" code_re="$4" raw="$JOBS/$1.raw" pid url='' code=''
  # No terminal: with one, gh waits for Enter before it polls GitHub.
  bash -c "$command" </dev/null >"$raw" 2>&1 &
  pid=$!
  while kill -0 "$pid" 2>/dev/null && { [ -z "$url" ] || [ -z "$code" ]; }; do
    sleep 0.3
    [ -n "$url" ] || { url="$(strip_ansi <"$raw" | grep -oE "$url_re[^ ]*" | head -n1 || true)"; [ -z "$url" ] || echo "A3DOCK_URL $url"; }
    [ -n "$code" ] || { code="$(strip_ansi <"$raw" | grep -oE "$code_re" | grep -oE '[A-Z0-9]{4}-[A-Z0-9]{4,6}' | head -n1 || true)"; [ -z "$code" ] || echo "A3DOCK_CODE $code"; }
  done
  wait_login "$pid" "$raw"
}

# A login that hands its page (with a localhost redirect) to $BROWSER: the hook passes it here
# through a fifo. The page's redirect lands on the CLI's own server on the VM;
# a relay makes that reachable through the edge for the app to forward a laptop port to.
login_browser() {
  local name="$1" command="$2" raw="$JOBS/$1.raw" fifo="$JOBS/$1.url" hook="$JOBS/$1.browser" pid url port relay=''
  command -v "${command%% *}" >/dev/null || die "${command%% *} is not installed"
  rm -f "$fifo"
  mkfifo "$fifo"
  printf '#!/bin/sh\nprintf "%%s\\n" "$1" > %s\n' "$fifo" >"$hook"
  chmod 700 "$hook"
  : >"$raw"
  BROWSER="$hook" script -qfec "$command" "$raw" </dev/null >/dev/null 2>&1 &
  pid=$!
  exec 3<>"$fifo"
  url=''
  until read -r -t 1 -u 3 url; do kill -0 "$pid" 2>/dev/null || break; done
  exec 3>&-
  if [ -n "$url" ]; then
    echo "A3DOCK_URL $url"
    port="$(callback_port "$url")"
    if [ -n "$port" ]; then
      echo "A3DOCK_CALLBACK $port"
      relay_to "$port" &
      relay=$!
      echo "A3DOCK_RELAY $RELAY_PORT"
    fi
  fi
  local status=0
  wait_login "$pid" "$raw" || status=$?
  [ -z "$relay" ] || kill "$relay" 2>/dev/null || true
  return "$status"
}

# The port of the page's redirect_uri=http://localhost:<port>/... (or 127.0.0.1).
callback_port() {
  node -e '
    try {
      const r = new URL(new URL(process.argv[1]).searchParams.get("redirect_uri"));
      if (["localhost", "127.0.0.1"].includes(r.hostname) && r.port) console.log(r.port);
    } catch {}' "$1"
}

# 0.0.0.0:RELAY_PORT -> 127.0.0.1:PORT, for as long as the login runs.
relay_to() {
  exec node -e '
    const net = require("net"), port = Number(process.argv[1]);
    net.createServer((c) => {
      const u = net.connect(port, "127.0.0.1");
      c.pipe(u).pipe(c);
      c.on("error", () => u.destroy());
      u.on("error", () => c.destroy());
    }).listen(Number(process.argv[2]), require("fs").existsSync("/root/.a3dock/provider") ? "127.0.0.1" : "0.0.0.0");' "$1" "$RELAY_PORT"
}

# Waits for the login's `script`; on failure prints the end of its output as the reason.
wait_login() {
  local pid="$1" raw="$2"
  if ! wait "$pid"; then
    strip_ansi <"$raw" | sed '/^Script \(started\|done\) on /d; /^[[:space:]]*$/d' | tail -n 5 >&2
    return 1
  fi
}

# T3 Connect: `t3 connect link` signs in (a device code) and marks T3 Connect on for T3's next
# start. The first time it asks to download T3's relay client (cloudflared): answered yes. Then
# the app restarts T3 (boot.sh restart-t3), which starts the tunnel itself.
login_connect() {
  local t3=/root/.local/bin/t3 raw="$JOBS/connect.raw" pid url='' code='' answered=0
  [ -x "$t3" ] || die "T3 is not installed"
  : >"$raw"
  # The relay client prompt reads a terminal: `script` gives it one, fed from this fifo.
  rm -f "$JOBS/connect.in"
  mkfifo "$JOBS/connect.in"
  exec 4<>"$JOBS/connect.in"
  script -qfec "$t3 connect link --headless" "$raw" <&4 >/dev/null 2>&1 &
  pid=$!
  while kill -0 "$pid" 2>/dev/null && { [ -z "$url" ] || [ -z "$code" ]; }; do
    sleep 0.3
    if [ "$answered" = 0 ] && strip_ansi <"$raw" | grep -q 'relay client is required.*(y/N)'; then
      printf 'y\r' >&4
      answered=1
    fi
    [ -n "$url" ] || { url="$(strip_ansi <"$raw" | grep -oE 'https://accounts\.t3\.codes/device[^ ]*' | head -n1 || true)"; [ -z "$url" ] || echo "A3DOCK_URL $url"; }
    [ -n "$code" ] || { code="$(strip_ansi <"$raw" | sed -n 's/^Code: \([A-Z0-9-]*\).*/\1/p' | head -n1)"; [ -z "$code" ] || echo "A3DOCK_CODE $code"; }
  done
  local status=0
  wait_login "$pid" "$raw" || status=$?
  exec 4>&-
  rm -f "$JOBS/connect.in"
  return "$status"
}

# --- jobs -----------------------------------------------------------------------------------

# Start with a background exec:  {"command":"/root/.a3dock/tools.sh job NAME login claude","background":true}
# Output (stdout and stderr) goes to $JOBS/NAME.log; the exit code to $JOBS/NAME.exit when it ends.
cmd_job() {
  local name="$1"
  shift
  valid_name "$name"
  mkdir -p "$JOBS"
  cmd_job_stop "$name" >/dev/null 2>&1 || true
  rm -f "$JOBS/$name.exit"
  : >"$JOBS/$name.log"
  # Its own process group, so job-stop ends everything it started (the CLI, a relay).
  echo "$$" >"$JOBS/$name.pid"
  local status=0
  "$0" "$@" >>"$JOBS/$name.log" 2>&1 </dev/null || status=$?
  echo "$status" >"$JOBS/$name.exit.next"
  mv -f "$JOBS/$name.exit.next" "$JOBS/$name.exit"
  rm -f "$JOBS/$name.pid"
}

cmd_job_read() {
  local name="$1" offset="${2:-0}"
  valid_name "$name"
  [ -f "$JOBS/$name.log" ] || die "no job $name"
  # The exit first: output read after it is complete.
  local exit_code
  exit_code="$(cat "$JOBS/$name.exit" 2>/dev/null || echo null)"
  tail -c "+$((offset + 1))" "$JOBS/$name.log" | OFFSET="$offset" EXIT="$exit_code" node -e '
    const chunks = [];
    process.stdin.on("data", (c) => chunks.push(c)).on("end", () => {
      const buf = Buffer.concat(chunks);
      // Whole lines only, so an A3DOCK_ line is never split across reads.
      const end = process.env.EXIT === "null" ? buf.lastIndexOf(10) + 1 : buf.length;
      const exit = process.env.EXIT === "null" ? null : Number(process.env.EXIT);
      console.log(JSON.stringify({ next: Number(process.env.OFFSET) + end, text: buf.subarray(0, end).toString("utf8"), exit }));
    });'
}

cmd_job_stop() {
  local name="$1" pid
  valid_name "$name"
  pid="$(cat "$JOBS/$name.pid" 2>/dev/null || true)"
  [ -n "$pid" ] || return 0
  # Its whole tree: a CLI under `script` runs in a session of its own, and may outlive a TERM
  # to `script` (codex's login does), so whatever is left gets a KILL.
  local tree
  tree="$(descendants "$pid") $pid"
  kill -TERM $tree 2>/dev/null || true
  for _ in $(seq 1 20); do
    any_alive $tree || break
    sleep 0.1
  done
  kill -KILL $tree 2>/dev/null || true
  rm -f "$JOBS/$name.pid"
  # Killed, it writes no exit of its own.
  [ -f "$JOBS/$name.exit" ] || echo 143 >"$JOBS/$name.exit"
}

any_alive() {
  local p
  for p; do kill -0 "$p" 2>/dev/null && return 0; done
  return 1
}

# Every process under PID, deepest last.
descendants() {
  local children c
  children="$(ps -o pid= --ppid "$1" | tr -d ' ' || true)"
  for c in $children; do
    echo "$c"
    descendants "$c"
  done
}

valid_name() { [[ "$1" =~ ^[A-Za-z0-9._-]+$ ]] || die "bad job name: $1"; }

# --- T3 ---------------------------------------------------------------------------------------

# Downloads and unpacks T3 VERSION on a running machine without switching to it, so the wake that
# moves the machine there only switches and restarts T3. Its launcher goes to a folder of A3Dock's
# own: T3 removes a version no launcher points at when it starts. provision.sh drops it.
cmd_stage_t3() {
  local version="$1"
  [[ "$version" =~ ^[0-9A-Za-z.+-]+$ ]] || die "bad version: $version"
  # One staged version: another one (T3 Code updated twice between wakes) replaces it.
  [ ! -e "$DIR/staged/t3" ] || [ "$(cat "$DIR/staged/version" 2>/dev/null)" != "$version" ] || return 0
  rm -rf "$DIR/staged"
  set -o pipefail
  curl -fsSL https://t3.codes/install.sh | T3CODE_VERSION="$version" T3CODE_INSTALL_BIN_DIR="$DIR/staged" sh >"$DIR/stage.log" 2>&1 ||
    { tail -n 20 "$DIR/stage.log" >&2; die "downloading T3 $version failed"; }
  echo "$version" >"$DIR/staged/version"
}

case "${1:-}" in
  install) shift; cmd_install "$@" ;;
  status) cmd_status ;;
  ssh-key) shift; cmd_ssh_key "$@" ;;
  login) shift; cmd_login "$@" ;;
  job) shift; cmd_job "$@" ;;
  job-read) shift; cmd_job_read "$@" ;;
  job-stop) shift; cmd_job_stop "$@" ;;
  stage-t3) shift; cmd_stage_t3 "$@" ;;
  ensure-profile) ensure_profile ;;
  *) die "usage: tools.sh install|status|ssh-key|login|job|job-read|job-stop|stage-t3|ensure-profile" ;;
esac
