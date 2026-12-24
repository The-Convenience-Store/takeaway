// Takeaway's Worker. The shapes it shares with the account service are in src/platform.ts.
// It checks tokens itself, keeps sign-outs and the plan in each user's Durable Object, sends
// finished recordings to Soniox, sends model requests through the platform's generate, and puts
// usage and events on the platform's ledger queue.
// Logs carry failures only: never audio, transcripts, custom words or anything a person said.
import { WorkerEntrypoint } from "cloudflare:workers";

import { alertOnErrors } from "./errors";
import { llmRoute } from "./llm";
import {
  platform,
  readBodyText,
  signIn,
  tooMany,
  unboundedBody,
} from "./metering";
import {
  type AccessClaims,
  type Jwks,
  type PlanChange,
  type PlatformHooks as Hooks,
  type Revocation,
  revokedInKv,
  TokenError,
  verifyAccessToken,
  type Refused,
} from "./platform";
import { recordRoute, viewPiece } from "./recordings";
import {
  dropReports,
  exportReports,
  fileReport,
  MAX_REPORT_BYTES,
  sweepReports,
} from "./reports";
import { sonioxCallback, sweepSoniox } from "./soniox";
import { user } from "./user-state";

const MAX_INVITES_BODY_BYTES = 16 * 1024;
/** {"clientId": "..."} with an id of at most 200 characters. */
const MAX_DISCONNECT_BODY_BYTES = 1024;
/** {"device": "<64 hex>"}, with room to spare. */
const MAX_TRIAL_BODY_BYTES = 1024;
/** A JSON-RPC request over the connector is small; cap the body before parsing it. */
const MAX_MCP_BODY_BYTES = 16 * 1024;
/** An email address is at most 254 characters. */
const MAX_EMAIL_LENGTH = 254;

/** Only the platform binds to this. It has no public route. */
export class PlatformHooks extends WorkerEntrypoint<Env> implements Hooks {
  async revoke(userId: string, r: Revocation) {
    await user(this.env, userId).setRevocation(r);
  }

  async deleteUser(userId: string) {
    await dropReports(this.env, userId);
    await user(this.env, userId).forget();
    return { done: true as const };
  }

  /** Billing changed the plan: the next request reads the new one, not the cached one (v0.25). */
  async planChanged(userId: string, _plan: PlanChange) {
    await user(this.env, userId).forgetAllowance();
  }

  /** Notes live on the person's devices; what is kept here is the reports they sent. */
  async exportUser(userId: string) {
    return exportReports(this.env, userId);
  }
}

/**
 * The connector's door into Takeaway, reached only over the platform's service binding, which has
 * already checked the token. Meetings live on the person's own devices, so there is nothing hosted
 * to offer an AI tool. It speaks enough MCP to say so.
 */
export class McpHandler extends WorkerEntrypoint<Env> {
  async fetch(req: Request): Promise<Response> {
    if (req.method !== "POST")
      return new Response(null, { status: 405, headers: { Allow: "POST" } });
    const text = await readBodyText(req, MAX_MCP_BODY_BYTES);
    if (text instanceof Response) return text;
    type McpCall = {
      id?: unknown;
      method?: unknown;
      params?: { protocolVersion?: unknown };
    };
    let call: McpCall | null = null;
    try {
      const parsed: unknown = JSON.parse(text);
      if (parsed && typeof parsed === "object" && !Array.isArray(parsed))
        call = parsed as McpCall;
    } catch {
      call = null;
    }
    const reply = (body: object) =>
      Response.json({ jsonrpc: "2.0", id: call?.id ?? null, ...body });
    if (!call || typeof call.method !== "string")
      return reply({ error: { code: -32600, message: "Invalid request" } });
    if (call.id === undefined) return new Response(null, { status: 202 }); // a notification
    switch (call.method) {
      case "initialize":
        return reply({
          result: {
            protocolVersion:
              typeof call.params?.protocolVersion === "string"
                ? call.params.protocolVersion
                : "2025-06-18",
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

/** One request invites at most this many people; the platform also limits per day. */
export const MAX_INVITES = 20;

/** The trimmed, lower-cased, de-duplicated emails of an invite body, or null when it isn't one. */
export function inviteEmails(body: unknown): string[] | null {
  const list = (body as { emails?: unknown } | null)?.emails;
  if (!Array.isArray(list) || list.length === 0 || list.length > MAX_INVITES)
    return null;
  if (!list.every((email) => typeof email === "string")) return null;
  const emails = [
    ...new Set(list.map((email: string) => email.trim().toLowerCase())),
  ];
  return emails.every(
    (email) =>
      email.length <= MAX_EMAIL_LENGTH &&
      /^[^\s@]+@[^\s@]+\.[^\s@]+$/.test(email),
  )
    ? emails
    : null;
}

/**
 * Platform's answer about connected assistants, as is; a refusal or a failure is an error the app
 * can tell apart, never an empty list that would read as "nothing connected".
 */
async function assistantsAnswer(
  ask: () => Promise<unknown>,
): Promise<Response> {
  let answer: unknown;
  try {
    answer = await ask();
  } catch {
    // Who or which assistant isn't logged: only that Platform failed.
    console.error("assistants call failed");
    return Response.json(
      { error: "unavailable" },
      { status: 503, headers: { "Retry-After": "60" } },
    );
  }
  const refused = answer as (Partial<Refused> & { refused?: boolean }) | null;
  // An assistant's own token is answered { refused: true } (v0.27 §20): only the person may ask.
  if (refused && typeof refused === "object" && refused.refused === true)
    return Response.json({ error: "refused" }, { status: 403 });
  if (refused && typeof refused === "object" && refused.ok === false)
    return refused.reason === "signed_out"
      ? signIn()
      : Response.json(
          { error: refused.reason ?? "unavailable" },
          { status: 503 },
        );
  return Response.json(answer);
}

/** Keys fetched from the issuer after a rotation, added to the configured ones. */
let fetchedKeys: Jwks["keys"] = [];

/**
 * Checks a token against the configured keys and any fetched since. A key id neither knows sends
 * this request to the issuer's JWKS, cached at Cloudflare's edge for a minute, so a rotation
 * signs no one out and a key id nobody has can't make us fetch more than the cache does.
 */
async function verify(token: string, env: Env): Promise<AccessClaims> {
  const check = () =>
    verifyAccessToken(token, {
      jwks: { keys: [...JSON.parse(env.PLATFORM_JWKS).keys, ...fetchedKeys] },
      issuer: env.PLATFORM_ISSUER,
      audience: env.AUDIENCE,
    });
  try {
    return await check();
  } catch (e) {
    if (!(e instanceof TokenError && e.message === "unknown key")) throw e;
  }
  // Per request: a promise can't be shared across requests in a Worker.
  const res = await fetch(
    new URL("/.well-known/jwks.json", env.PLATFORM_ISSUER),
    {
      cf: { cacheTtl: 60, cacheEverything: true },
      signal: AbortSignal.timeout(3000),
    },
  ).catch(() => null);
  const { keys } = res?.ok
    ? await res.json<Partial<Jwks>>().catch(() => ({}) as Partial<Jwks>)
    : {};
  if (Array.isArray(keys)) fetchedKeys = keys;
  return check();
}

/**
 * Takeaway's own sign-in clients, as the account service's contract lists them. Outside AI tools
 * can be granted this audience too, but they reach Takeaway through the connector instead.
 */
const CLIENTS = new Set([
  "takeaway-desktop",
  "takeaway-desktop-dev",
  "takeaway-desktop-staging",
  "takeaway-desktop-nightly",
  "takeaway-mobile",
  "takeaway-mobile-dev",
  "takeaway-mobile-staging",
  "takeaway-web",
]);

/** What a route handler gets. */
export interface Call {
  req: Request;
  env: Env;
  ctx: ExecutionContext;
  claims: AccessClaims;
  token: string;
  jobId?: string;
}

/**
 * How a route checks that the token wasn't signed out. none: the route checks it itself, or live.
 * kv: the KV copy first, at most about a minute behind. read: the KV copy alongside the work, for
 * reads with no side effects. live: the KV copy, then the platform, for rare, sensitive changes.
 */
type Check = "none" | "kv" | "read" | "live";

export interface Route {
  scope: "takeaway:record" | "takeaway:read" | "takeaway:write";
  check: Check;
  limiter?: (env: Env) => RateLimit | undefined;
  run: (c: Call) => Promise<Response>;
}

const record = (job: boolean): Route => ({
  scope: "takeaway:record",
  check: "none",
  limiter: (env) => env.STT_LIMITER,
  run: (c) => recordRoute(c.req, c.env, c.ctx, c.claims, c.token, job),
});

/**
 * Every route, the scope it needs and what it does, in one place. A request that matches none is
 * a 404, so a route can never fall through to another route's work.
 */
const ROUTES: Record<string, Route> = {
  // A finished recording, transcribed after the meeting.
  "POST /listen": record(false),
  // The path the Takeaway apps use for hosted speech.
  "POST /stt/listen": record(false),
  // The same, as a background job the app polls, so a dropped connection or a sleep loses nothing.
  "POST /stt/jobs": record(true),
  "GET /stt/jobs/:id": {
    scope: "takeaway:record",
    check: "kv",
    limiter: (env) => env.POLL_LIMITER,
    run: (c) => viewPiece(c.env, c.claims.sub, c.jobId!),
  },
  // Live, since the app asks right after a purchase.
  "GET /allowance": {
    scope: "takeaway:read",
    check: "none",
    run: async (c) => {
      const allowance = await user(c.env, c.claims.sub).allowanceFor(
        c.claims,
        true,
      );
      return allowance ? Response.json(allowance) : signIn();
    },
  },
  "GET /me": {
    scope: "takeaway:read",
    check: "read",
    run: async (c) => Response.json(await platform(c.env).user(c.claims.sub)),
  },
  // Referral link, counts and invite emails.
  "GET /referrals": {
    scope: "takeaway:read",
    check: "read",
    run: async (c) =>
      Response.json(await platform(c.env).referral(c.claims.sub)),
  },
  // The AI assistants the person connected, and cutting one off (Platform v0.27, section 20).
  "GET /assistants": {
    scope: "takeaway:read",
    check: "kv",
    run: (c) => assistantsAnswer(() => platform(c.env).assistants(c.token)),
  },
  "POST /assistants/disconnect": {
    scope: "takeaway:write",
    check: "kv",
    run: async (c) => {
      const refused = unboundedBody(c.req, MAX_DISCONNECT_BODY_BYTES);
      if (refused) return refused;
      const text = await readBodyText(c.req, MAX_DISCONNECT_BODY_BYTES);
      if (text instanceof Response) return text;
      let body: unknown = null;
      try {
        body = JSON.parse(text);
      } catch {
        body = null;
      }
      const { clientId } = (body && typeof body === "object" ? body : {}) as {
        clientId?: unknown;
      };
      if (typeof clientId !== "string" || !clientId || clientId.length > 200)
        return new Response("expected { clientId }", { status: 400 });
      return assistantsAnswer(() =>
        platform(c.env).disconnectAssistant(c.token, clientId),
      );
    },
  },
  // Report a problem: the person's words and, if they ticked it, the app's scrubbed logs.
  "POST /report": {
    scope: "takeaway:write",
    check: "kv",
    limiter: (env) => env.REPORT_LIMITER,
    run: async (c) => {
      const refused = unboundedBody(c.req, MAX_REPORT_BYTES);
      if (refused) return refused;
      return fileReport(c.req, c.env, c.ctx, c.claims.sub);
    },
  },
  "POST /invites": {
    scope: "takeaway:write",
    check: "kv",
    run: async (c) => {
      const refused = unboundedBody(c.req, MAX_INVITES_BODY_BYTES);
      if (refused) return refused;
      const text = await readBodyText(c.req, MAX_INVITES_BODY_BYTES);
      if (text instanceof Response) return text;
      let parsed: unknown = null;
      try {
        parsed = JSON.parse(text);
      } catch {
        parsed = null;
      }
      const emails = inviteEmails(parsed);
      if (!emails)
        return new Response(
          `expected { emails: [...] }, at most ${MAX_INVITES}`,
          { status: 400 },
        );
      // The email says who it's from; the platform has no names, so it gets the account's.
      const name =
        (await platform(c.env).user(c.claims.sub))?.name ?? undefined;
      return Response.json(
        await platform(c.env).invite(c.claims.sub, emails, name || undefined),
      );
    },
  },
  "POST /signout-everywhere": {
    scope: "takeaway:write",
    check: "kv",
    run: async (c) => {
      await platform(c.env).signOutEverywhere(c.token);
      return new Response(null, { status: 204 });
    },
  },
  "POST /trial": {
    scope: "takeaway:write",
    check: "live",
    run: async (c) => {
      // {"device": "<64 hex>"} at most, or no body at all from older apps.
      const refused = c.req.body && unboundedBody(c.req, MAX_TRIAL_BODY_BYTES);
      if (refused) return refused;
      let body: { device?: unknown } | null = {};
      if (c.req.body) {
        const text = await readBodyText(c.req, MAX_TRIAL_BODY_BYTES);
        if (text instanceof Response) return text;
        try {
          const parsed: unknown = JSON.parse(text);
          body =
            parsed && typeof parsed === "object"
              ? (parsed as { device?: unknown })
              : {};
        } catch {
          body = {};
        }
      }
      // Already a hash; anything else is dropped, as Platform would.
      const device =
        typeof body?.device === "string" && /^[0-9a-f]{64}$/.test(body.device)
          ? body.device
          : undefined;
      const allowance = await user(c.env, c.claims.sub).startTrial(
        c.claims,
        device,
      );
      return allowance ? Response.json(allowance) : signIn();
    },
  },
  // The token is the proof the user asked.
  "DELETE /account": {
    scope: "takeaway:write",
    check: "live",
    run: async (c) => {
      const deleted = await platform(c.env).deleteAccount(c.token);
      // A deleted account takes its reports with it.
      if (deleted.status !== "owns_team")
        c.ctx.waitUntil(dropReports(c.env, c.claims.sub));
      return Response.json(deleted);
    },
  },
  // Hosted summaries and chat. The apps send a Messages API body; Platform's generate answers it.
  "POST /llm/messages": {
    scope: "takeaway:write",
    check: "none",
    limiter: (env) => env.LLM_LIMITER,
    run: (c) => llmRoute(c.req, c.env, c.ctx, c.claims, c.token),
  },
};

/** The route for a request, or undefined. Own keys only, so no prototype name ever matches. */
export function routeFor(
  method: string,
  path: string,
): { key: string; route?: Route; jobId?: string } {
  const jobId = path.match(/^\/stt\/jobs\/(chunk_[\w.:-]{1,120})$/)?.[1];
  const key = `${method} ${jobId ? "/stt/jobs/:id" : path}`;
  return {
    key,
    route: Object.hasOwn(ROUTES, key) ? ROUTES[key] : undefined,
    jobId,
  };
}

/**
 * False only when the limiter says so. A limiter that fails lets a signed-in person through and is
 * logged: it only slows abuse, while plan hours and billing holds are checked after it.
 */
const withinLimit = (limiter: RateLimit, key: string) =>
  Promise.resolve()
    .then(() => limiter.limit({ key }))
    .then(
      (answer) => answer.success,
      () => (console.error("rate limiter failed"), true),
    );

/** Runs a route behind its sign-out check. */
export async function runChecked(route: Route, c: Call): Promise<Response> {
  const revoked = () => revokedInKv(c.env.PLATFORM_REVOCATIONS, c.claims);
  if (route.check === "read") {
    // The KV read and the work start together; a signed-out token still gets nothing back, and an
    // error from the work never hides that it was signed out.
    const work = route.run(c).then(
      (res) => ({ res }),
      (err: unknown) => ({ err }),
    );
    const [out, done] = await Promise.all([revoked(), work]);
    if (out) return signIn();
    if ("err" in done) throw done.err;
    return done.res;
  }
  if (route.check !== "none" && (await revoked())) return signIn();
  if (
    route.check === "live" &&
    !(await platform(c.env).checkSession(c.claims)).ok
  )
    return signIn();
  return route.run(c);
}

export default alertOnErrors({
  async fetch(req, env, ctx): Promise<Response> {
    const path = new URL(req.url).pathname;
    if (path === "/health" && (req.method === "GET" || req.method === "HEAD"))
      return new Response(req.method === "HEAD" ? null : "ok");
    // Soniox's callback carries its own secret, not a person's token.
    if (req.method === "POST" && path === "/soniox/webhook")
      return sonioxCallback(req, env, ctx);
    let claims: AccessClaims;
    let token: string;
    try {
      token =
        req.headers.get("Authorization")?.match(/^Bearer (.+)$/)?.[1] ?? "";
      claims = await verify(token, env);
    } catch {
      return signIn();
    }
    if (!CLIENTS.has(claims.client_id))
      return new Response("only the Takeaway apps can use this API", {
        status: 403,
      });
    const { route, jobId } = routeFor(req.method, path);
    if (!route) return new Response("Not found", { status: 404 });
    if (!claims.scope.split(" ").includes(route.scope)) {
      return new Response(`needs ${route.scope}`, {
        status: 403,
        headers: {
          "WWW-Authenticate": `Bearer error="insufficient_scope", scope="${route.scope}"`,
        },
      });
    }
    const limiter = route.limiter?.(env);
    if (limiter && !(await withinLimit(limiter, claims.sub))) return tooMany();
    return runChecked(route, { req, env, ctx, claims, token, jobId });
  },

  async scheduled(_controller, env) {
    await Promise.all([sweepSoniox(env), sweepReports(env)]);
  },
} satisfies ExportedHandler<Env>);

// What tests and wrangler reach through the main module.
export { UserState } from "./user-state";
export {
  LONGEST_REQUEST_MS,
  MAX_UPLOAD_BYTES,
  ORPHAN_AGE_MS,
  sweepSoniox,
  toWords,
  transcribeWait,
} from "./soniox";
export { limitReached, refusedResponse, spent } from "./metering";
export { SCOPE, outputBudget, scoped } from "./llm";
