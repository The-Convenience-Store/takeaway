import {
  createExecutionContext,
  waitOnExecutionContext,
} from "cloudflare:test";
import { env } from "cloudflare:workers";
import { afterEach, describe, expect, it, vi } from "vitest";
import { llm, STALL } from "../src/llm";

const real = STALL.ms;
afterEach(() => {
  STALL.ms = real;
  vi.restoreAllMocks();
});

async function ask(
  upstream: (signal: AbortSignal) => Promise<Response>,
  settings: Partial<Env> = {},
) {
  STALL.ms = 50;
  vi.spyOn(globalThis, "fetch").mockImplementation((_input, init) =>
    upstream(init!.signal!),
  );
  const done = vi.fn(async (_used: number) => {});
  const ctx = createExecutionContext();
  const res = await llm(
    { messages: [] },
    100,
    { ...env, ...settings },
    ctx,
    "usr_stall",
    done,
  );
  return { res, ctx, done };
}

const aborted = (signal: AbortSignal, fail: (reason: unknown) => void) =>
  signal?.addEventListener("abort", () => fail(signal.reason));

describe("a model provider that stops answering", () => {
  it("is given up on before the app itself gives up, at 60 s", () => {
    expect(real).toBeLessThan(60_000);
  });

  it("is waited for much longer when it's a model you run yourself", async () => {
    expect(STALL.selfRunMs).toBeGreaterThanOrEqual(300_000);
    // Silent for longer than the hosted limit.
    const { res } = await ask(
      () =>
        new Promise((answer) =>
          setTimeout(() => answer(new Response("data: {}\n\n")), 200),
        ),
      { LLM_BASE_URL: "https://models.example.com/v1" },
    );
    expect(res.status).toBe(200);
  });

  it("is given up on before it replies, and the hold is let go", async () => {
    const { res, ctx, done } = await ask(
      (signal) => new Promise((_, reject) => aborted(signal, reject)),
    );
    expect(res.status).toBe(502);
    await waitOnExecutionContext(ctx);
    expect(done).toHaveBeenCalledExactlyOnceWith(0);
  });

  it("is given up on mid-reply, and the hold is let go", async () => {
    const { res, ctx, done } = await ask(async (signal) => {
      const body = new ReadableStream<Uint8Array>({
        start(stream) {
          stream.enqueue(new TextEncoder().encode("data: {}\n\n"));
          aborted(signal, (reason) => stream.error(reason));
        },
      });
      return new Response(body);
    });
    expect(res.status).toBe(200);
    await expect(res.text()).rejects.toThrow();
    await waitOnExecutionContext(ctx);
    expect(done).toHaveBeenCalledExactlyOnceWith(0);
  });
});
