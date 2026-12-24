#!/bin/zsh
# Builds Takeaway Staging from this checkout and publishes it, one version above the live one,
# or at APP_VERSION when that is set.
# Three stages, as in publish-production.sh, so third-party build code never gets a secret in
# its env:
#
#   build   compiles everything. Needs TAKEAWAY_ISSUER_URL, TAKEAWAY_API_URL, POSTHOG_API_KEY and
#           STAGING_DOWNLOADS.
#   sign    bundles, signs, notarises and signs the update. Takes APPLE_SIGNING_IDENTITY,
#           APPLE_TEAM_ID, APPLE_ID and APPLE_PASSWORD (or APPLE_NOTARY_PROFILE), and
#           UPDATER_SIGNING_PRIVATE_KEY.
#   upload  checks the bundle, then uploads. Needs STAGING_BUCKET, STAGING_DOWNLOADS and
#           Cloudflare credentials.
#
# The deploy-staging workflow runs each stage as its own step. With no argument, all three run;
# on a Mac that holds the update key in its keychain, the key can be left out.
# shortcut: the limits of this split are the ones noted in publish-production.sh; give signing
# its own job on a fresh runner if the dependency tree stops being trusted.
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/../../.." && pwd)
APP="$ROOT/apps/desktop-gpui"
# Kept between runs so each build only recompiles what changed.
CACHE="${TAKEAWAY_STAGING_CACHE:-$HOME/Library/Caches/takeaway-staging-ci}"
BUNDLE="$APP/target/packaging.noindex/aarch64-apple-darwin/release/bundle"
SECRETS=(APPLE_ID APPLE_PASSWORD UPDATER_SIGNING_PRIVATE_KEY CLOUDFLARE_API_TOKEN CLOUDFLARE_ACCOUNT_ID)
mkdir -p "$CACHE"

build() (
unset $SECRETS
: "${TAKEAWAY_ISSUER_URL:?}" "${TAKEAWAY_API_URL:?}" "${STAGING_DOWNLOADS:?}"
# The app's analytics key is a public project key that ships inside the app. Stopping here beats
# shipping a build that silently sends no usage or error reports.
[[ "${POSTHOG_API_KEY:-}" == phc_* ]] || { echo "POSTHOG_API_KEY is missing or not a phc_ project key. Add the POSTHOG_API_KEY secret to this environment." >&2; exit 1; }
live=$(curl -fsS "$STAGING_DOWNLOADS/latest.json" | python3 -c 'import json,sys; print(json.load(sys.stdin)["version"])')
if [[ -n "${APP_VERSION:-}" ]]; then
  VERSION=$APP_VERSION
  # The app parses its version as semver; anything else turns its updater off for good.
  [[ $VERSION =~ '^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$' ]] \
    || { echo "APP_VERSION $VERSION must be MAJOR.MINOR.PATCH"; exit 1; }
  # The updater never moves down, so a build below the live one would reach nobody. The same
  # version is allowed when named on purpose, to replace a build that was never rolled out; installs
  # already on it are not offered it, so people need the DMG.
  python3 -c 'import sys; v=lambda s: tuple(map(int, s.split("."))); sys.exit(v(sys.argv[1]) < v(sys.argv[2]))' "$VERSION" "$live" \
    || { echo "APP_VERSION $VERSION is below the live $live"; exit 1; }
else
  VERSION=$(python3 -c 'import sys; a,b,c=sys.argv[1].split("."); print(f"{a}.{b}.{int(c)+1}")' "$live")
fi
echo "Publishing staging $VERSION (live: $live)"
print -r -- "$VERSION" > "$CACHE/version"

export TAKEAWAY_CHANNEL=staging APP_VERSION=$VERSION

echo "== CLI"
# The update signer is built here, with the CLI, so the sign stage compiles nothing.
(cd "$ROOT" && CARGO_TARGET_DIR="$CACHE/workspace" cargo build --locked --release -p takeaway-cli \
  && CARGO_TARGET_DIR="$CACHE/workspace" cargo build --locked --release -p updater-core --bins)
# An official CLI ignores POSTHOG_HOST only if it was built with its channel.
"$CACHE/workspace/release/takeaway" --version | grep -qF "($TAKEAWAY_CHANNEL)" \
  || { echo "The bundled CLI was built without TAKEAWAY_CHANNEL; refusing to package it." >&2; exit 1; }
cp "$CACHE/workspace/release/takeaway" "$APP/packaging/resources/cli/takeaway-cli-aarch64-apple-darwin"

echo "== Meeting helpers"
(cd "$APP" && node packaging/prepare-meeting-helpers.mjs)

echo "== App"
(cd "$APP" && CARGO_TARGET_DIR="$CACHE/app" cargo build --locked --release)
# The app ships stripped; its dSYM turns crash reports back into names and lines.
"$APP/packaging/archive-dsym.sh" "$CACHE/app/release/desktop-gpui" "$APP/target/dsym/Takeaway-Staging-$VERSION.dSYM.zip"
)

sign() (
unset CLOUDFLARE_API_TOKEN CLOUDFLARE_ACCOUNT_ID
VERSION=$(<"$CACHE/version")

echo "== Bundle"
# Ad-hoc unless a Developer ID identity is given; APPLE_NOTARY_PROFILE turns on notarisation.
(cd "$APP" && APPLE_SIGNING_IDENTITY="${APPLE_SIGNING_IDENTITY:--}" UPDATER_SIGNER="${(q)CACHE}/workspace/release/sign-updater-artifact" \
  python3 packaging/bundle.py bundle --channel staging \
  --target aarch64-apple-darwin --binary "$CACHE/app/release/desktop-gpui" --version "$VERSION" \
  --meeting-helpers ../../target/meeting-helpers)
)

upload() (
unset APPLE_ID APPLE_PASSWORD UPDATER_SIGNING_PRIVATE_KEY
: "${STAGING_BUCKET:?}" "${STAGING_DOWNLOADS:?}"
VERSION=$(<"$CACHE/version")
DMG=$(ls "$BUNDLE"/dmg/*"_${VERSION}_"*.dmg)
python3 "$APP/packaging/release_checks.py" size "$DMG"
put() {
  (cd "$ROOT/apps/takeaway-api" && pnpm exec wrangler r2 object put "$STAGING_BUCKET/$1" \
    --file "$2" --content-type "$3" --cache-control "$4" --remote)
}

ZST="$BUNDLE/update/Takeaway-Staging.app.tar.zst"
# Newer builds update from the zstd archive; refuse before uploading anything if it or its feed
# entry is missing (bundle.py skips it without the zstd tool).
[[ -f "$ZST" ]] && python3 -c 'import json,sys; json.load(open(sys.argv[1]))["platforms"]["darwin-aarch64-zst"]' "$BUNDLE/update/latest.json" \
  || { echo "The zstd update archive or its feed entry is missing; install zstd and rebuild"; exit 1; }

echo "== Upload"
# The installer and the update archive go first, the feed last, so no app sees a version
# before its files are there.
# The models and fonts this build downloads on first use, before anything that points at it.
"$APP/packaging/upload-models.sh" "$STAGING_BUCKET" "$STAGING_DOWNLOADS"
put "releases/$VERSION/Takeaway-Staging.app.tar.gz" "$BUNDLE/update/Takeaway-Staging.app.tar.gz" application/gzip no-cache
put "releases/$VERSION/Takeaway-Staging.app.tar.zst" "$ZST" application/zstd no-cache
python3 "$APP/packaging/release_checks.py" archives "$BUNDLE/update" "$STAGING_DOWNLOADS" "$VERSION" Takeaway-Staging
put Takeaway-Staging.dmg "$DMG" application/x-apple-diskimage no-cache
put latest.json "$BUNDLE/update/latest.json" application/json no-store
python3 "$APP/packaging/release_checks.py" feed "$BUNDLE/update" "$STAGING_DOWNLOADS"
echo "Staging $VERSION is live"
)

case ${1:-all} in
  build | sign | upload) $1 ;;
  all) build; sign; upload ;;
  *) echo "Usage: publish-staging.sh [build|sign|upload]"; exit 2 ;;
esac
