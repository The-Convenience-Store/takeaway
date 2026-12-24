// One record per named piece, in its owner's Durable Object: the single source of truth for
// whether a piece runs, what it holds, what it bills and whether its transcript can still be read.
// Requests only claim and view a piece; nothing but this module ends a hold or bills.
//
//   uploading ─▶ running ─▶ done ─▶ delivered ─▶ spent   (read, then dropped: Retranscribe is new work)
//       │            │        └──────────────────▶ lost    (billed, dropped unread: re-runs free)
//       └────────────┴─▶ failed                            (nothing billed: the next try is new)
//
// A free re-run (of a lost piece) goes through Platform like any run, under the billed try's key
// with `rerun`, and bills nothing; if it fails, the piece is lost again, with nothing used up.
// Every write re-reads the record and bumps its version, so nothing read before network I/O is
// ever written back over a newer state.
import { alert, recordedMessages, twice, zeroReport } from "./metering";
import { SONIOX, SONIOX_CALL_MS, removeAtSoniox } from "./soniox";

export type PieceState =
  | "uploading"
  | "running"
  | "done"
  | "delivered"
  | "failed"
  | "lost"
  | "spent";

export interface PieceRecord {
  /** Bumped on every write; a write planned before an await checks it hasn't moved. */
  v: number;
  user: string;
  /** The app's name for the piece; the try's Platform key is attemptId(key, n). */
  key: string;
  n: number;
  /** Held seconds, fixed when the piece is first seen: the name binds its bytes. */
  seconds: number;
  ref: string;
  state: PieceState;
  hold?: string;
  /** This run re-runs a lost piece already billed: Platform covers it, and it bills nothing. */
  free?: boolean;
  /** An admitted try carried the whole audio its name says: only then may a retry skip the plan. */
  proven?: boolean;
  /**
   * The failed try this one retries: the same recording, so Platform lets it in on that try's
   * standing, without a plan (a meeting at a trial's end still transcribes). Platform v0.28 takes
   * each try as a retryOf once and at most 10 new tries per piece; past that it is new work, and
   * with no plan the person sees the usual out-of-hours answer.
   */
  retryOf?: string;
  /** The piece's size in bytes, fixed when first seen: a free re-run must send the same audio. */
  size?: number;
  /** When Platform last refused this piece a free re-run past its ceiling. */
  ceilingAt?: number;
  /** When Soniox last answered about this running job. */
  checkedAt?: number;
  /** The hold was assumed, not answered (the admit threw): never chain a retryOf to it. */
  holdGuessed?: boolean;
  /** When the paid try a free re-run re-runs was admitted: Platform forgets keys after 15 days. */
  paidAt?: number;
  /** When each free re-run started, for the abuse guard. */
  reruns?: number[];
  soniox?: { job: string; file: string };
  /** While uploading: when the uploading request started, and how long it may take. */
  lease?: number;
  leaseMs: number;
  durationMs?: number;
  /** This try's usage is on the ledger: set only once the send succeeded. */
  billed?: boolean;
  /** Soniox no longer has this finished try's transcript: lost once it's billed (from durationMs). */
  missing?: boolean;
  at: number;
  doneAt?: number;
  deliveredAt?: number;
}

export type Claim =
  /** retryOf: the failed try this one retries, which Platform knows (v0.28: once per try). */
  | { act: "run"; id: string; free: boolean; retryOf?: string }
  | { act: "wait"; id: string }
  /**
   * busy: the last try's bill isn't out yet, so a Retranscribe waits. capped: the abuse guard on
   * free re-runs (never a limit a person sees; the app just tries again later). mismatch: a free
   * re-run whose audio isn't the piece's.
   */
  | {
      act: "refuse";
      id: string;
      why: "busy" | "capped" | "mismatch" | "deleted" | "ceiling";
    };

/** A job Soniox hasn't finished by then is cancelled, and nothing is billed. */
export const JOB_CANCEL_MS = 2 * 3600_000;
/**
 * Nothing of a try stays at Soniox past this from its upload, billed or not, running or done. With
 * the next alarm (5 min) or sweep (10 min) it stays inside the privacy page's "about two and a half
 * hours". An unread transcript gone by then is re-run free when the app asks again.
 */
export const SONIOX_KEEP_MS = 135 * 60_000;
/** A read transcript stays this long, for an answer lost on the way. */
export const DELIVERED_KEEP_MS = 10 * 60_000;
/** Free re-runs of one lost piece an hour: unlimited over time, never a loop. */
export const RERUNS_PER_PIECE_A_DAY = 24;
/** And across all of a person's pieces: far above 8 hours of meetings on flaky Wi-Fi. */
export const RERUNS_PER_USER_A_DAY = 2000;
/** Well past Platform's 15-day memory of keys, so a forgotten try is never re-admitted unheld. */
export const PIECE_TTL_MS = 45 * 86_400_000;
/** How often the alarm settles pieces still under way. */
export const SETTLE_EVERY_MS = 5 * 60_000;

/** Platform's key for try `n` of a piece. */
export const attemptId = (key: string, n: number) => (n ? `${key}.r${n}` : key);
/** The piece's own name, from a try's key. */
export const pieceOf = (id: string) => id.replace(/\.r\d+$/, "");
/** The hold Platform gives a try's key (v0.24). */
export const holdOf = (id: string) => `hold_k_${id}`;

const ACTIVE: readonly PieceState[] = [
  "uploading",
  "running",
  "done",
  "delivered",
];

/** The Durable Object's storage, env and a per-piece lock, which settle() runs under. */
export interface Ctx {
  storage: DurableObjectStorage;
  env: Env;
  locks: Map<string, Promise<unknown>>;
}

const name = (key: string) => `piece:${key}`;
/** Still something to settle: a run under way, or a transcript waiting. */
const busy = (record: PieceRecord) => ACTIVE.includes(record.state);

/**
 * A zero report a failed try owes Platform, to end its hold. Kept under its own key, never on the
 * piece's record, so a new try can't drop it; sent again until Platform has it.
 */
interface OwedZero {
  user: string;
  hold: string;
  ref?: string;
  id: string;
  /** When it was first owed. */
  at?: number;
}
const ZERO = "zero:";

/**
 * A bill or zero report not sent by then is given up, and we hear: Platform remembers usage ids
 * for 15 days, so a send after that could be counted twice. Settled by hand from the alert.
 */
export const GIVE_UP_MS = 10 * 86_400_000;

/** The account was deleted: nothing of its pieces is written, run, billed or sent again. */
const accountGone = (ctx: Ctx) => ctx.storage.get<boolean>("deleted");

async function owe(ctx: Ctx, zero: OwedZero) {
  if (await accountGone(ctx)) return;
  zero = { ...zero, at: zero.at ?? Date.now() };
  await ctx.storage.put(ZERO + zero.id, zero);
  if ((await ctx.storage.getAlarm()) === null)
    await ctx.storage.setAlarm(Date.now() + SETTLE_EVERY_MS);
  await sendOwed(ctx, zero);
}

async function sendOwed(ctx: Ctx, zero: OwedZero) {
  if (await zeroReport(ctx.env, zero.user, zero.hold, zero.ref, zero.id))
    await ctx.storage.delete(ZERO + zero.id);
}

/** Sends every zero report still owed. True while any is left. */
export async function sendOwedZeros(ctx: Ctx): Promise<boolean> {
  const owed = await ctx.storage.list<OwedZero>({ prefix: ZERO });
  for (const zero of owed.values()) {
    if (Date.now() - (zero.at ?? Date.now()) > GIVE_UP_MS) {
      await ctx.storage.delete(ZERO + zero.id);
      await alert(ctx.env, "send_given_up", { kind: "zero" });
    } else await sendOwed(ctx, zero);
  }
  return (await ctx.storage.list({ prefix: ZERO, limit: 1 })).size > 0;
}

/**
 * Writes the record over the stored one, bumping the version. Storage calls only, so nothing
 * else for this user runs between a caller's read and this write.
 */
async function save(ctx: Ctx, record: Omit<PieceRecord, "v"> & { v?: number }) {
  // A request that began before the account was deleted writes nothing back.
  if (await accountGone(ctx))
    return { ...record, v: record.v ?? 0 } as PieceRecord;
  const stored = await ctx.storage.get<PieceRecord>(name(record.key));
  const next = { ...record, v: (stored?.v ?? 0) + 1 } as PieceRecord;
  await ctx.storage.put(name(record.key), next);
  await markBusy(ctx, record.key, busy(next));
  if (busy(next) && (await ctx.storage.getAlarm()) === null)
    await ctx.storage.setAlarm(Date.now() + SETTLE_EVERY_MS);
  return next;
}

/**
 * The keys of the pieces still under way, so the alarm reads those few and not every record kept
 * for 45 days. Absent until the first alarm builds it from the records (data from before it).
 */
const BUSY = "busy";

async function markBusy(ctx: Ctx, key: string, isBusy: boolean) {
  if (await accountGone(ctx)) return;
  const keys = await ctx.storage.get<string[]>(BUSY);
  if (!keys) {
    // A first piece starts the list; older records wait for the alarm to find them once.
    const kept = await ctx.storage.list({ prefix: "piece:", limit: 2 });
    if (kept.size <= 1) await ctx.storage.put(BUSY, isBusy ? [key] : []);
    return;
  }
  if (keys.includes(key) === isBusy) return;
  await ctx.storage.put(
    BUSY,
    isBusy ? [...keys, key] : keys.filter((k) => k !== key),
  );
}

/**
 * Applies `change` to the record as stored now, if it is still the version `seen` was read at.
 * For writes planned before network I/O: a record that moved meanwhile is left as it is.
 */
async function update(
  ctx: Ctx,
  seen: PieceRecord,
  change: (record: PieceRecord) => Omit<PieceRecord, "v">,
) {
  const now = await ctx.storage.get<PieceRecord>(name(seen.key));
  if (!now || now.v !== seen.v) return now;
  return save(ctx, change(now));
}

/** The current try of a piece, if `id` names it. */
async function current(ctx: Ctx, id: string) {
  const record = await ctx.storage.get<PieceRecord>(name(pieceOf(id)));
  return record && attemptId(record.key, record.n) === id ? record : undefined;
}

const today = (times: number[] | undefined, now: number) =>
  (times ?? []).filter((t) => now - t < 86_400_000);

/**
 * A request with a piece's audio asks to run it. It runs when nothing for the piece is under way
 * or worth reading, or the request uploading it ran past its lease; else it waits on the record.
 * `retranscribe` is the person asking for a new transcript of a piece already read, which is new
 * work. Storage only, so no other call for this user runs in between.
 */
export async function claim(
  ctx: Ctx,
  input: {
    user: string;
    key: string;
    seconds: number;
    size?: number;
    ref: string;
    leaseMs: number;
    retranscribe?: boolean;
  },
): Promise<Claim> {
  if (await accountGone(ctx))
    return { act: "refuse", id: attemptId(input.key, 0), why: "deleted" };
  // An owed zero report goes first, so the hold it ends isn't still taking up a slot.
  await sendOwedZeros(ctx);
  const now = Date.now();
  const last = await ctx.storage.get<PieceRecord>(name(input.key));
  const begin = (n: number, free: boolean, retryOf?: string) =>
    save(ctx, {
      retryOf,
      // Tries stored before this mark have none, and keep their standing.
      proven: retryOf ? last?.proven : false,
      user: input.user,
      key: input.key,
      n,
      // A paid try is this request's audio. A free re-run must be the billed try's audio, whose
      // size passed the digest check; a refused request's never sticks to the piece.
      seconds: free ? last!.seconds : input.seconds,
      size: free ? last!.size : input.size,
      ref: last?.ref ?? input.ref,
      state: "uploading",
      free,
      reruns: free ? [...today(last?.reruns, now), now] : last?.reruns,
      paidAt: free ? (last?.paidAt ?? last?.at) : now,
      lease: now,
      leaseMs: input.leaseMs,
      billed: free,
      at: now,
    });
  const run = (record: PieceRecord): Claim => ({
    act: "run",
    id: attemptId(record.key, record.n),
    free: !!record.free,
    ...(record.retryOf ? { retryOf: record.retryOf } : {}),
  });
  if (!last) return run(await begin(0, false));
  const id = attemptId(last.key, last.n);
  switch (last.state) {
    case "uploading":
      if (now - (last.lease ?? 0) < last.leaseMs) return { act: "wait", id };
      // Its uploader is gone: take the try over, hold and all.
      return run(
        await save(ctx, { ...last, lease: now, leaseMs: input.leaseMs }),
      );
    case "running":
      return { act: "wait", id };
    case "done":
    case "delivered":
      if (!input.retranscribe) return { act: "wait", id };
      // Never past a try whose bill isn't out: settle() sends it, then the Retranscribe runs.
      return last.billed
        ? run(await begin(last.n + 1, false))
        : { act: "refuse", id, why: "busy" };
    case "failed":
      // Named after the last try Platform held; one it refused never reached it (v0.28).
      if (!last.free)
        return run(
          await begin(
            last.n + 1,
            false,
            // Wrong or cut-off audio proves nothing was let in: the next send is new work.
            last.proven === false
              ? undefined
              : last.hold && !last.holdGuessed
                ? id
                : (last.retryOf ?? id),
          ),
        );
    // A free re-run that failed is still owed: as for lost.
    // falls through
    case "lost":
    case "spent": {
      if (input.retranscribe) return run(await begin(last.n + 1, false));
      // Past Platform's free re-run ceiling within the last day: only a Retranscribe runs it.
      if (last.ceilingAt && now - last.ceilingAt < 86_400_000)
        return { act: "refuse", id, why: "ceiling" };
      // Owed: its transcript is gone, read or not, and the person never asked for new work. Free,
      // for the same audio only, under an abuse guard no real use comes near.
      if (
        (last.size !== undefined && input.size !== last.size) ||
        input.seconds !== last.seconds
      )
        return { act: "refuse", id, why: "mismatch" };
      const everyone = today(await ctx.storage.get<number[]>("reruns"), now);
      if (
        today(last.reruns, now).length >= RERUNS_PER_PIECE_A_DAY ||
        everyone.length >= RERUNS_PER_USER_A_DAY
      )
        return { act: "refuse", id, why: "capped" };
      await ctx.storage.put("reruns", [...everyone, now]);
      return run(await begin(last.n, true));
    }
  }
}

/** Platform held the try. False when the try is no longer this request's to run. */
export async function admitted(ctx: Ctx, id: string, hold?: string) {
  if (await accountGone(ctx)) return false;
  const record = await current(ctx, id);
  if (record?.state !== "uploading") return false;
  if (hold && !record.free) await save(ctx, { ...record, hold });
  return true;
}

/** Soniox has the job. False when the try ended meanwhile, so the caller deletes what it made. */
export async function started(
  ctx: Ctx,
  id: string,
  soniox: { job: string; file: string },
) {
  if (await accountGone(ctx)) return false;
  const record = await current(ctx, id);
  if (record?.state !== "uploading") return false;
  await save(ctx, {
    ...record,
    state: "running",
    soniox,
    lease: undefined,
    proven: true,
  });
  return true;
}

/** How long Platform remembers a billed key and a usage id (v0.30): 15 days. */
export const PLATFORM_KEY_MEMORY_MS = 15 * 86_400_000;

/**
 * Platform wouldn't cover a free re-run. Past its memory of the billed key, the piece is plain new
 * work: the try ends failed, the re-run isn't counted, and the next send is a normal paid try.
 * Inside it, the person is past Platform's free re-run ceiling: the piece stays owed and is never
 * charged twice. True then, for the alert.
 */
export async function notCovered(
  ctx: Ctx,
  id: string,
  why?: "forgotten" | "ceiling",
): Promise<boolean> {
  const record = await current(ctx, id);
  if (record?.state !== "uploading" || !record.free) return false;
  // Platform says which (v0.30); an answer without it is judged by the billed try's age.
  const ceiling =
    why === "ceiling" ||
    (why === undefined &&
      Date.now() - (record.paidAt ?? record.at) <= PLATFORM_KEY_MEMORY_MS);
  if (ceiling) {
    // Remembered, so the app's retries are refused here, not asked of Platform and alerted again.
    await fail(ctx, { ...record, ceilingAt: Date.now() });
    return true;
  }
  const everyone = (await ctx.storage.get<number[]>("reruns")) ?? [];
  await ctx.storage.put("reruns", everyone.slice(0, -1));
  await save(ctx, {
    ...record,
    state: "failed",
    free: undefined,
    billed: false,
    lease: undefined,
    reruns: record.reruns?.slice(0, -1),
  });
  return false;
}

/** The uploading request failed before Soniox had a job: the run ends, its hold at zero. */
export async function uploadFailed(
  ctx: Ctx,
  id: string,
  refused = false,
  proven = false,
) {
  const record = await current(ctx, id);
  if (record?.state === "uploading")
    await fail(
      ctx,
      { ...record, proven: proven || record.proven },
      refused,
    );
}

/**
 * A request's admit threw, or Platform held a try this request no longer runs: end what it may
 * have held, by the hold's derived name, unless a run of that try is still under way or billed.
 */
export async function abandon(ctx: Ctx, id: string, hold = holdOf(id)) {
  const record = await ctx.storage.get<PieceRecord>(name(pieceOf(id)));
  const mine = !!record && attemptId(record.key, record.n) === id;
  if (mine && record!.state === "uploading")
    return fail(ctx, {
      ...record!,
      hold: record!.hold ?? hold,
      holdGuessed: !record!.hold,
    });
  if (mine && (record!.state !== "failed" || record!.free)) return;
  // A zero report on a hold that never existed, or already ended, is harmless.
  if (record) await owe(ctx, { user: record.user, hold, ref: record.ref, id });
}

/** The transcript reached a request. The first read starts the keep for lost answers. */
export async function delivered(ctx: Ctx, id: string) {
  const record = await current(ctx, id);
  if (record?.state === "done")
    await save(ctx, { ...record, state: "delivered", deliveredAt: Date.now() });
}

/** Where a billed try whose transcript is gone ends: spent once read, lost if never. */
const gone = (
  record: PieceRecord,
): Pick<PieceRecord, "state" | "soniox" | "missing"> => ({
  state: record.state === "delivered" ? "spent" : "lost",
  soniox: undefined,
  missing: undefined,
});

/**
 * Soniox no longer has the transcript of a finished try. Billed first, always: until the send
 * has gone through, the piece only notes it, and settle() bills it, then marks it gone.
 */
export async function lost(ctx: Ctx, id: string) {
  const record = await current(ctx, id);
  if (!record || (record.state !== "done" && record.state !== "delivered"))
    return;
  if (!record.billed) await save(ctx, { ...record, missing: true });
  else await save(ctx, { ...record, ...gone(record) });
}

/**
 * The run ends with nothing billed. A paid try fails, its hold ended at zero, and the next try is
 * new. A free re-run goes back to lost: it used nothing up, and the piece stays owed.
 */
async function fail(ctx: Ctx, record: PieceRecord, refused = false) {
  const id = attemptId(record.key, record.n);
  // Any paid try not billed owes a zero report, on the hold Platform may have made even when the
  // record never heard of it (a reply lost after Platform committed). One that never existed is harmless.
  // A refused try owes one only if an earlier admit of it left a hold.
  const owesZero =
    !record.billed && !record.free && (!refused || !!record.hold);
  // A free re-run that failed goes back to where it came from, still owed.
  const back = record.free ? (record.deliveredAt ? "spent" : "lost") : "failed";
  await save(ctx, {
    ...record,
    state: back,
    free: undefined,
    soniox: undefined,
    lease: undefined,
  });
  if (owesZero)
    await owe(ctx, {
      user: record.user,
      hold: record.hold ?? holdOf(id),
      ref: record.ref,
      id,
    });
}

const sonioxGet = (env: Env, path: string) =>
  fetch(`${SONIOX}/${path}`, {
    headers: { authorization: `Bearer ${env.SONIOX_API_KEY}` },
    signal: AbortSignal.timeout(SONIOX_CALL_MS),
  }).catch(() => null);

/**
 * Brings a piece up to date with Soniox, one call at a time per piece: the only place a try
 * ends, bills or drops its transcript. A Soniox answer it couldn't get changes nothing.
 */
export function settle(
  ctx: Ctx,
  key: string,
  quick = false,
): Promise<PieceRecord | undefined> {
  const run = (ctx.locks.get(key) ?? Promise.resolve())
    .catch(() => {})
    .then(() => settleNow(ctx, key, quick));
  ctx.locks.set(key, run);
  run
    .finally(() => ctx.locks.get(key) === run && ctx.locks.delete(key))
    .catch(() => {});
  return run;
}

/** With the webhook on, how long an app's check trusts the last answer Soniox gave. */
export const QUICK_CHECK_MS = 30_000;

async function settleNow(
  ctx: Ctx,
  key: string,
  quick = false,
): Promise<PieceRecord | undefined> {
  const { env } = ctx;
  if (await accountGone(ctx)) return undefined;
  const read = () => ctx.storage.get<PieceRecord>(name(key));
  let record = await read();
  if (!record) return undefined;
  const now = Date.now();
  if (
    record.state === "uploading" &&
    now - (record.lease ?? 0) >= record.leaseMs
  ) {
    await fail(ctx, record);
    return read();
  }
  // An app's check while the webhook will say when the job ends: the last answer stands a while.
  const fresh =
    quick &&
    !!env.SONIOX_WEBHOOK_SECRET &&
    now - (record.checkedAt ?? 0) < QUICK_CHECK_MS &&
    now - record.at <= SONIOX_KEEP_MS;
  if (record.state === "running" && record.soniox && !fresh) {
    let seen = record;
    const soniox = seen.soniox!;
    const res = await sonioxGet(env, `transcriptions/${soniox.job}`);
    // Noted for the app's next checks; what follows compares against this version.
    if (res?.ok && env.SONIOX_WEBHOOK_SECRET)
      seen =
        (await update(ctx, seen, (r) => ({ ...r, checkedAt: now }))) ?? seen;
    const job = res?.ok
      ? await res
          .json<{ status: string; audio_duration_ms?: number }>()
          .catch(() => undefined)
      : undefined;
    // Whatever Soniox said, only the record as it was then is moved on.
    const unmoved = async () => (await read())?.v === seen.v;
    if (job?.status === "completed") {
      await update(ctx, seen, (r) => ({
        ...r,
        state: "done",
        durationMs: job.audio_duration_ms ?? 0,
        doneAt: now,
      }));
      // The audio leaves Soniox the moment the job ends; the transcript waits for the app.
      await removeAtSoniox(env, `files/${soniox.file}`);
    } else if (job?.status === "error" || res?.status === 404) {
      if (await unmoved()) await fail(ctx, seen);
      await alert(env, "soniox_failed", { step: "job" });
      await removeAtSoniox(env, `files/${soniox.file}`);
      await removeAtSoniox(env, `transcriptions/${soniox.job}`);
      return read();
    } else if (
      (job && now - seen.at > JOB_CANCEL_MS) ||
      now - seen.at > SONIOX_KEEP_MS
    ) {
      // Still running after 2 h by Soniox's own answer, or past the bound whatever it answers.
      if (await removeAtSoniox(env, `transcriptions/${soniox.job}`)) {
        await removeAtSoniox(env, `files/${soniox.file}`);
        if (await unmoved()) await fail(ctx, seen);
        await alert(env, "soniox_timeout", { step: "job" });
        return read();
      }
    }
  }
  // Deleted while Soniox was asked: nothing is billed, the record is gone with the rest.
  if (await accountGone(ctx)) return undefined;
  record = (await read()) ?? record;
  if (
    (record.state === "done" || record.state === "delivered") &&
    !record.billed
  ) {
    const seen = record;
    const id = attemptId(seen.key, seen.n);
    if (now - (seen.doneAt ?? seen.at) > GIVE_UP_MS) {
      // Past this a send could be counted twice: never sent again, and we hear.
      await alert(env, "send_given_up", { kind: "bill" });
      return save(ctx, { ...seen, billed: true });
    }
    const messages = recordedMessages(
      env,
      seen.user,
      id,
      seen.durationMs ?? 0,
      seen.ref,
      seen.hold,
    );
    // Billed only once the send went through; a repeat is dropped by its id at Platform.
    const sent = await twice(() =>
      env.PLATFORM_LEDGER.sendBatch(messages.map((body) => ({ body }))),
    )
      .then(() => true)
      .catch((e) => (console.error("ledger send failed", e), false));
    const after = await read();
    // Whatever else moved, this try's usage is on the ledger now.
    if (sent && after && after.n === seen.n && !after.billed)
      await save(ctx, { ...after, billed: true });
  }
  record = (await read()) ?? record;
  if (record.missing && record.billed)
    return save(ctx, { ...record, ...gone(record) });
  const expired =
    (record.state === "done" || record.state === "delivered") &&
    now - record.at > SONIOX_KEEP_MS;
  const stale =
    record.state === "delivered" &&
    now - (record.deliveredAt ?? now) > DELIVERED_KEEP_MS;
  if ((expired || stale) && record.soniox && (expired || record.billed)) {
    // Past the bound it goes, billed or not: the bill needs only the seconds, sent from the record
    // until it goes through, and then the piece is marked gone.
    const seen = record;
    if (await removeAtSoniox(env, `transcriptions/${seen.soniox!.job}`)) {
      await removeAtSoniox(env, `files/${seen.soniox!.file}`);
      await update(ctx, seen, (r) =>
        r.billed
          ? { ...r, ...gone(r) }
          : { ...r, soniox: undefined, missing: true },
      );
    }
  }
  return read();
}

/**
 * The account is deleted: every piece's audio and transcript leave Soniox now, and nothing of its
 * pieces, owed zero reports or re-run counts is kept, so nothing is billed after this. A delete
 * Soniox refuses is caught by the sweep, the piece's record being gone.
 */
export async function forgetAll(ctx: Ctx) {
  // The keys go before any network wait, so nothing reads them meanwhile; the marker, already
  // set, stops anything from writing them back.
  const pieces = await ctx.storage.list<PieceRecord>({ prefix: "piece:" });
  const zeros = await ctx.storage.list({ prefix: ZERO });
  const keys = [...pieces.keys(), ...zeros.keys(), "reruns", BUSY, PRUNE_AFTER];
  for (let i = 0; i < keys.length; i += 128)
    await ctx.storage.delete(keys.slice(i, i + 128));
  await Promise.all(
    [...pieces.values()].map(async ({ soniox }) => {
      if (!soniox) return;
      await removeAtSoniox(ctx.env, `transcriptions/${soniox.job}`);
      await removeAtSoniox(ctx.env, `files/${soniox.file}`);
    }),
  );
}

/** The alarm: settle every piece under way, and forget finished ones past PIECE_TTL_MS. */
export async function settleAll(ctx: Ctx): Promise<boolean> {
  if (await ctx.storage.get("deleted")) return false;
  let keys = await ctx.storage.get<string[]>(BUSY);
  if (!keys) {
    // Records from before the busy list: found once, the old way.
    const pieces = await ctx.storage.list<PieceRecord>({ prefix: "piece:" });
    keys = [...pieces.values()].filter(busy).map((record) => record.key);
    await ctx.storage.put(BUSY, keys);
  }
  let active = await sendOwedZeros(ctx);
  for (const key of keys) {
    const settled = await settle(ctx, key).catch(() => null);
    // A passing storage or network error: still under way, so the alarm comes back for it.
    if (settled === null) {
      active = true;
      continue;
    }
    // A record that is gone, or no longer under way, leaves the list.
    if (!settled || !busy(settled)) await markBusy(ctx, key, false);
    else active = true;
  }
  // Idle: forget finished pieces past PIECE_TTL_MS, a page at a time.
  return active || (await prunePage(ctx));
}

/** A page of the records kept, oldest kept for PIECE_TTL_MS. True while more pages remain. */
const PRUNE_PAGE = 500;
const PRUNE_AFTER = "prune_after";

async function prunePage(ctx: Ctx): Promise<boolean> {
  const now = Date.now();
  const after = await ctx.storage.get<string>(PRUNE_AFTER);
  const page = await ctx.storage.list<PieceRecord>({
    prefix: "piece:",
    limit: PRUNE_PAGE,
    ...(after ? { startAfter: after } : {}),
  });
  const old = [...page]
    .filter(([, record]) => !busy(record) && now - record.at > PIECE_TTL_MS)
    .map(([stored]) => stored);
  for (let i = 0; i < old.length; i += 128)
    await ctx.storage.delete(old.slice(i, i + 128));
  if (page.size < PRUNE_PAGE) {
    await ctx.storage.delete(PRUNE_AFTER);
    return false;
  }
  await ctx.storage.put(PRUNE_AFTER, [...page.keys()].at(-1)!);
  return true;
}
