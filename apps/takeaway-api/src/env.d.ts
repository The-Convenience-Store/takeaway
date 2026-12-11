declare namespace Cloudflare {
  interface GlobalProps {
    mainModule: typeof import("./index");
    durableNamespaces: "UserState";
  }
  interface Env {
    /** platform-metering's AppApi, with props { app: "takeaway" }. Typed as AppApiRpc where used. */
    PLATFORM: Fetcher;
    PLATFORM_LEDGER: Queue<import("./platform").LedgerMessage>;
    PLATFORM_REVOCATIONS: KVNamespace;
    PLATFORM_ISSUER: string;
    /** The platform's public signing keys, as JWKS JSON. */
    PLATFORM_JWKS: string;
    AUDIENCE: string;
    /** The key for Soniox, which transcribes finished recordings. */
    SONIOX_API_KEY: string;
    /** A Soniox file model other than the default. */
    SONIOX_MODEL?: string;
    LLM_API_KEY: string;
    /** Where Anthropic Messages API requests go. Defaults to Anthropic itself. */
    LLM_BASE_URL?: string;
    /** The model behind hosted summaries and chat. */
    LLM_MODEL: string;
    USERS: DurableObjectNamespace<import("./index").UserState>;
    /** Per-user request caps from wrangler.jsonc. A copy without them runs uncapped. */
    STT_LIMITER?: RateLimit;
    LLM_LIMITER?: RateLimit;
  }
}
interface Env extends Cloudflare.Env {}
