# Agent guide

Takeaway is a local-first meeting notepad for the Mac: it records a meeting on the computer, then turns the recording into a transcript, clean notes and a summary. Everything that can stay on the Mac does; a small hosted API serves people who sign in.

This is the one guide for agents and people. Read [ARCHITECTURE.md](ARCHITECTURE.md) first, then the nearest `AGENTS.md` to the code you change. [CONTRIBUTING.md](CONTRIBUTING.md) says how we write code.

## Where to change what

| I want to change | Go to |
| --- | --- |
| The note editor or transcript view | `apps/desktop-gpui/src/editor/` |
| Recording, upload, summaries | `apps/desktop-gpui/src/meeting/` |
| Notes, search, calendar | `apps/desktop-gpui/src/workspace/` |
| Settings, onboarding, account screens | `apps/desktop-gpui/src/product/` |
| Chat about a meeting | `apps/desktop-gpui/src/chat/` |
| Recording and transcription pipeline | `crates/listener-core/`, `crates/audio/` |
| Database, schema, migrations | `crates/db-app/`, `crates/db-core/`, `crates/db-migrate/` |
| Change notices and reactive queries | `crates/db-change/`, `crates/db-reactive/` |
| PDF and Markdown export | `crates/export-core/` |
| Calendar parsing | `crates/calendar/` |
| Design tokens and fonts | `packages/design-system/` (the app theme is `apps/desktop-gpui/src/ui/theme.rs`) |
| The hosted API | `apps/takeaway-api/` |
| The CLI and MCP server | `apps/cli/` |

Other places: `skills/takeaway/` and `docs/reference/` hold the agent skill and the CLI and MCP reference, which CLI tests check against the real commands; `tools/repo-guard/` holds the pre-push checks; `licenses/` and `THIRD_PARTY_NOTICES.md` record third-party material.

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

To run one test, add its name: `cargo test --locked -p <crate> <name>` at the root, `cargo test --locked --workspace <name>` in `apps/desktop-gpui`, and `pnpm test -- <file>` in `apps/takeaway-api`.

If the checkout path has a space in it, set `CARGO_TARGET_DIR` to a folder without one.

Swift helpers live in `tools/meeting-capture`, `crates/dictation-ui-macos/swift-lib` and `apps/desktop-gpui/swift/local-llm-swift`. Run `swift build` in the one you change.

CI is `.github/workflows/ci.yml`. It runs on every pull request and picks the checks your files need: the Mac app, the shared crates, the Swift helpers, the API and the repository guard. Run the matching ones locally first, because Mac runners can be slow to start.

## Rules agents get wrong most often

- The app is its own Cargo workspace with its own lockfile and toolchain. Run its commands from `apps/desktop-gpui`; a root command misses it.
- Keep shipped SQLite migrations append-only. New ones are additive, with new columns nullable or given a default, so an older build can open a newer database. If that is impossible, put a `-- breaking` line in the migration's leading comment block.
- Keep schema creation and migrations in Rust.
- Write one regression test per fix. Do not test CSS, copy, mock call counts, private state or file layout.
- Tests check the order of events, never a clock.
- Use `crates/audio-mock` for recording tests. Do not depend on a real microphone.
- The app ships in English. Its strings are in `apps/desktop-gpui/locales/en/messages.po`, compiled by `apps/desktop-gpui/build.rs`. A test fails when the catalog holds a string no source file uses.
- Read [DESIGN.md](DESIGN.md) before changing the interface.
- Use design kit values from `packages/design-system/src/tokens.css`, not hand-typed sizes or colours.
- Ask in the issue before adding a dependency.
- Comment only what the code cannot show, and say why.
- Leave `name:` off workflow steps unless a step needs one to be clear.
- Do not add summary documents or example files nobody asked for.
- Credit for third-party work goes in the licence files only. See [CONTRIBUTING.md](CONTRIBUTING.md).
- If a check cannot run, say which command, what happened and why. Do not report it as passed.

## What needs a maintainer

- Signing, notarising, releases and the release workflows.
- The contract with the account service (`apps/takeaway-api/src/platform.ts`): that service must agree first.
- Plans, billing and anything people are charged for.
- A new dependency, a new platform, or a change to what ships.
- Secrets, repository settings and the release process.

## Secrets

Never commit a secret, a real address, an account id or meeting content. Secrets live in the Keychain, in Worker secrets or in gitignored `*.local.*` and `.dev.vars` files.

## Commits and pull requests

Branches are `staging` and `main`. Work lands on `staging` first. One change per commit, with an imperative subject of 72 characters or fewer. Follow [CONTRIBUTING.md](CONTRIBUTING.md) and the [pull request template](.github/PULL_REQUEST_TEMPLATE.md).

Nothing merges into `staging` without Aayush's own approval on GitHub. Only Aayush merges `staging` into `main`. Agents never approve, never merge without that approval, and never push straight to either branch: open a pull request and ask Aayush.
