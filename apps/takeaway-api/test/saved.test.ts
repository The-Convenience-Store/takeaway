import { createExecutionContext, waitOnExecutionContext } from "cloudflare:test";
import { env } from "cloudflare:workers";
import { afterEach, expect, it, vi } from "vitest";

import { routeFor } from "../src/index";
import type { Piece } from "../src/recordings";
import { startAtSoniox } from "../src/soniox";
import { user } from "../src/user-state";
import { sonioxSim } from "./fixtures";

afterEach(() => vi.restoreAllMocks());

it("drops a transcript the app says it saved, but never one it wasn't given", async () => {
  expect(routeFor("DELETE", "/stt/jobs/chunk_rec_ab").route).toBeDefined();
  const sim = sonioxSim();
  const me = user(env, "usr_saved");
  const key = "chunk_rec_ab";
  const dropped = () => sim.deletedPaths.includes("/v1/transcriptions/job_1");
  await me.claim({ user: "usr_saved", key, seconds: 60, ref: "mtg_saved", leaseMs: 60_000 });
  sim.jobs.set("job_1", { status: "completed", file: "file_1", deleted: false, createdAt: Date.now() });
  await me.started(key, { job: "job_1", file: "file_1" });
  await me.settle(key);
  await me.saved(key);
  expect(dropped()).toBe(false);
  await me.delivered(key);
  await me.saved(key);
  expect(dropped()).toBe(true);
  expect((await me.settle(key))?.state).toBe("spent");
});

/** A piece transcribed and handed to a request, as the app's poll leaves it. */
async function handedOver(sub: string) {
  const sim = sonioxSim();
  const me = user(env, sub);
  const key = "chunk_rec_cd";
  const claim = () =>
    me.claim({ user: sub, key, seconds: 60, ref: "mtg_saved", leaseMs: 60_000 });
  await claim();
  sim.jobs.set("job_1", { status: "completed", file: "file_1", deleted: false, createdAt: Date.now() });
  await me.started(key, { job: "job_1", file: "file_1" });
  await me.settle(key);
  await me.delivered(key);
  const drops = () =>
    sim.deletedPaths.filter((path) => path === "/v1/transcriptions/job_1").length;
  return { me, key, claim, drops };
}

// A lost confirm, an app closed before it saved and an old app all look the same from here.
it("keeps an unconfirmed transcript for the ten minutes, then owes it free", async () => {
  const { me, key, claim, drops } = await handedOver("usr_unconfirmed");
  const start = Date.now();
  const clock = vi.spyOn(Date, "now").mockReturnValue(start + 9 * 60_000);
  expect((await me.settle(key))?.state).toBe("delivered");
  // Asking again is the same try, not new work.
  expect((await claim()).act).toBe("wait");
  expect(drops()).toBe(0);
  clock.mockReturnValue(start + 11 * 60_000);
  expect((await me.settle(key))?.state).toBe("spent");
  expect(drops()).toBe(1);
  expect(await claim()).toMatchObject({ act: "run", free: true });
});

it("drops a transcript once when it is confirmed twice", async () => {
  const { me, key, drops } = await handedOver("usr_twice");
  await me.saved(key);
  await me.saved(key);
  expect(drops()).toBe(1);
  expect((await me.settle(key))?.state).toBe("spent");
});

it("tells of a full limit once, not for every piece it refuses", async () => {
  sonioxSim().createFull = 2;
  const alert = vi.fn(async () => {});
  const send = async () => {
    const ctx = createExecutionContext();
    const piece: Piece = {
      body: new Response("audio").body!,
      size: 5,
      type: "audio/mpeg",
      seconds: 1,
      refused: () => undefined,
      digest: () => undefined,
    };
    const res = await startAtSoniox(
      new Request("https://takeaway.example.com/stt/jobs", { method: "POST" }),
      piece,
      { ...env, PLATFORM: { alert } } as unknown as Env,
      ctx,
    );
    await waitOnExecutionContext(ctx);
    return (res as Response).status;
  };
  expect(await send()).toBe(502);
  expect(await send()).toBe(502);
  expect(alert.mock.calls).toEqual([["soniox_full", { step: "create" }]]);
});
