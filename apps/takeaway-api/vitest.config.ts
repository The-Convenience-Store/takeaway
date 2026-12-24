import { cloudflareTest } from "@cloudflare/vitest-plugin";
import { defineConfig } from "vitest/config";

// A test signing key: the Worker gets its public half, the tests sign with the private half.
const pair = await crypto.subtle.generateKey(
  { name: "ECDSA", namedCurve: "P-256" },
  true,
  ["sign", "verify"],
);
const { kty, crv, x, y, d } = await crypto.subtle.exportKey(
  "jwk",
  pair.privateKey,
);

// Stands in for platform-metering: AppApi with per-user limits the tests set (userId:ai for AI
// tokens) less what the ledger has received, and the ledger queue's consumer, which keeps what
// arrives so the tests can read it, dropping ids it has seen as Platform does. admitWork answers what a test set for the user (one answer or a
// list in turn), or ok with no hold as before v0.18, and keeps what it was asked. startTrial keeps its options. OldAppApi is a platform from before admitWork. AppApi has no alert, as
// before v0.19. GenAppApi adds generate, which streams a fixed reply or answers what a test set and keeps what it was asked, and
// alert, which keeps each alert until a test reads them.
const fakePlatform = `
import { WorkerEntrypoint } from 'cloudflare:workers';
const limits = new Map();
const received = [];
const seen = new Set();
// Every message the queue got, repeats included, so a duplicate can't hide behind Platform's dedupe.
const sentAll = [];
const holds = new Map();
const assistantsOf = new Map();
// A plan and status a test sets, as Platform reports them (a cancellation keeps the plan name).
const overrides = new Map();
const admits = new Map();
const asked = [];
const keys = new Set();
// v0.28: the tries already named by a retryOf, and how many new tries each key is from its piece.
const retried = new Set();
const reruns = new Map();
// People whose re-runs Platform doesn't cap, to reach the Worker's own backstop.
const uncapped = new Set();
const tries = new Map();
const generates = new Map();
const generated = [];
const alerts = [];
const trials = [];
const SSE = 'event: message_start\\ndata: {"type":"message_start","message":{"usage":{"input_tokens":5,"output_tokens":1}}}\\n\\n' +
  'event: content_block_delta\\ndata: {"type":"content_block_delta","delta":{"type":"text_delta","text":"Routed"}}\\n\\n';
const allowance = (userId) => {
  const override = overrides.get(userId) ?? {};
  const limit = limits.get(userId) ?? 7200;
  const aiLimit = limits.get(userId + ':ai') ?? 200000;
  const used = (metric) => received.filter((m) => m.userId === userId && m.metric === metric).reduce((a, m) => a + m.quantity, 0);
  const usedS = used('transcribe_batch_seconds');
  const usedT = used('ai_tokens');
  return { ...{ plan: 'test', status: 'active' }, ...override.head, period: { start: '2026-12-01T00:00:00Z', end: '2027-01-01T00:00:00Z' },
    limits: { transcribe_seconds: limit, ai_tokens: aiLimit }, used: { transcribe_seconds: usedS, ai_tokens: usedT },
    remaining: { transcribe_seconds: limit - usedS, ai_tokens: userId === 'usr_no_ai' ? 0 : aiLimit - usedT }, asOf: new Date().toISOString() };
};
const proof = (token) => { if (typeof token !== 'string' || token.split('.').length !== 3) throw new Error('needs the access token'); };
export class OldAppApi extends WorkerEntrypoint {
  async allowance(userId) { return allowance(userId); }
  async startTrial(userId, opts) { trials.push({ userId, opts }); return allowance(userId); }
  async trials(userId) { return trials.filter((t) => t.userId === userId).map((t) => t.opts); }
  async user(userId) { return { id: userId, email: 'someone@example.com', name: null }; }
  async checkSession() { return { ok: true }; }
  // Like the real one, these take the user's access token as proof, never a user id.
  async signOutEverywhere(token) { proof(token); }
  async deleteAccount(token) { proof(token); return { status: 'deleting' }; }
  async setLimit(userId, seconds) { limits.set(userId, seconds); }
  async received(userId) { return received.filter((m) => m.userId === userId); }
  async known(userId) { return [...keys].filter((k) => k.startsWith(userId + ' ')).map((k) => k.slice(userId.length + 1)); }
  async openHolds(userId) { return [...holds.entries()].filter(([, h]) => h.userId === userId && h.open).map(([id]) => id); }
  async sent(userId) { return sentAll.filter((m) => m.userId === userId); }
}
export class AppApi extends OldAppApi {
  async admitWork(token, work) {
    proof(token);
    const userId = JSON.parse(atob(token.split('.')[1].replace(/-/g, '+').replace(/_/g, '/'))).sub;
    let set = admits.get(userId);
    // Like v0.25: a key it has seen gets its hold back at once, held, reported or run out, with no
    // allowance check. Only a new key is held, so tests can tell a fresh hold from a reused one.
    const fresh = !work.key || !keys.has(userId + ' ' + work.key);
    asked.push({ userId, work, fresh });
    // A list is answered in turn, its last answer from then on.
    if (Array.isArray(set)) {
      const next = set.length > 1 ? set.shift() : set[0];
      if (next?.throw) {
        // As an RPC that breaks after Platform held the piece.
        if (next.held && work.key && !work.rerun && !keys.has(userId + ' ' + work.key)) {
          keys.add(userId + ' ' + work.key);
          holds.set('hold_k_' + work.key, { userId, quantity: work.quantity, open: true });
        }
        throw new Error(next.throw);
      }
      if (next?.pass) { if (!set.length || set[0] === next) admits.delete(userId); set = undefined; }
      else return next;
    }
    // Like v0.26: a re-run is covered only under a key it already knows, and holds nothing new.
    // Like v0.31: three covered re-runs a piece, then the ceiling.
    if (work.rerun) {
      if (!keys.has(userId + ' ' + work.key)) return { ok: false, reason: 'not_covered', why: 'forgotten' };
      const runs = (reruns.get(userId + ' ' + work.key) ?? 0) + 1;
      reruns.set(userId + ' ' + work.key, runs);
      return runs > 3 && !uncapped.has(userId)
        ? { ok: false, reason: 'not_covered', why: 'ceiling' }
        : { ok: true, allowance: allowance(userId), hold: 'hold_k_' + work.key, covered: true };
    }
    if (set?.throw) throw new Error(set.throw);
    if (set) return set;
    if (work.key && keys.has(userId + ' ' + work.key))
      return { ok: true, allowance: allowance(userId), hold: 'hold_k_' + work.key };
    // A new try of a recording already let in: held afresh, with no plan or room needed. Like
    // v0.28, each try names one new try at most, and a piece gets 10 new tries; past that, new work.
    const first = work.retryOf && (tries.get(userId + ' ' + work.retryOf) ?? { tries: 0 });
    if (work.key && work.retryOf && keys.has(userId + ' ' + work.retryOf)
        && !retried.has(userId + ' ' + work.retryOf) && first.tries < 10) {
      retried.add(userId + ' ' + work.retryOf);
      tries.set(userId + ' ' + work.key, { tries: first.tries + 1 });
      keys.add(userId + ' ' + work.key);
      holds.set('hold_k_' + work.key, { userId, quantity: work.quantity, open: true });
      return { ok: true, allowance: allowance(userId), hold: 'hold_k_' + work.key };
    }
    // A new piece is held against what's left, less what's already held, two at once at most.
    const open = [...holds.values()].filter((h) => h.userId === userId && h.open);
    if (work.quantity !== undefined && work.key) {
      const left = allowance(userId).remaining.transcribe_seconds - open.reduce((a, h) => a + h.quantity, 0);
      if (work.quantity > left)
        return { ok: false, reason: 'limit', allowance: allowance(userId), ranOut: 'transcribe_seconds',
          resetsAt: '2027-01-01T00:00:00Z', checkoutUrl: 'http://localhost:8790/billing/checkout?app=takeaway' };
      if (open.length >= 2) return { ok: false, reason: 'busy' };
      holds.set('hold_k_' + work.key, { userId, quantity: work.quantity, open: true });
    }
    if (work.key) keys.add(userId + ' ' + work.key);
    return { ok: true, allowance: allowance(userId), ...(work.key ? { hold: 'hold_k_' + work.key } : {}) };
  }
  async setAdmit(userId, answer) { admits.set(userId, answer); }
  // v0.27 §20: what each person connected, or a refusal a test sets.
  async setAssistants(userId, list) { assistantsOf.set(userId, list); }
  async setPlan(userId, head) { overrides.set(userId, { head }); }
  async uncapReruns(userId) { uncapped.add(userId); }
  async assistants(token) {
    proof(token);
    const userId = JSON.parse(atob(token.split('.')[1].replace(/-/g, '+').replace(/_/g, '/'))).sub;
    return assistantsOf.get(userId) ?? [];
  }
  async disconnectAssistant(token, clientId) {
    proof(token);
    const userId = JSON.parse(atob(token.split('.')[1].replace(/-/g, '+').replace(/_/g, '/'))).sub;
    const list = assistantsOf.get(userId);
    if (!Array.isArray(list)) return list ?? { disconnected: 0 };
    const kept = list.filter((a) => a.clientId !== clientId);
    assistantsOf.set(userId, kept);
    return { disconnected: list.length - kept.length };
  }
  async asked(userId) { return asked.filter((a) => a.userId === userId).map((a) => a.work); }
  async admissions(userId) { return asked.filter((a) => a.userId === userId).map((a) => [a.work.key, a.fresh]); }
  async setGenerate(userId, answer) { generates.set(userId, answer); }
  async generated(userId) { return generated.filter((g) => g.userId === userId).map((g) => g.work); }
  async alerts() { return alerts.splice(0); }
}
export class GenAppApi extends AppApi {
  async generate(token, work) {
    proof(token);
    const userId = JSON.parse(atob(token.split('.')[1].replace(/-/g, '+').replace(/_/g, '/'))).sub;
    generated.push({ userId, work });
    let set = generates.get(userId);
    // A list is answered in turn, its last answer from then on.
    if (Array.isArray(set)) set = set.length > 1 ? set.shift() : set[0];
    if (set?.throw) throw new Error(set.throw);
    // A feature this Platform has no route for yet, the others answered as usual.
    if (set?.noRouteFor) return set.noRouteFor === work.feature ? { ok: false, reason: 'no_route' } : { ok: true, provider: 'openrouter', model: 'anthropic/claude-haiku-5.5', body: new Response(SSE).body };
    return set ?? { ok: true, provider: 'openrouter', model: 'anthropic/claude-haiku-5.5', body: new Response(SSE).body };
  }
  async alert(kind, detail) { alerts.push([kind, detail]); }
}
export default {
  fetch() { return new Response('ok'); },
  // Like Platform's ledger: a message id it has seen is dropped as a repeat.
  async queue(batch) { for (const m of batch.messages) { sentAll.push(m.body); const h = holds.get(m.body.hold); if (h && m.body.kind === 'usage') h.open = false; } for (const m of batch.messages) { const id = m.body.userId + ' ' + m.body.id; if (!seen.has(id)) { seen.add(id); received.push(m.body); } } },
};`;

export default defineConfig({
  // A transcript read that fails is tried three times over three seconds.
  // Room for the ledger queue on a loaded machine (the tests wait up to 20 s for it).
  test: { testTimeout: 40_000 },
  plugins: [
    cloudflareTest({
      wrangler: { configPath: "./wrangler.jsonc" },
      miniflare: {
        r2Buckets: ["REPORTS"],
        bindings: {
          PLATFORM_ISSUER: "http://localhost:8790",
          PLATFORM_JWKS: JSON.stringify({
            keys: [{ kty, crv, x, y, kid: "test1" }],
          }),
          TEST_SIGNING_KEY: JSON.stringify({ kty, crv, x, y, d, kid: "test1" }),
          SONIOX_API_KEY: "sx_test",
          SONIOX_WEBHOOK_SECRET: "whsec_test",
          LLM_API_KEY: "ant_test",
          LLM_MODEL: "claude-haiku-5-5",
          // The interleaving test's seeds are 1-200 past this: 0 in CI, a fresh base nightly.
          PROP_SEED_BASE: process.env.PROP_SEED_BASE ?? "0",
          PROP_SEED_COUNT: process.env.PROP_SEED_COUNT ?? "200",
        },
        serviceBindings: {
          OLD_PLATFORM: { name: "platform-metering", entrypoint: "OldAppApi" },
          GEN_PLATFORM: { name: "platform-metering", entrypoint: "GenAppApi" },
        },
        workers: [
          {
            name: "platform-metering",
            modules: true,
            compatibilityDate: "2026-12-01",
            script: fakePlatform,
            queueConsumers: {
              "platform-ledger-takeaway": { maxBatchTimeout: 0 },
            },
          },
        ],
      },
    }),
  ],
});
