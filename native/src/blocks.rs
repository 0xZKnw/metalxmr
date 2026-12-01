//! Téléchargement des blocs en parallèle sur plusieurs connexions au même nœud.
//!
//! Une seule connexion plafonne à quelques blocs par seconde : le nœud et, à travers Tor, chaque
//! circuit limitent le débit. Un lot est donc découpé en tranches contiguës, chacune demandée sur
//! sa propre connexion (son propre circuit Tor), puis recollée dans l'ordre. Mesuré sur mainnet
//! (1000 blocs, 1er décembre 2026) : Tor, 1 circuit ~5 blocs/s ; 4 circuits ~94 blocs/s.
//!
//! Rien n'est modifié ici : abandonner le futur à n'importe quel point d'attente (verrouillage
//! pendant la synchro) annule les requêtes en cours sans autre effet.

use std::{future::Future, ops::RangeInclusive};

use futures::future::try_join_all;
use metalxmr_core::{InterfaceError, MoneroDaemon};
use monero_wallet::{
  interface::{
    ProvidesBlockchainMeta, ProvidesUnvalidatedScannableBlocks, ProvidesUnvalidatedTransactions,
    PrunedTransactionWithPrunableHash, TransactionsError, UnvalidatedScannableBlock,
  },
  transaction::Transaction,
};

use crate::net::NodeTransport;

type Daemon = MoneroDaemon<NodeTransport>;

/// En dessous, une tranche coûte plus en aller-retour qu'elle ne rapporte en débit.
const MIN_SLICE: usize = 25;

/// Plusieurs connexions au même nœud, utilisées pour la synchronisation uniquement.
#[derive(Clone)]
pub struct ParallelBlocks {
  daemons: Vec<Daemon>,
}

impl ParallelBlocks {
  /// `daemons` ne doit pas être vide.
  pub fn new(daemons: Vec<Daemon>) -> Self {
    assert!(!daemons.is_empty(), "au moins une connexion");
    ParallelBlocks { daemons }
  }

  fn first(&self) -> &Daemon {
    &self.daemons[0]
  }

}

/// Tranches contiguës couvrant `range` dans l'ordre, au plus `connections`.
fn slices(connections: usize, range: &RangeInclusive<usize>) -> Vec<RangeInclusive<usize>> {
  let (start, end) = (*range.start(), *range.end());
  if start > end {
    return vec![];
  }
  let len = end - start + 1;
  let count = connections.min(len.div_ceil(MIN_SLICE)).max(1);
  let size = len.div_ceil(count);
  (0 .. count)
    .map(|i| start + i * size)
    .filter(|&from| from <= end)
    .map(|from| from ..= (from + size - 1).min(end))
    .collect()
}

impl ProvidesBlockchainMeta for ParallelBlocks {
  fn latest_block_number(&self) -> impl Send + Future<Output = Result<usize, InterfaceError>> {
    self.first().latest_block_number()
  }
}

impl ProvidesUnvalidatedTransactions for ParallelBlocks {
  fn transactions(
    &self,
    hashes: &[[u8; 32]],
  ) -> impl Send + Future<Output = Result<Vec<Transaction>, TransactionsError>> {
    <Daemon as ProvidesUnvalidatedTransactions>::transactions(self.first(), hashes)
  }

  fn pruned_transactions(
    &self,
    hashes: &[[u8; 32]],
  ) -> impl Send + Future<Output = Result<Vec<PrunedTransactionWithPrunableHash>, TransactionsError>> {
    <Daemon as ProvidesUnvalidatedTransactions>::pruned_transactions(self.first(), hashes)
  }
}

impl ProvidesUnvalidatedScannableBlocks for ParallelBlocks {
  fn contiguous_scannable_blocks(
    &self,
    range: RangeInclusive<usize>,
  ) -> impl Send + Future<Output = Result<Vec<UnvalidatedScannableBlock>, InterfaceError>> {
    let requests: Vec<_> = slices(self.daemons.len(), &range)
      .into_iter()
      .zip(&self.daemons)
      .map(|(slice, daemon)| <Daemon as ProvidesUnvalidatedScannableBlocks>::contiguous_scannable_blocks(daemon, slice))
      .collect();
    async move { Ok(try_join_all(requests).await?.into_iter().flatten().collect()) }
  }

  fn scannable_block(
    &self,
    hash: [u8; 32],
  ) -> impl Send + Future<Output = Result<UnvalidatedScannableBlock, InterfaceError>> {
    <Daemon as ProvidesUnvalidatedScannableBlocks>::scannable_block(self.first(), hash)
  }

  fn scannable_block_by_number(
    &self,
    number: usize,
  ) -> impl Send + Future<Output = Result<UnvalidatedScannableBlock, InterfaceError>> {
    <Daemon as ProvidesUnvalidatedScannableBlocks>::scannable_block_by_number(self.first(), number)
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn slices_cover_the_range_in_order() {
    for (connections, range) in [(4, 100 ..= 1099), (4, 5 ..= 5), (4, 10 ..= 40), (3, 0 ..= 99), (4, 7 ..= 106)] {
      let got = slices(connections, &range);
      assert!(got.len() <= connections);
      let flat: Vec<usize> = got.iter().flat_map(|r| r.clone()).collect();
      assert_eq!(flat, range.clone().collect::<Vec<_>>(), "{connections} {range:?}");
    }
    // Petits lots : pas de tranche sous MIN_SLICE inutilement.
    assert_eq!(slices(4, &(0 ..= 9)).len(), 1);
    #[allow(clippy::reversed_empty_ranges)]
    let empty = 1 ..= 0;
    assert!(slices(4, &empty).is_empty());
  }
}
