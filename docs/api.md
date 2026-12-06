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

The person's allowance and what is left of it. Cached for up to 5 minutes.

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

## GET /listen and GET /stt/listen

A live call, as a WebSocket. `/stt/listen` is the path the Takeaway apps use. Both behave the same.

- **Scope:** `takeaway:record`
- **Request:** a WebSocket upgrade. Binary messages are 16-bit linear PCM audio. Text messages are passed to the speech provider as they are (`KeepAlive`, `Finalize`, `CloseStream`).
- **Query:**

  | Name          | Meaning                                                           |
  | ------------- | ----------------------------------------------------------------- |
  | `sample_rate` | 8000 to 48000. Default 16000                                      |
  | `channels`    | 1 or 2. Default 1. Two channels are transcribed separately        |
  | `model`       | A speech model. `cloud`, or nothing, means the default            |
  | `language`    | Once for one language. Repeated, or absent, means several         |
  | `keyword`     | A custom word to listen for. Up to 100, each up to 100 characters |
  | `meeting_id`  | The app's id for the meeting, used in the usage record            |

- **Response:** the speech provider's transcript messages, as text.
- **Errors before the call starts:**

  | Status | When                                             |
  | ------ | ------------------------------------------------ |
  | 400    | The sample rate or channel count is out of range |
  | 402    | No transcription time is left                    |
  | 426    | The request wasn't a WebSocket upgrade           |
  | 502    | The speech provider couldn't be reached          |

- **Close codes:**

  | Code | When                                                                         |
  | ---- | ---------------------------------------------------------------------------- |
  | 1000 | The call ended normally                                                      |
  | 4001 | The person signed out                                                        |
  | 4002 | The transcription limit was reached. The provider finishes what it has first |
  | 4003 | The account was deleted                                                      |
  | 1011 | The speech provider failed                                                   |
