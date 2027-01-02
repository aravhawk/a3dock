# A3Dock

A3Dock manages remote [T3 Code](https://t3.codes) machines from the macOS menu bar. Run machines on several providers at once. Switch accounts without interrupting an agent, dropping a local connection or changing another account’s templates.

**Supported providers** include Agent37, Blaxel, Boat, Custom SSH / Hetzner, Daytona, E2B, Fly.io Sprites, InstaBox, Modal and Vercel Sandbox. The [provider guide](apps/desktop/docs/providers.md) covers setup, sleep behavior and billing for each.

## What you get

- **Machine management.** Create, pair, wake, pause and delete machines. A3Dock installs the matching T3 Code server, checks its health and keeps the local address stable across wakes.
- **Reusable setups.** Sign in to Claude, Codex and GitHub, configure SSH and save a private template. Sync the selected tools, packages and optional developer profile to other accounts without changing their defaults.
- **Credential sync.** Apply a saved profile to selected templates, account defaults or existing machines in one action. Choose API keys, a GitHub token, Git identity, SSH public access and per-machine signing keys.
- **Terminals and previews.** Open a shell, attach to a named tmux session, run a command, inspect service logs and diagnostics, or open a private dev server in the browser.
- **Project handoff.** Send a local project, its committed branch and matching `.env` files.
- **Outside MCP clients.** Give a machine's T3 MCP server a public URL and connect a remote MCP client to it with T3's OAuth sign-in. Every provider except Fly.io Sprites and Custom SSH.
- **Phone and browser access.** On Agent37 and Blaxel, pair T3 Code on your phone by QR code at the machine's own public address, with no T3 account. It wakes a sleeping machine. Daytona, Boat and InstaBox offer the same link while the machine is awake. On every provider, T3 Connect works too: A3Dock checks that devices really reach the machine, repairs a tunnel that didn't come back after a wake, and lists devices waiting for approval.
- **Sleep and capacity.** Choose a work profile, monitor storage, set idle and rate-limit sleep rules, and get a warning if the provider doesn’t confirm a pause. A message in T3 Code wakes a sleeping machine.
- **Spending controls.** Track daily and monthly costs, check the remaining budget and set limits for each account or machine. The panel distinguishes provider charges, estimates and prepaid balances.
- **Agent access.** Let local coding agents manage machines through the built-in MCP server. Each request can target a specific provider account.

## What it costs

You pay your providers directly. A3Dock defaults to three minutes of idle time before sleep. Disk, snapshot, plan and host charges can continue during sleep. Keep A3Dock running for wake requests, health checks, previews and spending controls. Local limits are best effort.

Providers differ in how they preserve a session, allocate resources and report costs. Work profiles adjust the VM, container, session or guest workload. A3Dock grows resizable home disks automatically, lets you add space to them, and warns when a fixed disk is nearly full. If a provider doesn’t report costs, enter an hourly rate for a local estimate. See the [provider matrix](apps/desktop/docs/providers.md#provider-matrix) before starting a machine.

## What you need

- A Mac with Apple Silicon. Linux is also supported for development.
- The [T3 Code desktop app](https://t3.codes).
- A supported cloud account or a Linux SSH host with a trusted host key, root or passwordless sudo, and Docker or Podman.

## Install

### From GitHub Releases

Download the Apple Silicon `.dmg` from [A3Dock on GitHub Releases](https://github.com/aravhawk/a3dock/releases/latest), open it, and drag the signed and notarized app into Applications. Open it from there and look for the menu bar icon.

The app checks for updates automatically at startup. Choose **Settings → Check for updates** to check manually. Review the version and release notes, then choose **Install & Relaunch** when ready.

### From CI

For a development build, download the `a3dock-macos-arm64` artifact from a successful [CI run](https://github.com/aravhawk/a3dock/actions/workflows/ci.yml). Unzip it and use the disk image or app archive. CI builds are ad hoc signed and lack Apple notarization. macOS may block them on first launch.

### From source

You need [Rust](https://rustup.rs) and [Bun](https://bun.sh). Linux also needs [Tauri's system packages](https://v2.tauri.app/start/prerequisites/#linux) (Debian/Ubuntu: `sudo apt install libwebkit2gtk-4.1-dev libayatana-appindicator3-dev librsvg2-dev libxdo-dev libssl-dev build-essential file`).

```sh
git clone https://github.com/aravhawk/a3dock && cd a3dock
bun install --frozen-lockfile
bun run build:desktop
```

The app lands in `apps/desktop/src-tauri/target/release/bundle/`: `macos/A3Dock.app` on macOS, `deb/` and `appimage/` on Linux.

### Agent install / setup prompt

Paste this into your coding agent to build A3Dock from source.

```text
Clone A3Dock, then check the prerequisites in CONTRIBUTING.md before building.

git clone git@github.com:aravhawk/a3dock.git
cd a3dock

bun install --frozen-lockfile
(cd apps/desktop && bun run build)
(cd apps/desktop/src-tauri && cargo clippy --all-targets)
(cd apps/desktop/src-tauri && cargo test --all-targets)
bun run build:desktop

Report each result and the path to the built app or installer.
```

If you used a development build under the previous name, reconnect your accounts in A3Dock. It uses separate local storage and machine tags. Check your provider dashboard for older machines that may still be billing.

## Usage

1. Open A3Dock in the menu bar and connect a provider. Use **Add provider** for another account.
2. In **Settings → Templates**, use a setup machine for a private image. Finish the sign-in checklist, close any setup terminal and save. For a tool and package list, choose **Portable template** to save without starting a machine.
3. Use **Sync credentials and keys** to enroll trusted destinations. **Sync template across accounts** copies the declared setup and can include that enrollment. Browser sessions, private SSH keys and arbitrary files stay in the original workspace.
4. Choose **New machine**, select your template and projects, and accept the backend in T3 Code. Check the destination before sending project files.
5. Open machine details for terminal options, previews, sign-ins and sizing. In **Settings**, configure sleep and spending or add the MCP server to Claude Code and Codex.

<img src="apps/desktop/docs/screenshots/picker-dark.png" alt="Choose a provider and compare sleep and session behavior" width="304"> <img src="apps/desktop/docs/screenshots/list-light.png" alt="Machine status, spending and account switching in light mode" width="304">

## Development

```sh
bun run dev           # menu bar app (Tauri)
bun --filter @a3dock/desktop dev   # the panel alone in a browser, on mock data
```

See the [release guide](apps/desktop/docs/releases.md), [architecture](apps/desktop/docs/architecture.md), [provider guide](apps/desktop/docs/providers.md) and [local checks](CONTRIBUTING.md).

## Credits and license

A3Dock is based on [paukraft/t3boat](https://github.com/paukraft/t3boat) by Pau Kraft. The [MIT license](LICENSE) preserves his copyright. The theme and UI components come from [T3 Code](https://github.com/pingdotgg/t3code/tree/a04b1b197514db7adea22b8011257e73ae47d1a0/apps/web/src) under [its MIT license](apps/desktop/src/components/ui/LICENSE).

Theo’s T3 ecosystem inspired the name. I used my own initial, A for Arav, in A3 so I wouldn’t step on his brand.

A3Dock is an independent open-source app. It is not affiliated with or endorsed by T3 Code or any supported sandbox provider.
