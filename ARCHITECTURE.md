# Architecture

Takeaway is a Mac app that keeps everything on the person's computer, plus one small hosted API for people who sign in. This page says what the parts are, how data moves between them, where the trust boundaries are and where each secret lives.

## The parts

| Part | Where | What it does |
| --- | --- | --- |
| Mac app | `apps/desktop-gpui` | The window, the recorder, the editor and Settings. Rust, drawn with GPUI |
| App runtime | `apps/desktop-gpui/runtime` | One background runtime that owns the database and runs network and file work off the UI thread |
| Shared crates | `crates/` | Audio capture and echo cancelling, speech provider adapters, the SQLite schema and migrations, export, calendars, on-device models |
| Takeaway API | `apps/takeaway-api` | A Cloudflare Worker. Checks sign-in tokens, relays recordings to the speech provider and summary requests to the language model, meters usage |
| Account service | Another repository | Signs people in and keeps each account's allowance. Takeaway talks to it only through the contract below |
| CLI and MCP server | `apps/cli` | Lets a person's AI agent read meetings and propose changes |

These are the main modules inside the Mac app.

- `product/`: Settings, onboarding, the account and plan, providers, connections to Slack and Zapier. `product/platform.rs` is the hosted sign-in.
- `workspace/`: the note list, an open note with its tabs (Summary, Clean copy, Full transcript, My notes), search and the calendar.
- `meeting/`: recording, transcription and clean notes.
- `editor/`: the note editor and the transcript view.
- `chat/`: questions about a meeting, answered by the AI the person chose.
- `telemetry/`: usage data and error reports. Both are off until the person turns them on.

## How data flows

```mermaid
flowchart LR
    A[Microphone and system audio] --> B[listener-core records the meeting]
    B --> C[Each finished minute: the speech provider]
    C --> D[Words saved in the local database]
    D --> E[The language model writes the summary]
    E --> F[Note, clean copy and transcript on screen]
```

Signed in, the Takeaway API stands between the app and the speech provider; with an own key or an on-device model the app talks to the provider itself.

**A recording, with no account.**

1. `crates/audio` captures the microphone and the system audio.
2. `crates/listener-core` records the meeting in one-minute pieces. Each finished piece goes to the speech provider the person picked while the call runs, and the rest when it ends. That is an on-device model, or their own key at a provider. No words appear live.
3. Words come back and are written to the local SQLite database (`crates/db-app` owns the schema).
4. When the meeting ends, the chosen language model writes the summary. The clean copy is made locally from the transcript by dropping filler words and joining each speaker's turn.

Meeting content leaves the Mac only for the providers the person chose and the places they send it. The app also checks for updates, reads release notes from GitHub, downloads speech models from Takeaway's download host on request, reads the calendar (Apple Calendar directly, Google Calendar after sign-in), and sends usage data and error reports only when they are switched on.

**A recording, signed in.**

1. The app posts each finished piece to the Takeaway API at `/stt/jobs` with the person's access token, then asks for the result until it is ready.
2. The Worker checks the token and asks the account service how much transcription time is left. It sends the piece to Soniox with speaker labels, the meeting's languages and its own words.
3. The Worker deletes the audio at Soniox as soon as the job ends, and the transcription once the app says it has saved the words. A cleanup every ten minutes removes anything left behind. The Worker puts a usage message for the piece's length on the account service's queue.
4. The Worker stores no audio and no transcript. The words go back to the app, which saves them locally.
5. For clean notes and for chat, the app posts to `/llm/messages`. The Worker hands the request to the account service, which picks the model, checks the plan and spending limits, and counts the tokens. A self-run Worker without the account service relays it with the operator's key and counts the tokens itself.

**Sign-in.** OAuth 2.1 authorization code with PKCE. The app opens the browser at the account service, the person signs in and presses Allow, and the browser returns a one-time code to a listener on `127.0.0.1`. The app swaps the code for tokens.

**Sharing.** The person connects Slack or Zapier on the Connections page. The link lets anyone post there, so it stays in the Keychain, and the app posts to it directly. Notes go to Slack after a preview, and tasks go to Zapier. With Add to Slack the person picks a channel on Slack's page; the Worker holds that channel's link for five minutes at most, until the app claims it. Notes never pass through the Worker.

**An AI agent.** The CLI and its MCP server read meetings from the local database. Changes an agent wants (a new summary, a new memo) are proposals. They stay pending until the person approves them in the app.

## How a change reaches the screen

1. A write runs on a pooled SQLite connection. `crates/db-change` installs SQLite's update hook on each one, so every changed table is remembered.
2. On commit the remembered changes are published on a broadcast channel. In WAL mode that is the WAL hook, after the commit is visible to other connections; the other journal modes use the commit hook.
3. `crates/db-reactive` receives each notice, matches the changed tables to the subscriptions that depend on them through the schema catalog, and re-runs those queries.
4. The new rows go to each subscription's sink. The GPUI view updates on the main actor and redraws.

## Trust boundaries

| Boundary | What crosses it | How it is checked |
| --- | --- | --- |
| Browser to app (sign-in) | A one-time code | PKCE, a random `state`, loopback only, one request accepted, 15-minute window |
| App to Slack and Zapier | A note or its tasks | Only that service's webhook host and path, over HTTPS |
| App to Takeaway API | Access token, audio | The Worker verifies the token's signature (ES256), issuer, audience, expiry and scope on every request, then checks sign-outs |
| Takeaway API to account service | User id, usage | A service binding and a queue. Neither has a public address |
| Takeaway API to Soniox | A piece of a recording | TLS, the operator's key, audio deleted at Soniox once transcribed and the words once the app has them, with the ten-minute cleanup |
| Agent to app (MCP) | Reads and proposals | Local only. Writes need the person's approval |
| App to error reporting | Crash reports | Off by default. Reports are stripped of messages, paths, emails and ids before they are kept or sent |

The Worker logs failures only. Request URLs are logged without their query string, because a call's settings can hold names.

## Where each secret lives

Names only. No value is in this repository.

| Secret | Where it lives |
| --- | --- |
| The person's sign-in tokens | The macOS Keychain, through the app's secure store |
| The person's own provider keys | The macOS Keychain |
| Slack and Zapier links | The macOS Keychain |
| `SLACK_CLIENT_ID`, `SLACK_CLIENT_SECRET` | Set on the Worker for Add to Slack. Without both, the app offers only a pasted link |
| `SONIOX_API_KEY`, `LLM_API_KEY` | Worker secrets (`wrangler secret put`), or `.dev.vars` locally |
| `PLATFORM_JWKS` | Public signing keys. A Worker variable set when the Worker is published |
| Staging addresses and resource ids | `apps/takeaway-api/wrangler.staging.local.jsonc`, gitignored |
| Signing and notarising credentials | The owner's Apple account. Never in this repository or in CI variables that pull requests can read |

## The contract with the account service

`apps/takeaway-api/src/platform.ts` holds the app-facing part: the token check, the sign-out record, the allowance shape and the usage message. The Worker exports `PlatformHooks` (`revoke`, `deleteUser`, `exportUser`) for the account service to call. A sign-out reaches a person's Durable Object in about a second, and their next request is refused.
