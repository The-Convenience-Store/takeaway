# Agent guide

Takeaway is a local-first meeting notepad. This repository is a Rust and pnpm workspace. Read [ARCHITECTURE.md](ARCHITECTURE.md) first, then the nearest `AGENTS.md` to the code you change.

## Layout

| Path | What it is |
| --- | --- |
| `apps/desktop-gpui/` | The Mac app. Rust and GPUI, with its own Cargo workspace, lockfile and `rust-toolchain.toml` |
| `apps/cli/` | The CLI and MCP server. Package `takeaway-cli`, binary `takeaway`, in the root Cargo workspace |
| `apps/takeaway-api/` | Takeaway's API. A Cloudflare Worker in TypeScript. See its [README](apps/takeaway-api/README.md) |
| `crates/` | Shared Rust crates, in the root Cargo workspace |
| `packages/design-system/` | The design tokens and fonts. The Mac app's `build.rs` reads them |
| `skills/takeaway/`, `docs/reference/` | The agent skill and the CLI and MCP reference. CLI tests check both against the real commands |
| `tools/` | `meeting-capture` (Swift recorder helper) and `repo-guard` (the pre-push checks) |
| `licenses/`, `THIRD_PARTY_NOTICES.md` | Records for third-party material |

Sessions are the core entity. Every note, transcript and summary belongs to a session. Documents are ProseMirror JSON in the TipTap dialect, converted and validated in `crates/tiptap`.

`crates/db-app` owns the SQLite schema and migrations. `crates/db-core` starts the database and `crates/db-migrate` runs migrations. Read `crates/db-app/AGENTS.md` before touching them.

## Commands

Run the checks for every part you change. A root `cargo` command does not cover `apps/desktop-gpui`.

| Where | Command |
| --- | --- |
| `apps/desktop-gpui` | `cargo run --locked` |
| `apps/desktop-gpui` | `cargo fmt --check` |
| `apps/desktop-gpui` | `cargo clippy --locked --workspace --all-targets --no-deps -- -D warnings` |
| `apps/desktop-gpui` | `cargo test --locked --workspace` |
| Root | `cargo test --locked -p <crate>`, for example `-p takeaway-cli` |
| Root | `pnpm install --frozen-lockfile` |
| Root | `pnpm exec dprint fmt`, then `pnpm exec dprint check` |
| Root | `pnpm check:clean` |
| `apps/takeaway-api` | `pnpm run typecheck` and `pnpm test` |

If the checkout path has a space in it, set `CARGO_TARGET_DIR` to a folder without one.

Swift helpers live in `tools/meeting-capture`, `crates/dictation-ui-macos/swift-lib` and `apps/desktop-gpui/swift/local-llm-swift`. Run `swift build` in the one you change.

CI is `.github/workflows/ci.yml`. It runs the API typecheck and tests on pull requests and pushes to `staging` and `main`. Everything else is checked locally, so run it.

## Rules

- Never commit a secret, a real address, an account id or meeting content. Secrets live in the Keychain, in Worker secrets or in gitignored `*.local.*` and `.dev.vars` files.
- Keep shipped SQLite migrations append-only. New ones are additive, with new columns nullable or given a default, so an older build can open a newer database. If that is impossible, put a `-- breaking` line in the migration's leading comment block.
- Keep schema creation and migrations in Rust.
- The app ships in English. Its strings are in `apps/desktop-gpui/locales/en/messages.po`, compiled by `apps/desktop-gpui/build.rs`. A test fails when the catalog holds a string no source file uses.
- A change to the contract with the account service (`apps/takeaway-api/src/platform.ts`) needs that service to agree first.
- Write one regression test per fix. Do not test CSS, copy, mock call counts, private state or file layout.
- Use `crates/audio-mock` for recording tests. Do not depend on a real microphone.
- Comment only what the code cannot show, and say why.
- Leave `name:` off workflow steps unless a step needs one to be clear.
- Do not add summary documents or example files nobody asked for.
- Credit for third-party work goes in the licence files only. See [CONTRIBUTING.md](CONTRIBUTING.md).

## Commits and pull requests

Branches are `staging` and `main`. Work lands on `staging` first. One change per commit, with an imperative subject of 72 characters or fewer. Follow [CONTRIBUTING.md](CONTRIBUTING.md) and the [pull request template](.github/PULL_REQUEST_TEMPLATE.md).

If a check cannot run on your machine, say which command, what happened and why. Do not report it as passed.
