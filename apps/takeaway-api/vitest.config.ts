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
// arrives so the tests can read it. admitWork answers what a test set for the user, or ok, and keeps
// what it was asked. OldAppApi is a platform from before admitWork. GenAppApi adds generate, which
// streams a fixed reply or answers what a test set, and keeps what it was asked.
const fakePlatform = `
import { WorkerEntrypoint } from 'cloudflare:workers';
const limits = new Map();
const received = [];
const admits = new Map();
const asked = [];
const generates = new Map();
const generated = [];
const SSE = 'event: message_start\\ndata: {"type":"message_start","message":{"usage":{"input_tokens":5,"output_tokens":1}}}\\n\\n' +
  'event: content_block_delta\\ndata: {"type":"content_block_delta","delta":{"type":"text_delta","text":"Routed"}}\\n\\n';
const allowance = (userId) => {
  const limit = limits.get(userId) ?? 7200;
  const aiLimit = limits.get(userId + ':ai') ?? 200000;
  const used = (metric) => received.filter((m) => m.userId === userId && m.metric === metric).reduce((a, m) => a + m.quantity, 0);
  const usedS = used('transcribe_batch_seconds');
  const usedT = used('ai_tokens');
  return { plan: 'test', status: 'active', period: { start: '2026-12-01T00:00:00Z', end: '2027-01-01T00:00:00Z' },
    limits: { transcribe_seconds: limit, ai_tokens: aiLimit }, used: { transcribe_seconds: usedS, ai_tokens: usedT },
    remaining: { transcribe_seconds: limit - usedS, ai_tokens: userId === 'usr_no_ai' ? 0 : aiLimit - usedT }, asOf: new Date().toISOString() };
};
const proof = (token) => { if (typeof token !== 'string' || token.split('.').length !== 3) throw new Error('needs the access token'); };
export class OldAppApi extends WorkerEntrypoint {
  async allowance(userId) { return allowance(userId); }
  async startTrial(userId) { return allowance(userId); }
  async user(userId) { return { id: userId, email: 'someone@example.com', name: null }; }
  async checkSession() { return { ok: true }; }
  // Like the real one, these take the user's access token as proof, never a user id.
  async signOutEverywhere(token) { proof(token); }
  async deleteAccount(token) { proof(token); return { status: 'deleting' }; }
  async setLimit(userId, seconds) { limits.set(userId, seconds); }
  async received(userId) { return received.filter((m) => m.userId === userId); }
}
export class AppApi extends OldAppApi {
  async admitWork(token, work) {
    proof(token);
    const userId = JSON.parse(atob(token.split('.')[1].replace(/-/g, '+').replace(/_/g, '/'))).sub;
    asked.push({ userId, work });
    return admits.get(userId) ?? { ok: true, allowance: allowance(userId) };
  }
  async setAdmit(userId, answer) { admits.set(userId, answer); }
  async asked(userId) { return asked.filter((a) => a.userId === userId).map((a) => a.work); }
  async setGenerate(userId, answer) { generates.set(userId, answer); }
  async generated(userId) { return generated.filter((g) => g.userId === userId).map((g) => g.work); }
}
export class GenAppApi extends AppApi {
  async generate(token, work) {
    proof(token);
    const userId = JSON.parse(atob(token.split('.')[1].replace(/-/g, '+').replace(/_/g, '/'))).sub;
    generated.push({ userId, work });
    return generates.get(userId) ?? { ok: true, provider: 'openrouter', model: 'anthropic/claude-haiku-5.5', body: new Response(SSE).body };
  }
}
export default {
  fetch() { return new Response('ok'); },
  async queue(batch) { for (const m of batch.messages) received.push(m.body); },
};`;

export default defineConfig({
  plugins: [
    cloudflareTest({
      wrangler: { configPath: "./wrangler.jsonc" },
      miniflare: {
        bindings: {
          PLATFORM_ISSUER: "http://localhost:8790",
          PLATFORM_JWKS: JSON.stringify({
            keys: [{ kty, crv, x, y, kid: "test1" }],
          }),
          TEST_SIGNING_KEY: JSON.stringify({ kty, crv, x, y, d, kid: "test1" }),
          SONIOX_API_KEY: "sx_test",
          LLM_API_KEY: "ant_test",
          LLM_MODEL: "claude-haiku-5-5",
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
