#!/usr/bin/env bash
# Minimal images need Bash, coreutils, util-linux and a Node runtime with node:sqlite.
# Install the runtime under the app's own directory, leaving system Node untouched.
set -euo pipefail
export HOME=/root
export PATH="/root/.a3dock/node/bin:/root/.local/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin"
dir="$HOME/.a3dock"
mkdir -p "$dir"
chmod 700 "$dir"
if ! (command -v curl && command -v flock && command -v git && command -v setsid &&
      command -v xz && command -v tar && command -v ps && command -v ssh-keygen && command -v script) >/dev/null; then
  if command -v apt-get >/dev/null; then
    export DEBIAN_FRONTEND=noninteractive
    apt-get update -qq
    apt-get install -y -qq --no-install-recommends ca-certificates curl util-linux git xz-utils tar procps openssh-client
  elif command -v dnf >/dev/null; then
    dnf install -y -q ca-certificates curl-minimal util-linux git xz tar procps-ng openssh-clients
  else
    echo "Choose a Debian, Ubuntu or RPM-based Linux image with curl, git and util-linux." >&2
    exit 1
  fi
fi
if ! node --no-warnings -e 'require("node:sqlite"); if (!globalThis.WebSocket) process.exit(1)' 2>/dev/null; then
  case "$(uname -m)" in
    x86_64) arch=x64 ;;
    aarch64|arm64) arch=arm64 ;;
    *) echo "Choose an x86-64 or ARM64 Linux image." >&2; exit 1 ;;
  esac
  folder="$(mktemp -d)"
  trap 'rm -rf "$folder"' EXIT
  cd "$folder"
  base=https://nodejs.org/dist/latest-v24.x
  curl -fsSL "$base/SHASUMS256.txt" -o checksums
  package="$(awk -v tail="-linux-$arch.tar.xz" 'index($2,tail) {print $2; exit}' checksums)"
  [[ "$package" =~ ^node-v24\.[0-9]+\.[0-9]+-linux-(arm64|x64)\.tar\.xz$ ]]
  curl -fsSL "$base/$package" -o "$package"
  awk -v name="$package" '$2==name' checksums | sha256sum -c -
  mkdir -p "$dir/node"
  tar -xJf "$package" --strip-components=1 -C "$dir/node"
  node --no-warnings -e 'require("node:sqlite")'
fi
