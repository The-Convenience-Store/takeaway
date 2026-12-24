import { env, exports } from "cloudflare:workers";
import { afterEach, describe, expect, it, vi } from "vitest";

import { routeFor, runChecked, type Call, type Route } from "../src/index";
import { b64url, type AccessClaims } from "../src/platform";

const ORIGIN = "https://takeaway.example.com";
const enc = new TextEncoder();
const ALL = "takeaway:read takeaway:write takeaway:record";

afterEach(() => vi.restoreAllMocks());

async function signingKey(kid: string) {
  const pair = (await crypto.subtle.generateKey({ name: "ECDSA", namedCurve: "P-256" }, true, ["sign", "verify"])) as CryptoKeyPair;
  return { ...((await crypto.subtle.exportKey("jwk", pair.privateKey)) as JsonWebKey), kid };
}

async function token(claims: Partial<AccessClaims> = {}, signer: string = env.TEST_SIGNING_KEY) {
  const { kty, crv, x, y, d, kid } = JSON.parse(signer);
  const key = await crypto.subtle.importKey("jwk", { kty, crv, x, y, d }, { name: "ECDSA", namedCurve: "P-256" }, false, ["sign"]);
  const now = Math.floor(Date.now() / 1000);
  const body: AccessClaims = {
    iss: "http://localhost:8790", sub: "usr_router", aud: ORIGIN, client_id: "takeaway-desktop", scope: ALL,
    sid: "sid_1", iat: now, exp: now + 600, jti: crypto.randomUUID(), ...claims,
  };
  const input = `${b64url(enc.encode(JSON.stringify({ alg: "ES256", typ: "at+jwt", kid })))}.${b64url(enc.encode(JSON.stringify(body)))}`;
  const sig = await crypto.subtle.sign({ name: "ECDSA", hash: "SHA-256" }, key, enc.encode(input));
  return `${input}.${b64url(new Uint8Array(sig))}`;
}

const send = async (method: string, path: string, auth?: string) =>
  exports.default.fetch(new Request(ORIGIN + path, { method, headers: { Authorization: `Bearer ${auth ?? (await token())}` } }));

describe("one route table (O26)", () => {
  it("allows public health probes but still requires a token elsewhere", async () => {
    const probe = (path: string, method = "GET") => exports.default.fetch(new Request(ORIGIN + path, { method }));
    const health = await probe("/health");
    expect(health.status).toBe(200);
    expect(await health.text()).toBe("ok");
    expect((await probe("/health", "HEAD")).status).toBe(200);
    expect((await probe("/health", "POST")).status).toBe(401);
    for (const path of ["/me", "/health/details", "/unknown"])
      expect((await probe(path)).status, path).toBe(401);
  });

  it("answers 404 for every path it doesn't list, and never deletes the account", async () => {
    const misses: [string, string][] = [
      ["DELETE", "/accounts"], ["DELETE", "/account/"], ["DELETE", "/Account"], ["GET", "/account"],
      ["POST", "/account"], ["PUT", "/account"], ["GET", "/usage"], ["DELETE", "/me"],
      ["GET", "/constructor"], ["GET", "/__proto__"], ["GET", "/stt/jobs/not-a-chunk"], ["DELETE", "/"],
    ];
    for (const [method, path] of misses) {
      const res = await send(method, path);
      expect(res.status, `${method} ${path}`).toBe(404);
      expect(await res.text()).toBe("Not found");
    }
  });

  it("still deletes on the one route that asks for it", async () => {
    const res = await send("DELETE", "/account");
    expect(res.status).toBe(200);
    expect(await res.json()).toEqual({ status: "deleting" });
  });

  it("matches only its own keys", () => {
    for (const path of ["/toString", "/hasOwnProperty", "/__proto__", "/constructor"])
      expect(routeFor("GET", path).route).toBeUndefined();
    expect(routeFor("GET", "/stt/jobs/chunk_rec-1_ab").jobId).toBe("chunk_rec-1_ab");
    expect(routeFor("DELETE", "/account").route?.check).toBe("live");
  });
});

describe("JWKS fetch on a stalled issuer (O19)", () => {
  it("gives up when the fetch times out, refuses the token, and lets the next request try afresh", async () => {
    const rotated = await signingKey("router_rot");
    const { kty, crv, x, y, kid } = rotated;
    let asked = 0;
    let stall = true;
    vi.spyOn(globalThis, "fetch").mockImplementation((_input, init) => {
      asked++;
      if (!stall) return Promise.resolve(Response.json({ keys: [{ kty, crv, x, y, kid }] }));
      // Never answers; only the request's own signal can end it.
      return new Promise((_resolve, reject) =>
        init?.signal?.addEventListener("abort", () => reject(init.signal!.reason)),
      );
    });
    // The Worker asks for a timeout; the test fires it at once and checks the length asked for.
    const timeouts: number[] = [];
    vi.spyOn(AbortSignal, "timeout").mockImplementation((ms) => {
      timeouts.push(ms);
      const c = new AbortController();
      setTimeout(() => c.abort(new DOMException("timed out", "TimeoutError")), 10);
      return c.signal;
    });
    const auth = await token({ sub: "usr_rot_stall" }, JSON.stringify(rotated));
    expect((await send("GET", "/me", auth)).status).toBe(401);
    expect(timeouts).toEqual([3000]);
    // Nothing is left hanging for the next request: the issuer is back and the key works.
    stall = false;
    expect((await send("GET", "/me", auth)).status).toBe(200);
    expect(asked).toBe(2);
  });
});

describe("parallel reads (O5)", () => {
  const claims = { sub: "usr_par", iat: Math.floor(Date.now() / 1000) - 10, sid: "sid_1" } as AccessClaims;
  // A KV the test answers by hand, so it can hold the read open.
  const heldKv = () => {
    let answer!: (v: unknown) => void;
    const kv = { get: () => new Promise((r) => (answer = r)) } as unknown as KVNamespace;
    return { kv, answer: (v: unknown) => answer(v) };
  };
  const callWith = (kv: KVNamespace) => ({ env: { PLATFORM_REVOCATIONS: kv } as unknown as Env, claims } as Call);
  const read = (run: Route["run"]): Route => ({ scope: "takeaway:read", check: "read", run });

  it("starts the work before the revocation read answers, and returns it when not signed out", async () => {
    const { kv, answer } = heldKv();
    let started = false;
    const out = runChecked(read(async () => ((started = true), Response.json({ id: "usr_par" }))), callWith(kv));
    await Promise.resolve();
    expect(started).toBe(true);
    answer(null);
    const res = await out;
    expect(res.status).toBe(200);
    expect(await res.json()).toEqual({ id: "usr_par" });
  });

  it("still refuses a signed-out token, even when the work finished first", async () => {
    const { kv, answer } = heldKv();
    const out = runChecked(read(async () => Response.json({ secret: true })), callWith(kv));
    await new Promise((r) => setTimeout(r, 5));
    answer({ signedOutAt: Math.floor(Date.now() / 1000), sids: [] });
    expect((await out).status).toBe(401);
  });

  it("refuses a signed-out token even when the work failed, and passes the failure on otherwise", async () => {
    const boom = () => Promise.reject(new Error("platform down"));
    const signedOut = heldKv();
    const a = runChecked(read(boom), callWith(signedOut.kv));
    signedOut.answer({ signedOutAt: null, sids: ["sid_1"] });
    expect((await a).status).toBe(401);
    const fine = heldKv();
    const b = runChecked(read(boom), callWith(fine.kv));
    fine.answer(null);
    await expect(b).rejects.toThrow("platform down");
  });

  it("keeps /me and /referrals on the parallel check, through the real Worker", async () => {
    expect(routeFor("GET", "/me").route?.check).toBe("read");
    expect(routeFor("GET", "/referrals").route?.check).toBe("read");
    await env.PLATFORM_REVOCATIONS.put("u:usr_par_kv", JSON.stringify({ signedOutAt: null, sids: ["sid_9"] }));
    expect((await send("GET", "/me", await token({ sub: "usr_par_kv", sid: "sid_9" }))).status).toBe(401);
    expect((await send("GET", "/me", await token({ sub: "usr_par_kv", sid: "sid_8" }))).status).toBe(200);
  });
});
