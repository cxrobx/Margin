#!/usr/bin/env bash
# Build, sign, notarize and staple a Margin Notes release into one folder.
#
#   scripts/release.sh VERSION [--notes-file FILE] [--allow-dirty] [--publish]
#
# Without --publish this only builds: nothing is tagged, pushed or uploaded,
# and the exact `gh release create` command is printed for you to run. With
# --publish it tags HEAD, uploads a draft, makes it public and checks the feed.
#
# Output: release/distribution/VERSION/ holding
#   Margin-VERSION-macOS-arm64.dmg      to install
#   Margin.Notes.app.tar.gz + .sig      what the Tauri updater downloads
#   latest.json                         the Tauri update feed (0.2 on)
#   Margin-VERSION-macOS-arm64.zip      what Electron installs (0.1.x) download
#   latest-mac.yml                      their feed, so they move to this app
#   Margin-Quick-Capture.alfredworkflow
# and a .sha256 beside each download. The unpacked .app is deleted afterwards:
# every .app left on disk shows up in Spotlight and Alfred as another "Margin Notes".
#
# Needs: the Developer ID certificate in the login keychain, a notarytool
# keychain profile (default DiskSight, same team), and the updater key:
# ~/.tauri/margin.key, or TAURI_SIGNING_PRIVATE_KEY via
# `secret run -k TAURI_SIGNING_PRIVATE_KEY_MARGIN`. Override with CSC_NAME and
# APPLE_KEYCHAIN_PROFILE. No credential is ever created or printed here.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
REPO="cxrobx/Margin"
CSC_NAME="${CSC_NAME:-Christopher Robinson (CCYV5HQZCM)}"
APPLE_KEYCHAIN_PROFILE="${APPLE_KEYCHAIN_PROFILE:-DiskSight}"
IDENTITY="Developer ID Application: $CSC_NAME"
KEY_FILE="$HOME/.tauri/margin.key"

VERSION=""; PUBLISH=0; ALLOW_DIRTY=0; NOTES_FILE=""
while [ $# -gt 0 ]; do
  case "$1" in
    --publish) PUBLISH=1 ;;
    --allow-dirty) ALLOW_DIRTY=1 ;;
    --notes-file) shift; NOTES_FILE="${1:-}" ;;
    -h|--help) sed -n '2,25p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'; exit 0 ;;
    -*) echo "Unknown option: $1" >&2; exit 2 ;;
    *) if [ -z "$VERSION" ]; then VERSION="$1"; else echo "Unexpected argument: $1" >&2; exit 2; fi ;;
  esac
  shift
done

step() { printf '\n==> %s\n' "$*"; }
die() { printf 'release: %s\n' "$*" >&2; exit 1; }

[ -n "$VERSION" ] || die "usage: scripts/release.sh VERSION [--notes-file FILE] [--allow-dirty] [--publish]"
[[ "$VERSION" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || die "VERSION must be a stable x.y.z; the updater ignores prereleases (got '$VERSION')"
[ "$(uname)" = Darwin ] || die "signing and notarizing need macOS"
cd "$ROOT"
git rev-parse --is-inside-work-tree >/dev/null 2>&1 || die "$ROOT is not a git work tree"
export PATH="$HOME/.cargo/bin:$PATH"

step "Checking the tree, tag and version"
if [ -n "$(git status --porcelain)" ]; then
  if [ "$ALLOW_DIRTY" = 1 ] && [ "$PUBLISH" = 0 ]; then
    echo "WARNING: building from a dirty tree (--allow-dirty). This is for dry runs only; do not ship it."
  else
    git status --short >&2
    die "the git tree is dirty. Commit first so the release matches a commit (--allow-dirty is for dry runs and is refused with --publish)"
  fi
fi
TAG="v$VERSION"
git rev-parse -q --verify "refs/tags/$TAG" >/dev/null && die "tag $TAG already exists locally"
REMOTE_TAG=0; git ls-remote --exit-code --tags origin "refs/tags/$TAG" >/dev/null 2>&1 || REMOTE_TAG=$?
case "$REMOTE_TAG" in
  0) die "tag $TAG already exists on origin" ;;
  2) ;;
  *) echo "WARNING: could not reach origin to check for $TAG; only the local tags were checked." ;;
esac
PKG_VERSION="$(node -p "require('./package.json').version")"
[ "$PKG_VERSION" = "$VERSION" ] || die "package.json is at $PKG_VERSION, not $VERSION. Bump package.json, package-lock.json, src-tauri/tauri.conf.json and src-tauri/Cargo.toml first"
LOCK_VERSION="$(node -p "const l=require('./package-lock.json'); l.version + ' ' + l.packages[''].version")"
[ "$LOCK_VERSION" = "$VERSION $VERSION" ] || die "package-lock.json versions are '$LOCK_VERSION', expected '$VERSION $VERSION'"
CONF_VERSION="$(node -p "require('./src-tauri/tauri.conf.json').version")"
CARGO_VERSION="$(sed -n 's/^version = "\([^"]*\)"/\1/p' src-tauri/Cargo.toml | head -1)"
[ "$CONF_VERSION $CARGO_VERSION" = "$VERSION $VERSION" ] || die "src-tauri versions are tauri.conf.json=$CONF_VERSION Cargo.toml=$CARGO_VERSION, expected $VERSION"
if [ "$PUBLISH" = 1 ] && [ -z "$(git branch -r --contains HEAD 2>/dev/null)" ]; then die "HEAD is not on origin yet; push it first so the tag lands on this commit"; fi

step "Checking the updater key"
# A pubkey in tauri.conf.json that doesn't match the signing key still builds,
# signs and publishes; every installed copy then rejects every update.
if [ -z "${TAURI_SIGNING_PRIVATE_KEY:-}" ]; then
  [ -f "$KEY_FILE" ] || die "no updater key: $KEY_FILE is missing and TAURI_SIGNING_PRIVATE_KEY is unset (secret run -k TAURI_SIGNING_PRIVATE_KEY_MARGIN)"
  export TAURI_SIGNING_PRIVATE_KEY="$(cat "$KEY_FILE")"
fi
export TAURI_SIGNING_PRIVATE_KEY_PASSWORD="${TAURI_SIGNING_PRIVATE_KEY_PASSWORD:-}"
if [ -f "$KEY_FILE.pub" ]; then
  node -e "process.exit(require('./src-tauri/tauri.conf.json').plugins.updater.pubkey === require('fs').readFileSync(process.argv[1],'utf8').trim() ? 0 : 1)" "$KEY_FILE.pub" \
    || die "plugins.updater.pubkey in tauri.conf.json does not match $KEY_FILE.pub; updates would be rejected by every install"
  echo "pubkey matches $KEY_FILE.pub"
fi

step "Checking signing and notarization credentials"
[[ "$(security find-identity -v -p codesigning)" == *"\"$IDENTITY\""* ]] || die "no '$IDENTITY' certificate in the keychain"
# A locked Mac hides the profile; scripts/notary.sh then uses the secrets APPLE_NOTARY_ID + APPLE_NOTARY_PASSWORD.
. "$ROOT/scripts/notary.sh"
TEAM_ID="${IDENTITY##*(}"; TEAM_ID="${TEAM_ID%)}"
notary_init "$APPLE_KEYCHAIN_PROFILE" "$TEAM_ID" \
  || die "notarytool can't sign in with the keychain profile '$APPLE_KEYCHAIN_PROFILE' or the secrets APPLE_NOTARY_ID + APPLE_NOTARY_PASSWORD. Not creating credentials; fix or set APPLE_KEYCHAIN_PROFILE"
echo "identity: $IDENTITY"; echo "notarizing with $NOTARY_VIA"
[ -x node_modules/.bin/tauri ] || die "dependencies are missing; run npm ci"

step "Testing"
(cd src-tauri && cargo test --quiet 2>&1 | grep -E "^test result|FAILED|panicked") || die "cargo test failed"
npm test >/dev/null 2>&1 || die "npm test failed"

OUT="$ROOT/release/build/$VERSION"
DIST="$ROOT/release/distribution/$VERSION"
rm -rf "$OUT" "$DIST"; mkdir -p "$OUT" "$DIST"
ZIP="Margin-$VERSION-macOS-arm64.zip"; DMG="Margin-$VERSION-macOS-arm64.dmg"; TARBALL="Margin.Notes.app.tar.gz"

step "Building and signing Margin Notes $VERSION (hardened runtime)"
# Only the keychain profile may drive notarization; ignore other credentials in the environment.
env -u APPLE_ID -u APPLE_PASSWORD -u APPLE_TEAM_ID -u APPLE_API_KEY -u APPLE_API_ISSUER \
  APPLE_SIGNING_IDENTITY="$IDENTITY" npx --no-install tauri build --bundles app
BUILT="src-tauri/target/release/bundle/macos/Margin Notes.app"
# The build folder's copy would also claim margin:// links.
/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister -u "$BUILT" 2>/dev/null || true
APP="$OUT/Margin Notes.app"; ditto "$BUILT" "$APP"
codesign --verify --deep --strict "$APP" || die "the app's signature does not verify"
for bin in "Margin Notes" margin-mcp; do
  [[ "$(codesign -dv "$APP/Contents/MacOS/$bin" 2>&1)" == *"(runtime)"* ]] || die "$bin is not signed with the hardened runtime"
done

notarize() { # path to a .zip or .dmg
  notary submit "$1" --wait --output-format json > "$OUT/notary.json" \
    || { cat "$OUT/notary.json" >&2; die "notarytool failed for $1"; }
  node -e "const r=require(process.argv[1]); if (r.status !== 'Accepted') { console.error(r); process.exit(1) }" "$OUT/notary.json" \
    || die "Apple did not accept $1; see: xcrun notarytool log <id>"
}

step "Notarizing and stapling the app"
ditto -c -k --keepParent "$APP" "$OUT/notarize.zip"
notarize "$OUT/notarize.zip"; rm "$OUT/notarize.zip"
xcrun stapler staple "$APP"
xcrun stapler validate "$APP"
[[ "$(spctl -a -t exec -vv "$APP" 2>&1)" == *"source=Notarized Developer ID"* ]] || die "Gatekeeper does not accept the stapled app"

step "Packaging both updates (after stapling, so each carries the ticket)"
COPYFILE_DISABLE=1 tar -czf "$DIST/$TARBALL" -C "$OUT" "Margin Notes.app"
npx --no-install tauri signer sign "$DIST/$TARBALL" >/dev/null
[ -s "$DIST/$TARBALL.sig" ] || die "the updater signature was not written"
node scripts/verify-updater-signature.mjs "$DIST/$TARBALL.sig" "$DIST/$TARBALL" src-tauri/tauri.conf.json | tail -1
ditto -c -k --sequesterRsrc --keepParent "$APP" "$DIST/$ZIP"

step "Making the disk image"
STAGE="$OUT/dmg"; mkdir -p "$STAGE"; ditto "$APP" "$STAGE/Margin Notes.app"; ln -s /Applications "$STAGE/Applications"
hdiutil create -quiet -volname "Margin Notes $VERSION" -srcfolder "$STAGE" -fs HFS+ -format UDZO "$DIST/$DMG"
rm -rf "$STAGE"
codesign --force --sign "$IDENTITY" --timestamp "$DIST/$DMG"
notarize "$DIST/$DMG"; rm "$OUT/notary.json"
xcrun stapler staple "$DIST/$DMG"
xcrun stapler validate "$DIST/$DMG"
rm -rf "$APP"

step "Writing both update feeds and the Alfred workflow"
NOTES_TEXT="Margin Notes $VERSION"
[ -n "$NOTES_FILE" ] && NOTES_TEXT="$(cat "$NOTES_FILE")"
node - "$VERSION" "$NOTES_TEXT" "$DIST" "$REPO" "$ZIP" "$DMG" "$TARBALL" <<'NODE'
const fs = require('node:fs'), path = require('node:path'), crypto = require('node:crypto');
const [version, notes, dist, repo, zip, dmg, tarball] = process.argv.slice(2);
const now = new Date().toISOString();
const feed = { version, notes, pub_date: now.replace(/\.\d+Z$/, 'Z'), platforms: { 'darwin-aarch64': {
  signature: fs.readFileSync(path.join(dist, tarball + '.sig'), 'utf8').trim(),
  url: `https://github.com/${repo}/releases/download/v${version}/${tarball}` } } };
fs.writeFileSync(path.join(dist, 'latest.json'), JSON.stringify(feed, null, 2) + '\n');
// electron-updater's feed. JSON is valid YAML; Squirrel.Mac installs from the zip.
const entry = name => { const bytes = fs.readFileSync(path.join(dist, name)); return { url: name, sha512: crypto.createHash('sha512').update(bytes).digest('base64'), size: bytes.length }; };
const files = [entry(zip), entry(dmg)];
const yml = { version, files, path: zip, sha512: files[0].sha512, releaseNotes: notes, releaseDate: now };
fs.writeFileSync(path.join(dist, 'latest-mac.yml'), JSON.stringify(yml, null, 2) + '\n');
NODE
python3 scripts/build-alfred.py >/dev/null
cp "integrations/alfred/Margin Quick Capture.alfredworkflow" "$DIST/Margin-Quick-Capture.alfredworkflow"
( cd "$DIST" && for f in "$DMG" "$ZIP" "$TARBALL" Margin-Quick-Capture.alfredworkflow; do shasum -a 256 "$f" > "$f.sha256"; done )
ls -l "$DIST"

step "Verifying the feeds in that folder"
bash "$ROOT/scripts/verify-update-feed.sh" "$DIST"

NOTES="${NOTES_FILE:-$DIST/release-notes.md}"
FILES=("$DIST/$DMG" "$DIST/$ZIP" "$DIST/$TARBALL" "$DIST/$TARBALL.sig" "$DIST/latest.json" "$DIST/latest-mac.yml" "$DIST/Margin-Quick-Capture.alfredworkflow" "$DIST"/*.sha256)
CREATE=(gh release create "$TAG" "${FILES[@]}" --repo "$REPO" --target "$(git rev-parse HEAD)" --title "Margin Notes $VERSION" --notes-file "$NOTES" --draft)
PUBLISH_CMD=(gh release edit "$TAG" --repo "$REPO" --draft=false --latest)

printf '\nRelease %s is built and verified in %s\n\n' "$VERSION" "$DIST"
echo "The update dialog shows the release notes, so write them to: $NOTES"
[ -f "$NOTES" ] || echo "  (that file does not exist yet)"
echo; echo "Push the commit first if you have not (the tag is created on it), then:"; echo
printf '  '; printf '%q ' "${CREATE[@]}"; echo
echo "  # check the draft, then make it public so the updaters see a complete release:"
printf '  '; printf '%q ' "${PUBLISH_CMD[@]}"; echo; echo

if [ "$PUBLISH" = 1 ]; then
  [ -f "$NOTES" ] || die "--publish needs the release notes file: $NOTES"
  step "Publishing (--publish)"
  "${CREATE[@]}"
  "${PUBLISH_CMD[@]}"
  bash "$ROOT/scripts/verify-update-feed.sh"
else
  echo "Not published (no --publish). Nothing has been tagged, pushed or uploaded."
fi
