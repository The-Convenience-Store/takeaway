import {
  MAX_JUNK_BYTES,
  MAX_PREFIX_BYTES,
  type Mp3Frames,
  probe,
  PROBE_BYTES,
} from "./audio";
import {
  admitRecording,
  alert,
  contentLength,
  endHold,
  limitReached,
  meetingRef,
  recordedMessages,
  refusedResponse,
  signIn,
  spent,
  tooMany,
  twice,
} from "./metering";
import { attemptId, pieceOf } from "./pieces";
import { type AccessClaims } from "./platform";
import {
  MAX_POLL_MS,
  MAX_UPLOAD_BYTES,
  POLL_MS,
  readTranscript,
  removeJobAndFile,
  SONIOX,
  SONIOX_CALL_MS,
  startAtSoniox,
  transcribeWait,
  transcriptResponse,
  uploadTimeout,
} from "./soniox";
import { user } from "./user-state";

/** A long meeting. The apps split anything longer than an hour. */
const MAX_HOLD_SECONDS = 4 * 3600;
/** MP3 or AAC may play a little longer than its first frame's bitrate says before it's cut off. */
const LENGTH_SLACK = 1.02;
const LENGTH_SLACK_SECONDS = 2;
/**
 * The app's fixed name for one piece of one recording, `chunk_<recording>_<digest>`, where the
 * digest is the first 32 hex (128 bits) of the body's SHA-256, checked here as the body streams. It is
 * Platform's key for the hold and the usage id, so a retried piece is held and billed once (v0.24).
 */
export const CHUNK_KEY = /^chunk_[\w.:-]{1,63}_[0-9a-f]{32}$/;

/**
 * What went wrong with a recording, as contract/transcription.json lists it. The apps decide what
 * to do from this and the status, never from the words in `message`.
 */
export type TranscriptionErrorKind =
  | "bad_request"
  /** 410: a free re-run Platform won't cover; only the person's Retranscribe runs it, billed. */
  | "rerun_limit"
  | "signed_out"
  | "out_of_hours"
  | "paused"
  | "rejected_format"
  | "too_long"
  | "rate_limited"
  | "provider_down"
  | "no_route";

/** A transcription error: `kind` for the app, `message` for a person, any extra fields kept. */
export const transcriptionError = (
  kind: TranscriptionErrorKind,
  status: number,
  message: string,
  init: { headers?: HeadersInit; extra?: Record<string, unknown> } = {},
) =>
  Response.json(
    { ...init.extra, kind, message },
    { status, headers: init.headers },
  );

/** Refuses a recording body before anything is admitted or held for it. */
export function badUpload(req: Request): Response | null {
  const size = contentLength(req);
  if (!req.body || size === 0)
    return transcriptionError(
      "bad_request",
      400,
      "send the recording as the request body",
    );
  if (size === undefined)
    return transcriptionError(
      "bad_request",
      411,
      "send the recording with a Content-Length",
    );
  if (size > MAX_UPLOAD_BYTES)
    return transcriptionError(
      "too_long",
      413,
      `the recording is over ${MAX_UPLOAD_BYTES / 1024 / 1024} MB, too large to transcribe`,
    );
  return null;
}

/** One piece of a recording, read far enough to know what it is and admitted for its real length. */
export interface Piece {
  /** Soniox rejected the job for what the request asked. */
  badRequest?: boolean;
  /** The body as it streams on to Soniox, the bytes read so far first. */
  body: ReadableStream<Uint8Array>;
  size: number;
  /** What its bytes are, whatever the app called them. */
  type: string;
  /** Its real length, as held. */
  seconds: number;
  /**
   * The answer once the upload was cut off before Soniox had it all: MP3 or AAC that played past its
   * hold or carried bytes that aren't frames, or a body whose digest isn't the one its name says.
   */
  refused: () => Response | undefined;
  /** The app's fixed name for it, when it sends one. */
  key?: string;
  /** The first 32 hex of the body's SHA-256, once all of it has been read. */
  digest: () => string | undefined;
}

/**
 * Reads the start of an upload already checked by badUpload: MP3, AAC or WAV with its real length,
 * or the answer that refuses it. Nothing is held or sent anywhere before this says yes.
 */
export async function readPiece(req: Request): Promise<Piece | Response> {
  const size = contentLength(req)!;
  const reader = req.body!.getReader();
  const head: Uint8Array[] = [];
  let got = 0;
  const prefix = () => {
    const all = new Uint8Array(got);
    head.reduce((at, part) => (all.set(part, at), at + part.length), 0);
    return all;
  };
  // Probed on fixed lengths of the body, never on however the network split it, so the same
  // bytes always hold the same seconds.
  let probed: ReturnType<typeof probe> = "more";
  let probedBytes = 0;
  for (const want of [PROBE_BYTES, MAX_PREFIX_BYTES]) {
    const target = Math.min(size, want);
    while (got < target) {
      const read = await reader.read().catch(() => null);
      if (!read || read.done) break;
      head.push(read.value);
      got += read.value.length;
    }
    probedBytes = Math.min(got, target);
    probed = probe(prefix().subarray(0, probedBytes), size);
    if (probed !== "more" || got < target) break;
  }
  if (!probed || probed === "more") {
    reader.cancel().catch(() => {});
    return transcriptionError(
      "rejected_format",
      415,
      "send the recording as MP3, AAC or WAV audio",
    );
  }
  const seconds = Math.ceil(probed.seconds);
  if (seconds > MAX_HOLD_SECONDS) {
    reader.cancel().catch(() => {});
    return transcriptionError(
      "too_long",
      413,
      "the recording is over four hours, split it to transcribe",
    );
  }
  const frames: Mp3Frames | undefined =
    probed.format === "wav" ? undefined : probed.frames;
  const most = seconds * LENGTH_SLACK + LENGTH_SLACK_SECONDS;
  // What was read past the probed bytes is counted like the rest of the stream.
  frames?.feed(prefix().subarray(probedBytes));
  if (frames && frames.junkAfterFirst > MAX_JUNK_BYTES) {
    reader.cancel().catch(() => {});
    return transcriptionError(
      "rejected_format",
      415,
      "send the recording as MP3, AAC or WAV audio",
    );
  }
  if (frames && frames.seconds > most) {
    reader.cancel().catch(() => {});
    return transcriptionError(
      "too_long",
      422,
      "the recording plays longer than its file says",
    );
  }
  const named = req.headers.get("x-takeaway-chunk") ?? "";
  const key = CHUNK_KEY.test(named) ? named : undefined;
  // The name ends in the first 32 hex (128 bits) of the body's SHA-256: the server checks it, so a name billed
  // once can never carry other audio.
  const digest = new crypto.DigestStream("SHA-256");
  const hashing = digest.getWriter();
  for (const part of head) hashing.write(part).catch(() => {});
  let hashed: string | undefined;
  let refused: Response | undefined;
  const refuse = (
    answer: Response,
    c: ReadableStreamDefaultController<Uint8Array>,
  ) => {
    refused = answer;
    reader.cancel().catch(() => {});
    c.error(new Error("refused"));
  };
  return {
    size,
    type: { mp3: "audio/mpeg", aac: "audio/aac", wav: "audio/wav" }[
      probed.format
    ],
    seconds,
    refused: () => refused,
    key,
    digest: () => hashed,
    body: new ReadableStream<Uint8Array>({
      start(c) {
        for (const part of head) c.enqueue(part);
      },
      async pull(c) {
        const read = await reader.read();
        if (read.done) {
          await hashing.close();
          const hex = [...new Uint8Array(await digest.digest)]
            .map((byte) => byte.toString(16).padStart(2, "0"))
            .join("");
          hashed = hex.slice(0, 32);
          if (key && !key.endsWith(`_${hashed}`))
            return refuse(
              transcriptionError(
                "bad_request",
                400,
                "the piece's name doesn't match its audio",
              ),
              c,
            );
          return c.close();
        }
        hashing.write(read.value).catch(() => {});
        frames?.feed(read.value);
        // Stop before Soniox has it all, so nothing runs unbilled.
        if (frames && frames.seconds > most)
          return refuse(
            transcriptionError(
              "too_long",
              422,
              "the recording plays longer than its file says",
            ),
            c,
          );
        if (frames && frames.junkAfterFirst > MAX_JUNK_BYTES)
          return refuse(
            transcriptionError(
              "rejected_format",
              415,
              "send the recording as MP3, AAC or WAV audio",
            ),
            c,
          );
        c.enqueue(read.value);
      },
      cancel: (reason) => reader.cancel(reason),
    }),
  };
}

export const unavailable = () =>
  transcriptionError(
    "provider_down",
    502,
    "transcription is unavailable, try again",
  );

/**
 * An unnamed piece from an older app, or a copy without Platform: transcribed in this request,
 * billed only once its transcript is read, and deleted at Soniox before the app gets its answer.
 */
export async function transcribe(
  req: Request,
  piece: Piece,
  env: Env,
  ctx: ExecutionContext,
  userId: string,
  hold?: string,
): Promise<Response> {
  const started = await startAtSoniox(req, piece, env, ctx);
  if (started instanceof Response) return started;
  try {
    const until = Date.now() + transcribeWait(piece.seconds);
    let job: { status: string; audio_duration_ms?: number } | undefined;
    for (let wait = POLL_MS; ; wait = Math.min(wait * 2, MAX_POLL_MS)) {
      const polled = await fetch(`${SONIOX}/transcriptions/${started.job}`, {
        headers: { authorization: `Bearer ${env.SONIOX_API_KEY}` },
        signal: AbortSignal.timeout(SONIOX_CALL_MS),
      }).catch(() => null);
      // A failed poll is often a passing gateway error, and the job is already paid for, so wait on.
      if (polled?.ok) job = await polled.json();
      if (job?.status === "completed" || job?.status === "error") break;
      if (Date.now() > until) {
        ctx.waitUntil(alert(env, "soniox_timeout"));
        return unavailable();
      }
      await new Promise((done) => setTimeout(done, wait));
    }
    if (job.status !== "completed") {
      ctx.waitUntil(alert(env, "soniox_failed", { step: "job" }));
      return unavailable();
    }
    const tokens = await readTranscript(env, started.job);
    if (!tokens) {
      ctx.waitUntil(alert(env, "soniox_failed", { step: "transcript" }));
      return unavailable();
    }
    const ref =
      meetingRef(new URL(req.url).searchParams) ?? `mtg_${crypto.randomUUID()}`;
    // An older app sends a piece again when the reply was lost, so the same audio bills once.
    const audio = piece.digest();
    if (!audio || (await user(env, userId).billUnnamed(audio))) {
      const messages = recordedMessages(
        env,
        userId,
        undefined,
        job.audio_duration_ms ?? 0,
        ref,
        hold,
      );
      ctx.waitUntil(
        twice(() =>
          env.PLATFORM_LEDGER.sendBatch(messages.map((body) => ({ body }))),
        ).catch((e) => console.error("ledger send failed", e)),
      );
    } else if (hold) ctx.waitUntil(endHold(req, env, userId, hold));
    return transcriptResponse(
      tokens,
      Math.round((job.audio_duration_ms ?? 0) / 1000),
    );
  } finally {
    // The recording leaves Soniox before the app gets its answer, under waitUntil if it hung up.
    const removed = removeJobAndFile(env, started.job, started.file);
    ctx.waitUntil(removed);
    await removed;
  }
}

/**
 * What a request sees of a named piece right now: its transcript once done (and the piece marked
 * delivered), a 202 while it runs, or a retryable 502 once its try ended or its transcript is
 * gone, which the app answers by sending the piece again. Settles the piece first.
 */
export async function viewPiece(
  env: Env,
  userId: string,
  id: string,
): Promise<Response> {
  const me = user(env, userId);
  // The app asks every few seconds; with the webhook on, Soniox isn't asked each time.
  const record = await me.settle(pieceOf(id), true);
  if (!record) return new Response("Not found", { status: 404 });
  const current = attemptId(record.key, record.n);
  if (record.state === "uploading" || record.state === "running")
    return Response.json(
      { id: current, state: "running" },
      { status: 202, headers: { "Retry-After": "2" } },
    );
  if (
    (record.state === "done" || record.state === "delivered") &&
    record.soniox
  ) {
    const tokens = await readTranscript(env, record.soniox.job);
    if (tokens) {
      await me.delivered(current);
      return transcriptResponse(
        tokens,
        Math.round((record.durationMs ?? 0) / 1000),
      );
    }
    if (tokens === null) await me.lost(current);
    else await alert(env, "soniox_failed", { step: "transcript" });
  }
  return transcriptionError(
    "provider_down",
    502,
    "transcription failed, send the piece again",
  );
}

/**
 * Past Platform's free re-run ceiling: final, so the app stops sending it (410, which the contract
 * lists as not retried). The person's Retranscribe still runs it as new work.
 */
const notFreeAgain = () =>
  transcriptionError(
    "rerun_limit",
    410,
    "This recording can't be transcribed again for free. Retranscribe runs it again.",
  );

/**
 * A named piece: claims a run from its record, or waits on the run already under way. /stt/jobs
 * answers 202 with the try's key at once; /stt/listen waits for the transcript, and runs the
 * piece itself with its own audio if the run it waited on ended without one.
 */
export async function runPiece(
  req: Request,
  piece: Piece,
  key: string,
  env: Env,
  ctx: ExecutionContext,
  userId: string,
  token: string,
  background: boolean,
): Promise<Response> {
  const me = user(env, userId);
  const ref =
    meetingRef(new URL(req.url).searchParams) ?? `mtg_${crypto.randomUUID()}`;
  const deadline = Date.now() + transcribeWait(piece.seconds);
  let audio: Piece | undefined = piece;
  let id = key;
  /** A 502 seen while waiting: a fresh claim decides whether this request's audio runs. */
  let failed: Response | undefined;
  for (;;) {
    if (audio) {
      const retranscribe = req.headers.get("x-takeaway-retranscribe") === "1";
      // A Retranscribe never starts past a try whose bill isn't out: send that first.
      if (retranscribe) await me.settle(key);
      const claim = await me.claim({
        user: userId,
        key,
        seconds: audio.seconds,
        size: audio.size,
        ref,
        leaseMs: uploadTimeout(audio.size) + 60_000,
        retranscribe,
      });
      id = claim.id;
      if (claim.act === "refuse") {
        audio.body.cancel().catch(() => {});
        if (claim.why === "deleted") return signIn();
        if (claim.why === "ceiling") return notFreeAgain();
        if (claim.why === "mismatch")
          return transcriptionError(
            "bad_request",
            400,
            "this isn't the audio the piece was named for",
          );
        // The abuse guard on free re-runs: the operator hears of it; the app just tries again.
        if (claim.why === "capped") await alert(env, "rerun_cap");
        return transcriptionError(
          "rate_limited",
          429,
          "busy, try again shortly",
          {
            headers: { "Retry-After": claim.why === "capped" ? "1800" : "5" },
          },
        );
      }
      if (claim.act === "run") {
        const run = audio;
        audio = undefined;
        const refused = await runTry(req, run, env, ctx, userId, token, claim);
        if (refused) return refused;
      } else if (failed) {
        // Nothing to run: the transcript is there but couldn't be read just now.
        audio.body.cancel().catch(() => {});
        return failed;
      }
    }
    if (background) {
      audio?.body.cancel().catch(() => {});
      return Response.json({ id }, { status: 202 });
    }
    const view = await viewPiece(env, userId, id);
    if (view.status !== 202 && view.status !== 502) {
      audio?.body.cancel().catch(() => {});
      return view;
    }
    if (view.status === 502) {
      if (!audio) return view;
      // The run it waited on may have ended without a transcript: claim again, at once.
      failed = view;
      continue;
    }
    if (Date.now() > deadline) {
      audio?.body.cancel().catch(() => {});
      // The piece runs on, and is billed and kept for the app's next ask.
      return transcriptionError(
        "provider_down",
        502,
        "still transcribing, ask again shortly",
      );
    }
    await new Promise((done) => setTimeout(done, POLL_MS * 2));
  }
}

/**
 * Runs the try this request claimed. Platform admits every run: a paid try is held, and a free
 * re-run of a lost piece is checked (signed in, a plan, not paused) and covered, holding nothing.
 * Then the audio streams to Soniox. Undefined once Soniox has the job; else the answer for the
 * app, with the run ended in its record.
 */
async function runTry(
  req: Request,
  piece: Piece,
  env: Env,
  ctx: ExecutionContext,
  userId: string,
  token: string,
  claim: { id: string; free: boolean; retryOf?: string },
): Promise<Response | undefined> {
  const me = user(env, userId);
  // A throw may come after Platform held the try: end it by the hold's name, and the run, and
  // tell the app to try again.
  let admitted: Awaited<ReturnType<typeof admitRecording>>;
  try {
    admitted = await admitRecording(
      req,
      env,
      token,
      piece.seconds,
      claim.id,
      claim.free,
      claim.retryOf,
    );
  } catch (e) {
    console.error("admit failed", e);
    await me.abandon(claim.id);
    piece.body.cancel().catch(() => {});
    return refusedResponse({ ok: false, reason: "unavailable" });
  }
  // Platform doesn't count a free re-run as paid for: never run it free, never charge it twice.
  const uncovered =
    claim.free &&
    !!admitted &&
    (admitted.ok ? !admitted.covered : admitted.reason === "not_covered");
  if (uncovered) {
    const why = admitted && !admitted.ok ? admitted.why : undefined;
    if (await me.notCovered(claim.id, why)) {
      await alert(env, "rerun_not_covered");
      return notFreeAgain();
    }
    return refusedResponse({ ok: false, reason: "unavailable" });
  }
  if (admitted && !admitted.ok) {
    // Platform refused it, so there's no hold to end.
    await me.uploadFailed(claim.id, true);
    return refusedResponse(admitted);
  }
  if (!(await me.admitted(claim.id, admitted?.hold))) {
    // The run ended while Platform held it: let go of that hold.
    if (admitted?.hold) await me.abandon(claim.id, admitted.hold);
    piece.body.cancel().catch(() => {});
    return undefined;
  }
  const started = await startAtSoniox(req, piece, env, ctx, {
    reference: `${userId}/${claim.id}`,
    ...(env.SONIOX_WEBHOOK_SECRET
      ? {
          webhook: {
            // Whose job it is, so the callback needs no Soniox call to find out.
            url: `${new URL("/soniox/webhook", req.url).href}?ref=${encodeURIComponent(`${userId}/${claim.id}`)}`,
            secret: env.SONIOX_WEBHOOK_SECRET,
          },
        }
      : {}),
  });
  if (started instanceof Response) {
    // digest() is also set when the name didn't match, so refused() must be empty too.
    await me.uploadFailed(
      claim.id,
      false,
      !!piece.digest() && !piece.refused() && !piece.badRequest,
    );
    return started;
  }
  // The try ended meanwhile, its lease run out: nobody will bill this job, so it goes.
  if (!(await me.started(claim.id, started)))
    ctx.waitUntil(removeJobAndFile(env, started.job, started.file));
  return undefined;
}

/** POST /stt/jobs, /stt/listen and /listen: a finished piece of a recording, to transcribe. */
export async function recordRoute(
  req: Request,
  env: Env,
  ctx: ExecutionContext,
  claims: AccessClaims,
  token: string,
  background: boolean,
): Promise<Response> {
  const me = user(env, claims.sub);
  // Signed out or deleted: refused before anything is read, held or run.
  if (!(await me.signedIn(claims))) return signIn();
  // Before any hold, since a bad body has nothing to transcribe.
  const bad = badUpload(req);
  if (bad) return bad;
  // Background pieces are named, so each is run and billed once whatever happens to the request.
  // Apps from before piece names still send unnamed pieces to /listen and /stt/listen: those run
  // on the legacy path below, until no app sends them.
  const name = req.headers.get("x-takeaway-chunk") ?? "";
  const named = CHUNK_KEY.test(name);
  if ((background || name) && !named)
    return transcriptionError(
      "bad_request",
      400,
      "name the piece with x-takeaway-chunk",
    );
  const piece = await readPiece(req);
  if (piece instanceof Response) return piece;
  // A named piece under Platform goes through its record: one run per piece, whoever asks.
  if (piece.key && env.PLATFORM) {
    const work = runPiece(
      req,
      piece,
      piece.key,
      env,
      ctx,
      claims.sub,
      token,
      background,
    );
    ctx.waitUntil(work);
    return work;
  }
  // An unnamed piece from an older app, or a copy without Platform. Logged (no user or content)
  // so the path can be retired once nothing uses it.
  if (env.PLATFORM) console.warn("legacy unnamed piece");
  const { seconds } = piece;
  const admitted = await admitRecording(req, env, token, seconds);
  if (admitted && !admitted.ok) return refusedResponse(admitted);
  let release = () => {};
  // With Platform's hold (v0.18) Platform holds the time and caps two at once. Without it,
  // the user's Durable Object does both: it hears a sign-out within seconds and holds a guess
  // of each request's use until the real use is on the ledger. shortcut: a request is let in
  // while anything is left and counted in full, so one request can overrun by its own size;
  // upgrade to metering as the work runs if that overrun starts to matter.
  if (!admitted?.hold) {
    const held = await me.reserve(claims, "transcribe_seconds", seconds);
    if (!held) return signIn();
    const { allowance, id } = held;
    if (!id)
      return spent(allowance, "transcribe_seconds")
        ? limitReached(env, allowance, "transcribe_seconds")
        : tooMany();
    release = () => void me.release(id).catch(() => {});
  }
  const hold = admitted?.hold;
  // Under waitUntil, so the hold ends even when the app hangs up: a 200 billed it, anything
  // else, thrown or answered, ends it at zero.
  const ended = () =>
    hold ? endHold(req, env, claims.sub, hold) : Promise.resolve();
  const work = transcribe(req, piece, env, ctx, claims.sub, hold)
    .then(
      async (res) => (res.ok || (await ended()), res),
      async (e) => {
        await ended();
        throw e;
      },
    )
    .finally(release);
  ctx.waitUntil(work);
  return work;
}
