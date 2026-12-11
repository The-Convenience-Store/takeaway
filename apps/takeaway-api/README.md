# Takeaway API

A Cloudflare Worker for people who sign in to Takeaway. It checks their access token, sends finished recordings to a speech provider and summary requests to a language model, and reports usage to the account service.

It stores no audio and no transcript. The endpoints are in [docs/api.md](../../docs/api.md), and how it fits with the rest is in [ARCHITECTURE.md](../../ARCHITECTURE.md).

## What it needs

Everything below is read in `src/index.ts` and typed in `src/env.d.ts`. `wrangler.jsonc` shows the shape of a deployment, with example values.

### Bindings

| Name | Kind | What it is for |
| --- | --- | --- |
| `PLATFORM` | Service binding to `platform-metering`, entrypoint `AppApi`, props `{ "app": "takeaway" }` | Asks the account service for a person's allowance, their profile, a trial, a session check, sign-out everywhere and account deletion |
| `PLATFORM_LEDGER` | Queue producer, queue `platform-ledger-takeaway` | Sends usage and event messages to the account service |
| `PLATFORM_REVOCATIONS` | KV namespace | A read-only copy of recent sign-outs, kept by the account service |
| `USERS` | Durable Object namespace, class `UserState`, SQLite-backed | One object per person. Holds their sign-out record and caches their allowance for 5 minutes |

### Variables

| Name | What it is for |
| --- | --- |
| `PLATFORM_ISSUER` | The address of the account service. A token's `iss` must match it |
| `AUDIENCE` | The address a token must be made for. A token's `aud` must match it. Build or run the Mac app with `TAKEAWAY_AUDIENCE` set to the same value |
| `LLM_MODEL` | The model id used for hosted summaries and chat. It replaces whatever model a request names |
| `LLM_BASE_URL` | Where summary and chat requests go. Any provider that speaks the Anthropic Messages API works, such as `https://api.anthropic.com/v1` or `https://openrouter.ai/api/v1`. Defaults to Anthropic |
| `PLATFORM_JWKS` | The account service's public signing keys, as JWKS JSON. Tokens are checked against these. A token signed with a key not listed here sends the Worker to the issuer's `/.well-known/jwks.json`, at most once a minute, so a key rotation needs no redeploy. Set it in your own copy of the config, or in `.dev.vars` locally |

### Secrets

| Name | What it is for |
| --- | --- |
| `SONIOX_API_KEY` | The key for the speech provider, which transcribes finished recordings |
| `LLM_API_KEY` | The key for the model provider at `LLM_BASE_URL` |

Set them with `wrangler secret put <NAME>` when deployed, and in `.dev.vars` locally. No value is in this repository.

### What it exports

The account service binds to two entrypoints. Neither has a public route.

- `PlatformHooks` has `revoke`, `deleteUser` and `exportUser`.
- `McpHandler` answers MCP requests. It lists no tools, because meetings live on the person's own devices.

The shapes both sides share are in `src/platform.ts`.

## Tests and typecheck

Install once from the repository root with `pnpm install --frozen-lockfile`. Then, in this folder:

```bash
pnpm test
```

```bash
pnpm run typecheck
```

The tests run inside the Workers runtime. `vitest.config.ts` makes a signing key for each run and supplies a stand-in for the account service, so they need no account and no secrets.

## Run it locally

```bash
cp .dev.vars.example .dev.vars
```

Fill in `.dev.vars`, then start the Worker.

```bash
pnpm dev
```

This runs `wrangler dev`. A request is accepted only when its token is signed by a key in `PLATFORM_JWKS` and names `PLATFORM_ISSUER` and `AUDIENCE`. Calls that ask for an allowance also need a Worker named `platform-metering` running beside it. Without one, those calls fail.

## Staging

Staging has its own config file, which is not committed.

```bash
cp wrangler.staging.example.jsonc wrangler.staging.local.jsonc
```

Replace each `REPLACE_WITH_…` value with the staging issuer and the id of the staging KV namespace. Set `PLATFORM_JWKS` to the staging signing keys. The file is gitignored, so those values stay on your machine.

```bash
pnpm exec wrangler deploy -c wrangler.staging.local.jsonc
```

The staging Worker is named `takeaway-api-staging`. It binds to `platform-metering-staging` and the queue `platform-ledger-takeaway-staging`. Staging is deployed from the `staging` branch and production from `main`.

## Running it yourself

This Worker is the hosted side of Takeaway. It runs only beside the account service. Every request needs a token signed by that service, and the Worker asks it for the person's allowance before it relays anything. The account service is in another repository, and the only stand-in for it is the one the tests use.

The Mac app works without this Worker. Skip the account step and pick an on-device model or your own provider key in Settings.
