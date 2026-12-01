#!/bin/bash
# Compile la bibliothèque Rust puis l'app SwiftUI, et assemble build/MetalXMR.app.
set -euo pipefail
cd "$(dirname "$0")/.."

# SwiftUI a besoin du plugin de macros livré avec Xcode (absent des Command Line Tools).
export DEVELOPER_DIR="${DEVELOPER_DIR:-/Applications/Xcode.app/Contents/Developer}"
export MACOSX_DEPLOYMENT_TARGET=14.0
source scripts/build-env.sh

# Version unique du projet (fichier VERSION) ; le numéro de build compte les commits.
VERSION="$(tr -d '[:space:]' < VERSION)"
BUILD="$(git rev-list --count HEAD 2>/dev/null || echo 1)"

# `--demo` : variante d'aperçu avec des données factices (aucun moteur, aucun réseau).
FLAGS=()
APP=build/MetalXMR.app
if [ "${1:-}" = "--demo" ]; then
  FLAGS=(-Xswiftc -DDEMO --scratch-path .build-demo)
  APP=build/MetalXMR-demo.app
fi

[ -n "${SKIP_CARGO:-}" ] || cargo build --release -p metalxmr-native -p mxmr
(cd app && swift build -c release ${FLAGS[@]+"${FLAGS[@]}"} 2>&1 | grep -vE "was built for newer|^$" || true)
BIN="$(cd app && swift build -c release ${FLAGS[@]+"${FLAGS[@]}"} --show-bin-path)/MetalXMR"
[ -x "$BIN" ] || { echo "échec de la compilation Swift" >&2; exit 1; }

rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$BIN" "$APP/Contents/MacOS/MetalXMR"
cp app/Icon/AppIcon.icns "$APP/Contents/Resources/AppIcon.icns"

# P2Pool (GPL-3.0) : binaire officiel vérifié (voir fetch-p2pool.sh), lancé par l'app pour miner
# sur la sidechain nano. Sa licence et l'adresse de son code source accompagnent le binaire.
P2POOL_DIR="$(./scripts/fetch-p2pool.sh)"
cp "$P2POOL_DIR/p2pool" "$APP/Contents/MacOS/p2pool"
mkdir -p "$APP/Contents/Resources/p2pool"
cp "$P2POOL_DIR/LICENSE" "$APP/Contents/Resources/p2pool/LICENSE"
cat > "$APP/Contents/Resources/p2pool/SOURCE.txt" <<SRC
P2Pool $(basename "$P2POOL_DIR" | sed 's/^p2pool-//'), by SChernykh, GPL-3.0 (see LICENSE).
Unmodified official macOS aarch64 build. Source code:
https://github.com/SChernykh/p2pool/releases/tag/$(basename "$P2POOL_DIR" | sed 's/^p2pool-//')
SRC
# mxmr : la commande des agents IA, un client sans clé du socket local de l'app (voir cli/).
cp target/release/mxmr "$APP/Contents/MacOS/mxmr"
cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>MetalXMR</string>
  <key>CFBundleDisplayName</key><string>MetalXMR</string>
  <key>CFBundleIdentifier</key><string>app.metalxmr.wallet</string>
  <key>CFBundleExecutable</key><string>MetalXMR</string>
  <key>CFBundleIconFile</key><string>AppIcon</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>$VERSION</string>
  <key>CFBundleVersion</key><string>$BUILD</string>
  <key>LSMinimumSystemVersion</key><string>14.0</string>
  <key>LSApplicationCategoryType</key><string>public.app-category.finance</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSPrincipalClass</key><string>NSApplication</string>
</dict>
</plist>
PLIST

# Signature avec le « hardened runtime ». Le JIT de RandomX exige l'autorisation allow-jit ;
# rien d'autre n'est ouvert (pas de mémoire exécutable non signée, pas de variables DYLD, pas de
# bibliothèques tierces).
#
# Par défaut la signature est locale (« ad hoc », identité « - ») : elle garantit l'intégrité du
# bundle mais ne porte aucune identité, donc n'importe quel programme du même compte peut
# remplacer l'app par une autre. Avec un certificat Developer ID, exporter par exemple
#   METALXMR_SIGN_IDENTITY="Developer ID Application: Nom (ABCDE12345)"
# l'app porte alors un identifiant d'équipe, que l'installeur de mises à jour exige ensuite.
SIGN_IDENTITY="${METALXMR_SIGN_IDENTITY:--}"
cat > build/MetalXMR.entitlements <<'ENT'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>com.apple.security.cs.allow-jit</key><true/>
</dict>
</plist>
ENT
# Exécutables imbriqués d'abord (P2Pool vérifie les parts avec RandomX, d'où le même allow-jit).
codesign --force --sign "$SIGN_IDENTITY" --options runtime --entitlements build/MetalXMR.entitlements "$APP/Contents/MacOS/p2pool"
# mxmr n'exécute aucun code généré : hardened runtime sans aucune autorisation.
codesign --force --sign "$SIGN_IDENTITY" --options runtime "$APP/Contents/MacOS/mxmr"
codesign --force --sign "$SIGN_IDENTITY" --options runtime --entitlements build/MetalXMR.entitlements "$APP"
echo "OK : $APP"
