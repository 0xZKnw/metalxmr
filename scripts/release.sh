#!/bin/bash
# Publie une release de MetalXMR (même principe que MLXL3 Desktop) :
#   1. VERSION à jour et notes dans docs/releases/v<version>.md, arbre git propre ;
#   2. compilation et signature ad hoc de l'app ;
#   3. DMG (avec raccourci Applications), SHA-256, signature Ed25519 (clé scellée par le Secure
#      Enclave : Touch ID ou mot de passe du Mac demandé, voir scripts/release-key.swift) ;
#   4. tag annoté v<version>, release GitHub avec le DMG, le .sha256 et le .sig.
# Usage : scripts/release.sh            (release stable, marquée « latest »)
#         scripts/release.sh --beta N   (pré-release v<version>-beta.N)
set -euo pipefail
cd "$(dirname "$0")/.."
export DEVELOPER_DIR="${DEVELOPER_DIR:-/Applications/Xcode.app/Contents/Developer}"
# Mêmes réglages de compilation que build-app.sh (sinon tout serait recompilé deux fois).
source scripts/build-env.sh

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
# La clé de signature doit être scellée par le Secure Enclave : en clair dans le trousseau, tout
# programme du même compte pouvait la lire sans confirmation et signer une fausse mise à jour.
swift scripts/release-key.swift status 2>/dev/null \
  || { echo "clé de signature non scellée : lancez « swift scripts/release-key.swift protect »" >&2; exit 1; }
if security find-generic-password -a metalxmr-release -s metalxmr-release-signing >/dev/null 2>&1; then
  echo "attention : l'ancienne clé en clair est encore dans le trousseau" >&2
  echo "            (après sauvegarde hors ligne : swift scripts/release-key.swift forget-legacy)" >&2
fi

# Dépendances : aucun avis de sécurité connu non traité (exceptions justifiées dans .cargo/audit.toml).
cargo audit --version >/dev/null 2>&1 || { echo "cargo-audit manquant : cargo install cargo-audit --locked" >&2; exit 1; }
cargo audit -q >/dev/null 2>&1 || { cargo audit; exit 1; }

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
swift scripts/release-key.swift sign "$NAME" "$SHA" > "$DMG.sig"
[ -s "$DMG.sig" ] || { echo "signature vide" >&2; exit 1; }
echo "DMG : $DMG ($(du -h "$DMG" | cut -f1)), sha256 $SHA"

# Publication
git tag -a "$TAG" -m "MetalXMR $TAG"
git push -q origin "$TAG"
gh release create "$TAG" --repo "$REPO" --verify-tag --title "MetalXMR $TAG" --notes-file "$NOTES" \
  ${PRERELEASE[@]+"${PRERELEASE[@]}"} "$DMG" "$DMG.sha256" "$DMG.sig"
echo "Publié : https://github.com/$REPO/releases/tag/$TAG"
