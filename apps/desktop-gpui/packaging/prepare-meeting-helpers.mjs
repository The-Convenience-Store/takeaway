// Builds the meeting capture helper (tools/meeting-capture) and stages it for a macOS bundle.
//
//   node apps/desktop-gpui/packaging/prepare-meeting-helpers.mjs
//   python3 apps/desktop-gpui/packaging/bundle.py bundle ... --meeting-helpers target/meeting-helpers
//
// Output goes to `target/meeting-helpers/` at the repository root, or to `MEETING_HELPERS_OUT`.
// `TARGET_TRIPLE` picks the architecture and defaults to the host's.
import { execFileSync } from "node:child_process";
import { cpSync, mkdirSync, rmSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const HELPER_BIN = "takeaway-meeting-capture";
const root = path.resolve(
  path.dirname(fileURLToPath(import.meta.url)),
  "../../..",
);

function main(env) {
  if (process.platform !== "darwin") {
    throw new Error("macOS only");
  }
  const triple =
    env.TARGET_TRIPLE ??
    (process.arch === "arm64" ? "aarch64-apple-darwin" : "x86_64-apple-darwin");
  const arch = triple.startsWith("aarch64") ? "arm64" : "x86_64";
  const out = env.MEETING_HELPERS_OUT
    ? path.resolve(env.MEETING_HELPERS_OUT)
    : path.join(root, "target", "meeting-helpers");

  rmSync(out, { recursive: true, force: true });
  mkdirSync(out, { recursive: true });

  const swiftBuild = [
    "build",
    "-c",
    "release",
    "--arch",
    arch,
    "--package-path",
    path.join(root, "tools", "meeting-capture"),
  ];
  execFileSync("swift", [...swiftBuild, "--product", HELPER_BIN], {
    stdio: "inherit",
  });
  const built = execFileSync("swift", [...swiftBuild, "--show-bin-path"])
    .toString()
    .trim();
  cpSync(path.join(built, HELPER_BIN), path.join(out, HELPER_BIN));
  console.log(`[meeting-helpers] ready in ${out}`);
}

try {
  main(process.env);
} catch (error) {
  console.error(`[meeting-helpers] ${error.message}`);
  process.exit(1);
}
