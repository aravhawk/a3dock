# t337

t337 creates cloud machines on your [Agent37](https://www.agent37.com) account and adds them to [T3 Code](https://t3.codes). They sleep when idle, so you pay for compute only while your agents run. A sleeping machine bills its disk alone.

Chat in T3 Code as usual. A message to a sleeping machine wakes it in about a second, with everything it was running still there. Work keeps going with your laptop closed.

t337 is a fork of [t3boat](https://github.com/paukraft/t3boat) by Pau Kraft, moved from Boat to Agent37.

## What you get

- Create, resize and delete machines from the menu bar: small (2 vCPU / 4 GB) or large (4 vCPU / 8 GB) VMs
- A base env: sign in to GitHub, Claude Code and Codex once, add your SSH key and tools, and every new machine starts that way
- Add projects the way T3 Code's "Add to another machine" does, `.env` files included
- Disks that start at 10 GB and grow on their own while idle, up to 30 GB
- A terminal on any machine, one click away
- T3 Connect, to reach a machine from your phone or browser
- Cost per machine, today and this month, and your wallet balance
- An MCP server, so agents on your computer can manage machines

## What it costs

You pay Agent37 directly, from a prepaid wallet. There is no plan or minimum.

| | While awake | While asleep |
|---|---|---|
| Small VM (2 vCPU / 4 GB) | $0.015 per hour | – |
| Large VM (4 vCPU / 8 GB) | $0.030 per hour | – |
| Disk | $0.08 per GB a month | $0.08 per GB a month |
| Base env template | $0.08 per GB a month of what it holds | |

Machines sleep 3 minutes after their agents finish. One small machine awake 3 hours a day with a 10 GB disk comes to about $2.15 a month.

## What you need

- A Mac with Apple Silicon (Linux works for development)
- [T3 Code](https://t3.codes) desktop app
- An [Agent37](https://www.agent37.com) account and an API key from its dashboard

## Install

### From CI

Every push builds an unsigned macOS app. Download the `t337-macos-arm64` artifact from the latest Actions run and unzip it. Open the `.dmg`, or unzip `t337.app.zip`, and move `t337.app` to `/Applications`.

The build isn't notarized by Apple, so macOS blocks it the first time. Either run:

```sh
xattr -dr com.apple.quarantine /Applications/t337.app
```

or open the app once, dismiss the warning, and click **Open Anyway** in **System Settings → Privacy & Security**. The app lives in the menu bar.

### From source

You need [Rust](https://rustup.rs) and [Bun](https://bun.sh). Linux also needs [Tauri's system packages](https://v2.tauri.app/start/prerequisites/#linux) (Debian/Ubuntu: `sudo apt install libwebkit2gtk-4.1-dev libayatana-appindicator3-dev librsvg2-dev libxdo-dev libssl-dev build-essential file`).

```sh
git clone https://github.com/aravhawk/t337 && cd t337
bun install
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

1. Click t337 in the menu bar and paste your Agent37 API key. It's kept in the macOS Keychain.
2. Set up your base env: sign in to GitHub, Claude Code and Codex on it, then save it as your template.
3. Create a machine and accept the new backend in T3 Code.
4. Work in T3 Code as usual. Push or open a PR from the machine.

To let Claude Code or Codex on your computer manage machines, click "Add" next to them in t337's settings.

## Development

```sh
bun run dev           # menu bar app (Tauri)
bun --filter @t337/desktop dev   # the panel alone in a browser, on mock data
```

Architecture: [apps/desktop/docs/architecture.md](apps/desktop/docs/architecture.md).

## License

[MIT](LICENSE). Based on t3boat by Pau Kraft. Not affiliated with or endorsed by T3 Code or Agent37.
