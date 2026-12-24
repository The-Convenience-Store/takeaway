import { runInDurableObject } from "cloudflare:test";
import { env } from "cloudflare:workers";
import { afterEach, describe, expect, it, vi } from "vitest";

type Sent = {
  id?: string;
  kind: string;
  quantity?: number;
  hold?: string;
  userId?: string;
};

const platform = env.PLATFORM as unknown as {
  sent(userId: string): Promise<Sent[]>;
  received(userId: string): Promise<Sent[]>;
};

afterEach(() => {
  vi.restoreAllMocks();
});

describe("a paid try whose hold ends before it is billed", () => {
  it("sends its zero report first, bills it afterwards, and counts the usage once", async () => {
    const userId = "usr_order_hold";
    const key = `chunk_${"a".repeat(32)}`;
    const hold = `hold_k_${key}`;
    const stub = env.USERS.get(env.USERS.idFromName(userId)) as any;

    // Claim and admit a paid try, then begin its start at Soniox.
    expect(
      await stub.claim({
        user: userId,
        key,
        seconds: 60,
        size: 480_000,
        ref: "m-order",
        leaseMs: 60_000,
      }),
    ).toEqual({ act: "run", id: key, free: false });
    expect(await stub.admitted(key, hold)).toBe(true);

    // Hold `started` after it reads the uploading record and before it saves `running`.
    // While it is paused the upload ends: the record fails and Platform gets `<key>:0`.
    const started = await runInDurableObject(stub, async (_object, state) => {
      const object = _object as any;
      const saved = state.storage.get;
      const get = saved.bind(state.storage);
      let reads = 0;
      let release!: () => void;
      const gate = new Promise<void>((done) => (release = done));
      let reached!: () => void;
      const atGate = new Promise<void>((done) => (reached = done));
      state.storage.get = (async (...args: unknown[]) => {
        const answer = await (get as any)(...args);
        if (args[0] === `piece:${key}` && ++reads === 1) {
          reached();
          await gate;
        }
        return answer;
      }) as typeof state.storage.get;
      const starting = object.started(key, { job: "job_1", file: "file_1" });
      await atGate;
      await object.uploadFailed(key);
      release();
      const result = await starting;
      state.storage.get = saved;
      return result;
    });
    expect(started).toBe(true);

    // Soniox answers a completed job when the resumed try is settled later.
    vi.spyOn(globalThis, "fetch").mockImplementation(async (input, init) => {
      const url = new URL(String(input));
      if (init?.method === "DELETE") return new Response(null, { status: 204 });
      if (url.pathname === "/v1/transcriptions/job_1")
        return Response.json({
          status: "completed",
          audio_duration_ms: 60_000,
          client_reference_id: `${userId}/${key}`,
        });
      return new Response("unexpected", { status: 500 });
    });
    await stub.settle(key);

    const sent = () => platform.sent(userId);
    const usage = async () => (await sent()).filter((m) => m.kind === "usage");
    const total = (messages: Sent[]) =>
      messages.reduce((sum, m) => sum + (m.quantity ?? 0), 0);
    const drain = async (id: string) => {
      await env.PLATFORM_LEDGER.send({
        v: 1,
        kind: "drain",
        id,
        userId,
      } as never);
      await vi.waitFor(
        async () =>
          expect(
            (await sent()).some((m) => m.id === id),
            "the ledger queue has delivered",
          ).toBe(true),
        { timeout: 20_000, interval: 10 },
      );
    };

    // The zero report precedes the paid try's bill, and the usage totals 60.
    await drain("drain_order_1");
    expect((await usage()).map((m) => [m.id, m.quantity, m.hold])).toEqual([
      [`${key}:0`, 0, hold],
      [key, 60, hold],
    ]);
    expect(total(await usage())).toBe(60);
    expect(total(await platform.received(userId))).toBe(60);

    // Settling again and draining the queue again adds no usage.
    await stub.settle(key);
    await drain("drain_order_2");
    expect((await usage()).map((m) => [m.id, m.quantity, m.hold])).toEqual([
      [`${key}:0`, 0, hold],
      [key, 60, hold],
    ]);
    expect(total(await usage())).toBe(60);
    expect(total(await platform.received(userId))).toBe(60);
  });
});
