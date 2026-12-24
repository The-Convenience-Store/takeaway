import { DurableObject } from "cloudflare:workers";

import { monthly, platform, type Pool, spent } from "./metering";
import * as pieces from "./pieces";
import { type Ctx } from "./pieces";
import {
  type AccessClaims,
  type Allowance,
  isRevoked,
  type Revocation,
  REVOCATION_TTL_SECONDS,
} from "./platform";
import { ORPHAN_AGE_MS } from "./soniox";

const ALLOWANCE_CACHE_MS = 5 * 60_000;
/** Two devices recording at once is real use; more is not. */
const MAX_RECORDINGS_AT_ONCE = 2;
/** Copies of one unnamed piece in a day that cost nothing after the first. */
const REPEATS_FREE = 3;
const UNNAMED_A_DAY = 500;
interface Unnamed {
  audio: string;
  at: number;
  paid: boolean;
}
/** A request's share of a pool, kept from admission until its usage is on the ledger. */
interface Hold {
  id: string;
  pool: Pool;
  amount: number;
  /** A request cut off before it let go still frees its hold by then. */
  until: number;
}

export const user = (env: Env, userId: string) =>
  env.USERS.get(env.USERS.idFromName(userId));

/** One per user. Keeps the sign-outs the platform pushes, the plan, and what requests in flight hold. */
export class UserState extends DurableObject<Env> {
  private cached?: { allowance: Allowance; at: number };

  async setRevocation(r: Revocation) {
    // Last call wins. Tokens live 10 minutes, so after 15 the record has nothing left to refuse.
    const until = Date.now() + REVOCATION_TTL_SECONDS * 1000;
    await this.ctx.storage.put({ revocation: r, revocationUntil: until });
    await this.ctx.storage.setAlarm(until);
  }

  /** Expires the sign-out record, and settles pieces still under way. The tombstone stays. */
  async alarm() {
    const now = Date.now();
    const until = await this.ctx.storage.get<number>("revocationUntil");
    // A record from before revocationUntil was kept expires on its first alarm, as it always did.
    if (!until || until <= now)
      await this.ctx.storage.delete(["revocation", "revocationUntil"]);
    const active = await pieces.settleAll(this.pieces);
    const next = Math.min(
      until && until > now ? until : Infinity,
      active ? Date.now() + pieces.SETTLE_EVERY_MS : Infinity,
    );
    if (next !== Infinity) await this.ctx.storage.setAlarm(next);
  }

  private pieces: Ctx = {
    storage: this.ctx.storage,
    env: this.env,
    locks: new Map(),
  };

  /** A request with a named piece's audio asks to run it (pieces.ts). */
  claim(input: {
    user: string;
    key: string;
    seconds: number;
    size?: number;
    ref: string;
    leaseMs: number;
    retranscribe?: boolean;
  }) {
    return pieces.claim(this.pieces, input);
  }
  admitted(id: string, hold?: string) {
    return pieces.admitted(this.pieces, id, hold);
  }
  started(id: string, soniox: { job: string; file: string }) {
    return pieces.started(this.pieces, id, soniox);
  }
  notCovered(id: string, why?: "forgotten" | "ceiling") {
    return pieces.notCovered(this.pieces, id, why);
  }
  uploadFailed(id: string, refused = false, proven = false) {
    return pieces.uploadFailed(this.pieces, id, refused, proven);
  }
  abandon(id: string, hold?: string) {
    return pieces.abandon(this.pieces, id, hold);
  }
  /** False once this token was signed out or the account deleted. */
  async signedIn(claims: AccessClaims) {
    return !(await this.revoked(claims));
  }
  delivered(id: string) {
    return pieces.delivered(this.pieces, id);
  }
  lost(id: string) {
    return pieces.lost(this.pieces, id);
  }
  /** Brings a piece up to date with Soniox; another user's piece is never here. */
  settle(key: string, quick = false) {
    return pieces.settle(this.pieces, key, quick);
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
    const allowance = monthly(await platform(this.env).allowance(userId));
    this.cached = { allowance, at: Date.now() };
    return allowance;
  }

  /** Null when this token was signed out. */
  async allowanceFor(
    claims: AccessClaims,
    fresh = false,
  ): Promise<Allowance | null> {
    return (await this.revoked(claims))
      ? null
      : this.allowance(claims.sub, fresh);
  }

  /**
   * Null when this token was signed out. An id when the request may go ahead with `amount` held for
   * it, none when the pool, minus what requests in flight hold, has nothing left.
   */
  async reserve(
    claims: AccessClaims,
    pool: Pool,
    amount: number,
  ): Promise<{ allowance: Allowance; id?: string } | null> {
    if (await this.revoked(claims)) return null;
    // Recordings read the plan live. Replies use the cache, which release counts down, and look
    // live only when it says spent, in case the plan was topped up.
    const live = pool === "transcribe_seconds";
    let allowance = await this.allowance(claims.sub, live);
    if (!live && spent(allowance, pool))
      allowance = await this.allowance(claims.sub, true);
    // No awaits but storage from here to the put, so no other request of this user's runs between.
    const now = Date.now();
    const holds = ((await this.ctx.storage.get<Hold[]>("holds")) ?? []).filter(
      (hold) => hold.until > now,
    );
    const mine = holds.filter((hold) => hold.pool === pool);
    const left =
      (allowance.remaining[pool] ?? 0) -
      mine.reduce((sum, hold) => sum + hold.amount, 0);
    if (left <= 0 || (live && mine.length >= MAX_RECORDINGS_AT_ONCE))
      return { allowance };
    const id = crypto.randomUUID();
    await this.ctx.storage.put("holds", [
      ...holds,
      { id, pool, amount, until: now + ORPHAN_AGE_MS },
    ]);
    return { allowance, id };
  }

  /** Lets go of a hold once its usage is on the ledger, and counts that usage in the cached plan. */
  async release(id: string, used = 0) {
    const holds = (await this.ctx.storage.get<Hold[]>("holds")) ?? [];
    await this.ctx.storage.put(
      "holds",
      holds.filter((hold) => hold.id !== id),
    );
    const pool = holds.find((hold) => hold.id === id)?.pool;
    // The platform counts it only once it reads the ledger queue, so the cache counts it now.
    if (pool && this.cached)
      this.cached.allowance.remaining[pool] = Math.max(
        0,
        (this.cached.allowance.remaining[pool] ?? 0) - used,
      );
  }

  /** Null when this token was signed out or the account is deleted. */
  async startTrial(
    claims: AccessClaims,
    device?: string,
  ): Promise<Allowance | null> {
    if (await this.revoked(claims)) return null;
    const allowance = monthly(
      await platform(this.env).startTrial(claims.sub, device ? { device } : {}),
    );
    this.cached = { allowance, at: Date.now() };
    return allowance;
  }

  /** planChanged: drop the cached plan. Idempotent, as Platform may call it twice. */
  forgetAllowance() {
    this.cached = undefined;
  }

  /**
   * Whether an unnamed piece is billed: it has no record, so the same audio again within a day of
   * its bill is taken as a lost reply. Past REPEATS_FREE copies each one is billed again.
   */
  async billUnnamed(audio: string): Promise<boolean> {
    if (await this.ctx.storage.get("deleted")) return false;
    const now = Date.now();
    const seen = (
      (await this.ctx.storage.get<Unnamed[]>("unnamed")) ?? []
    ).filter((one) => one.at > now - 86_400_000);
    // shortcut: 500 pieces a day are remembered; past that each one bills. Dropping old ones
    // instead would forget free copies and give them again.
    if (seen.length >= UNNAMED_A_DAY) return true;
    const same = seen.filter((one) => one.audio === audio);
    const paid =
      !same.some((one) => one.paid) ||
      same.filter((one) => !one.paid).length >= REPEATS_FREE;
    await this.ctx.storage.put("unnamed", [...seen, { audio, at: now, paid }]);
    return paid;
  }

  /** deleteUser: leave the tombstone first, so nothing for this user is served or written again. */
  /** Account deleted (12-12 decision): the marker first, then everything this user had at Soniox. */
  async forget() {
    await this.ctx.storage.put("deleted", true);
    this.cached = undefined;
    await pieces.forgetAll(this.pieces);
    await this.ctx.storage.delete(["holds", "unnamed"]);
  }
}
