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
    DEEPGRAM_API_KEY: string;
    ANTHROPIC_API_KEY: string;
    /** The model behind hosted summaries and chat. */
    LLM_MODEL: string;
    USERS: DurableObjectNamespace<import("./index").UserState>;
  }
}
interface Env extends Cloudflare.Env {}
