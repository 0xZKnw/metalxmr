# Crates monero-oxide corrigés

Copies de `monero-interface` 0.2.0 et `monero-daemon-rpc` 0.2.0 (crates.io, licence MIT, voir
`LICENSE` dans chaque dossier), branchées par `[patch.crates-io]` dans le `Cargo.toml` racine.

## Pourquoi

Les nœuds Monero actuels renvoient, dans `get_blocks.bin` avec `prune=true`, un `prunable_hash`
nul pour les transactions RingCT (monero-project/monero#10120). Sans ce hash, monero-oxide ne peut
pas recalculer le hash des transactions élaguées : il abandonne alors `get_blocks.bin` et repasse
par JSON, avec deux à trois requêtes par bloc (`get_block`, `get_transactions`, `get_o_indexes`).
À travers Tor, chaque requête coûte un aller-retour d'environ une seconde : le scan tombait à
moins d'un bloc par seconde. Tous les nœuds publics testés le 1er décembre 2026 étaient concernés.

## Ce qui change

- `monero-daemon-rpc/src/bin_rpc/epee.rs` : un `prunable_hash` absent ou nul n'interrompt plus
  `get_blocks.bin` ; la transaction est gardée sans hash.
- `monero-interface/src/provides_transactions.rs` : `PrunedTransactionWithPrunableHash::new`
  accepte une transaction v2 sans hash ; `verify_as_possible` ne peut alors pas vérifier son hash.

Résultat mesuré : 20 blocs en 1 requête au lieu de 60. Avec le téléchargement parallèle
(`native/src/blocks.rs`) : ~135 blocs/s à travers Tor et ~250 en direct, au lieu de ~0,7.

## Ce que ça coûte

Pour ces transactions, on ne vérifie plus que le contenu élagué correspond au hash listé dans le
bloc. C'est le comportement de `wallet2` (Monero GUI/CLI, Cake Wallet, Feather). Le gain de
sécurité perdu est faible : les blocs eux-mêmes ne sont pas vérifiés (ni preuve de travail, ni
consensus), un nœud malveillant peut donc déjà inventer des blocs entiers. Les envois, eux,
n'utilisent pas ces données : leurs leurres et sorties viennent d'autres appels, inchangés.

## Mettre à jour

Lors d'une montée de version de monero-oxide, recopier les crates depuis le registre et réappliquer
les deux modifications ci-dessus (repérées par le commentaire `MetalXMR`), ou supprimer ce dossier
et le `[patch.crates-io]` si le problème est corrigé en amont.
