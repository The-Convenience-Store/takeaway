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

// Stands in for platform-metering: AppApi with a per-user limit the tests set, and the ledger
// queue's consumer, which keeps what arrives so the tests can read it.
const fakePlatform = `
import { WorkerEntrypoint } from 'cloudflare:workers';
const limits = new Map();
const received = [];
const allowance = (userId) => {
  const limit = limits.get(userId) ?? 7200;
  return { plan: 'test', status: 'active', period: { start: '2026-12-01T00:00:00Z', end: '2027-01-01T00:00:00Z' },
    limits: { transcribe_seconds: limit, ai_tokens: 200000 }, used: { transcribe_seconds: 0, ai_tokens: 0 },
    remaining: { transcribe_seconds: limit, ai_tokens: userId === 'usr_no_ai' ? 0 : 200000 }, asOf: new Date().toISOString() };
};
const proof = (token) => { if (typeof token !== 'string' || token.split('.').length !== 3) throw new Error('needs the access token'); };
export class AppApi extends WorkerEntrypoint {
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
          DEEPGRAM_API_KEY: "dg_test",
          ANTHROPIC_API_KEY: "ant_test",
          LLM_MODEL: "claude-opus-5-5",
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
