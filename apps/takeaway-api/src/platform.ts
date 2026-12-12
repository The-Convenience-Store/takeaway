// The app-facing part of the account service's contract: token checks, sign-outs, the RPC
// shapes and the ledger message.

export type SigningJwk = JsonWebKey & { kid: string };
export type Jwks = { keys: SigningJwk[] };

export interface AccessClaims {
  iss: string;
  sub: string;
  aud: string;
  client_id: string;
  scope: string;
  plan?: string;
  /** The sign-in session this token belongs to. Sign-out revokes it. */
  sid?: string;
  iat: number;
  exp: number;
  jti: string;
}

export class TokenError extends Error {}

const enc = new TextEncoder();
const dec = new TextDecoder();
const ALG = { name: "ECDSA", namedCurve: "P-256" } as const;
const SIG = { name: "ECDSA", hash: "SHA-256" } as const;

export const b64url = (bytes: Uint8Array): string =>
  btoa(String.fromCharCode(...bytes))
    .replace(/\+/g, "-")
    .replace(/\//g, "_")
    .replace(/=+$/, "");
const fromB64url = (s: string): Uint8Array =>
  Uint8Array.from(atob(s.replace(/-/g, "+").replace(/_/g, "/")), (c) =>
    c.charCodeAt(0),
  );

const keyCache = new Map<string, Promise<CryptoKey>>();
function verifyKey({ kty, crv, x, y, kid }: SigningJwk): Promise<CryptoKey> {
  const id = `${kid}:${x}`;
  let key = keyCache.get(id);
  if (!key) {
    key = crypto.subtle.importKey("jwk", { kty, crv, x, y }, ALG, false, [
      "verify",
    ]);
    keyCache.set(id, key);
  }
  return key;
}

export async function verifyAccessToken(
  token: string,
  opts: {
    jwks: Jwks;
    issuer: string;
    audience: string;
    now?: number;
    leeway?: number;
  },
): Promise<AccessClaims> {
  const parts = token.split(".");
  if (parts.length !== 3) throw new TokenError("malformed");
  let header: { alg?: string; typ?: string; kid?: string };
  let claims: AccessClaims;
  let sig: Uint8Array;
  try {
    header = JSON.parse(dec.decode(fromB64url(parts[0])));
    claims = JSON.parse(dec.decode(fromB64url(parts[1])));
    sig = fromB64url(parts[2]);
  } catch {
    throw new TokenError("malformed");
  }
  if (header.alg !== "ES256" || header.typ !== "at+jwt")
    throw new TokenError("wrong type");
  const jwk = opts.jwks.keys.find((k) => k.kid === header.kid);
  if (!jwk) throw new TokenError("unknown key");
  const ok = await crypto.subtle.verify(
    SIG,
    await verifyKey(jwk),
    sig,
    enc.encode(`${parts[0]}.${parts[1]}`),
  );
  if (!ok) throw new TokenError("bad signature");
  const now = opts.now ?? Math.floor(Date.now() / 1000);
  const leeway = opts.leeway ?? 60;
  if (claims.iss !== opts.issuer) throw new TokenError("wrong issuer");
  if (claims.aud !== opts.audience) throw new TokenError("wrong audience");
  if (typeof claims.exp !== "number" || claims.exp + leeway <= now)
    throw new TokenError("expired");
  if (typeof claims.sub !== "string" || !claims.sub)
    throw new TokenError("no subject");
  return claims;
}

/** Signed out at or sids revoked. Every copy is only kept for 15 minutes, the token lifetime plus margin. */
export interface Revocation {
  signedOutAt: number | null;
  sids: string[];
}

export const REVOCATION_TTL_SECONDS = 15 * 60;

export function isRevoked(
  claims: { iat: number; sid?: string },
  r: Revocation | null | undefined,
): boolean {
  if (!r) return false;
  if (r.signedOutAt !== null && claims.iat < r.signedOutAt) return true;
  return !!claims.sid && r.sids.includes(claims.sid);
}

/** The KV copy, up to about a minute behind. For requests that skip the user's Durable Object. */
export async function revokedInKv(
  kv: KVNamespace,
  claims: { sub: string; iat: number; sid?: string },
): Promise<boolean> {
  return isRevoked(claims, await kv.get<Revocation>(`u:${claims.sub}`, "json"));
}

export interface PlatformHooks {
  deleteUser(
    userId: string,
  ): Promise<{ done: true } | { done: false; retryAfterSeconds?: number }>;
  exportUser(userId: string): Promise<ReadableStream<Uint8Array>>;
  revoke(userId: string, r: Revocation): Promise<void>;
}

export interface Allowance {
  plan: string;
  status: string;
  period: { start: string; end: string };
  limits: Record<string, number>;
  used: Record<string, number>;
  remaining: Record<string, number>;
  asOf: string;
  /** True only while the person has never held a plan for this app. */
  trialAvailable?: boolean;
  /** Today's use, on plans with a daily cap. */
  today?: {
    limits: Record<string, number>;
    used: Record<string, number>;
    remaining: Record<string, number>;
    resetsAt: string;
  };
}

/** env.PLATFORM: service platform-metering, entrypoint AppApi, props { app: "takeaway" }. */
export interface AppApiRpc {
  allowance(userId: string): Promise<Allowance>;
  user(
    userId: string,
  ): Promise<{ id: string; email: string; name: string | null } | null>;
  startTrial(userId: string): Promise<Allowance>;
  deleteAccount(accessToken: string): Promise<{ status: "deleting" | "gone" }>;
  checkSession(claims: {
    sub: string;
    sid?: string;
    iat: number;
  }): Promise<{ ok: boolean }>;
  signOutEverywhere(accessToken: string): Promise<void>;
  /** The user's referral link and what it has earned so far. */
  referral(userId: string): Promise<Referral>;
  /** Emails the referral link to each address the platform hasn't already invited. */
  invite(
    userId: string,
    emails: string[],
    fromName?: string,
  ): Promise<InviteResult>;
  /** Plan and spend checks before work Takeaway pays its own provider for. A refusal is an answer, never a throw. */
  admitWork(
    accessToken: string,
    work: Work & { limit: string },
  ): Promise<{ ok: true; allowance: Allowance } | Refused>;
  /**
   * A model reply in Messages API format. Platform picks the model, holds the limits and writes
   * the ledger, so the app reports no usage for it. A refusal is an answer, never a throw.
   */
  generate(
    accessToken: string,
    work: Work & Generate,
  ): Promise<Generated | Refused>;
}

/** Takeaway's model features. */
export type AiFeature =
  "meeting_summary" | "note_title" | "note_chat" | "clean_copy";

/** The Messages API request, minus the model. maxTokens is clamped to 16,000..64,000. */
export interface Generate {
  messages: unknown[];
  system?: unknown;
  maxTokens: number;
  tools?: unknown[];
  toolChoice?: unknown;
  stream?: boolean;
}

export interface Generated {
  ok: true;
  provider: string;
  model: string;
  /** With stream: true, Messages API server-sent events. Otherwise the Messages API response. */
  body: unknown | ReadableStream<Uint8Array>;
}

export interface Work {
  /** Takeaway's: "recorded_transcript", or an AiFeature for generate. It goes on the ledger entry. */
  feature: string;
  /** True when a person is looking at the screen for this result. */
  waiting: boolean;
  /** The meeting id. */
  ref?: string;
}

export interface Refused {
  ok: false;
  /** `paused`: hosted work is stopped for this person or app until the next UTC day. */
  reason:
    | "signed_out"
    | "no_plan"
    | "limit"
    | "daily_limit"
    | "paused"
    | "unavailable";
  allowance?: Allowance;
  /** With `limit` and `daily_limit`, the limit that ran out. */
  ranOut?: string;
  /** With `limit` and `daily_limit`, when it fills again. */
  resetsAt?: string;
  /** With `no_plan`, `limit` and `daily_limit`, the plan page, absent when no plan gives more. */
  checkoutUrl?: string;
}

export interface Referral {
  link: string;
  joined: number;
  paying: number;
  /** Signed up through the link, not paying yet. */
  pending: number;
  monthsEarned: number;
  monthsCap: number;
}

export interface InviteResult {
  sent: number;
  skipped: {
    email: string;
    reason: "invalid" | "limit" | "skipped";
  }[];
}

/** What goes on the platform-ledger-takeaway queue. */
export type LedgerMessage =
  | {
      v: 1;
      kind: "usage";
      id: string;
      app: "takeaway";
      userId: string;
      metric:
        "transcribe_live_seconds" | "transcribe_batch_seconds" | "ai_tokens";
      quantity: number;
      at: string;
      ref?: string;
      /** Paid work: what it was for, what produced it, and what the provider billed. */
      feature?: string;
      provider?: string;
      model?: string;
      units?: Partial<
        Record<
          "audio_seconds" | "input_tokens" | "output_tokens" | "cached_tokens",
          number
        >
      >;
    }
  | {
      v: 1;
      kind: "event" | "outcome";
      id: string;
      app: "takeaway";
      userId: string;
      type: string;
      at: string;
      subject?: { type: string; id: string };
      data?: Record<string, unknown>;
    };
