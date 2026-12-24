import { alert, readBodyText } from "./metering";

/**
 * Report a problem (O38). The one thing a person sends us that is tied to their account, because
 * they chose to send it: kept 30 days, then deleted. The app scrubs its logs before they leave
 * (allow-list, with a preview), so the Worker takes text only and never reads it.
 */

export const MAX_REPORT_BYTES = 5 * 1024 * 1024;
export const REPORT_DAYS = 30;
/** Reports one account may have kept at once: 10 × 5 MB bounds what one account can store. */
export const MAX_KEPT_REPORTS = 10;

const DAY_MS = 86_400_000;
const prefixOf = (userId: string) => `reports/${userId}/`;

/** What the app sends: its own words and, if the person ticked it, the scrubbed log text. */
type Report = { message: string; logs?: string; app?: string };

function reportOf(body: unknown): Report | undefined {
  if (!body || typeof body !== "object" || Array.isArray(body)) return;
  const { message, logs, app, ...rest } = body as Record<string, unknown>;
  if (Object.keys(rest).length) return;
  if (typeof message !== "string" || !message.trim() || message.length > 10_000)
    return;
  if (logs !== undefined && typeof logs !== "string") return;
  if (app !== undefined && (typeof app !== "string" || app.length > 100))
    return;
  return { message, logs, app };
}

export async function fileReport(
  req: Request,
  env: Env,
  ctx: ExecutionContext,
  userId: string,
): Promise<Response> {
  if (!env.REPORTS)
    return new Response("reports aren't set up here", { status: 404 });
  const text = await readBodyText(req, MAX_REPORT_BYTES);
  if (text instanceof Response) return text;
  let parsed: unknown = null;
  try {
    parsed = JSON.parse(text);
  } catch {
    parsed = null;
  }
  const report = reportOf(parsed);
  if (!report)
    return new Response("send { message, logs?, app? } as text", {
      status: 400,
    });
  const kept = await env.REPORTS.list({
    prefix: prefixOf(userId),
    limit: MAX_KEPT_REPORTS,
  });
  if (kept.objects.length >= MAX_KEPT_REPORTS)
    return new Response(
      "you've sent several reports already; we'll be in touch",
      {
        status: 429,
      },
    );
  const id = crypto.randomUUID();
  const body = JSON.stringify(report);
  await env.REPORTS.put(prefixOf(userId) + id, body, {
    httpMetadata: { contentType: "application/json" },
    customMetadata: {
      expiresAt: new Date(Date.now() + REPORT_DAYS * DAY_MS).toISOString(),
    },
  });
  // The id and size only: whoever reads it opens the report, the alert carries none of it.
  ctx.waitUntil(alert(env, "report_received", { id, bytes: body.length }));
  return Response.json({ id }, { status: 201 });
}

/** Deletes reports past their 30 days; the cron runs it. */
export async function sweepReports(env: Env, now = Date.now()) {
  if (!env.REPORTS) return;
  let cursor: string | undefined;
  do {
    const page = await env.REPORTS.list({
      prefix: "reports/",
      cursor,
      include: ["customMetadata"],
    });
    const old = page.objects
      .filter(
        (o) =>
          Date.parse(o.customMetadata?.expiresAt ?? "") <= now ||
          o.uploaded.getTime() + REPORT_DAYS * DAY_MS <= now,
      )
      .map((o) => o.key);
    if (old.length) await env.REPORTS.delete(old);
    cursor = page.truncated ? page.cursor : undefined;
  } while (cursor);
}

/** Everything the person sent with Report a problem, as NDJSON lines, for their data export. */
export function exportReports(env: Env, userId: string): ReadableStream<Uint8Array> {
  const encoder = new TextEncoder();
  return new ReadableStream<Uint8Array>({
    async start(controller) {
      let cursor: string | undefined;
      try {
        do {
          const page = await env.REPORTS?.list({ prefix: prefixOf(userId), cursor });
          for (const { key } of page?.objects ?? []) {
            const text = await (await env.REPORTS!.get(key))?.text();
            if (text === undefined) continue;
            controller.enqueue(
              encoder.encode(
                `${JSON.stringify({ report: key.slice(prefixOf(userId).length), ...JSON.parse(text) })}\n`,
              ),
            );
          }
          cursor = page?.truncated ? page.cursor : undefined;
        } while (cursor);
        controller.close();
      } catch (error) {
        controller.error(error);
      }
    },
  });
}

/** A deleted account takes its reports with it. */
export async function dropReports(env: Env, userId: string) {
  if (!env.REPORTS) return;
  let cursor: string | undefined;
  do {
    const page = await env.REPORTS.list({ prefix: prefixOf(userId), cursor });
    if (page.objects.length)
      await env.REPORTS.delete(page.objects.map((o) => o.key));
    cursor = page.truncated ? page.cursor : undefined;
  } while (cursor);
}
