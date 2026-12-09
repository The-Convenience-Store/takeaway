# Contributing

Issues, bug reports, documentation fixes and pull requests are welcome.

## Before you start

- Search existing issues and pull requests before a large change.
- Keep each change focused. Add a test for behaviour that can regress.
- Read [ARCHITECTURE.md](ARCHITECTURE.md) to find the right code. [AGENTS.md](AGENTS.md) lists the layout and the rules for the codebase.

## Set up

You need these.

- A Mac with Xcode 26 or later and its Metal toolchain (`xcodebuild -downloadComponent MetalToolchain`). The Command Line Tools alone cannot build the on-device transcription code.
- Rust through [rustup](https://rustup.rs). The versions are pinned in `rust-toolchain.toml` and `apps/desktop-gpui/rust-toolchain.toml`.
- Node.js 22 or later and pnpm 11.1.1, for the API and the formatter.

```bash
pnpm install --frozen-lockfile
```

## Run the Mac app

```bash
cd apps/desktop-gpui
```

```bash
cargo run --locked
```

The app needs no account and no secrets. If the checkout path has a space in it, set `CARGO_TARGET_DIR` to a folder without one.

To work on the API, read [apps/takeaway-api/README.md](apps/takeaway-api/README.md).

## Check your change

Format first.

```bash
pnpm exec dprint fmt
```

```bash
pnpm exec dprint check
```

Then run the checks for each part you changed.

```bash
# The Mac app, from apps/desktop-gpui
cargo fmt --check
cargo clippy --locked --workspace --all-targets --no-deps -- -D warnings
cargo test --locked --workspace
```

```bash
# The CLI and shared crates, from the root
cargo test --locked -p <crate>
```

```bash
# The API, from apps/takeaway-api
pnpm run typecheck
pnpm test
```

Before you push, check that nothing private is in your files or your commits.

```bash
pnpm check:clean
```

## Commits and branches

- The branches are `staging` and `main`. Open your pull request against `staging`.
- One change per commit.
- Write the subject in the imperative, in 72 characters or fewer. "Fix the empty transcript after a paused recording", not "Fixed bug".

## Open a pull request

- Write the title as a specific action that states the outcome. Not a file name, a ticket number or a generic label.
- Follow the [pull request template](.github/PULL_REQUEST_TEMPLATE.md). Say what happened before under Context, what was wrong and what you want under Intention, and the approach under Direction. One or two short sentences each. Do not paste a commit log.
- Link an issue when one exists. You do not need one.
- Attach a short recording or GIF under Demo that shows the problem and the fix. For a change with nothing to show, write `N/A` and one line saying why.
- List the commands and manual checks you ran.
- Sign the [Contributor License Agreement](CLA.md) on your first pull request.

## Secrets and private data

Never commit credentials, keys, tokens, customer configuration, meeting content or any other private data. This covers commit messages and file names too. If you find a secret in the repository, report it as [SECURITY.md](SECURITY.md) says. Do not open a public issue.

## Licences

Takeaway is licensed under the [GNU Affero General Public License, version 3 only](LICENSE). Jino Labs can also license its own code on other terms, but not the GPL code listed in [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md). See [COMMERCIAL.md](COMMERCIAL.md).

Because of that, you sign the [Contributor License Agreement](CLA.md) before your first pull request is merged. A bot comments on the pull request with a link. Follow it, sign in with GitHub and agree. You keep the copyright in your work, and every version that ships with it stays available under the AGPL.

Only submit material you have the right to license this way.

## Third-party material

Do not add third-party code, models, fonts or other material without a record. Before you reuse any, do three things.

1. Check that its licence allows use in an AGPL project.
2. Record its exact upstream revision and licence in `licenses/provenance-<name>.md`.
3. Add its notice to [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).

Credit for third-party work lives in those files, not in code comments or other documents.
