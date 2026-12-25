# Contributing

Issues, bug reports, documentation fixes and pull requests are welcome.

## Start here

1. Read [ARCHITECTURE.md](ARCHITECTURE.md) to see the parts of Takeaway.
2. Read [AGENTS.md](AGENTS.md), and the nearest one inside the folder you change.
3. Changing the interface? Read [DESIGN.md](DESIGN.md) too.
4. Pick an issue below.
5. Set up and run the app.
6. Check your change before you push.

## Before you start

- Search existing issues and pull requests before a large change.
- Keep each change focused. Add a test for behaviour that can regress.
- Read [ARCHITECTURE.md](ARCHITECTURE.md) to find the right code. [AGENTS.md](AGENTS.md) lists the layout and the rules for the codebase.

## Pick an issue

- Look through the open issues. Ones marked "good first issue" are small and self-contained; "help wanted" are ready for someone outside the team.
- Comment on the issue to say you are taking it, so two people don't write the same change.
- One issue per pull request. Pull requests go to the `staging` branch.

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

## How we write code

- Match the code around you: its names, layout and error style.
- Make the smallest change that fully solves the problem.
- Write plain code. Optimise only when a measurement says it matters.
- Every speed-up has a one-line reason next to it and a test or benchmark that fails if it is lost.
- A bug fix comes with a test that fails without the fix.
- Tests check the order of events, never a clock.
- Ask in the issue before adding a dependency.
- Keep functions and files under the limits CI checks.
- A UI change comes with a light and a dark screenshot and uses values from the design kit.
- Never include a secret, personal data or another product's name.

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

## After you open it

- Checks run on your pull request.
- A maintainer reviews it, usually with a few comments.
- Small, focused changes land fastest.

Nothing merges into `staging` without Aayush's own approval on GitHub. Only Aayush merges `staging` into `main`. Agents never approve, never merge without that approval, and never push straight to either branch: open a pull request and ask Aayush.

## Secrets and private data

Never commit credentials, keys, tokens, customer configuration, meeting content or any other private data. This covers commit messages and file names too. If you find a secret in the repository, report it as [SECURITY.md](SECURITY.md) says. Do not open a public issue.

## Licences

Takeaway is licensed under the [GNU Affero General Public License, version 3 only](LICENSE). Jino Labs can also license its own code on other terms, but not the GPL code listed in [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md). See [COMMERCIAL.md](COMMERCIAL.md).

Because of that, you sign the [Contributor License Agreement](CLA.md) before your first pull request is merged. We post a link on your pull request. Follow it, sign in with GitHub and agree. You keep the copyright in your work, and every version that ships with it stays available under the AGPL.

Only submit material you have the right to license this way.

## Third-party material

Do not add third-party code, models, fonts or other material without a record. Before you reuse any, do three things.

1. Check that its licence allows use in an AGPL project.
2. Record its exact upstream revision and licence in `licenses/provenance-<name>.md`.
3. Add its notice to [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).

Credit for third-party work lives in those files, not in code comments or other documents.
