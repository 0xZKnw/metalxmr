//! Téléchargement des blocs en parallèle, sur plusieurs connexions et plusieurs nœuds.
//!
//! Une connexion seule plafonne à quelques blocs par seconde, et un nœud seul vers 100 blocs/s.
//! Un lot est donc découpé en petites tranches contiguës, servies par une file de travail : chaque
//! connexion (son propre circuit Tor, ou HTTPS direct) prend la tranche suivante dès qu'elle a
//! fini, puis le lot est recollé dans l'ordre. Les blocs sont ensuite validés comme une seule
//! chaîne (chaque bloc doit pointer vers le précédent) : un nœud incohérent fait échouer le lot.
//! Mesuré sur mainnet le 1er décembre 2026, scan compris : 0,7 bloc/s avant ; avec 5 nœuds,
//! ~250 blocs/s en direct et ~135 à travers Tor.
//!
//! Rien n'est modifié ici : abandonner le futur à n'importe quel point d'attente (verrouillage
//! pendant la synchro) annule les requêtes en cours sans autre effet.

use std::{
  future::Future,
  ops::RangeInclusive,
  sync::{
    atomic::{AtomicUsize, Ordering},
    Mutex, PoisonError,
  },
};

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
/// Tranches par connexion et par lot : assez pour qu'un nœud lent ne retienne pas le lot.
const CHUNKS_PER_CONNECTION: usize = 3;

/// Plusieurs connexions, à un ou plusieurs nœuds, pour la synchronisation uniquement.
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

/// Tranches contiguës couvrant `range` dans l'ordre, au plus `count`.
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
    let daemons = &self.daemons;
    // File de travail : le lot est coupé en petites tranches, et chaque connexion prend la
    // suivante dès qu'elle a fini. Un nœud lent traite moins de tranches au lieu de retarder
    // tout le lot.
    let chunks = slices(daemons.len() * CHUNKS_PER_CONNECTION, &range);
    let results: Vec<Mutex<Option<Vec<UnvalidatedScannableBlock>>>> = chunks.iter().map(|_| Mutex::new(None)).collect();
    let next = AtomicUsize::new(0);
    async move {
      let workers = (0 .. daemons.len()).map(|w| {
        let (chunks, results, next) = (&chunks, &results, &next);
        async move {
          loop {
            let i = next.fetch_add(1, Ordering::Relaxed);
            let Some(chunk) = chunks.get(i) else { return Ok::<_, InterfaceError>(()) };
            // Une connexion qui échoue (nœud qui coupe, circuit tombé) : la tranche est
            // redemandée sur les suivantes avant d'abandonner le lot.
            let mut last = None;
            let mut blocks = None;
            for daemon in daemons.iter().cycle().skip(w).take(daemons.len()) {
              match <Daemon as ProvidesUnvalidatedScannableBlocks>::contiguous_scannable_blocks(daemon, chunk.clone()).await {
                Ok(b) => {
                  blocks = Some(b);
                  break;
                }
                Err(e) => last = Some(e),
              }
            }
            match blocks {
              Some(b) => *results[i].lock().unwrap_or_else(PoisonError::into_inner) = Some(b),
              None => return Err(last.expect("au moins une connexion")),
            }
          }
        }
      });
      try_join_all(workers).await?;
      let mut out = Vec::with_capacity(range.end().saturating_sub(*range.start()) + 1);
      for slot in results {
        let blocks = slot.into_inner().unwrap_or_else(PoisonError::into_inner).ok_or_else(|| {
          InterfaceError::InternalError("tranche de blocs manquante".to_owned())
        })?;
        out.extend(blocks);
      }
      Ok(out)
    }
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
