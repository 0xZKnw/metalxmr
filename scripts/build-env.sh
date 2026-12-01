# Réglages communs aux scripts de build (à charger avec `source`, depuis la racine du dépôt).
#
# Chemins de compilation neutres : sans cela, le binaire publié contient des centaines de chemins
# du type /Users/<nom>/.cargo/…, donc le nom d'utilisateur de la machine de build.
# Séparateur 0x1f : `CARGO_ENCODED_RUSTFLAGS` accepte ainsi un dossier personnel avec des espaces.
ROOT="$(pwd)"
export CARGO_ENCODED_RUSTFLAGS="--remap-path-prefix=$HOME=/home"$'\x1f'"--remap-path-prefix=$ROOT=/src"
# Code C/C++ compilé par les dépendances (RandomX).
export CFLAGS="${CFLAGS:-} -ffile-prefix-map=$HOME=/home"
export CXXFLAGS="${CXXFLAGS:-} -ffile-prefix-map=$HOME=/home"
