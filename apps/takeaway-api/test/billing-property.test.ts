import { runDurableObjectAlarm } from "cloudflare:test";
import { env, exports } from "cloudflare:workers";
import { describe, expect, it, vi } from "vitest";

import { sweepSoniox } from "../src/index";
import { keyFor, loud, platform, sonioxSim, uncapped } from "./fixtures";

const SECOND = loud(41);

type SeedContext = {
  seed: number;
  key: string;
  userId: string;
  signedOutAt: number;
  sim: ReturnType<typeof sonioxSim>;
  stub: any;
  next: () => number;
  pick: <T>(items: T[]) => T;
  trace: string[];
  pending: Promise<Response>[];
  delivered: boolean;
  retranscribes: number;
  trialEnded: boolean;
  planRefused: boolean;
  late: number;
  outage?: { mockRestore(): void };
  atDelivery?: { jobs: number; retranscribes: number };
};

/** A small seeded generator, so a failing case replays exactly. */
const random = (seed: number) => () => {
  seed = (seed + 0x6d2b79f5) | 0;
  let t = Math.imul(seed ^ (seed >>> 15), 1 | seed);
  t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
  return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
};

async function queueRequest(run: SeedContext, request: Promise<Response>) {
  run.pending.push(request);
  await request.catch(() => {});
}

function sendSeed(
  run: SeedContext,
  opts: {
    hangUp?: boolean;
    retranscribe?: boolean;
    stale?: boolean;
  } = {},
) {
  let sent = false;
  const body = opts.hangUp
    ? new ReadableStream<Uint8Array>({
        async pull(c) {
          if (sent) return c.error(new Error("the app hung up"));
          sent = true;
          c.enqueue(SECOND.subarray(0, 8000));
        },
      })
    : SECOND;
  const res = uncapped("/stt/jobs?meeting_id=m-prop", {
    method: "POST",
    headers: {
      "content-type": "audio/mpeg",
      "content-length": String(SECOND.length),
      "x-takeaway-chunk": run.key,
      ...(opts.retranscribe ? { "x-takeaway-retranscribe": "1" } : {}),
    },
    claims: {
      sub: run.userId,
      ...(opts.stale ? { iat: run.signedOutAt - 100 } : {}),
    },
    body,
  });
  return res.then((r) => {
    run.trace.push(
      `${opts.retranscribe ? "rt" : opts.hangUp ? "hu" : "send"}=${r.status}`,
    );
    if (opts.stale)
      expect(r.status, `seed ${run.seed}: a signed-out token`).toBe(401);
    // Asked for, whether or not its try then ran: a failed one is carried on by a plain
    // retry as the same paid work. Only a stale token or a busy refusal starts nothing.
    if (opts.retranscribe && ![401, 429].includes(r.status))
      run.retranscribes++;
    return r;
  });
}

/** Soniox jobs and Retranscribes when the app first had the transcript. */
async function pollSeed(run: SeedContext) {
  const res = await uncapped(`/stt/jobs/${run.key}`, {
    claims: { sub: run.userId },
  });
  run.trace.push(`poll=${res.status}`);
  if (res.status === 200) {
    run.delivered = true;
    run.atDelivery ??= {
      jobs: run.sim.created,
      retranscribes: run.retranscribes,
    };
  }
  return res.status;
}

function seedSteps(run: SeedContext): (() => Promise<unknown>)[] {
  const { next, pick, sim } = run;
  const poll = () => pollSeed(run);
  return [
    async () => queueRequest(run, sendSeed(run, { hangUp: next() < 0.3 })),
    async () => queueRequest(run, sendSeed(run)),
    async () => queueRequest(run, sendSeed(run, { retranscribe: true })),
    // A signed-out token, while its sign-out still stands (a token lives 10 minutes).
    async () =>
      run.late === 0 && queueRequest(run, sendSeed(run, { stale: true })),
    async () => {
      const queued = sim.queued();
      if (queued.length) pick(queued)[1].status = "completed";
    },
    async () => {
      const queued = sim.queued();
      if (queued.length) pick(queued)[1].status = "error";
    },
    async () => (sim.createFails += 1),
    async () => (sim.statusFails += 2),
    // Platform's admit throws once, as an RPC that breaks after it held.
    async () =>
      platform.setAdmit(run.userId, [
        { throw: "rpc lost", held: true },
        { pass: true },
      ]),
    // The ledger queue fails a couple of sends.
    async () => {
      run.outage = vi
        .spyOn(env.PLATFORM_LEDGER, "sendBatch")
        .mockRejectedValueOnce(new Error("queue down"))
        .mockRejectedValueOnce(new Error("queue down"));
    },
    async () => {
      // Hours pass between requests, never inside one: an upload's own timeout is shorter
      // than its lease, so a live upload can't outlast it.
      await Promise.allSettled(run.pending);
      run.late += pick([11 * 60_000, 3 * 3600_000]);
    },
    async () => runDurableObjectAlarm(run.stub),
    async () => sweepSoniox(env),
    poll,
    // Other audio under the piece's name: never run free, never billed.
    async () =>
      queueRequest(
        run,
        uncapped("/stt/jobs?meeting_id=m-prop", {
          method: "POST",
          headers: {
            "content-type": "audio/mpeg",
            "content-length": String(loud(40).length),
            "x-takeaway-chunk": run.key,
          },
          claims: { sub: run.userId },
          body: loud(40),
        }),
      ),
    // The trial ends once Platform has let the recording in: its retries still run.
    async () => {
      const known = await (
        platform as unknown as { known(u: string): Promise<string[]> }
      ).known(run.userId);
      if (known.length) {
        await platform.setLimit(run.userId, 0);
        run.trialEnded = true;
      }
    },
  ];
}

describe("one record per piece, under any interleaving", () => {
  it("bills each finished paid try exactly once, never a free re-run, and always delivers", async () => {
    const key = await keyFor(SECOND, "prop");
    const signedOutAt = Math.floor(Date.now() / 1000) - 100;
    // Fixed seeds on every push; the nightly run passes a fresh base (PROP_SEED_BASE), and a
    // failure names its seed so it replays exactly.
    const base = Number(
      (env as unknown as { PROP_SEED_BASE?: string }).PROP_SEED_BASE ?? 0,
    );
    const count = Number(
      (env as unknown as { PROP_SEED_COUNT?: string }).PROP_SEED_COUNT ?? 200,
    );
    for (let seed = base + 1; seed <= base + count; seed++) {
      const next = random(seed);
      const pick = <T>(items: T[]) => items[Math.floor(next() * items.length)];
      const userId = `usr_prop_${seed}`;
      const stub = env.USERS.get(env.USERS.idFromName(userId)) as any;
      // Tokens issued before this were signed out; the person's current ones are fine.
      await exports.PlatformHooks.revoke(userId, { signedOutAt, sids: [] });
      const sim = sonioxSim();
      const start = Date.now();
      const run: SeedContext = {
        seed,
        key,
        userId,
        signedOutAt,
        sim,
        stub,
        next,
        pick,
        trace: [],
        pending: [],
        delivered: false,
        retranscribes: 0,
        trialEnded: false,
        planRefused: false,
        late: 0,
      };
      const clock = vi
        .spyOn(Date, "now")
        .mockImplementation(() => start + run.late);
      const steps = seedSteps(run);
      for (let i = 0; i < 14; i++) {
        const k = Math.floor(next() * steps.length);
        run.trace.push(`s${k}`);
        await steps[k]();
      }
      await Promise.allSettled(run.pending);
      await platform.setAdmit(userId, [{ pass: true }]);
      // Then the world recovers: the ledger, Soniox, and the app keeps asking.
      run.outage?.mockRestore();
      sim.createFails = 0;
      sim.statusFails = 0;
      for (let round = 0; round < 10 && !run.delivered; round++) {
        for (const [, job] of sim.queued()) job.status = "completed";
        // The app keeps asking for a while; the fake Soniox sends no webhook to cut that short.
        run.late += 31_000;
        const status = await pollSeed(run);
        if (status === 202) continue;
        const res = await sendSeed(run);
        // Past the trial, Platform v0.28 lets a piece's failed try be retried 10 times; after
        // that it is new work, and with no plan the answer is out of hours.
        if (res.status === 402 && run.trialEnded) {
          run.planRefused = true;
          break;
        }
        if (res.status === 429) run.late += 3600_000;
      }
      // A try still running when the steps ran out (a Retranscribe after the transcript was
      // read) finishes now: a run's hold stays open until it does.
      for (const [, job] of sim.queued()) job.status = "completed";
      run.late += 31_000;
      // The alarm settles whatever is left, such as a send the ledger refused, on its next runs.
      for (let i = 0; i < 3; i++) await runDurableObjectAlarm(stub);
      clock.mockRestore();
      // The ledger queue delivers on its own time, in order: a marker sent after the last
      // message is delivered only once every message before it has been.
      const marker = `drain_${seed}`;
      await env.PLATFORM_LEDGER.send({
        v: 1,
        kind: "drain",
        id: marker,
        userId,
      } as never);
      let sent: Awaited<ReturnType<typeof platform.sent>> = [];
      await vi.waitFor(
        async () => {
          sent = await platform.sent(userId);
          expect(
            sent.some((m) => m.id === marker),
            "the ledger queue has delivered",
          ).toBe(true);
        },
        { timeout: 20_000, interval: 10 },
      );
      sent = sent.filter((m) => m.kind === "usage");
      const paid = sent.filter((m) => (m.quantity ?? 0) > 0);
      const ids = paid.map((m) => m.id!);
      const context = `seed ${seed}: ${JSON.stringify(sent.map((m) => [m.id, m.quantity]))}, trace ${run.trace.join(" ")}`;
      expect(run.delivered || run.planRefused, context).toBe(true);
      // Each paid try sent its usage once, under its own hold.
      expect(new Set(ids).size, context).toBe(ids.length);
      for (const m of paid) {
        expect(m.quantity, context).toBe(60);
        expect(m.hold, context).toBe(`hold_k_${m.id}`);
      }
      // A zero report may precede a paid try's bill: a try that failed or was abandoned ends its
      // hold at zero (id `<key>:0`), and the same attempt can still finish and be billed under
      // `<key>`. Platform counts that usage whatever became of the hold (services/metering
      // ledger.ts `record`: the hold is bookkeeping, usage is always added), so what matters is
      // that every paid id is billed once, 60, above; a zero never stands in for a bill.
      // Every job the Worker saw finish was paid for, by its own try or the billed try it re-ran.
      const finished = [...sim.jobs.values()]
        .filter((job) => job.seenDone)
        .map((job) => job.reference?.split("/")[1]);
      for (const id of finished) expect(ids, context).toContain(id);
      // A new paid try only ever comes from the person asking for one.
      expect(ids.length, context).toBeLessThanOrEqual(1 + run.retranscribes);
      // Once the app had its transcript, Soniox ran again only for a Retranscribe.
      if (run.atDelivery)
        expect(sim.created - run.atDelivery.jobs, context).toBeLessThanOrEqual(
          run.retranscribes - run.atDelivery.retranscribes,
        );
      // Soniox ran each paid try once, plus only the free re-runs Platform covered.
      const asked = await platform.asked(userId);
      const freeRuns = asked.filter(
        (w) => (w as { rerun?: boolean }).rerun,
      ).length;
      const completed = [...sim.jobs.values()].filter(
        (job) => job.seenDone,
      ).length;
      expect(completed, context).toBeLessThanOrEqual(ids.length + freeRuns);
      // Every Soniox job was let in by Platform first, free re-runs included.
      expect(
        (await platform.asked(userId)).length,
        context,
      ).toBeGreaterThanOrEqual(sim.created);
      // Nothing is left held once the piece is settled (the queue may still be delivering).
      const openHolds = () =>
        (
          platform as unknown as { openHolds(u: string): Promise<string[]> }
        ).openHolds(userId);
      await vi
        .waitFor(async () => expect(await openHolds()).toEqual([]), {
          timeout: 5000,
        })
        .catch(async () =>
          expect(
            await openHolds(),
            `${context}, trace ${run.trace.join(" ")}, asked ${JSON.stringify(asked.map((w: any) => [w.key, w.retryOf, w.rerun]))}`,
          ).toEqual([]),
        );
      vi.restoreAllMocks();
    }
  }, 3_600_000);
});
