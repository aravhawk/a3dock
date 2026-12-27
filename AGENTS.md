# t337

t337 is a Tauri menu bar app with a Rust/Cargo backend and a Bun workspace. Use Bun for JavaScript dependencies and scripts.

| Task | Working directory | Command |
| --- | --- | --- |
| Install | Repository root | `bun install --frozen-lockfile` |
| Develop | Repository root | `bun run dev` |
| Build frontend | `apps/desktop` | `bun run build` |
| Lint Rust | `apps/desktop/src-tauri` | `cargo clippy --all-targets` |
| Test Rust | `apps/desktop/src-tauri` | `cargo test --all-targets` |
| Build desktop app | Repository root | `bun run build:desktop` |

Clippy warnings do not fail CI. CI omits `cargo fmt --check` because the code is not rustfmt-clean yet.

- Keep changes scoped to the task.
- Never weaken or delete tests to make a change pass.
- Never commit provider API keys, tokens, `.env` files, or other credentials.
- Author commits as `aravhawk@gmail.com`, sign them with SSH, and push over SSH.
