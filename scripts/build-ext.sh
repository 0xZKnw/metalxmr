#!/bin/bash
# Construit l'extension Chrome/Brave : le moteur WebAssembly dans extension/pkg, puis une copie
# prête à charger dans build/extension (« Charger l'extension non empaquetée »).
#   ./scripts/build-ext.sh
set -euo pipefail
cd "$(dirname "$0")/.."
source scripts/build-env.sh

command -v wasm-bindgen >/dev/null || {
  echo "wasm-bindgen introuvable : cargo install wasm-bindgen-cli --version 0.2.105" >&2
  exit 1
}

cargo build -p metalxmr-ext --target wasm32-unknown-unknown --release
wasm-bindgen --target web --out-dir extension/pkg target/wasm32-unknown-unknown/release/metalxmr_ext.wasm

# La version de l'extension suit celle de l'app.
VERSION="$(tr -d '[:space:]' < VERSION)"
rm -rf build/extension
mkdir -p build/extension
cp -R extension/. build/extension/
rm -f build/extension/pkg/*.d.ts build/extension/pkg/.gitignore
sed -i '' "s/\"version\": \"[^\"]*\"/\"version\": \"${VERSION%%-*}\"/" build/extension/manifest.json
echo "Extension prête : build/extension (version ${VERSION%%-*})"
