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
  let header: unknown;
  let claims: unknown;
  let sig: Uint8Array;
  try {
    header = JSON.parse(dec.decode(fromB64url(parts[0])));
    claims = JSON.parse(dec.decode(fromB64url(parts[1])));
    sig = fromB64url(parts[2]);
  } catch {
    throw new TokenError("malformed");
  }
  if (!header || typeof header !== "object" || Array.isArray(header))
    throw new TokenError("wrong type");
  const { alg, typ, kid } = header as {
    alg?: unknown;
    typ?: unknown;
    kid?: unknown;
  };
  if (alg !== "ES256" || typ !== "at+jwt") throw new TokenError("wrong type");
  if (typeof kid !== "string" || !kid) throw new TokenError("wrong type");
  const jwk = opts.jwks.keys.find((k) => k.kid === kid);
  if (!jwk) throw new TokenError("unknown key");
  const ok = await crypto.subtle.verify(
    SIG,
    await verifyKey(jwk),
    sig,
    enc.encode(`${parts[0]}.${parts[1]}`),
  );
  if (!ok) throw new TokenError("bad signature");
  if (!claims || typeof claims !== "object" || Array.isArray(claims))
    throw new TokenError("malformed");
  const now = opts.now ?? Math.floor(Date.now() / 1000);
  const leeway = opts.leeway ?? 60;
  const c = claims as Partial<AccessClaims>;
  if (c.iss !== opts.issuer) throw new TokenError("wrong issuer");
  if (c.aud !== opts.audience) throw new TokenError("wrong audience");
  if (
    typeof c.exp !== "number" ||
    !Number.isFinite(c.exp) ||
    c.exp + leeway <= now
  )
    throw new TokenError("expired");
  if (typeof c.sub !== "string" || !c.sub)
    throw new TokenError("no subject");
  if (typeof c.iat !== "number" || !Number.isFinite(c.iat))
    throw new TokenError("no issued time");
  if (typeof c.scope !== "string" || typeof c.client_id !== "string")
    throw new TokenError("malformed");
  if (c.sid !== undefined && typeof c.sid !== "string")
    throw new TokenError("malformed");
  return c as AccessClaims;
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
  if (typeof r.signedOutAt === "number" && claims.iat <= r.signedOutAt)
    return true;
  return !!claims.sid && Array.isArray(r.sids) && r.sids.includes(claims.sid);
}

/** The KV copy, up to about a minute behind. For requests that skip the user's Durable Object. */
export async function revokedInKv(
  kv: KVNamespace,
  claims: { sub: string; iat: number; sid?: string },
): Promise<boolean> {
  return isRevoked(claims, await kv.get<Revocation>(`u:${claims.sub}`, "json"));
}

/** Every app Worker exports a WorkerEntrypoint named PlatformHooks with these methods. */
export interface PlatformHooks {
  /** Delete everything the app holds for the user. Idempotent. done:false or a throw means try again later. */
  deleteUser(userId: string): Promise<{ done: true } | { done: false; retryAfterSeconds?: number }>;
  /** Everything the user can take with them, as NDJSON lines. */
  exportUser(userId: string): Promise<ReadableStream<Uint8Array>>;
  /**
   * The user signed out, was signed out everywhere, banned or is being deleted. Store it in the
   * user's Durable Object for 15 minutes and refuse tokens where isRevoked(claims, r) is true.
   * Called again with the latest state on every change, so the last call wins.
   */
  revoke(userId: string, r: Revocation): Promise<void>;
  /**
   * Teams (contract section 12). Someone joined, changed role, left or was removed (role null). Drop a
   * removed member's access to the team's data at once. Pushed within seconds, retried until it lands.
   */
  membershipChanged?(teamId: string, userId: string, role: Role | null): Promise<void>;
  /** The team is gone. Delete everything the app keeps for it, with the same rules as deleteUser. */
  deleteTeam?(teamId: string): Promise<{ done: true } | { done: false; retryAfterSeconds?: number }>;
  /**
   * The person's plan just changed (a payment, renewal, change, failed payment or cancel). Drop any cached
   * allowance for them. Called right after the payment provider's webhook applies, tried twice. The same
   * (userId, periodEnd, status) can arrive again, so act on it idempotently. A team plan calls it for each member.
   */
  planChanged?(userId: string, e: PlanChange): Promise<void>;
}

/** What planChanged says. periodEnd is ISO 8601. */
export interface PlanChange { plan: string; status: 'active' | 'trialing' | 'past_due' | 'canceled'; periodEnd: string; teamId?: string }

export interface Allowance {
  plan: PlanId;
  status: string;
  period: { start: string; end: string };
  limits: Record<string, number>;
  used: Record<string, number>;
  remaining: Record<string, number>;
  /** True while startTrial would start a trial. One trial per user per app. */
  trialAvailable: boolean;
  /** Set when the plan is a seat on a team's plan. The team's page is <issuer>/account/team?app=<app>. */
  teamId?: string;
  /** Only on a plan with a fixed daily cap: today's limits, use and what's left, by limit name, until the next UTC midnight. */
  today?: { limits: Record<string, number>; used: Record<string, number>; remaining: Record<string, number>; resetsAt: string };
  /**
   * How the free trial was sorted (contract section 18), on a running trial or one refused at the start.
   * `full`: work, school or own-domain email. `small`: personal email, with `growUrl` to add a work or school
   * address for the full trial. `none`: no hosted trial, `why` says whether the email is disposable or this
   * person, address or Mac already had one. On-device, own key and every plan stay open whatever it says.
   */
  trial?: { tier: 'full' | 'small' | 'none'; why?: 'disposable' | 'used'; growUrl?: string };
  asOf: string;
}

/** What an app reaches as env.PLATFORM (platform-metering, entrypoint AppApi, props { app }). */
export interface AppApiRpc {
  /** With a team, the person's allowance on the team's plan for this app, if they are a member and it has one. */
  allowance(userId: string, teamId?: string): Promise<Allowance>;
  /** Teams (contract section 12). A refusal is an answer, never a throw. */
  teams<C extends TeamCall>(call: C): Promise<TeamAnswers[C['op']]>;
  /** The shelf (contract section 13). A refusal is an answer, never a throw. */
  shelf<C extends ShelfCall>(call: C): Promise<ShelfAnswers[C['op']]>;
  user(userId: string): Promise<{ id: string; email: string; name: string | null } | null>;
  /** `device`: sha256 of the app's salt and this Mac's hardware UUID, 64 lower-case hex. One trial per Mac. */
  startTrial(userId: string, opts?: { device?: string }): Promise<Allowance>;
  /** Referrals (contract section 16). The person's link and how it has done. Throws where the app has referrals off. */
  referral(userId: string): Promise<Referral>;
  /** Emails an invite to each address, within the limits. `fromName` is the inviter's name as the app knows it. */
  invite(userId: string, emails: string[], fromName?: string): Promise<InviteResult>;
  /** Takes the user's current access token from the app's own client, as proof they asked. Throws without one. */
  /** `owns_team`: the person owns a team with other members, and must hand it over or delete it first. */
  deleteAccount(accessToken: string): Promise<{ status: 'deleting' | 'gone' | 'owns_team' }>;
  /** Live check for sensitive actions (payments, export, connecting an AI client, recording). */
  checkSession(claims: { sub: string; sid?: string; iat: number }): Promise<{ ok: boolean }>;
  /** "Sign out of every device". Reaches every app within seconds. Takes the same proof as deleteAccount. */
  signOutEverywhere(accessToken: string): Promise<void>;
  /** AI assistants the person let reach this app (contract section 20). Takes the same proof as deleteAccount. */
  assistants(accessToken: string): Promise<ConnectedAssistant[]>;
  /** Ends every grant that assistant holds for this app. Its next call gets a 401. Pressing it twice is fine. */
  disconnectAssistant(accessToken: string, clientId: string): Promise<{ disconnected: number }>;
  /** Paid work (contract section 10). A refusal is an answer, never a throw. */
  startLive(accessToken: string, work: Work): Promise<LiveStart | Refused>;
  generate(accessToken: string, work: Work & GenerateInput): Promise<Generated | Refused>;
  /** Work the app pays its provider for itself. `limit` names the plan limit it uses, such as "transcribe_seconds". */
  admitWork(accessToken: string, work: Work & { limit: string; quantity?: number; provider?: string; model?: string; key?: string; rerun?: boolean; retryOf?: string }): Promise<{ ok: true; allowance: Allowance; hold?: string; covered?: true } | Refused>;
  /** Something a person should look at: logged, and emailed to the operator at most once per kind per hour. */
  alert(kind: string, detail?: Record<string, unknown>): Promise<void>;
}

/** Takeaway's model features. */
export type AiFeature =
  | "meeting_summary"
  | "meeting_brief"
  | "note_title"
  | "note_chat"
  | "clean_copy";

/** The Messages API request, minus the model. Platform caps maxTokens per feature from its registry. */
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
  /** `paused`: no longer sent (v0.31: no per-person daily ceiling, owner 12-18). Kept so older apps still compile. */
  /** `busy`: this person already has as much of this work running as one person may. Try again when one finishes. */
  /** `app_paused`: hosted work is stopped for everyone in this app until tomorrow (UTC), a runaway backstop. Say so, and offer their own key. */
  /** `trial_paused`: today's free-trial pool is spent, so trials pause until tomorrow (UTC). Say "Hosted is busy today" and offer on-device. */
  /**
   * `rate_limited`: this app's calls for the person are coming too fast, try again in a moment. `no_route`: no priced
   * provider is set up for this work here. `unavailable`: only a real outage, the one refusal an app may answer with its own key.
   * `not_covered`: a free re-run (`rerun: true`) Platform won't cover; `why` says which (v0.30).
   */
  reason: 'signed_out' | 'no_plan' | 'limit' | 'daily_limit' | 'paused' | 'app_paused' | 'trial_paused' | 'unavailable' | 'busy' | 'rate_limited' | 'no_route' | 'not_covered';
  allowance?: Allowance;
  /** With `limit` and `daily_limit`, the limit that ran out. */
  ranOut?: string;
  /** With `limit` and `daily_limit`, when it fills again. */
  resetsAt?: string;
  /** With `no_plan`, `limit` and `daily_limit`, the app's plan page, when a plan could help. Absent when none gives more. */
  checkoutUrl?: string;
  /**
   * With `not_covered` (v0.30). `forgotten`: Platform doesn't hold this key, because it was never billed or is past the
   * 15 days a key is remembered; run it as a normal paid try. `ceiling`: the person is past the free re-run ceiling
   * (60 pieces in 30 days), or this one piece has had its 3 covered re-runs (v0.31); don't charge them again.
   */
  why?: 'forgotten' | 'ceiling';
}

export interface ConnectedAssistant {
  clientId: string;
  name: string;
  approvedAt: string;
  lastUsedAt: string | null;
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
        | "transcribe_live_seconds"
        | "transcribe_batch_seconds"
        | "ai_tokens";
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
      /** The hold admitWork returned for this work. Reporting it ends the hold. */
      hold?: string;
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


// Teams (contract section 12). One team across every app; each app keys its own data by team id.
export type Role = 'owner' | 'admin' | 'member';

/** Writes take the user's access token as proof, like deleteAccount. Reads take a user id, like allowance. */
export type TeamCall =
  | { op: 'createTeam'; accessToken: string; name: string }
  | { op: 'renameTeam'; accessToken: string; teamId: string; name: string }
  | { op: 'deleteTeam'; accessToken: string; teamId: string }
  | { op: 'invite'; accessToken: string; teamId: string; email: string; role: 'admin' | 'member' }
  | { op: 'cancelInvitation'; accessToken: string; teamId: string; invitationId: string }
  | { op: 'acceptInvitation'; accessToken: string; invitationId: string }
  | { op: 'setRole'; accessToken: string; teamId: string; userId: string; role: 'admin' | 'member' }
  /** Your own user id means leave. */
  | { op: 'removeMember'; accessToken: string; teamId: string; userId: string }
  | { op: 'transferOwnership'; accessToken: string; teamId: string; userId: string }
  | { op: 'team'; teamId: string; userId: string }
  | { op: 'teamsOf'; userId: string }
  | { op: 'membership'; teamId: string; userId: string }
  | { op: 'invitationsFor'; userId: string };

export interface TeamAnswers {
  createTeam: { ok: true; team: Team } | TeamRefused;
  renameTeam: { ok: true } | TeamRefused;
  deleteTeam: { ok: true } | TeamRefused;
  invite: { ok: true; invitationId: string } | TeamRefused;
  cancelInvitation: { ok: true } | TeamRefused;
  acceptInvitation: { ok: true; teamId: string; role: Role } | TeamRefused;
  setRole: { ok: true } | TeamRefused;
  removeMember: { ok: true } | TeamRefused;
  transferOwnership: { ok: true } | TeamRefused;
  /** Null unless the user is a member. */
  team: Team | null;
  teamsOf: { teamId: string; name: string; role: Role }[];
  membership: { role: Role } | null;
  /** Pending invitations to the user's own email address. */
  invitationsFor: { id: string; teamId: string; teamName: string; role: Role; sentAt: string }[];
}

export type ShelfCall =
  | { op: 'put'; accessToken: string; item: { text: string; tags?: string[]; private?: boolean }; id?: string; team?: string }
  | { op: 'list'; accessToken: string; team?: string; tag?: string; query?: string; before?: string; limit?: number }
  | { op: 'forget'; accessToken: string; id: string; team?: string };

export interface ShelfAnswers {
  put: { ok: true; item: ShelfItem } | ShelfRefused;
  /** `granted` says whether the person lets this app read what others put on the shelf. */
  list: { ok: true; items: ShelfItem[]; granted: boolean } | ShelfRefused;
  forget: { ok: true } | ShelfRefused;
}

export interface LiveStart {
  ok: true;
  allowance: Allowance;
  provider: string;
  model: string;
  /** Open the stream at `url` with `Authorization: Bearer <token>`. The token only has to be valid when the stream opens. */
  connect: { url: string; token: string; expiresAt: string };
}

/** Messages API fields. `body` in the answer is a Messages API response, or its server-sent events with `stream`. */
export interface GenerateInput {
  messages: unknown[];
  system?: unknown;
  maxTokens: number;
  tools?: unknown[];
  toolChoice?: unknown;
  stream?: boolean;
}


// The shelf (contract section 13). The person's memory across apps; a team has one too.
export interface ShelfItem {
  id: string;
  text: string;
  tags: string[];
  /** Only the app that wrote it can read it. */
  private: boolean;
  /** The app id that wrote it, or "agent" for the person's own AI tool. */
  by: string;
  team?: string;
  createdAt: string;
  updatedAt: string;
}

export interface ShelfRefused {
  ok: false;
  reason: 'signed_out' | 'not_granted' | 'not_found' | 'full' | 'bad_input';
}

export interface Team {
  id: string;
  name: string;
  /** The asking user's role. */
  role: Role;
  /** Seats on this app's plan for the team. Every member and pending invitation holds one. */
  seats: { total: number; used: number; pending: number };
  members: { userId: string; name: string | null; email: string; role: Role; joinedAt: string }[];
  /** Owners and admins only. Empty for members. */
  invitations: { id: string; email: string; role: Role; sentAt: string }[];
}

export interface TeamRefused {
  ok: false;
  reason: 'signed_out' | 'not_allowed' | 'not_found' | 'team_full' | 'already_member' | 'last_owner' | 'owns_team' | 'bad_input';
}

export type PlanId = string;
