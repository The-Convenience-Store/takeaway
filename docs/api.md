# Takeaway API

The endpoints of `apps/takeaway-api`. Every request carries `Authorization: Bearer <access token>` from the account service. The token must be an ES256 `at+jwt` for the audience the deployment sets in `AUDIENCE`, unexpired and not signed out.

Every endpoint can return these errors.

| Status | When                                                                                                 |
| ------ | ---------------------------------------------------------------------------------------------------- |
| 401    | The token is missing, malformed, forged, expired, for another audience, or signed out. Sign in again |
| 403    | The token lacks the scope the endpoint needs. The `WWW-Authenticate` header names it                 |
| 404    | No such endpoint                                                                                     |

## GET /me

Who is signed in.

- **Scope:** `takeaway:read`
- **Response:** `{ "id": "usr_…", "email": "…", "name": "…" | null }`

## GET /allowance

The person's allowance and what is left of it, read fresh on every call.

- **Scope:** `takeaway:read`
- **Response:** `{ "plan", "status", "period": { "start", "end" }, "limits", "used", "remaining", "asOf" }`. `remaining.transcribe_seconds` is the transcription time left.

## POST /trial

Starts the one trial an account gets. Asks the account service to confirm the session first. It passes the caller's access token as proof too.

- **Scope:** `takeaway:write`
- **Response:** the allowance, as above.

## POST /signout-everywhere

Signs the person out on every device. Live calls end within about a second. The API hands the account service the caller's own access token as proof, so only the app's own sign-in can do this.

- **Scope:** `takeaway:write`
- **Response:** 204, no body.

## DELETE /account

Starts deleting the account across every app. Asks the account service to confirm the session first.

- **Scope:** `takeaway:write`
- **Response:** `{ "status": "deleting" | "gone" }`

## POST /llm/messages

Hosted summaries and chat. Send a Messages API body and read the reply as a server-sent event stream.

- **Scope:** `takeaway:write`
- **Model:** the one set in the deployment's `LLM_MODEL`. The API replaces `model` with it and offers no provider-run tools.
- **Metering:** input and output tokens count against `ai_tokens`.
- **Response:** the stream, or 402 when no AI tokens are left.

## POST /listen and POST /stt/listen

A finished recording, transcribed after the meeting. `/stt/listen` is the path the Takeaway apps use. Both behave the same.

- **Scope:** `takeaway:record`
- **Request:** the audio file as the body, with its `Content-Type` (for example `audio/mpeg` or `audio/wav`).
- **Query:**

  | Name         | Meaning                                                                 |
  | ------------ | ----------------------------------------------------------------------- |
  | `language`   | A spoken language to expect, such as `en`. Repeat for several, up to 10 |
  | `keyword`    | A name or term the meeting uses. Up to 100, each up to 100 characters   |
  | `meeting_id` | The app's id for the meeting, used in the usage record                  |

- **Metering:** the recording's length counts against `transcribe_seconds`.
- **Privacy:** the speech provider deletes the recording and its transcript before the API answers.
- **Response:** a file transcript: `results.channels[0].alternatives[0]` holds `transcript` and `words`, each word with `word`, `punctuated_word`, `start` and `end` in seconds, `confidence` and `speaker` (0, 1, ...).
- **Errors:**

  | Status | When                                                          |
  | ------ | ------------------------------------------------------------- |
  | 400    | The body was empty                                            |
  | 401    | The person signed out or the account was deleted              |
  | 402    | No transcription time is left                                 |
  | 502    | The speech provider couldn't transcribe it, try again         |
  | 503    | Paused until tomorrow (UTC) or unavailable. See `Retry-After` |
