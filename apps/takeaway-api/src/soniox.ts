import { alert, readBodyText, type AlertKind } from "./metering";
import { pieceOf, SONIOX_KEEP_MS } from "./pieces";
import { type Piece, unavailable } from "./recordings";
import { user } from "./user-state";

export const SONIOX = "https://api.soniox.com/v1";
/** Soniox's file model, unless the deployment names another in SONIOX_MODEL. */
export const SONIOX_MODEL = "stt-async-v6";
/** The least a recording waits for Soniox before it's reported as failed, so the app can retry. */
const TRANSCRIBE_TIMEOUT_MS = 15 * 60_000;
/** The most: a quarter of the audio's length, so a long imported file gets longer, up to an hour. */
const MAX_TRANSCRIBE_WAIT_MS = 60 * 60_000;
/** Every Soniox call but the upload, so a hung one fails instead of holding the request. */
export const SONIOX_CALL_MS = 30_000;
/** Just under Cloudflare's 100 MB request body limit. The apps compress or refuse anything bigger. */
export const MAX_UPLOAD_BYTES = 95 * 1024 * 1024;
export const POLL_MS = 1_000;
export const MAX_POLL_MS = 2_000;
/** A slow uplink gets 32 kB a second, never under the least wait. */
export const uploadTimeout = (size: number) =>
  Math.max(TRANSCRIBE_TIMEOUT_MS, size / 32);
/** Upload, job, three transcript tries and the deletes: the longest one recording can take. */
export const LONGEST_REQUEST_MS =
  uploadTimeout(MAX_UPLOAD_BYTES) + MAX_TRANSCRIBE_WAIT_MS + 8 * SONIOX_CALL_MS;
/** Past the longest request, so anything this old on Soniox lost its request. */
export const ORPHAN_AGE_MS = LONGEST_REQUEST_MS + 10 * 60_000;
// The name is at most 102, so a try's `.rN` keeps it within Platform's 120 for any N under 10^15.

/** The header Soniox sends back on its callback, carrying SONIOX_WEBHOOK_SECRET. */
const WEBHOOK_HEADER = "x-takeaway-webhook";
/** The callback's JSON body is tiny (an id and a status), so cap it before parsing. */
export const MAX_WEBHOOK_BODY_BYTES = 16 * 1024;

interface SonioxToken {
  text: string;
  start_ms: number;
  end_ms: number;
  confidence: number;
  speaker?: string | null;
}

/** A word as the apps read a file transcript, the shape Deepgram's file API made common. */
export interface Word {
  word: string;
  punctuated_word: string;
  start: number;
  end: number;
  confidence: number;
  channel: number;
  speaker: number | null;
}

/** Chinese, Japanese, Thai, Lao, Khmer and Burmese have no spaces, so each such piece is a word of its own. */
const UNSPACED =
  /^[\p{Script=Han}\p{Script=Hiragana}\p{Script=Katakana}\p{Script=Thai}\p{Script=Lao}\p{Script=Khmer}\p{Script=Myanmar}]/u;

/**
 * Soniox sends word pieces; a piece after a space (its own, a trailing one or a space-only piece), an
 * unspaced-script piece or a new speaker starts a new word. Speakers "1".. become 0..
 */
export function toWords(tokens: SonioxToken[]): Word[] {
  const words: (Word & { pieces: number })[] = [];
  let boundary = false;
  for (const token of tokens) {
    const text = token.text.trim();
    const spaced = boundary || /^\s/.test(token.text);
    boundary = /\s$/.test(token.text);
    if (!text) continue;
    const last = words[words.length - 1];
    const number = Number(token.speaker);
    const speaker = Number.isInteger(number) && number > 0 ? number - 1 : null;
    if (last && !spaced && !UNSPACED.test(text) && last.speaker === speaker) {
      last.punctuated_word += text;
      last.end = token.end_ms / 1000;
      last.confidence =
        (last.confidence * last.pieces + token.confidence) / (last.pieces + 1);
      last.pieces += 1;
      continue;
    }
    words.push({
      word: "",
      punctuated_word: text,
      start: token.start_ms / 1000,
      end: token.end_ms / 1000,
      confidence: token.confidence,
      // The app works out mic or system audio from the local recording, and moves a mono track with several
      // voices to mixed capture itself; a solo mic recording stays the user's.
      channel: 0,
      speaker,
      pieces: 1,
    });
  }
  return words.map(({ pieces: _, ...word }) => ({
    ...word,
    word:
      word.punctuated_word.toLowerCase().replace(/[^\p{L}\p{N}'-]/gu, "") ||
      word.punctuated_word,
  }));
}

/** The transcript in the file-transcript shape the apps read. */
export function transcriptResponse(
  tokens: SonioxToken[],
  seconds: number,
): Response {
  const words = toWords(tokens);
  const confidence = words.length
    ? words.reduce((sum, word) => sum + word.confidence, 0) / words.length
    : 0;
  return Response.json({
    metadata: { duration: seconds, channels: 1 },
    results: {
      channels: [
        {
          alternatives: [
            {
              // Soniox's own spacing, so Chinese and Japanese read without gaps.
              transcript: tokens
                .map((token) => token.text)
                .join("")
                .trim(),
              confidence,
              words,
            },
          ],
        },
      ],
    },
  });
}

/** Where Soniox calls when a job ends, and who it belongs to; for named, held pieces only. */
interface Owner {
  /** `<userId>/<try>`, so a callback or the sweep finds whose piece it is. */
  reference: string;
  webhook?: { url: string; secret: string };
}

/** How long a request waits for Soniox on a piece of this length. */
export const transcribeWait = (seconds: number) =>
  Math.min(
    MAX_TRANSCRIBE_WAIT_MS,
    Math.max(TRANSCRIBE_TIMEOUT_MS, seconds * 250),
  );

/** A full limit refuses every piece at once, so it is told once in this long, not per piece. */
export const FULL_ALERT_MS = 5 * 60_000;
let toldFull = 0;

/**
 * Streams a piece, already read by readPiece, to Soniox and starts its job, with speaker labels
 * and the meeting's own words. The body is never held whole, so a long recording fits in memory.
 * The Soniox ids, or the answer for the app when it couldn't start (the file deleted again).
 */
export async function startAtSoniox(
  req: Request,
  piece: Piece,
  env: Env,
  ctx: ExecutionContext,
  owner?: Owner,
): Promise<{ job: string; file: string } | Response> {
  const query = new URL(req.url).searchParams;
  const auth = { authorization: `Bearer ${env.SONIOX_API_KEY}` };
  const fail = (kind: AlertKind, detail?: Record<string, unknown>) => {
    ctx.waitUntil(alert(env, kind, detail));
    return unavailable();
  };
  // Soniox answers 429 when a limit is full. The app waits and retries, as for any 502.
  const full = (step: string) => {
    if (Date.now() - toldFull < FULL_ALERT_MS) return unavailable();
    toldFull = Date.now();
    return fail("soniox_full", { step });
  };
  // A multipart body by hand around the stream, since FormData would read it all into memory.
  const boundary = `takeaway-${crypto.randomUUID()}`;
  const head = new TextEncoder().encode(
    `--${boundary}\r\nContent-Disposition: form-data; name="file"; filename="recording"\r\n` +
      `Content-Type: ${piece.type}\r\n\r\n`,
  );
  const tail = new TextEncoder().encode(`\r\n--${boundary}--\r\n`);
  const { readable, writable } = new FixedLengthStream(
    head.length + piece.size + tail.length,
  );
  // Not awaited: if the app sends short, the stream errors and the upload below fails with it.
  (async () => {
    const writer = writable.getWriter();
    await writer.write(head);
    writer.releaseLock();
    await piece.body.pipeTo(writable, { preventClose: true });
    const rest = writable.getWriter();
    await rest.write(tail);
    await rest.close();
  })().catch(() => {});
  const uploaded = await fetch(`${SONIOX}/files`, {
    method: "POST",
    headers: {
      ...auth,
      "content-type": `multipart/form-data; boundary=${boundary}`,
    },
    body: readable,
    // This also times the app's own upload.
    signal: AbortSignal.timeout(uploadTimeout(piece.size)),
  }).catch(() => null); // the app hung up, sent short, or the body was refused
  const refused = piece.refused();
  if (refused) return refused;
  if (!uploaded) return unavailable();
  if (!uploaded.ok) {
    console.error("soniox upload failed", uploaded.status);
    if (uploaded.status === 429) return full("upload");
    return fail("soniox_failed", { step: "upload", status: uploaded.status });
  }
  const file = (await uploaded.json<{ id: string }>()).id;
  const languages = [
    ...new Set(query.getAll("language").map((tag) => tag.split(/[-_]/)[0])),
  ]
    .filter((code) => /^[a-z]{2,3}$/.test(code))
    .slice(0, 10);
  const terms = query
    .getAll("keyword")
    .filter((term) => term.length <= 100)
    .slice(0, 100);
  const created = await fetch(`${SONIOX}/transcriptions`, {
    method: "POST",
    headers: { ...auth, "content-type": "application/json" },
    body: JSON.stringify({
      model: env.SONIOX_MODEL || SONIOX_MODEL,
      file_id: file,
      enable_speaker_diarization: true,
      ...(languages.length ? { language_hints: languages } : {}),
      ...(terms.length ? { context: { terms } } : {}),
      ...(owner
        ? {
            client_reference_id: owner.reference,
            ...(owner.webhook
              ? {
                  webhook_url: owner.webhook.url,
                  webhook_auth_header_name: WEBHOOK_HEADER,
                  webhook_auth_header_value: owner.webhook.secret,
                }
              : {}),
          }
        : {}),
    }),
    signal: AbortSignal.timeout(SONIOX_CALL_MS),
  }).catch(() => null);
  if (!created?.ok) {
    console.error("soniox transcription refused", created?.status);
    ctx.waitUntil(removeAtSoniox(env, `files/${file}`));
    // The request picks the languages and words: one Soniox rejects was never let in.
    const status = created?.status ?? 500;
    if (status === 400 || status === 422) piece.badRequest = true;
    if (status === 429) return full("create");
    return fail("soniox_failed", { step: "create", status: created?.status });
  }
  return { job: (await created.json<{ id: string }>()).id, file };
}

/** The transcript of a finished job, read with three tries; null when Soniox no longer has it. */
export async function readTranscript(
  env: Env,
  job: string,
): Promise<SonioxToken[] | null | undefined> {
  for (const wait of [0, 1000, 2000]) {
    if (wait) await new Promise((done) => setTimeout(done, wait));
    const res = await fetch(`${SONIOX}/transcriptions/${job}/transcript`, {
      headers: { authorization: `Bearer ${env.SONIOX_API_KEY}` },
      signal: AbortSignal.timeout(SONIOX_CALL_MS),
    }).catch(() => null);
    if (res?.ok) return (await res.json<{ tokens: SonioxToken[] }>()).tokens;
    if (res?.status === 404) return null;
  }
  return undefined;
}

/**
 * Deletes a job and its file at once. Soniox may keep a file while its job exists, so a file that
 * won't go is tried again once the job is gone.
 */
export async function removeJobAndFile(
  env: Env,
  jobId: string | undefined,
  fileId: string,
) {
  const job = jobId
    ? removeAtSoniox(env, `transcriptions/${jobId}`)
    : Promise.resolve(true);
  await Promise.all([
    job,
    removeAtSoniox(env, `files/${fileId}`, false).then(
      (gone) => gone || job.then(() => removeAtSoniox(env, `files/${fileId}`)),
    ),
  ]);
}

/** Soniox's callback when a job ends. Only Soniox has the secret; the job says whose it is. */
export async function sonioxCallback(
  req: Request,
  env: Env,
  ctx: ExecutionContext,
) {
  const secret = env.SONIOX_WEBHOOK_SECRET;
  if (
    !secret ||
    !(await sameSecret(req.headers.get(WEBHOOK_HEADER) ?? "", secret))
  )
    return new Response("Not found", { status: 404 });
  const text = await readBodyText(req, MAX_WEBHOOK_BODY_BYTES);
  if (text instanceof Response) return text;
  let parsed: unknown = null;
  try {
    parsed = JSON.parse(text);
  } catch {
    parsed = null;
  }
  const id =
    parsed && typeof parsed === "object"
      ? (parsed as { id?: unknown }).id
      : undefined;
  if (typeof id !== "string") return new Response(null, { status: 204 });
  // Whose job it is, from the callback's own address; jobs from before that ask Soniox.
  const named = jobOwner(new URL(req.url).searchParams.get("ref") ?? undefined);
  if (named) {
    ctx.waitUntil(
      user(env, named.userId)
        .settle(pieceOf(named.id))
        .catch(() => {}),
    );
    return new Response(null, { status: 204 });
  }
  const res = await fetch(
    `${SONIOX}/transcriptions/${encodeURIComponent(id)}`,
    {
      headers: { authorization: `Bearer ${env.SONIOX_API_KEY}` },
      signal: AbortSignal.timeout(SONIOX_CALL_MS),
    },
  ).catch(() => null);
  const owner = jobOwner(
    res?.ok
      ? (await res.json<{ client_reference_id?: string }>()).client_reference_id
      : undefined,
  );
  if (owner)
    ctx.waitUntil(
      user(env, owner.userId)
        .settle(pieceOf(owner.id))
        .catch(() => {}),
    );
  return new Response(null, { status: 204 });
}

/** Whose piece a Soniox reference names, `<userId>/<try>`. */
function jobOwner(reference?: string) {
  const match = reference?.match(/^([\w-]{1,64})\/(chunk_[\w.:-]{1,120})$/);
  return match ? { userId: match[1], id: match[2] } : undefined;
}

/** Compares secrets in constant time, by their hashes. */
async function sameSecret(given: string, secret: string) {
  const digest = async (text: string) =>
    new Uint8Array(
      await crypto.subtle.digest("SHA-256", new TextEncoder().encode(text)),
    );
  const [a, b] = await Promise.all([digest(given), digest(secret)]);
  return a.reduce((diff, byte, i) => diff | (byte ^ b[i]), 0) === 0;
}

/** True once it's gone from Soniox. */
export async function removeAtSoniox(env: Env, path: string, log = true) {
  const res = await fetch(`${SONIOX}/${path}`, {
    method: "DELETE",
    headers: { authorization: `Bearer ${env.SONIOX_API_KEY}` },
    signal: AbortSignal.timeout(SONIOX_CALL_MS),
  }).catch(() => null);
  if (res && (res.ok || res.status === 404)) return true;
  if (log)
    console.error(
      `soniox cleanup failed: DELETE ${path.split("/")[0]}`,
      res?.status,
    );
  return false;
}

/** Deletes every file and job on Soniox older than any request could still be using. */
export async function sweepSoniox(env: Env) {
  const auth = { authorization: `Bearer ${env.SONIOX_API_KEY}` };
  const before = Date.now() - ORPHAN_AGE_MS;
  const leftovers: Record<string, number> = {};
  let undeleted = 0;
  // Jobs first, since a job holds on to its file.
  for (const kind of ["transcriptions", "files"] as const) {
    let cursor: string | null | undefined;
    do {
      const url = new URL(`${SONIOX}/${kind}`);
      url.searchParams.set("limit", "1000");
      if (cursor) url.searchParams.set("cursor", cursor);
      const res = await fetch(url, {
        headers: auth,
        signal: AbortSignal.timeout(SONIOX_CALL_MS),
      }).catch(() => null);
      if (!res?.ok) {
        console.error(`soniox sweep failed: GET ${kind}`, res?.status);
        await alert(env, "soniox_cleanup_failed", {
          step: "list",
          kind,
          status: res?.status,
        });
        break;
      }
      const page = await res.json<
        { next_page_cursor?: string | null } & {
          [k in typeof kind]?: {
            id: string;
            created_at: string;
            client_reference_id?: string;
          }[];
        }
      >();
      for (const item of page[kind] ?? []) {
        // A background job: settled here if its callback was lost, and its transcript kept
        // until the app has read it.
        const owner = jobOwner(item.client_reference_id);
        // Past the privacy bound it goes, whatever its piece's record could say or not: the
        // record then bills from its own seconds and marks the piece lost, or fails the try.
        if (
          owner &&
          Date.parse(item.created_at) < Date.now() - SONIOX_KEEP_MS
        ) {
          leftovers[kind] = (leftovers[kind] ?? 0) + 1;
          if (!(await removeAtSoniox(env, `${kind}/${item.id}`))) undeleted++;
          continue;
        }
        if (owner) {
          // A young one is its piece's own: the alarm, the webhook and the app's checks settle it.
          if (Date.parse(item.created_at) >= before) continue;
          // Its piece's record settles it, bills it and drops it when it's done with it.
          const record = await user(env, owner.userId)
            .settle(pieceOf(owner.id))
            .catch(() => null);
          if (record === null) continue; // couldn't tell, so keep it for the next sweep
          const orphan = !record || record.soniox?.job !== item.id;
          if (orphan && Date.parse(item.created_at) < before) {
            leftovers[kind] = (leftovers[kind] ?? 0) + 1;
            if (!(await removeAtSoniox(env, `${kind}/${item.id}`))) undeleted++;
          }
          continue;
        }
        if (Date.parse(item.created_at) < before) {
          leftovers[kind] = (leftovers[kind] ?? 0) + 1;
          if (!(await removeAtSoniox(env, `${kind}/${item.id}`))) undeleted++;
        }
      }
      cursor = page.next_page_cursor;
    } while (cursor);
  }
  if (Object.keys(leftovers).length)
    await alert(env, "soniox_leftovers", leftovers);
  if (undeleted)
    await alert(env, "soniox_cleanup_failed", { step: "delete", undeleted });
}
