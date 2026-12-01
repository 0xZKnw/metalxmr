#!/bin/bash
# Publie une release de MetalXMR (même principe que MLXL3 Desktop) :
#   1. VERSION à jour et notes dans docs/releases/v<version>.md, arbre git propre ;
#   2. compilation et signature ad hoc de l'app ;
#   3. DMG (avec raccourci Applications), SHA-256, signature Ed25519 (clé du trousseau) ;
#   4. tag annoté v<version>, release GitHub avec le DMG, le .sha256 et le .sig.
# Usage : scripts/release.sh            (release stable, marquée « latest »)
#         scripts/release.sh --beta N   (pré-release v<version>-beta.N)
set -euo pipefail
cd "$(dirname "$0")/.."
export DEVELOPER_DIR="${DEVELOPER_DIR:-/Applications/Xcode.app/Contents/Developer}"

REPO="0xZKnw/metalxmr"
VERSION="$(tr -d '[:space:]' < VERSION)"
TAG="v$VERSION"
PRERELEASE=()
if [ "${1:-}" = "--beta" ]; then
  [[ "${2:-}" =~ ^[1-9][0-9]*$ ]] || { echo "usage : release.sh --beta N" >&2; exit 2; }
  TAG="v$VERSION-beta.$2"
  PRERELEASE=(--prerelease --latest=false)
fi
NOTES="docs/releases/$TAG.md"

[[ "$VERSION" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || { echo "VERSION invalide : $VERSION" >&2; exit 1; }
[ -f "$NOTES" ] || { echo "notes manquantes : $NOTES" >&2; exit 1; }
[ -z "$(git status --porcelain)" ] || { echo "arbre git non propre : commitez d'abord" >&2; exit 1; }
[ "$(git rev-parse --abbrev-ref HEAD)" = "main" ] || { echo "les releases partent de main" >&2; exit 1; }
git rev-parse -q --verify "refs/tags/$TAG" >/dev/null && { echo "le tag $TAG existe déjà" >&2; exit 1; }
security find-generic-password -a metalxmr-release -s metalxmr-release-signing >/dev/null \
  || { echo "clé de signature absente du trousseau" >&2; exit 1; }

# Tests, puis app
cargo test --release -q -p metalxmr-core -p metalxmr-native >/dev/null
./scripts/build-app.sh
APP=build/MetalXMR.app
BUILD="$(/usr/libexec/PlistBuddy -c 'Print :CFBundleVersion' "$APP/Contents/Info.plist")"
[ "$(/usr/libexec/PlistBuddy -c 'Print :CFBundleShortVersionString' "$APP/Contents/Info.plist")" = "$VERSION" ]
codesign --verify --deep --strict "$APP"

# DMG
mkdir -p dist
NAME="MetalXMR-$TAG-b$BUILD-Apple-Silicon.dmg"
DMG="dist/$NAME"
STAGE="$(mktemp -d)"
trap 'rm -rf "$STAGE"' EXIT
ditto "$APP" "$STAGE/MetalXMR.app"
ln -s /Applications "$STAGE/Applications"
rm -f "$DMG"
hdiutil create -quiet -volname "MetalXMR" -srcfolder "$STAGE" -format UDZO -imagekey zlib-level=9 "$DMG"

# Empreinte et signature
SHA="$(shasum -a 256 "$DMG" | cut -d' ' -f1)"
(cd dist && shasum -a 256 "$NAME" > "$NAME.sha256")
security find-generic-password -a metalxmr-release -s metalxmr-release-signing -w \
  | swift scripts/sign-update.swift "$NAME" "$SHA" > "$DMG.sig"
echo "DMG : $DMG ($(du -h "$DMG" | cut -f1)), sha256 $SHA"

# Publication
git tag -a "$TAG" -m "MetalXMR $TAG"
git push -q origin "$TAG"
gh release create "$TAG" --repo "$REPO" --verify-tag --title "MetalXMR $TAG" --notes-file "$NOTES" \
  ${PRERELEASE[@]+"${PRERELEASE[@]}"} "$DMG" "$DMG.sha256" "$DMG.sig"
echo "Publié : https://github.com/$REPO/releases/tag/$TAG"
