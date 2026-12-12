declare namespace Cloudflare {
  interface Env {
    TEST_SIGNING_KEY: string;
    /** The fake platform from before admitWork. */
    OLD_PLATFORM: Fetcher;
    /** The fake platform with generate. */
    GEN_PLATFORM: Fetcher;
  }
}
