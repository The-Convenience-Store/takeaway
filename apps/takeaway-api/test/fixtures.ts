import {
  createExecutionContext,
  waitOnExecutionContext,
} from "cloudflare:test";
import { env } from "cloudflare:workers";
import { vi } from "vitest";

import worker from "../src/index";
import { b64url, type AccessClaims } from "../src/platform";

/** Made-up audio and bindings for the API tests. */
const enc = new TextEncoder();
/** The API's test origin. */
export const ORIGIN = "https://takeaway.example.com";
/** `count` copies of one MP3 frame of `length` bytes that starts with `header`. */
export function frames(count: number, header: number[], length: number) {
  const frame = new Uint8Array(length);
  frame.set(header);
  const out = new Uint8Array(count * length);
  for (let i = 0; i < count; i++) out.set(frame, i * length);
  return out;
}
/** The apps' MP3: 128 kbps at 48 kHz, 384-byte frames of 24 ms, so a minute is 960,000 bytes. */
export const loud = (count: number) =>
  frames(count, [0xff, 0xfb, 0x94, 0xc4], 384);
/** MPEG-2 at 8 kbps and 24 kHz: 24-byte frames of 24 ms, a minute in 60,000 bytes. */
export const quiet = (count: number) =>
  frames(count, [0xff, 0xf3, 0x14, 0xc4], 24);
/** The phone's AAC: 16 kHz mono ADTS frames of 64 ms, `length` bytes each with the header. */
export const aac = (count: number, length = 384) =>
  frames(
    count,
    [
      0xff,
      0xf1,
      0x60,
      0x40 | (length >> 11),
      (length >> 3) & 0xff,
      ((length & 7) << 5) | 0x1f,
      0xfc,
    ],
    length,
  );
export const join = (...parts: Uint8Array[]) => {
  const out = new Uint8Array(parts.reduce((n, p) => n + p.length, 0));
  parts.reduce((at, p) => (out.set(p, at), at + p.length), 0);
  return out;
};
/** `seconds` of 16 kHz mono 16-bit WAV, PCM unless `format` says otherwise. */
export function wavFile(seconds: number, format = 1, subformat = 1) {
  const rate = 16_000;
  const extensible = format === 0xfffe;
  const fmt = extensible ? 40 : 16;
  const wav = new Uint8Array(20 + fmt + 8 + rate * 2 * seconds);
  const view = new DataView(wav.buffer);
  wav.set(enc.encode("RIFF"), 0);
  view.setUint32(4, wav.length - 8, true);
  wav.set(enc.encode("WAVEfmt "), 8);
  view.setUint32(16, fmt, true);
  view.setUint16(20, format, true);
  view.setUint16(22, 1, true);
  view.setUint32(24, rate, true);
  view.setUint32(28, rate * 2, true);
  view.setUint16(32, 2, true);
  view.setUint16(34, 16, true);
  if (extensible) {
    view.setUint16(36, 22, true);
    view.setUint16(44, subformat, true);
  }
  wav.set(enc.encode("data"), 20 + fmt);
  view.setUint32(24 + fmt, rate * 2 * seconds, true);
  return wav;
}

/** Just under a second of the apps' MP3. */

/** The rate limit binding's fixed window, counted on a clock the test moves. */
export function limiterOn(
  clock: { now: number },
  limit = 120,
  period = 60_000,
): RateLimit {
  let window = Math.floor(clock.now / period);
  let count = 0;
  return {
    limit: async () => {
      const current = Math.floor(clock.now / period);
      if (current !== window) {
        window = current;
        count = 0;
      }
      count += 1;
      return { success: count <= limit };
    },
  } as RateLimit;
}

/** The fake platform-metering from vitest.config.ts. */
export const platform = env.PLATFORM as unknown as {
  setLimit(userId: string, seconds: number): Promise<void>;
  setAdmit(userId: string, answer: object | object[]): Promise<void>;
  trials(userId: string): Promise<({ device?: string } | undefined)[]>;
  asked(userId: string): Promise<object[]>;
  setGenerate(userId: string, answer: object): Promise<void>;
  setPlan(
    userId: string,
    head: { plan: string; status: string },
  ): Promise<void>;
  generated(userId: string): Promise<Record<string, unknown>[]>;
  /** Every alert since the last read, from any test. */
  alerts(): Promise<[string, Record<string, unknown>?][]>;
  sent(
    userId: string,
  ): Promise<{ id?: string; kind: string; quantity?: number; hold?: string }[]>;
  received(userId: string): Promise<
    {
      id?: string;
      kind: string;
      metric?: string;
      type?: string;
      quantity?: number;
      ref?: string;
      subject?: { id: string };
      feature?: string;
      provider?: string;
      model?: string;
      units?: Record<string, number>;
      hold?: string;
    }[]
  >;
};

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

/**
 * call() on a copy without the per-person request cap, whose minute runs on the real clock:
 * a seed sends more than ten pieces in what the mocked clock calls hours.
 */
export async function uncapped(
  path: string,
  init: {
    method?: string;
    headers?: Record<string, string>;
    claims?: Partial<AccessClaims>;
    body?: BodyInit;
  } = {},
  overrides: Partial<Env> = {},
) {
  const piece =
    /^\/(stt\/)?(listen|jobs)\b/.test(path) && init.body instanceof Uint8Array;
  const ctx = createExecutionContext();
  const res = await worker.fetch(
    new Request(ORIGIN + path, {
      method: init.method,
      headers: {
        Authorization: `Bearer ${await token(init.claims)}`,
        ...(piece && init.headers?.["x-takeaway-chunk"] === undefined
          ? { "x-takeaway-chunk": await keyFor(init.body as Uint8Array) }
          : {}),
        ...init.headers,
      },
      body: init.body,
    }),
    { ...env, STT_LIMITER: undefined, ...overrides } as unknown as Env,
    ctx,
  );
  await waitOnExecutionContext(ctx);
  return res;
}

/** The app's name for a piece: its recording, then the first 16 hex of its bytes' SHA-256. */
export async function keyFor(body: Uint8Array, recording = "rec-1") {
  const digest = new Uint8Array(await crypto.subtle.digest("SHA-256", body));
  const hex = [...digest]
    .map((byte) => byte.toString(16).padStart(2, "0"))
    .join("");
  return `chunk_${recording}_${hex.slice(0, 32)}`;
}

/** Soniox with any number of jobs, each finished, failed or left running by the test. */
export function sonioxSim() {
  type SimJob = {
    status: string;
    file: string;
    reference?: string;
    deleted: boolean;
    createdAt: number;
    /** The Worker read it as finished. Past the privacy bound a job it never could is just deleted. */
    seenDone?: boolean;
  };
  const sim = {
    jobs: new Map<string, SimJob>(),
    next: 1,
    createFails: 0,
    /** Creates refused as a bad request, as for a language Soniox does not know. */
    createRefused: 0,
    /** Creates refused because a limit is full. */
    createFull: 0,
    statusFails: 0,
    created: 0,
    /** Every path a DELETE reached. */
    deletedPaths: [] as string[],
    /** Run while a job is being created, or its status asked: to land something mid-request. */
    onCreate: undefined as (() => Promise<unknown>) | undefined,
    onStatus: undefined as (() => Promise<unknown>) | undefined,
    /** How long each DELETE takes, in ms. */
    slowDelete: 0,
    queued: () =>
      [...sim.jobs.entries()].filter(
        ([, j]) => j.status === "queued" && !j.deleted,
      ),
  };
  vi.spyOn(globalThis, "fetch").mockImplementation(async (input, init) => {
    const url = new URL(String(input));
    const method = init?.method ?? "GET";
    const path = url.pathname;
    const job = sim.jobs.get(path.split("/")[3] ?? "");
    if (method === "DELETE") {
      if (sim.slowDelete)
        await new Promise((done) => setTimeout(done, sim.slowDelete));
      sim.deletedPaths.push(path);
      if (job && path.split("/").length === 4) job.deleted = true;
      return new Response(null, { status: 204 });
    }
    if (method === "POST" && path === "/v1/files") {
      await new Response(init?.body, {
        headers: new Headers(init?.headers),
      }).formData();
      return Response.json({ id: `file_${sim.next++}` });
    }
    if (method === "POST" && path === "/v1/transcriptions") {
      if (sim.createRefused > 0)
        return (sim.createRefused--, new Response("bad", { status: 400 }));
      if (sim.createFull > 0)
        return (sim.createFull--, new Response("full", { status: 429 }));
      if (sim.createFails > 0)
        return (sim.createFails--, new Response("down", { status: 503 }));
      await sim.onCreate?.();
      const body = JSON.parse(String(init?.body));
      const id = `job_${sim.next++}`;
      sim.jobs.set(id, {
        status: "queued",
        file: body.file_id,
        reference: body.client_reference_id,
        deleted: false,
        createdAt: Date.now(),
      });
      sim.created++;
      return Response.json({ id });
    }
    if (method === "GET" && path === "/v1/transcriptions")
      return Response.json({
        transcriptions: [...sim.jobs.entries()]
          .filter(([, j]) => !j.deleted)
          .map(([id, j]) => ({
            id,
            created_at: new Date(j.createdAt).toISOString(),
            client_reference_id: j.reference,
          })),
      });
    if (method === "GET" && path === "/v1/files")
      return Response.json({ files: [] });
    if (!job || job.deleted) return new Response("gone", { status: 404 });
    if (path.endsWith("/transcript"))
      return job.status === "completed"
        ? Response.json({
            tokens: [
              {
                text: "Hi",
                start_ms: 0,
                end_ms: 100,
                confidence: 1,
                speaker: "1",
              },
            ],
          })
        : new Response("not ready", { status: 409 });
    if (sim.statusFails > 0)
      return (sim.statusFails--, new Response("bad gateway", { status: 502 }));
    await sim.onStatus?.();
    if (job.status === "completed") job.seenDone = true;
    return Response.json({
      status: job.status,
      audio_duration_ms: 60_000,
      client_reference_id: job.reference,
    });
  });
  return sim;
}
