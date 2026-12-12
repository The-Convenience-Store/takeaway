# Architecture

Takeaway is a Mac app that keeps everything on the person's computer, plus one small hosted API for people who sign in. This page says what the parts are, how data moves between them, where the trust boundaries are and where each secret lives.

## The parts

| Part | Where | What it does |
| --- | --- | --- |
| Mac app | `apps/desktop-gpui` | The window, the recorder, the editor and Settings. Rust, drawn with GPUI |
| App runtime | `apps/desktop-gpui/runtime` | One background runtime that owns the database and runs network and file work off the UI thread |
| Shared crates | `crates/` | Audio capture and echo cancelling, speech provider adapters, the SQLite schema and migrations, export, calendars, on-device models |
| Takeaway API | `apps/takeaway-api` | A Cloudflare Worker. Checks sign-in tokens, relays live audio to the speech provider and summary requests to the language model, meters usage |
| Account service | Another repository | Signs people in and keeps each account's allowance. Takeaway talks to it only through the contract below |
| CLI and MCP server | `apps/cli` | Lets a person's AI agent read meetings and propose changes |

These are the main modules inside the Mac app.

- `product/`: Settings, onboarding, the account and plan, providers. `product/platform.rs` is the hosted sign-in.
- `workspace/`: the note list, an open note with its tabs (Summary, Clean copy, Full transcript, My notes), search and the calendar.
- `meeting/`: recording, transcription after the meeting, and clean notes.
- `editor/`: the note editor and the transcript view.
- `chat/`: questions about a meeting, answered by the AI the person chose.
- `telemetry/`: usage data and error reports. Both are off until the person turns them on.

## How data flows

**A recording, with no account.**

1. `crates/audio` captures the microphone and the system audio.
2. `crates/listener-core` records the meeting. When it ends, the recording goes to the speech provider the person picked. That is an on-device model, or their own key at a provider.
3. Words come back and are written to the local SQLite database (`crates/db-app` owns the schema).
4. When the meeting ends, the chosen language model writes the summary. The clean copy is made locally from the transcript by dropping filler words and joining each speaker's turn.

Meeting content leaves the Mac only for the providers the person chose. The app also checks for updates, reads release notes from GitHub, downloads models from Hugging Face on request, reads Google Calendar after Google sign-in, and sends usage data and error reports only when they are switched on.

**A recording, signed in.**

1. The app records during the call. When it stops, it posts the recording to the Takeaway API at `/stt/listen` with the person's access token.
2. The Worker checks the token and asks the account service how much transcription time is left. It sends the recording to Soniox with speaker labels, the meeting's languages and its own words.
3. The Worker deletes the file and the job at Soniox before it answers, and puts a usage message for the recording's length on the account service's queue.
4. The Worker stores no audio and no transcript. The words go back to the app, which saves them locally.
5. For clean notes and for chat, the app posts to `/llm/messages`. The Worker hands the request to the account service, which picks the model, checks the plan and spending limits, and counts the tokens. A self-run Worker without the account service relays it with the operator's key and counts the tokens itself.

**Sign-in.** OAuth 2.1 authorization code with PKCE. The app opens the browser at the account service, the person signs in and presses Allow, and the browser returns a one-time code to a listener on `127.0.0.1`. The app swaps the code for tokens.

**An AI agent.** The CLI and its MCP server read meetings from the local database. Changes an agent wants (a new summary, a new memo) are proposals. They stay pending until the person approves them in the app.

## Trust boundaries

| Boundary | What crosses it | How it is checked |
| --- | --- | --- |
| Browser to app (sign-in) | A one-time code | PKCE, a random `state`, loopback only, one request accepted, 15-minute window |
| App to Takeaway API | Access token, audio | The Worker verifies the token's signature (ES256), issuer, audience, expiry and scope on every request, then checks sign-outs |
| Takeaway API to account service | User id, usage | A service binding and a queue. Neither has a public address |
| Takeaway API to Soniox | A finished recording | TLS, the operator's key, deleted at Soniox before the API answers |
| Agent to app (MCP) | Reads and proposals | Local only. Writes need the person's approval |
| App to error reporting | Crash reports | Off by default. Reports are stripped of messages, paths, emails and ids before they are kept or sent |

The Worker logs failures only. Request URLs are logged without their query string, because a call's settings can hold names.

## Where each secret lives

Names only. No value is in this repository.

| Secret | Where it lives |
| --- | --- |
| The person's sign-in tokens | The macOS Keychain, through the app's secure store |
| The person's own provider keys | The macOS Keychain |
| `SONIOX_API_KEY`, `LLM_API_KEY` | Worker secrets (`wrangler secret put`), or `.dev.vars` locally |
| `PLATFORM_JWKS` | Public signing keys. A Worker variable set at deploy |
| Staging addresses and resource ids | `apps/takeaway-api/wrangler.staging.local.jsonc`, gitignored |
| `SENTRY_DSN` | Set at build time for release builds. Absent in local builds, which then can't send reports |
| Signing and notarising credentials | The owner's Apple account. Never in this repository or in CI variables that pull requests can read |

## The contract with the account service

`apps/takeaway-api/src/platform.ts` holds the app-facing part: the token check, the sign-out record, the allowance shape and the usage message. The Worker exports `PlatformHooks` (`revoke`, `deleteUser`, `exportUser`) for the account service to call. A sign-out reaches a person's Durable Object in about a second and ends their live calls.
