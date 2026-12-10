#!/bin/zsh
# Builds Takeaway Staging from this checkout and publishes it, one version above the live one.
# Run by the deploy-staging workflow. Needs TAKEAWAY_ISSUER_URL, TAKEAWAY_API_URL,
# STAGING_BUCKET, STAGING_DOWNLOADS, Cloudflare credentials and UPDATER_SIGNING_PRIVATE_KEY in
# the environment; on a Mac that holds the key in its keychain, the last can be left out.
set -euo pipefail

: "${TAKEAWAY_ISSUER_URL:?}" "${TAKEAWAY_API_URL:?}" "${STAGING_BUCKET:?}" "${STAGING_DOWNLOADS:?}"
ROOT=$(cd "$(dirname "$0")/../../.." && pwd)
APP="$ROOT/apps/desktop-gpui"
# Kept between runs so each build only recompiles what changed.
CACHE="$HOME/Library/Caches/takeaway-staging-ci"
mkdir -p "$CACHE"

live=$(curl -fsS "$STAGING_DOWNLOADS/latest.json" | python3 -c 'import json,sys; print(json.load(sys.stdin)["version"])')
VERSION=$(python3 -c 'import sys; a,b,c=sys.argv[1].split("."); print(f"{a}.{b}.{int(c)+1}")' "$live")
echo "Publishing staging $VERSION (live: $live)"

export TAKEAWAY_CHANNEL=staging APP_VERSION=$VERSION

echo "== CLI"
(cd "$ROOT" && CARGO_TARGET_DIR="$CACHE/workspace" cargo build --locked --release -p takeaway-cli)
cp "$CACHE/workspace/release/takeaway" "$APP/packaging/resources/cli/takeaway-cli-aarch64-apple-darwin"

echo "== Meeting helpers"
(cd "$APP" && node packaging/prepare-meeting-helpers.mjs)

echo "== App"
(cd "$APP" && CARGO_TARGET_DIR="$CACHE/app" cargo build --locked --release)

echo "== Bundle"
# Ad-hoc unless a Developer ID identity is given; APPLE_NOTARY_PROFILE turns on notarisation.
(cd "$APP" && APPLE_SIGNING_IDENTITY="${APPLE_SIGNING_IDENTITY:--}" python3 packaging/bundle.py bundle --channel staging \
  --target aarch64-apple-darwin --binary "$CACHE/app/release/desktop-gpui" --version "$VERSION" \
  --meeting-helpers ../../target/meeting-helpers)

BUNDLE="$APP/target/packaging.noindex/aarch64-apple-darwin/release/bundle"
DMG=$(ls "$BUNDLE"/dmg/*"_${VERSION}_"*.dmg)
put() {
  (cd "$ROOT/apps/takeaway-api" && pnpm exec wrangler r2 object put "$STAGING_BUCKET/$1" \
    --file "$2" --content-type "$3" --cache-control "$4" --remote)
}

echo "== Upload"
# The installer and the update archive go first, the feed last, so no app sees a version
# before its files are there.
put Takeaway-Staging.dmg "$DMG" application/x-apple-diskimage no-cache
put Takeaway-Staging.app.tar.gz "$BUNDLE/update/Takeaway-Staging.app.tar.gz" application/gzip no-cache
put latest.json "$BUNDLE/update/latest.json" application/json no-store

served=$(curl -fsS "$STAGING_DOWNLOADS/latest.json" | python3 -c 'import json,sys; print(json.load(sys.stdin)["version"])')
[[ "$served" == "$VERSION" ]] || { echo "The feed serves $served, not $VERSION"; exit 1; }
want=$(shasum -a 256 "$BUNDLE/update/Takeaway-Staging.app.tar.gz" | cut -d' ' -f1)
got=$(curl -fsS "$STAGING_DOWNLOADS/Takeaway-Staging.app.tar.gz" | shasum -a 256 | cut -d' ' -f1)
[[ "$want" == "$got" ]] || { echo "The served update archive differs from the build"; exit 1; }
echo "Staging $VERSION is live"
