// Takeaway's Worker. The shapes it shares with the account service are in src/platform.ts.
// It checks tokens itself, keeps sign-outs and the plan in each user's Durable Object, relays
// live audio to Deepgram, and puts usage and events on the platform's ledger queue.
// Logs carry failures only: never audio, transcripts, a call's settings or anything a person said.
import { DurableObject, WorkerEntrypoint } from "cloudflare:workers";

import { Meter } from "./meter";
import {
  REVOCATION_TTL_SECONDS,
  isRevoked,
  revokedInKv,
  verifyAccessToken,
  type AccessClaims,
  type Allowance,
  type AppApiRpc,
  type LedgerMessage,
  type PlatformHooks as Hooks,
  type Revocation,
} from "./platform";

const DEEPGRAM_LISTEN = "https://api.deepgram.com/v1/listen";
/** What a client may pass to Deepgram. Encoding, rate, channels and the training opt-out are set here. */
const PASS_THROUGH = new Set([
  "model",
  "language",
  "detect_language",
  "multichannel",
  "diarize",
  "punctuate",
  "smart_format",
  "interim_results",
  "endpointing",
  "utterance_end_ms",
  "vad_events",
  "keyterm",
  "keywords",
  "numerals",
  "filler_words",
  "profanity_filter",
]);
/**
 * The Takeaway apps ask in their own words: `model=cloud`, one `language` per spoken language
 * and `keyword` for custom words. This turns that into Deepgram's settings.
 */
function appSettings(
  from: URLSearchParams,
  to: URLSearchParams,
  channels: number,
): void {
  const model = to.get("model");
  if (!model || model === "cloud" || !/^[a-z0-9-]{1,40}$/.test(model))
    to.set("model", "nova-3");
  const languages = to.getAll("language");
  if (languages.length !== 1) to.set("language", "multi");
  for (const word of from.getAll("keyword").slice(0, 100))
    if (word.length <= 100) to.append("keyterm", word);
  if (channels === 2) to.set("multichannel", "true");
  for (const key of ["interim_results", "smart_format", "punctuate"])
    if (!to.has(key)) to.set(key, "true");
  if (channels === 1 && !to.has("diarize")) to.set("diarize", "true");
}

const ALLOWANCE_CACHE_MS = 5 * 60_000;
/** Ask the platform again this close to the limit, so an upgrade mid-call doesn't cut the audio. */
const REASK_BEFORE_SECONDS = 60;
/** The verified claims, passed from the Worker to the user's Durable Object. Clients can't reach it directly. */
const CLAIMS = "cs-claims";

const platform = (env: Env) => env.PLATFORM as unknown as AppApiRpc;
const user = (env: Env, userId: string) =>
  env.USERS.get(env.USERS.idFromName(userId));

interface Call {
  claims: AccessClaims;
  end(code: number, reason: string): void;
}

/** One per user. Holds what the platform pushes (sign-outs), caches the plan, and runs live calls. */
export class UserState extends DurableObject<Env> {
  private calls = new Set<Call>();
  private cached?: { allowance: Allowance; at: number };

  async setRevocation(r: Revocation) {
    await this.ctx.storage.put("revocation", r);
    // Last call wins. Tokens live 10 minutes, so after 15 the record has nothing left to refuse.
    await this.ctx.storage.setAlarm(Date.now() + REVOCATION_TTL_SECONDS * 1000);
    for (const call of this.calls)
      if (isRevoked(call.claims, r)) call.end(4001, "signed out");
  }

  async alarm() {
    // Only the sign-out record expires. The deletion tombstone stays for good.
    await this.ctx.storage.delete("revocation");
  }

  private async revoked(claims: AccessClaims) {
    if (await this.ctx.storage.get("deleted")) return true;
    return isRevoked(
      claims,
      await this.ctx.storage.get<Revocation>("revocation"),
    );
  }

  private async allowance(userId: string, fresh = false): Promise<Allowance> {
    if (
      !fresh &&
      this.cached &&
      Date.now() - this.cached.at < ALLOWANCE_CACHE_MS
    )
      return this.cached.allowance;
    const allowance = await platform(this.env).allowance(userId);
    this.cached = { allowance, at: Date.now() };
    return allowance;
  }

  /** Null when this token was signed out. */
  async allowanceFor(claims: AccessClaims): Promise<Allowance | null> {
    return (await this.revoked(claims)) ? null : this.allowance(claims.sub);
  }

  /** Null when this token was signed out or the account is deleted. */
  async startTrial(claims: AccessClaims): Promise<Allowance | null> {
    if (await this.revoked(claims)) return null;
    const allowance = await platform(this.env).startTrial(claims.sub);
    this.cached = { allowance, at: Date.now() };
    return allowance;
  }

  /** deleteUser: leave the tombstone first, so nothing for this user is served or written again. */
  async forget() {
    await this.ctx.storage.put("deleted", true);
    for (const call of this.calls) call.end(4003, "account deleted");
    this.cached = undefined;
  }

  /** A live call, as a WebSocket. Binary messages are linear16 audio; text goes to Deepgram as is. */
  async fetch(req: Request): Promise<Response> {
    const claims: AccessClaims = JSON.parse(req.headers.get(CLAIMS)!);
    if (await this.revoked(claims))
      return new Response("signed out", { status: 401 });
    const query = new URL(req.url).searchParams;
    const sampleRate = Number(query.get("sample_rate") ?? 16000);
    const channels = Number(query.get("channels") ?? 1);
    if (
      !Number.isInteger(sampleRate) ||
      sampleRate < 8000 ||
      sampleRate > 48000 ||
      (channels !== 1 && channels !== 2)
    ) {
      return new Response(
        "send linear16 audio at 8 to 48 kHz, in one or two channels",
        { status: 400 },
      );
    }
    const meeting = query.get("meeting_id") ?? "";
    const ref = /^[\w-]{1,64}$/.test(meeting)
      ? meeting
      : `mtg_${crypto.randomUUID()}`;

    // shortcut: each call is metered against the allowance read when it starts, upgrade to a
    // count shared by the live calls in this object when use is reported per call.
    const start = await this.allowance(claims.sub, true);
    const meter = new Meter(
      sampleRate * channels * 2,
      start.remaining.transcribe_seconds ?? 0,
    );
    if (meter.over)
      return new Response("no transcription time left", { status: 402 });

    const url = new URL(DEEPGRAM_LISTEN);
    for (const [key, value] of query)
      if (PASS_THROUGH.has(key)) url.searchParams.append(key, value);
    appSettings(query, url.searchParams, channels);
    url.searchParams.set("encoding", "linear16");
    url.searchParams.set("sample_rate", String(sampleRate));
    url.searchParams.set("channels", String(channels));
    url.searchParams.set("mip_opt_out", "true"); // keeps the audio out of Deepgram's model training
    const upstream = (
      await fetch(url, {
        headers: {
          Upgrade: "websocket",
          Authorization: `Token ${this.env.DEEPGRAM_API_KEY}`,
        },
      })
    ).webSocket;
    if (!upstream)
      return new Response("transcription is unavailable, try again", {
        status: 502,
      });

    const [client, server] = Object.values(new WebSocketPair());
    // The standard default is Blob, which has no byteLength to meter.
    server.binaryType = "arraybuffer";
    upstream.accept();
    server.accept();

    const at = () => new Date().toISOString();
    const usage = (quantity: number): LedgerMessage => ({
      v: 1,
      kind: "usage",
      id: crypto.randomUUID(),
      app: "takeaway",
      userId: claims.sub,
      metric: "transcribe_live_seconds",
      quantity,
      at: at(),
      ref,
    });
    let ended = false;
    let asked = false;
    let stopping: [number, string] | undefined;
    const call: Call = {
      claims,
      end: (code, reason) => {
        if (ended) return;
        ended = true;
        this.calls.delete(call);
        const rest = meter.flush();
        const messages = rest > 0 ? [usage(rest)] : [];
        if (meter.counted > 0) {
          messages.push({
            v: 1,
            kind: "event",
            id: crypto.randomUUID(),
            app: "takeaway",
            userId: claims.sub,
            type: "meeting.recorded",
            at: at(),
            subject: { type: "meeting", id: ref },
          });
        }
        this.ledger(messages);
        for (const ws of [server, upstream]) {
          try {
            ws.close(code, reason);
          } catch {
            // already closed
          }
        }
      },
    };
    this.calls.add(call);

    server.addEventListener("message", ({ data }) => {
      if (ended) return;
      if (typeof data === "string") return upstream.send(data); // KeepAlive, Finalize, CloseStream
      if (stopping) return;
      const due = meter.add((data as ArrayBuffer).byteLength);
      upstream.send(data);
      this.ledger(due.map(usage));
      if (!asked && meter.counted >= meter.left - REASK_BEFORE_SECONDS) {
        asked = true;
        // Counts an upgrade (a bigger limit). If the ask fails, the call stops at the first limit.
        const reask = this.allowance(claims.sub, true).then((now) => {
          meter.left += Math.max(
            0,
            (now.limits.transcribe_seconds ?? 0) -
              (start.limits.transcribe_seconds ?? 0),
          );
        });
        this.ctx.waitUntil(
          reask.catch((e) => console.error("allowance re-ask failed", e)),
        );
      }
      if (meter.over) {
        // Let Deepgram finish what it has, then close the call with the reason.
        stopping = [4002, "transcription limit reached"];
        upstream.send(JSON.stringify({ type: "CloseStream" }));
      }
    });
    upstream.addEventListener("message", ({ data }) => {
      try {
        server.send(data);
      } catch {
        // the client is gone; its close event ends the call
      }
    });
    server.addEventListener("close", () => call.end(1000, "done"));
    server.addEventListener("error", () => call.end(1011, "client error"));
    upstream.addEventListener("close", () =>
      call.end(...(stopping ?? [1000, "done"])),
    );
    upstream.addEventListener("error", () =>
      call.end(1011, "transcription failed"),
    );

    return new Response(null, { status: 101, webSocket: client });
  }

  private ledger(messages: LedgerMessage[]) {
    if (!messages.length) return;
    // At-least-once is fine: the platform drops repeats by id.
    const send = this.env.PLATFORM_LEDGER.sendBatch(
      messages.map((body) => ({ body })),
    );
    this.ctx.waitUntil(
      send.catch((e) => console.error("ledger send failed", e)),
    );
  }
}

/** Only the platform binds to this. It has no public route. */
export class PlatformHooks extends WorkerEntrypoint<Env> implements Hooks {
  async revoke(userId: string, r: Revocation) {
    await user(this.env, userId).setRevocation(r);
  }

  async deleteUser(userId: string) {
    await user(this.env, userId).forget();
    return { done: true as const };
  }

  /** Notes live on the person's devices, so there is nothing here to export. */
  async exportUser(_userId: string) {
    return new ReadableStream<Uint8Array>({ start: (c) => c.close() });
  }
}

/** Each route and the scope it needs. */
const ROUTES: Record<string, string> = {
  "GET /listen": "takeaway:record",
  // The path the Takeaway apps use for hosted speech.
  "GET /stt/listen": "takeaway:record",
  "GET /allowance": "takeaway:read",
  "GET /me": "takeaway:read",
  "POST /trial": "takeaway:write",
  "POST /signout-everywhere": "takeaway:write",
  "DELETE /account": "takeaway:write",
  // Hosted summaries and chat. The apps send a Messages API body.
  "POST /llm/messages": "takeaway:write",
};

/**
 * The connector's door into Takeaway, reached only over the platform's service binding, which has
 * already checked the token. Meetings live on the person's own devices, so there is nothing hosted
 * to offer an AI tool. It speaks enough MCP to say so.
 */
export class McpHandler extends WorkerEntrypoint<Env> {
  async fetch(req: Request): Promise<Response> {
    if (req.method !== "POST")
      return new Response(null, { status: 405, headers: { Allow: "POST" } });
    const call = await req
      .json<{
        id?: unknown;
        method?: string;
        params?: { protocolVersion?: string };
      }>()
      .catch(() => null);
    const reply = (body: object) =>
      Response.json({ jsonrpc: "2.0", id: call?.id ?? null, ...body });
    if (!call || typeof call.method !== "string")
      return reply({ error: { code: -32600, message: "Invalid request" } });
    if (call.id === undefined) return new Response(null, { status: 202 }); // a notification
    switch (call.method) {
      case "initialize":
        return reply({
          result: {
            protocolVersion: call.params?.protocolVersion ?? "2025-06-18",
            capabilities: { tools: {} },
            serverInfo: { name: "takeaway", version: "0.1.0" },
          },
        });
      case "ping":
        return reply({ result: {} });
      case "tools/list":
        return reply({ result: { tools: [] } });
      default:
        return reply({ error: { code: -32601, message: "Method not found" } });
    }
  }
}

/** Input and output tokens of one streamed Messages API reply, cache reads and writes included. */
export async function tokensUsed(
  stream: ReadableStream<Uint8Array>,
): Promise<number> {
  let input = 0;
  let output = 0;
  let rest = "";
  const count = (line: string) => {
    if (!line.startsWith("data: ")) return;
    try {
      const event = JSON.parse(line.slice(6));
      const usage = event.message?.usage ?? event.usage ?? {};
      if (event.type === "message_start")
        input =
          (usage.input_tokens ?? 0) +
          (usage.cache_creation_input_tokens ?? 0) +
          (usage.cache_read_input_tokens ?? 0);
      // Cumulative, so the last one wins.
      if (usage.output_tokens !== undefined) output = usage.output_tokens;
    } catch {
      // Not ours to fix. The person still gets the stream.
    }
  };
  const decoder = new TextDecoder();
  for await (const chunk of stream) {
    const lines = (rest + decoder.decode(chunk, { stream: true })).split("\n");
    rest = lines.pop() ?? "";
    lines.forEach(count);
  }
  count(rest);
  return input + output;
}

/** Adds the operator's key and model to the app's request, streams the reply back and meters its tokens. */
async function llm(
  req: Request,
  env: Env,
  ctx: ExecutionContext,
  userId: string,
): Promise<Response> {
  const body = await req.json<Record<string, unknown>>().catch(() => null);
  if (!body || typeof body !== "object" || !Array.isArray(body.messages))
    return new Response("expected a Messages API body", { status: 400 });
  // The model comes from this deployment's settings, and provider-run tools are not offered.
  body.model = env.LLM_MODEL;
  body.stream = true;
  // The model thinks inside this budget too, so a small ask would cut the answer short.
  body.max_tokens = Math.max(Number(body.max_tokens) || 0, 16000);
  if (Array.isArray(body.tools))
    body.tools = body.tools.filter(
      (tool) => !tool?.type || tool.type === "custom",
    );
  // Any provider that speaks the Anthropic Messages API. Anthropic takes x-api-key, others a bearer token.
  const base = env.LLM_BASE_URL || "https://api.anthropic.com/v1";
  const auth: Record<string, string> =
    new URL(base).hostname === "api.anthropic.com"
      ? { "x-api-key": env.LLM_API_KEY }
      : { authorization: `Bearer ${env.LLM_API_KEY}` };
  const upstream = await fetch(`${base}/messages`, {
    method: "POST",
    headers: {
      "content-type": "application/json",
      ...auth,
      "anthropic-version": "2023-06-01",
    },
    body: JSON.stringify(body),
  });
  if (!upstream.ok || !upstream.body) {
    // 4xx is the app's request and worth showing it. Anything else is ours, and says nothing.
    const theirs =
      upstream.status >= 400 &&
      upstream.status < 500 &&
      upstream.status !== 401;
    return new Response(theirs ? upstream.body : "the model is unavailable", {
      status: theirs ? upstream.status : 502,
    });
  }
  const [reply, counted] = upstream.body.tee();
  ctx.waitUntil(
    tokensUsed(counted).then(async (quantity) => {
      if (quantity > 0)
        await env.PLATFORM_LEDGER.send({
          v: 1,
          kind: "usage",
          id: crypto.randomUUID(),
          app: "takeaway",
          userId,
          metric: "ai_tokens",
          quantity,
          at: new Date().toISOString(),
        });
    }),
  );
  return new Response(reply, {
    headers: {
      "content-type": "text/event-stream",
      "cache-control": "no-store",
    },
  });
}

const signIn = () =>
  new Response("sign in again", {
    status: 401,
    headers: { "WWW-Authenticate": 'Bearer error="invalid_token"' },
  });

export default {
  async fetch(req, env, ctx): Promise<Response> {
    let claims: AccessClaims;
    let token: string;
    try {
      token =
        req.headers.get("Authorization")?.match(/^Bearer (.+)$/)?.[1] ?? "";
      claims = await verifyAccessToken(token, {
        jwks: JSON.parse(env.PLATFORM_JWKS),
        issuer: env.PLATFORM_ISSUER,
        audience: env.AUDIENCE,
      });
    } catch {
      return signIn();
    }
    const route = `${req.method} ${new URL(req.url).pathname}`;
    const scope = ROUTES[route];
    if (!scope) return new Response("Not found", { status: 404 });
    if (!claims.scope.split(" ").includes(scope)) {
      return new Response(`needs ${scope}`, {
        status: 403,
        headers: {
          "WWW-Authenticate": `Bearer error="insufficient_scope", scope="${scope}"`,
        },
      });
    }
    const me = user(env, claims.sub);

    // Through the user's Durable Object, which hears a sign-out within seconds.
    if (route === "GET /listen" || route === "GET /stt/listen") {
      if (req.headers.get("Upgrade")?.toLowerCase() !== "websocket")
        return new Response("expected a WebSocket", { status: 426 });
      return me.fetch(
        new Request(req.url, {
          headers: { Upgrade: "websocket", [CLAIMS]: JSON.stringify(claims) },
        }),
      );
    }
    if (route === "GET /allowance" || route === "POST /llm/messages") {
      const allowance = await me.allowanceFor(claims);
      if (!allowance) return signIn();
      if (route === "GET /allowance") return Response.json(allowance);
      // shortcut: the allowance is checked before the reply, not reserved, upgrade to a reservation when replies are metered as they stream.
      if ((allowance.remaining.ai_tokens ?? 0) <= 0)
        return new Response("no AI tokens left", { status: 402 });
      return llm(req, env, ctx, claims.sub);
    }

    // The rest reads the KV copy, at most about a minute behind.
    if (await revokedInKv(env.PLATFORM_REVOCATIONS, claims)) return signIn();
    if (route === "GET /me")
      return Response.json(await platform(env).user(claims.sub));
    if (route === "POST /signout-everywhere") {
      await platform(env).signOutEverywhere(token);
      return new Response(null, { status: 204 });
    }
    // A plan change or deletion is rare and sensitive, so ask the platform live.
    if (!(await platform(env).checkSession(claims)).ok) return signIn();
    if (route === "POST /trial") {
      const allowance = await me.startTrial(claims);
      return allowance ? Response.json(allowance) : signIn();
    }
    return Response.json(await platform(env).deleteAccount(token)); // DELETE /account, the token is the proof the user asked
  },
} satisfies ExportedHandler<Env>;
