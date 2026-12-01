#!/bin/bash
# Récupère le binaire officiel de P2Pool (macOS arm64) pour l'embarquer dans l'app, et le vérifie :
#   1. SHA-256 de l'archive épinglé ici (pas de confiance dans le téléchargement) ;
#   2. ce même SHA-256 figure dans la liste signée par l'auteur (scripts/p2pool/sha256sums-*.asc),
#      signature vérifiée avec sa clé (scripts/p2pool/SChernykh.asc, publiée dans
#      monero-project/gitian.sigs), si GnuPG est installé.
# Affiche le chemin du dossier extrait (binaire `p2pool`, `LICENSE`). Cache : build/cache.
set -euo pipefail
cd "$(dirname "$0")/.."

VERSION="v4.18.1"
ASSET="p2pool-$VERSION-macos-aarch64.tar.gz"
SHA256="033fca6a0292e850c8807b93bc0ac39014d788b93ed4c5ea56ed09c949511c18"
# Empreinte de la clé de SChernykh (auteur de P2Pool).
FINGERPRINT="1FCAAB4D3DC3310D16CBD508C47F82B54DA87ADF"
URL="https://github.com/SChernykh/p2pool/releases/download/$VERSION/$ASSET"

CACHE=build/cache
mkdir -p "$CACHE"
ARCHIVE="$CACHE/$ASSET"
if [ ! -f "$ARCHIVE" ] || [ "$(shasum -a 256 "$ARCHIVE" | cut -d' ' -f1)" != "$SHA256" ]; then
  rm -f "$ARCHIVE"
  curl -sSfL --proto '=https' -o "$ARCHIVE.part" "$URL"
  mv "$ARCHIVE.part" "$ARCHIVE"
fi
[ "$(shasum -a 256 "$ARCHIVE" | cut -d' ' -f1)" = "$SHA256" ] || { echo "P2Pool : SHA-256 inattendu" >&2; exit 1; }

SUMS="scripts/p2pool/sha256sums-$VERSION.txt.asc"
grep -qi "$SHA256" "$SUMS" || { echo "P2Pool : SHA-256 absent de la liste signée" >&2; exit 1; }
if command -v gpg >/dev/null 2>&1; then
  HOME_GPG="$(mktemp -d)"
  trap 'rm -rf "$HOME_GPG"' EXIT
  GNUPGHOME="$HOME_GPG" gpg --quiet --batch --import scripts/p2pool/SChernykh.asc 2>/dev/null
  GNUPGHOME="$HOME_GPG" gpg --batch --status-fd 1 --verify "$SUMS" 2>/dev/null | grep -q "VALIDSIG $FINGERPRINT" \
    || { echo "P2Pool : signature de la liste invalide" >&2; exit 1; }
else
  echo "P2Pool : GnuPG absent, signature de la liste non revérifiée (SHA-256 épinglé vérifié)" >&2
fi

OUT="$CACHE/p2pool-$VERSION"
if [ ! -x "$OUT/p2pool" ]; then
  rm -rf "$OUT" "$OUT.tmp"
  mkdir -p "$OUT.tmp"
  tar -xzf "$ARCHIVE" -C "$OUT.tmp" --strip-components 1 "p2pool-$VERSION-macos-aarch64/p2pool" "p2pool-$VERSION-macos-aarch64/LICENSE"
  mv "$OUT.tmp" "$OUT"
fi
echo "$OUT"
