# Takeaway for Mac

This is the Mac app. It is written in Rust on GPUI. It records a meeting, transcribes it when the meeting ends and keeps your notes, the clean copy and the clean notes.

The app is its own Cargo workspace, with the `desktop-gpui` package and the `runtime/` crate, its own `Cargo.lock` and its own `rust-toolchain.toml`. Run every `cargo` command below from this folder.

## Run it

You need a Mac with Xcode 26 or later, its Metal toolchain, and Rust through [rustup](https://rustup.rs).

```sh
cargo run --locked
```

The first build takes a while. If the checkout path has a space in it, set `CARGO_TARGET_DIR` to a folder without one.

## Where a run keeps its data

A build from source is a sandbox run. It keeps everything in one profile folder and never touches an installed app's data.

- The default profile is `$HOME/.takeaway-sandbox`. The database is `library.sqlite` inside it.
- `--profile` picks another folder. It takes a folder, not a database file.

```sh
cargo run --locked -- --profile /absolute/path/to/profile
```

A packaged build is a channel run. The channel is compiled in from `TAKEAWAY_CHANNEL` and is one of `stable`, `nightly`, `staging` or `dev`. A channel run keeps its data in that channel's own folders, which `crates/desktop-identity` names. `--profile` still selects a sandbox, even in a channel build. A `stable` or `nightly` build must be a release build and a `dev` build must be a debug build, or the app refuses to start. `src/launch.rs` holds these rules.

## Environment variables

Read when the app is built.

| Variable | What it does |
| --- | --- |
| `TAKEAWAY_CHANNEL` | Makes a channel build. Leave it unset for a sandbox build |
| `APP_VERSION` | The version the app reports. Without it the app uses the version in `Cargo.toml` |
| `TAKEAWAY_GIT_SHA` | The commit the app reports. Without it `build.rs` asks `git` |
| `TAKEAWAY_ISSUER_URL`, `TAKEAWAY_API_URL` | The account service and Takeaway's API. Both are needed for hosted sign-in |
| `TAKEAWAY_AUDIENCE` | The audience the app asks tokens for. Set it to the `AUDIENCE` of the API you run |
| `SENTRY_DSN` | Where crash reports go. Without it the app sends none |
| `POSTHOG_API_KEY` | Where usage data goes. Without it the app sends none |

Read when the app runs.

| Variable | What it does |
| --- | --- |
| `TAKEAWAY_ISSUER_URL`, `TAKEAWAY_API_URL`, `TAKEAWAY_AUDIENCE` | The same three values. A value set at run time wins over the built-in one |
| `TAKEAWAY_NATIVE_RESOURCES` | One folder to read icons, notification icons and the bundled CLI from |
| `TAKEAWAY_MEETING_CAPTURE_HELPER` | The path of a `takeaway-meeting-capture` executable to record with |
| `TAKEAWAY_NATIVE_UPDATE_URL` | An update feed address to check |
| `TAKEAWAY_DISABLE_SENTRY` | Turns crash reporting off when set |

Usage data and crash reports are off until the person turns them on in the app.

## Test it

```sh
cargo fmt --check
cargo clippy --locked --workspace --all-targets --no-deps -- -D warnings
cargo test --locked --workspace
```

Tests use temporary databases. Recording tests use `crates/audio-mock`, and `.cargo/config.toml` sets `MOCK_PLAYBACK=0` so they stay silent.

`tests/a11y` runs the app without a window and checks the accessibility tree it gives to screen readers.

```sh
cargo test --locked --test a11y
```

## Render the screens

`tests/screens.rs` renders the app's screens to PNG files without opening a window. It seeds a library from `tests/screens/*.sql`, applied in name order. It does nothing unless `TAKEAWAY_SCREENS_DIR` is set, so a plain `cargo test` skips it.

```sh
TAKEAWAY_SCREENS_DIR=/tmp/screens cargo test --locked --test screens
```

| Variable | What it does |
| --- | --- |
| `TAKEAWAY_SCREENS_DIR` | The folder the PNG files go to |
| `TAKEAWAY_SCREENS_DARK` | Renders the Night theme when set |
| `TAKEAWAY_SCREENS_ONLY` | Renders one group. One of `notes`, `meeting`, `onboarding`, `settings`, `chat-edits`, `ai-features`, `art` or `zoom` |

## Package it

`packaging/bundle.py` turns a release binary into `Takeaway.app` and a DMG, then checks the result. It reads the channel configs in `packaging/config/` and the icons and resources in `packaging/`. It needs Python 3 and the tools that ship with macOS.

These steps make an unsigned staging build on an Apple silicon Mac.

1. Build the CLI from the repository root and put it where the bundler looks.

   ```sh
   cargo build --locked --release -p takeaway-cli
   cp target/release/takeaway apps/desktop-gpui/packaging/resources/cli/takeaway-cli-aarch64-apple-darwin
   ```

2. Build the app from this folder. The channel and version must match the ones you bundle.

   ```sh
   TAKEAWAY_CHANNEL=staging APP_VERSION=0.1.0 cargo build --locked --release
   ```

3. Build the meeting capture helper. This step is optional.

   ```sh
   node packaging/prepare-meeting-helpers.mjs
   ```

4. Bundle. Leave out `--meeting-helpers` if you skipped step 3.

   ```sh
   python3 packaging/bundle.py bundle --channel staging --target aarch64-apple-darwin \
     --binary target/release/desktop-gpui --version 0.1.0 --no-sign \
     --meeting-helpers ../../target/meeting-helpers
   ```

The app and the DMG land in `target/packaging.noindex/aarch64-apple-darwin/release/bundle`. `bundle` ends by running `verify`, which starts the bundled binary with `--print-package` and checks the channel, the version and the folders it reports. If you set `CARGO_TARGET_DIR`, the binary and the CLI are under that folder instead of `target`.

To sign, drop `--no-sign` and set these.

| Variable | What it does |
| --- | --- |
| `APPLE_SIGNING_IDENTITY` | The identity `codesign` signs with. `-` signs ad hoc |
| `APPLE_ID`, `APPLE_PASSWORD`, `APPLE_TEAM_ID` | Notarize the app when all three are set |
| `UPDATER_SIGNING_PRIVATE_KEY` | Signs the update archive, through `crates/updater-core`. Without it, `bundle` reads the login Keychain item `takeaway-updater-signing` whose account is the channel |

Pass `--team-id` to `verify` to require that Developer ID team.

Staging builds update themselves. They read `https://takeaway-staging.theconveniencestore.ai/latest.json`, and only an archive signed with the key whose public half is in `packaging/config/desktop.conf.staging.json` installs. A signed staging bundle also writes `bundle/update/`, which holds `latest.json` and `Takeaway-Staging.app.tar.gz`. Upload both beside the DMG, and raise `--version` for every build you publish. Stable and nightly builds do not update themselves.

The packaging tests run without a build.

```sh
python3 -m unittest discover -s packaging -p 'test_*.py'
```

## Where things are

| Path | What it is |
| --- | --- |
| `src/main.rs`, `src/launch.rs` | Start-up, launch arguments, sandbox or channel |
| `src/application/`, `src/workspace/` | The window, navigation, the note list and the note view |
| `src/editor/` | The note editor |
| `src/meeting/` | Recording, transcription after the meeting and the recording bar |
| `src/chat/` | Chat about a meeting |
| `src/dictation/` | Dictation |
| `src/product/` | Settings, onboarding, on-device models, providers and account |
| `src/platform/` | Tray, notifications, permissions, deep links, updates and the package layout |
| `src/ui/`, `src/zoom/` | Shared controls, theme and zoom |
| `runtime/` | The services behind the views, and the database access |
| `locales/en/messages.po` | The app's strings |
| `packaging/` | Bundling, channel configs, icons and resources |
| `swift/local-llm-swift/` | The Swift bridge to Apple's on-device language model |
| `changelog/` | Release notes the app shows |
