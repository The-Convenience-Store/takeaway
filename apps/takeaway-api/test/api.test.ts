import { env, exports } from "cloudflare:workers";
import { afterEach, describe, expect, it, vi } from "vitest";

import { CHECKPOINT_SECONDS, Meter } from "../src/meter";
import { b64url, type AccessClaims } from "../src/platform";

const ORIGIN = "https://takeaway.example.com";
const SECOND = 32_000; // bytes in a second of 16 kHz mono linear16
const enc = new TextEncoder();

/** The fake platform-metering from vitest.config.ts. */
const platform = env.PLATFORM as unknown as {
  setLimit(userId: string, seconds: number): Promise<void>;
  received(userId: string): Promise<
    {
      kind: string;
      metric?: string;
      type?: string;
      quantity?: number;
      ref?: string;
      subject?: { id: string };
    }[]
  >;
};

async function token(claims: Partial<AccessClaims> = {}) {
  const { kty, crv, x, y, d, kid } = JSON.parse(env.TEST_SIGNING_KEY);
  const key = await crypto.subtle.importKey(
    "jwk",
    { kty, crv, x, y, d },
    { name: "ECDSA", namedCurve: "P-256" },
    false,
    ["sign"],
  );
  const now = Math.floor(Date.now() / 1000);
  const body: AccessClaims = {
    iss: "http://localhost:8790",
    sub: "usr_test",
    aud: ORIGIN,
    client_id: "takeaway-desktop",
    scope: "takeaway:read takeaway:write takeaway:record",
    sid: "sid_1",
    iat: now,
    exp: now + 600,
    jti: crypto.randomUUID(),
    ...claims,
  };
  const input = `${b64url(enc.encode(JSON.stringify({ alg: "ES256", typ: "at+jwt", kid })))}.${b64url(enc.encode(JSON.stringify(body)))}`;
  const sig = await crypto.subtle.sign(
    { name: "ECDSA", hash: "SHA-256" },
    key,
    enc.encode(input),
  );
  return `${input}.${b64url(new Uint8Array(sig))}`;
}

async function call(
  path: string,
  init: {
    method?: string;
    headers?: Record<string, string>;
    claims?: Partial<AccessClaims>;
    body?: string;
  } = {},
) {
  const headers = {
    Authorization: `Bearer ${await token(init.claims)}`,
    ...init.headers,
  };
  return exports.default.fetch(
    new Request(ORIGIN + path, {
      method: init.method,
      headers,
      body: init.body,
    }),
  );
}

/** Answers the Worker's Deepgram connection with a socket the test plays Deepgram on. */
function fakeDeepgram() {
  const seen = { url: "", auth: "", bytes: 0 };
  vi.spyOn(globalThis, "fetch").mockImplementation(async (input, init) => {
    const [ours, theirs] = Object.values(new WebSocketPair());
    theirs.binaryType = "arraybuffer";
    theirs.accept();
    seen.url = String(input);
    seen.auth = new Headers(init?.headers).get("Authorization") ?? "";
    theirs.addEventListener("message", ({ data }: MessageEvent) => {
      if (typeof data !== "string") {
        if (!seen.bytes)
          theirs.send(
            JSON.stringify({
              type: "Results",
              channel: { alternatives: [{ transcript: "hello" }] },
            }),
          );
        seen.bytes += data.byteLength;
      } else if (JSON.parse(data).type === "CloseStream") {
        theirs.close(1000, "done");
      }
    });
    return new Response(null, { status: 101, webSocket: ours });
  });
  return seen;
}

async function listen(
  userId: string,
  query = "sample_rate=16000&channels=1&model=nova-3&encoding=mulaw&mip_opt_out=false",
) {
  const res = await call(`/listen?${query}`, {
    headers: { Upgrade: "websocket" },
    claims: { sub: userId },
  });
  const ws = res.webSocket!;
  ws.accept();
  const messages: string[] = [];
  ws.addEventListener("message", ({ data }) => {
    messages.push(String(data));
  });
  const closed = new Promise<CloseEvent>((resolve) =>
    ws.addEventListener("close", resolve),
  );
  return { ws, messages, closed };
}

/** Sends this many seconds of silence, ten at a time. */
function audio(ws: WebSocket, seconds: number) {
  for (let sent = 0; sent < seconds; sent += 10)
    ws.send(new Uint8Array(SECOND * Math.min(10, seconds - sent)));
}

/** What reached the ledger queue for this user, as [kind, metric or type, quantity]. */
async function ledger(userId: string, count: number) {
  let rows: unknown[][] = [];
  await vi.waitFor(
    async () => {
      rows = (await platform.received(userId)).map((m) => [
        m.kind,
        m.metric ?? m.type,
        m.quantity,
      ]);
      expect(rows).toHaveLength(count);
    },
    { timeout: 10_000, interval: 50 },
  );
  return rows;
}

afterEach(() => {
  vi.restoreAllMocks();
});

describe("Meter", () => {
  it("reports every five minutes of audio, then the rest rounded up", () => {
    const meter = new Meter(SECOND, 400);
    expect(meter.add(SECOND * 299)).toEqual([]);
    expect(meter.add(SECOND * 2)).toEqual([CHECKPOINT_SECONDS]);
    expect(meter.over).toBe(false);
    expect(meter.add(SECOND * 99.5)).toEqual([]);
    expect(meter.over).toBe(true);
    expect(meter.flush()).toBe(101);
    expect(meter.flush()).toBe(0);
  });
});

describe("tokens", () => {
  it("refuses a missing, foreign or under-scoped token", async () => {
    expect(
      (await exports.default.fetch(new Request(`${ORIGIN}/me`))).status,
    ).toBe(401);
    expect(
      (await call("/me", { claims: { aud: "https://other.example" } })).status,
    ).toBe(401);
    expect(
      (
        await call("/me", {
          claims: { exp: Math.floor(Date.now() / 1000) - 120 },
        })
      ).status,
    ).toBe(401);
    expect(
      (
        await call("/listen", {
          headers: { Upgrade: "websocket" },
          claims: { scope: "takeaway:read" },
        })
      ).status,
    ).toBe(403);
    expect(
      await (await call("/me", { claims: { sub: "usr_me" } })).json(),
    ).toMatchObject({ id: "usr_me" });
  });
});

describe("sign-out", () => {
  it("reaches the Durable Object in one call and ends a live call", async () => {
    fakeDeepgram();
    const live = await listen("usr_out");
    const signedOutAt = Math.floor(Date.now() / 1000) + 1;
    await exports.PlatformHooks.revoke("usr_out", { signedOutAt, sids: [] });
    expect((await live.closed).code).toBe(4001);
    expect(
      (await call("/allowance", { claims: { sub: "usr_out" } })).status,
    ).toBe(401);
    expect(
      (
        await call("/allowance", {
          claims: { sub: "usr_out", iat: signedOutAt + 1 },
        })
      ).status,
    ).toBe(200);
  });

  it("is read from the KV copy on routes that skip the Durable Object", async () => {
    await env.PLATFORM_REVOCATIONS.put(
      "u:usr_kv",
      JSON.stringify({ signedOutAt: null, sids: ["sid_1"] }),
    );
    expect((await call("/me", { claims: { sub: "usr_kv" } })).status).toBe(401);
    expect(
      (await call("/me", { claims: { sub: "usr_kv", sid: "sid_2" } })).status,
    ).toBe(200);
  });
});

describe("live calls", () => {
  it("relay audio with our settings and report usage in checkpoints", async () => {
    const deepgram = fakeDeepgram();
    const live = await listen(
      "usr_live",
      "sample_rate=16000&channels=1&model=nova-3&encoding=mulaw&mip_opt_out=false&meeting_id=ses_1",
    );
    audio(live.ws, 310);
    await vi.waitFor(() => expect(deepgram.bytes).toBe(SECOND * 310));
    live.ws.close(1000);

    const url = new URL(deepgram.url);
    expect(url.origin + url.pathname).toBe(
      "https://api.deepgram.com/v1/listen",
    );
    expect(Object.fromEntries(url.searchParams)).toEqual({
      model: "nova-3",
      language: "multi",
      interim_results: "true",
      smart_format: "true",
      punctuate: "true",
      diarize: "true",
      encoding: "linear16",
      sample_rate: "16000",
      channels: "1",
      mip_opt_out: "true",
    });
    expect(deepgram.auth).toBe("Token dg_test");
    expect(live.messages[0]).toContain("hello");
    expect((await ledger("usr_live", 3)).sort()).toEqual([
      ["event", "meeting.recorded", undefined],
      ["usage", "transcribe_live_seconds", 10],
      ["usage", "transcribe_live_seconds", 300],
    ]);
    expect(
      (await platform.received("usr_live")).every(
        (m) => (m.ref ?? m.subject?.id) === "ses_1",
      ),
    ).toBe(true);
  });

  it("stop at the limit", async () => {
    const deepgram = fakeDeepgram();
    await platform.setLimit("usr_limit", 20);
    const live = await listen("usr_limit");
    audio(live.ws, 30);
    expect((await live.closed).code).toBe(4002);
    expect(deepgram.bytes).toBe(SECOND * 20);
    expect((await ledger("usr_limit", 2)).sort()).toEqual([
      ["event", "meeting.recorded", undefined],
      ["usage", "transcribe_live_seconds", 20],
    ]);
  });

  it("keep going when the person upgrades mid-call", async () => {
    const deepgram = fakeDeepgram();
    await platform.setLimit("usr_up", 20);
    const live = await listen("usr_up");
    await platform.setLimit("usr_up", 100);
    audio(live.ws, 10);
    await vi.waitFor(() => expect(deepgram.bytes).toBe(SECOND * 10));
    await new Promise((resolve) => setTimeout(resolve, 200)); // the re-ask, near the first limit
    audio(live.ws, 20);
    await vi.waitFor(() => expect(deepgram.bytes).toBe(SECOND * 30));
    live.ws.close(1000);
    expect((await ledger("usr_up", 2)).sort()).toContainEqual([
      "usage",
      "transcribe_live_seconds",
      30,
    ]);
  });

  it("are refused with no time left", async () => {
    fakeDeepgram();
    await platform.setLimit("usr_none", 0);
    expect(
      (
        await call("/listen", {
          headers: { Upgrade: "websocket" },
          claims: { sub: "usr_none" },
        })
      ).status,
    ).toBe(402);
  });

  it("pass the access token as proof for whole-account calls", async () => {
    const claims = { sub: "usr_proof", scope: "takeaway:read takeaway:write" };
    expect(
      (await call("/signout-everywhere", { method: "POST", claims })).status,
    ).toBe(204);
    expect(
      await (await call("/account", { method: "DELETE", claims })).json(),
    ).toEqual({ status: "deleting" });
  });

  it("answer with our model and key, and count the tokens", async () => {
    const sse = [
      'event: message_start\ndata: {"type":"message_start","message":{"usage":{"input_tokens":40,"cache_read_input_tokens":10,"output_tokens":1}}}\n\n',
      'event: content_block_delta\ndata: {"type":"content_block_delta","delta":{"type":"text_delta","text":"Summary"}}\n\n',
      'event: message_delta\ndata: {"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":25}}\n\n',
    ].join("");
    let sent: { url: string; key: string | null; body: any } | undefined;
    vi.spyOn(globalThis, "fetch").mockImplementation(async (input, init) => {
      sent = {
        url: String(input),
        key: new Headers(init?.headers).get("x-api-key"),
        body: JSON.parse(String(init?.body)),
      };
      return new Response(sse, {
        headers: { "content-type": "text/event-stream" },
      });
    });
    const claims = { sub: "usr_ai", scope: "takeaway:write" };
    const res = await call("/llm/messages", {
      method: "POST",
      claims,
      body: JSON.stringify({
        model: "something-pricey",
        max_tokens: 100,
        messages: [{ role: "user", content: "Summarise" }],
        tools: [
          { name: "search_notes", input_schema: { type: "object" } },
          { type: "web_search_20260209", name: "web_search" },
        ],
      }),
    });
    expect(res.status).toBe(200);
    expect(await res.text()).toBe(sse);
    expect(sent).toMatchObject({
      url: "https://api.anthropic.com/v1/messages",
      key: "ant_test",
      body: { model: "claude-haiku-5-5", stream: true },
    });
    expect(sent!.body.tools.map((t: { name: string }) => t.name)).toEqual([
      "search_notes",
    ]);
    expect(await ledger("usr_ai", 1)).toEqual([["usage", "ai_tokens", 75]]);
  });

  it("send a bearer token to a provider other than Anthropic", async () => {
    let sent:
      | { url: string; auth: string | null; key: string | null }
      | undefined;
    vi.spyOn(globalThis, "fetch").mockImplementation(async (input, init) => {
      const headers = new Headers(init?.headers);
      sent = {
        url: String(input),
        auth: headers.get("authorization"),
        key: headers.get("x-api-key"),
      };
      return new Response("", {
        headers: { "content-type": "text/event-stream" },
      });
    });
    const before = env.LLM_BASE_URL;
    env.LLM_BASE_URL = "https://openrouter.ai/api/v1";
    const res = await call("/llm/messages", {
      method: "POST",
      claims: { sub: "usr_router", scope: "takeaway:write" },
      body: JSON.stringify({ messages: [{ role: "user", content: "Hi" }] }),
    }).finally(() => {
      env.LLM_BASE_URL = before;
    });
    expect(res.status).toBe(200);
    expect(sent).toEqual({
      url: "https://openrouter.ai/api/v1/messages",
      auth: "Bearer ant_test",
      key: null,
    });
  });

  it("refuse the model when no AI tokens are left", async () => {
    const upstream = vi.spyOn(globalThis, "fetch");
    const res = await call("/llm/messages", {
      method: "POST",
      claims: { sub: "usr_no_ai", scope: "takeaway:write" },
      body: JSON.stringify({ messages: [] }),
    });
    expect(res.status).toBe(402);
    expect(upstream).not.toHaveBeenCalled();
  });

  it("answer the connector with an empty tool list", async () => {
    const rpc = (method: string, id?: number) =>
      exports.McpHandler.fetch(
        new Request("https://internal/takeaway/mcp", {
          method: "POST",
          headers: { "cs-user-id": "usr_mcp", "cs-scope": "takeaway:read" },
          body: JSON.stringify({ jsonrpc: "2.0", id, method }),
        }),
      );
    expect(await (await rpc("tools/list", 1)).json()).toEqual({
      jsonrpc: "2.0",
      id: 1,
      result: { tools: [] },
    });
    expect((await rpc("notifications/initialized")).status).toBe(202);
    expect(
      ((await (await rpc("tools/call", 2)).json()) as any).error.code,
    ).toBe(-32601);
  });

  it("end when the account is deleted", async () => {
    fakeDeepgram();
    const live = await listen("usr_del");
    expect(await exports.PlatformHooks.deleteUser("usr_del")).toEqual({
      done: true,
    });
    expect((await live.closed).code).toBe(4003);
    // The tombstone: nothing is served or started for this user id again.
    const claims = { sub: "usr_del", scope: "takeaway:read takeaway:write" };
    expect((await call("/allowance", { claims })).status).toBe(401);
    expect((await call("/trial", { method: "POST", claims })).status).toBe(401);
  });

  it("take the app's own settings on the app's path", async () => {
    const deepgram = fakeDeepgram();
    const res = await call(
      "/stt/listen?model=cloud&channels=2&sample_rate=16000&language=en&language=ko&keyword=Falcon&redemption_time_ms=400",
      { headers: { Upgrade: "websocket" }, claims: { sub: "usr_app" } },
    );
    expect(res.status).toBe(101);
    res.webSocket!.accept();
    res.webSocket!.close(1000);
    const sent = new URL(deepgram.url).searchParams;
    expect(sent.get("model")).toBe("nova-3");
    expect(sent.get("language")).toBe("multi");
    expect(sent.getAll("keyterm")).toEqual(["Falcon"]);
    expect(sent.get("multichannel")).toBe("true");
    expect(sent.has("diarize")).toBe(false);
    expect(sent.has("redemption_time_ms")).toBe(false);
    expect(sent.has("keyword")).toBe(false);
  });

  it("log nothing a person said or asked for", async () => {
    const logged: string[] = [];
    for (const level of ["log", "info", "warn", "error", "debug"] as const) {
      vi.spyOn(console, level).mockImplementation((...args) => {
        logged.push(args.map(String).join(" "));
      });
    }
    fakeDeepgram();
    const live = await listen(
      "usr_logs",
      "sample_rate=16000&channels=1&keyterm=ProjectFalcon",
    );
    audio(live.ws, 10);
    await vi.waitFor(() => expect(live.messages.length).toBe(1));
    live.ws.close(1000);
    await ledger("usr_logs", 2);
    expect(logged.join("\n")).not.toMatch(/ProjectFalcon|hello/);
  });
});
