# Takeaway

Takeaway is a meeting notepad for your Mac. It records a meeting without a bot joining the call, then gives you the full transcript, a clean copy without the ums and ahs, and a short summary.

It is built on the best of open source, and every line here is open too. See [ARCHITECTURE.md](ARCHITECTURE.md) for how it fits together, [BUILD_RECEIPT.md](BUILD_RECEIPT.md) for how it was built, and [SECURITY.md](SECURITY.md) to report a problem.

## Run it in five minutes

You need a Mac with Xcode 26 or later, its Metal toolchain, and Rust through [rustup](https://rustup.rs). The repo pins the Rust version in `rust-toolchain.toml`.

```bash
xcodebuild -downloadComponent MetalToolchain
```

```bash
cd apps/desktop-gpui
```

```bash
cargo run --locked
```

The first build takes a while. If the folder path has a space in it, set `CARGO_TARGET_DIR` to a folder without one.

The app opens on a short setup. You can skip the account step and use it with no account:

1. Allow the microphone and system audio when asked.
2. Skip "Make your account".
3. In Settings → Transcription, pick an on-device model or add your own speech provider key.
4. Press Start recording.

Your notes, audio and transcripts stay in a local SQLite database on your Mac. If you sign in, recordings go to our servers for transcription and are deleted there once transcribed. See [Your data and privacy](docs/guides/privacy.md).

## What works without an account

Everything in the app runs on your Mac with an on-device model or your own provider key.

| Feature | With no account | Signed in |
| --- | --- | --- |
| Record a meeting, with no bot in the call | Yes | Yes |
| Transcript after the meeting, with speakers | On-device model or your own key | Hosted, within your plan |
| Clean copy | Yes, made on your Mac | Yes |
| Summary and chat about a meeting | On-device model or your own key | Hosted, within your plan |
| Search, folders, templates, dictation | Yes | Yes |
| Export to Markdown, PDF, plain text and Org | Yes | Yes |
| Apple Calendar | Yes | Yes |
| CLI and MCP server for your AI agent | Yes | Yes |

`apps/takeaway-api` is the API behind the signed-in column. It is, by nature, our hosted service, and the Mac app never needs it when you use your own keys.

## Hosted sign-in

A build signs in through the Convenience Store account service when it knows these two addresses, at build time or in the environment:

| Variable | What it is |
| --- | --- |
| `TAKEAWAY_ISSUER_URL` | The account service that signs people in |
| `TAKEAWAY_API_URL` | Takeaway's own API (`apps/takeaway-api`) |
| `TAKEAWAY_AUDIENCE` | The `AUDIENCE` of that API, when you run your own |

Sign-in opens your browser. You sign in there and press Allow, and the browser hands a one-time code back to the app on this computer. A signed-in account gets hosted transcription and clean notes within its plan.

## Checks

```bash
cd apps/desktop-gpui && cargo fmt --check && cargo clippy --locked --workspace --all-targets --no-deps -- -D warnings && cargo test --locked --workspace
```

```bash
pnpm install --frozen-lockfile && pnpm -F @takeaway/api typecheck && pnpm -F @takeaway/api test
```

## Layout

| Path | What it is |
| --- | --- |
| `apps/desktop-gpui/` | The Mac app (Rust, GPUI). Its [README](apps/desktop-gpui/README.md) covers profiles, tests and packaging |
| `apps/takeaway-api/` | Takeaway's API on Cloudflare Workers: token checks, transcription of finished recordings, usage metering |
| `apps/cli/` | Command-line tool and MCP server for AI agents |
| `crates/` | Shared Rust code: audio capture, transcription, storage, export |
| `packages/design-system/` | The design tokens and fonts |
| `skills/takeaway/` | The skill an AI agent loads to work with your meetings |
| `tools/meeting-capture/` | The Swift helper that records a call's audio |
| `docs/` | The API reference and the CLI and MCP reference |

## License

Copyright (C) 2026 Jino Labs. Licensed under the GNU Affero General Public License, version 3 only
(AGPL-3.0-only). See [LICENSE](LICENSE).

- Run it, change it and host it yourself for free. If you let others use a changed version,
  including over a network, the AGPL requires you to publish your changes under the same licence.
- Jino Labs can also license its own code in Takeaway on other terms. That cannot cover the GPL code listed in [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md), so it applies only to builds without it. See [COMMERCIAL.md](COMMERCIAL.md).
- Contributors sign our [Contributor License Agreement](CLA.md) on their first pull request.
- Code first released under the MIT licence keeps its notice in [LICENSE-MIT](LICENSE-MIT).
- Code ported from Char is used under GPL-3.0-or-later, whose text is in [LICENSE-GPL-3.0](LICENSE-GPL-3.0). The Mac app includes it, so the app as shipped is available only under the AGPL.
- Bundled third-party code and fonts keep their own licences: the Pretendard font (SIL OFL 1.1,
  `crates/export-core/fonts/OFL.txt`), mdast-util-to-markdown (MIT,
  `crates/tiptap/vendor/mdast_util_to_markdown/LICENSE`), and the models, fonts and icons listed
  in [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).
