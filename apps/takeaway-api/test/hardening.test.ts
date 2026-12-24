// The API hardening tests, moved out of api.test.ts to keep it inside the repo's source
// length limits. Each test is the one that lived there, unchanged.

import {
  createExecutionContext,
  runInDurableObject,
  waitOnExecutionContext,
} from "cloudflare:test";
import { env, exports } from "cloudflare:workers";
import { describe, expect, it, vi } from "vitest";

import worker from "../src/index";
import { ORIGIN, call, token } from "./support";

describe("hardening", () => {
  it("refuses a signed token missing or with malformed claims", async () => {
    for (const claims of [
      { scope: null as unknown as string },
      { client_id: 7 as unknown as string },
      { iat: undefined },
      { iat: "now" as unknown as number },
      { sid: 9 as unknown as string },
    ])
      expect((await call("/me", { claims })).status).toBe(401);
  });

  it("revokes a token issued in the same second as a sign-out", async () => {
    const signedOutAt = Math.floor(Date.now() / 1000);
    await exports.PlatformHooks.revoke("usr_same_sec", {
      signedOutAt,
      sids: [],
    });
    expect(
      (
        await call("/allowance", {
          claims: { sub: "usr_same_sec", iat: signedOutAt },
        })
      ).status,
    ).toBe(401);
    await env.PLATFORM_REVOCATIONS.put(
      "u:usr_same_sec_kv",
      JSON.stringify({ signedOutAt, sids: [] }),
    );
    expect(
      (
        await call("/me", {
          claims: { sub: "usr_same_sec_kv", iat: signedOutAt },
        })
      ).status,
    ).toBe(401);
  });

  it("refuse a connector request body over the size limit", async () => {
    const big = JSON.stringify({
      jsonrpc: "2.0",
      id: 1,
      method: "ping",
      pad: "x".repeat(32 * 1024),
    });
    const res = await exports.McpHandler.fetch(
      new Request("https://internal/takeaway/mcp", {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: big,
      }),
    );
    expect(res.status).toBe(413);
  });

  it("refuse a malformed Content-Length and a body bigger than its Content-Length", async () => {
    const auth = {
      Authorization: `Bearer ${await token({ sub: "usr_len_check" })}`,
    };
    const malformed = await exports.default.fetch(
      new Request(`${ORIGIN}/assistants/disconnect`, {
        method: "POST",
        headers: { ...auth, "content-length": "+10" },
        body: JSON.stringify({ clientId: "client_one" }),
      }),
    );
    expect(malformed.status).toBe(411);
    const lying = await exports.default.fetch(
      new Request(`${ORIGIN}/assistants/disconnect`, {
        method: "POST",
        headers: { ...auth, "content-length": "10" },
        body: JSON.stringify({ clientId: "x".repeat(2000) }),
      }),
    );
    expect(lying.status).toBe(413);
  });

  it("refuse a Soniox callback body over the size limit", async () => {
    const big = JSON.stringify({ id: "job_1", pad: "x".repeat(32 * 1024) });
    const res = await exports.default.fetch(
      new Request(`${ORIGIN}/soniox/webhook`, {
        method: "POST",
        headers: {
          "x-takeaway-webhook": "whsec_test",
          "content-type": "application/json",
        },
        body: big,
      }),
    );
    expect(res.status).toBe(413);
  });

  it("keeps reports when Platform refuses to delete the account", async () => {
    await env.REPORTS!.put(
      "reports/usr_team_keep/r1",
      JSON.stringify({ message: "keep me" }),
    );
    const ctx = createExecutionContext();
    const refusing = Object.assign({}, env, {
      PLATFORM: {
        checkSession: async () => ({ ok: true }),
        deleteAccount: async () => ({ status: "owns_team" }),
      },
    }) as unknown as Env;
    const res = await worker.fetch(
      new Request(`${ORIGIN}/account`, {
        method: "DELETE",
        headers: {
          Authorization: `Bearer ${await token({ sub: "usr_team_keep" })}`,
        },
      }),
      refusing,
      ctx,
    );
    await waitOnExecutionContext(ctx);
    expect(res.status).toBe(200);
    expect(await res.json()).toEqual({ status: "owns_team" });
    expect(
      (await env.REPORTS!.list({ prefix: "reports/usr_team_keep/" })).objects,
    ).toHaveLength(1);
  });

  it("lets signed-in requests through when the rate limiter itself fails", async () => {
    const broken = {
      limit: async () => {
        throw new Error("limiter down");
      },
    };
    const res = await call(
      "/stt/jobs/chunk_none",
      {},
      { POLL_LIMITER: broken },
    );
    expect(res.status).toBe(404);
  });

  it("caps free copies of an unnamed piece at three a day, however they're spaced", async () => {
    const me = env.USERS.get(env.USERS.idFromName("usr_unnamed_cap"));
    const bills = async (hours: number[]) => {
      const out = [];
      for (const hour of hours) {
        vi.setSystemTime(Date.UTC(2030, 0, 1, hour));
        out.push(await me.billUnnamed("same audio"));
      }
      vi.useRealTimers();
      return out;
    };
    expect(await bills([0, 0, 0, 0, 0, 0])).toEqual([
      true,
      false,
      false,
      false,
      true,
      true,
    ]);
    // Every 8 hours must not keep one old bill covering copies for ever.
    expect(await bills([48, 56, 64, 72, 80])).toEqual([
      true,
      false,
      false,
      true,
      false,
    ]);
  });

  it("bills every unnamed piece once the day's list is full", async () => {
    const me = env.USERS.get(env.USERS.idFromName("usr_unnamed_full"));
    await runInDurableObject(me, async (_, state) =>
      state.storage.put(
        "unnamed",
        Array.from({ length: 500 }, () => ({
          audio: "other",
          at: Date.now(),
          paid: true,
        })),
      ),
    );
    expect(await me.billUnnamed("other")).toBe(true);
    expect(await me.billUnnamed("new")).toBe(true);
    expect(await me.billUnnamed("new")).toBe(true);
  });

  it("writes nothing about an unnamed piece once the account is deleted", async () => {
    const me = env.USERS.get(env.USERS.idFromName("usr_unnamed_gone"));
    await me.forget();
    expect(await me.billUnnamed("audio")).toBe(false);
    await runInDurableObject(me, async (_, state) =>
      expect(await state.storage.get("unnamed")).toBeUndefined(),
    );
  });
});
