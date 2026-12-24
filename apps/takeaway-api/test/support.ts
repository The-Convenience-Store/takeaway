import { createExecutionContext, waitOnExecutionContext } from "cloudflare:test";
import { env, exports } from "cloudflare:workers";

import worker from "../src/index";
import { b64url, type AccessClaims } from "../src/platform";

export const ORIGIN = "https://takeaway.example.com";
const enc = new TextEncoder();

export async function token(
  claims: Partial<AccessClaims> = {},
  signer: string = env.TEST_SIGNING_KEY,
) {
  const { kty, crv, x, y, d, kid } = JSON.parse(signer);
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

export async function call(
  path: string,
  init: {
    method?: string;
    headers?: Record<string, string>;
    claims?: Partial<AccessClaims>;
    body?: BodyInit;
  } = {},
  overrides: Partial<Env> = {},
) {
  // A piece's audio goes named by its bytes, as the apps send it, unless the test names it.
  const piece =
    /^\/(stt\/)?(listen|jobs)\b/.test(path) && init.body instanceof Uint8Array;
  const headers = {
    Authorization: `Bearer ${await token(init.claims)}`,
    ...(piece && init.headers?.["x-takeaway-chunk"] === undefined
      ? { "x-takeaway-chunk": await keyFor(init.body as Uint8Array) }
      : {}),
    ...init.headers,
  };
  if (Object.keys(overrides).length === 0)
    return exports.default.fetch(
      new Request(ORIGIN + path, {
        method: init.method,
        headers,
        body: init.body,
      }),
    );
  // With overrides the Worker is called directly, as uncapped() does, to swap a binding.
  const ctx = createExecutionContext();
  const res = await worker.fetch(
    new Request(ORIGIN + path, {
      method: init.method,
      headers,
      body: init.body,
    }),
    { ...env, ...overrides } as unknown as Env,
    ctx,
  );
  await waitOnExecutionContext(ctx);
  return res;
}

export async function keyFor(body: Uint8Array, recording = "rec-1") {
  const digest = new Uint8Array(await crypto.subtle.digest("SHA-256", body));
  const hex = [...digest]
    .map((byte) => byte.toString(16).padStart(2, "0"))
    .join("");
  return `chunk_${recording}_${hex.slice(0, 32)}`;
}
