# t337

t337 adds remote machines to [T3 Code](https://t3.codes) from the macOS menu bar. Choose Agent37, Boat, InstaBox, Daytona, E2B, Fly.io Sprites, Blaxel, Modal or Vercel Sandbox, or attach a dedicated Linux host over SSH. The [provider guide](apps/desktop/docs/providers.md) covers accounts, VM requirements, idle charges and session limits.

Chat in T3 Code as usual. On providers that support sleep, a message wakes the machine. Some keep the running processes, others restart from disk. Check the picker before choosing a provider. Keep the app running for desktop-controlled sleep, wake, previews and spend checks.

t337 is a standalone open-source project originally based on [t3boat](https://github.com/paukraft/t3boat) by Pau Kraft. His MIT copyright and license are preserved in [LICENSE](LICENSE).

## What you get

- Connect multiple accounts, with credentials stored separately in macOS Keychain
- Sign in once on an Agent37 base env or in a provider's setup terminal. Install your own tools and save a template in a trusted workspace
- Provision selected API keys, Git identity, SSH public access and per-machine signing keys when machines launch
- Hand off a local project, its committed branch and matching `.env` files
- Open a terminal or preview a dev server through a local URL
- Adjust idle sleep, sleep during rate limits, and see warnings if a provider fails to confirm a pause
- T3 Connect, to reach a machine from your phone or browser
- Daily and monthly costs where available, optional estimates and spending limits
- Agent37 VM resizing, automatic disk growth and wallet balance
- An MCP server, so agents on your computer can manage machines

## What it costs

You pay the provider directly. Sleep can still incur disk, snapshot and plan charges. Limits in t337 are best effort. Check the [cost and capability table](apps/desktop/docs/providers.md#provider-matrix) before starting a machine.

For example, [Agent37](https://www.agent37.com) uses a prepaid wallet.

| | While awake | While asleep |
|---|---|---|
| Small VM (2 vCPU / 4 GB) | $0.015 per hour | – |
| Large VM (4 vCPU / 8 GB) | $0.030 per hour | – |
| Disk | $0.08 per GB a month | $0.08 per GB a month |
| Base env template | $0.08 per GB a month of what it holds | |

The default idle timer is 3 minutes. One small Agent37 machine awake 3 hours a day with a 10 GB disk comes to about $2.15 a month.

## What you need

- A Mac with Apple Silicon (Linux works for development)
- [T3 Code](https://t3.codes) desktop app
- A supported provider account or a dedicated Linux SSH host with a trusted host key and root or passwordless sudo

## Install

### From GitHub Releases

The first public release is pending. Once available, download the Apple Silicon `.dmg` from [GitHub Releases](https://github.com/aravhawk/t337/releases), open it, and drag the signed and notarized app into Applications. Open it from there and look for the menu bar icon.

The app checks for updates automatically at startup. Choose **Settings → Check for updates** to check manually. Review the version and release notes, then choose **Install & Relaunch** when ready.

### From CI

For a development build, download the `t337-macos-arm64` artifact from a successful [CI run](https://github.com/aravhawk/t337/actions/workflows/ci.yml). Unzip it and use the disk image or app archive. CI builds are ad hoc signed and lack Apple notarization. macOS may block them on first launch.

### From source

You need [Rust](https://rustup.rs) and [Bun](https://bun.sh). Linux also needs [Tauri's system packages](https://v2.tauri.app/start/prerequisites/#linux) (Debian/Ubuntu: `sudo apt install libwebkit2gtk-4.1-dev libayatana-appindicator3-dev librsvg2-dev libxdo-dev libssl-dev build-essential file`).

```sh
git clone https://github.com/aravhawk/t337 && cd t337
bun install --frozen-lockfile
bun run build:desktop
```

The app lands in `apps/desktop/src-tauri/target/release/bundle/`: `macos/t337.app` on macOS, `deb/` and `appimage/` on Linux.

### Agent install / setup prompt

Paste this into your coding agent to build t337 from source.

```text
Clone t337, then check the prerequisites in CONTRIBUTING.md before building.

git clone git@github.com:aravhawk/t337.git
cd t337

bun install --frozen-lockfile
(cd apps/desktop && bun run build)
(cd apps/desktop/src-tauri && cargo clippy --all-targets)
(cd apps/desktop/src-tauri && cargo test --all-targets)
bun run build:desktop

Report each result and the path to the built app or installer.
```

## Usage

1. Click t337 in the menu bar. Choose a provider and connect your account. Returning Agent37 users keep their existing machines and base env.
2. Open **Templates** or **Base env** to customize an image. Install tools, sign in, close the terminal and save. You can also start with the provider default.
3. Choose **New machine**, select your projects and accept the new backend in T3 Code. Review the selected files and destination before handing off a project.
4. In **Settings**, add more accounts, provision developer settings and set sleep and spending limits. Switching accounts keeps the other machines connected.

<img src="apps/desktop/docs/screenshots/picker-dark.png" alt="Provider picker showing memory, disk and session limits" width="304"> <img src="apps/desktop/docs/screenshots/list-light.png" alt="Machines with an unconfirmed sleep warning and estimated costs" width="304">

To let Claude Code or Codex on your computer manage machines, click "Add" next to them in t337's settings.

## Development

```sh
bun run dev           # menu bar app (Tauri)
bun --filter @t337/desktop dev   # the panel alone in a browser, on mock data
```

See the [release and rename guide](apps/desktop/docs/releases.md), [architecture](apps/desktop/docs/architecture.md), [provider guide](apps/desktop/docs/providers.md) and [local checks](CONTRIBUTING.md).

## License

[MIT](LICENSE). Based on t3boat by Pau Kraft. Not affiliated with or endorsed by T3 Code or Agent37.
