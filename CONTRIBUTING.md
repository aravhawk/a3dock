# Contributing to A3Dock

The [Code of Conduct](CODE_OF_CONDUCT.md) covers all participation. Use [GitHub issues](https://github.com/aravhawk/a3dock/issues) for bugs and feature requests. Report vulnerabilities privately as described in [SECURITY.md](SECURITY.md). Never open a public issue or pull request for a vulnerability.

## Set up

Install stable [Rust via rustup](https://rustup.rs/) with Clippy, [Bun](https://bun.sh/), and [Node.js](https://nodejs.org/) for frontend tools and guest service tests. CI uses Bun 1.3.14 and Node.js 24.

Linux also needs [Tauri system packages](https://v2.tauri.app/start/prerequisites/#linux). On Debian or Ubuntu, run

```sh
sudo apt install libwebkit2gtk-4.1-dev libayatana-appindicator3-dev librsvg2-dev libxdo-dev libssl-dev build-essential file
```

From the repository root, install dependencies and start the menu bar app.

```sh
bun install --frozen-lockfile
bun run dev
```

## Check and build

Run these commands from the repository root. The parentheses keep each directory change local to its command.

```sh
(cd apps/desktop && bun run typecheck && bun run lint && bun run test && bun run bundle)
(cd apps/desktop/src-tauri && cargo check)
(cd apps/desktop/src-tauri && cargo clippy --all-targets)
(cd apps/desktop/src-tauri && cargo test --all-targets)
bun run build:desktop
```

## Open a pull request

Branch from `main`. Explain what changed, why, and how you tested it. Mention any checks you couldn't run.
