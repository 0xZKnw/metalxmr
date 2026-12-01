//! État du wallet : scan des blocs, solde, historique, construction et envoi de transactions.

use crate::i18n::t;
use std::collections::{BTreeMap, HashMap, HashSet};

use rand_core::{OsRng, RngCore};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use monero_wallet::{
  address::{MoneroAddress, SubaddressIndex},
  interface::prelude::*,
  ringct::RctType,
  send::{Change, SendError, SignableTransaction},
  transaction::{Input, Timelock},
  OutputWithDecoys, Scanner, WalletOutput, DEFAULT_LOCK_WINDOW,
};

use crate::{keys::Keys, vault::Sealer, Error, Net, Result};

/// Taille d'anneau imposée par le consensus (CLSAG + Bulletproofs+).
const RING_LEN: u8 = 16;
/// Sous-adresses surveillées au-delà de la dernière générée (récupération après restauration).
const SUBADDRESS_LOOKAHEAD: u32 = 50;
/// Hachages de blocs récents conservés pour détecter une réorganisation.
const RECENT_BLOCKS: usize = 64;
/// Recul appliqué quand une réorganisation est détectée.
const REORG_REWIND: u64 = 16;
/// Une dépense jamais confirmée après ce nombre de blocs est considérée abandonnée.
const PENDING_TIMEOUT: u64 = 60;
/// Plafond accepté pour le tarif annoncé par le nœud (unités atomiques par octet) : un nœud
/// malveillant ne peut pas faire brûler le solde en frais.
const MAX_FEE_PER_WEIGHT: u64 = 2_000_000;
/// Nombre maximal d'entrées par transaction.
const MAX_INPUTS: usize = 64;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Lock {
  None,
  Block(u64),
  Time(u64),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Spent {
  tx: String,
  /// `None` tant que la dépense n'est pas minée.
  height: Option<u64>,
  /// Hauteur de scan au moment de l'envoi (pour expirer les dépenses jamais confirmées).
  since: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Owned {
  /// `WalletOutput` sérialisé (hex).
  data: String,
  key_image: String,
  amount: u64,
  height: u64,
  time: u64,
  tx: String,
  subaddress: u32,
  lock: Lock,
  spent: Option<Spent>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Sent {
  tx: String,
  dest: String,
  amount: u64,
  fee: u64,
}

#[derive(Serialize, Deserialize)]
struct State {
  version: u32,
  net: Net,
  entropy: Zeroizing<String>,
  restore_height: u64,
  /// Prochain bloc à scanner.
  next_height: u64,
  recent: Vec<(u64, String)>,
  /// Nombre de sous-adresses générées (l'adresse principale est l'index 0).
  subaddresses: u32,
  outputs: Vec<Owned>,
  sent: Vec<Sent>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Balance {
  pub total: u64,
  pub unlocked: u64,
  /// Monnaie attendue de transactions envoyées mais pas encore minées.
  pub pending_out: u64,
}

#[derive(Clone, Debug, Serialize)]
pub struct SyncProgress {
  pub scanned: u64,
  pub tip: u64,
  pub done: bool,
  pub new_outputs: usize,
}

#[derive(Clone, Debug, Serialize)]
pub struct HistoryEntry {
  pub tx: String,
  /// Montant net en unités atomiques ; `incoming` donne le sens.
  pub amount: u64,
  pub incoming: bool,
  pub fee: Option<u64>,
  pub dest: Option<String>,
  pub height: Option<u64>,
  pub time: Option<u64>,
  pub confirmations: u64,
}

/// Transaction prête à signer : les frais sont connus, rien n'a encore été diffusé.
pub struct PreparedSend {
  tx: SignableTransaction,
  pub dest: String,
  pub amount: u64,
  pub fee: u64,
  inputs: Vec<String>,
}

pub struct Wallet {
  state: State,
  keys: Keys,
  scanner: Scanner,
  sealer: Sealer,
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn refuses_a_creation_height_in_the_future() {
    // 1er décembre 2026 : mainnet était au bloc 3 818 559.
    let now = 1_796_146_548;
    let password = "mot de passe d'essai";
    assert!(Wallet::create(Net::Mainnet, password, 3_818_559, now).is_ok());
    // Un nœud qui annonce une hauteur lointaine rendrait le wallet aveugle : refusé.
    assert!(matches!(Wallet::create(Net::Mainnet, password, 10_000_000, now), Err(Error::NodeMisbehaved(_))));
  }

  fn owned(height: u64, amount: u64) -> Owned {
    Owned {
      data: String::new(),
      key_image: format!("{height:064x}"),
      amount,
      height,
      time: 0,
      tx: format!("{amount:064x}"),
      subaddress: 0,
      lock: Lock::None,
      spent: None,
    }
  }

  #[test]
  fn rescan_forgets_what_the_chain_said_and_keeps_the_rest() {
    let mut w = Wallet::create(Net::Stagenet, "mot de passe d'essai", 1_000, 1_796_146_548).unwrap();
    w.new_subaddress();
    // État appris d'un nœud : une sortie (peut-être inventée), des blocs récents, un envoi.
    w.state.next_height = 1_500;
    w.state.outputs.push(owned(1_200, 5 * crate::ATOMIC_PER_XMR));
    w.state.recent.push((1_499, "00".repeat(32)));
    w.state.sent.push(Sent { tx: "ab".repeat(32), dest: "dest".into(), amount: 1, fee: 1 });
    assert_eq!(w.balance().total, 5 * crate::ATOMIC_PER_XMR);
    let address = w.primary_address();

    // Sans hauteur : depuis la hauteur de restauration.
    assert_eq!(w.rescan(None), 1_000);
    assert_eq!((w.scanned_height(), w.restore_height(), w.balance().total), (1_000, 1_000, 0));
    assert!(w.state.recent.is_empty());
    // Gardés : clés, sous-adresses, détail des envois.
    assert_eq!((w.primary_address(), w.subaddress_count(), w.state.sent.len()), (address, 1, 1));

    // Plus tôt : accepté (hauteur de départ trop haute à la création). Plus tard que ce qui est
    // scanné : ramené à ce qui est scanné.
    assert_eq!(w.rescan(Some(400)), 400);
    assert_eq!(w.rescan(Some(9_000_000)), 400);
    assert_eq!(w.restore_height(), 400);

    // L'état rescanné survit à une fermeture.
    let reopened = Wallet::open("mot de passe d'essai", &w.seal().unwrap()).unwrap();
    assert_eq!((reopened.scanned_height(), reopened.balance().total), (400, 0));
  }
}

fn h(bytes: impl AsRef<[u8]>) -> String {
  hex::encode(bytes)
}

fn node<E: core::fmt::Display>(e: E) -> Error {
  Error::Node(e.to_string())
}

impl Wallet {
  fn build(state: State, sealer: Sealer) -> Result<Self> {
    let mut entropy = Zeroizing::new([0u8; 32]);
    hex::decode_to_slice(state.entropy.as_str(), entropy.as_mut())
      .map_err(|_| Error::BadVault(t("entropie illisible", "unreadable entropy").into()))?;
    let keys = Keys::from_entropy(entropy);
    let mut scanner = Scanner::new(keys.view_pair());
    for i in 1 ..= state.subaddresses.saturating_add(SUBADDRESS_LOOKAHEAD) {
      scanner.register_subaddress(SubaddressIndex::new(0, i).expect("index non nul"));
    }
    Ok(Wallet { state, keys, scanner, sealer })
  }

  fn fresh(keys: Keys, net: Net, password: &str, restore_height: u64) -> Result<Self> {
    crate::vault::check_new_password(password)?;
    let state = State {
      version: 1,
      net,
      entropy: Zeroizing::new(h(keys.entropy().as_slice())),
      restore_height,
      next_height: restore_height,
      recent: vec![],
      subaddresses: 0,
      outputs: vec![],
      sent: vec![],
    };
    Self::build(state, Sealer::new(password)?)
  }

  /// Nouveau wallet. `height` = hauteur actuelle de la chaîne, annoncée par le nœud : rien
  /// d'antérieur n'est à scanner. `unix_time` = l'heure de la machine.
  ///
  /// Une hauteur dans le futur est refusée : le wallet ne scannerait rien avant que la chaîne ne
  /// l'atteigne, et ne verrait donc aucun paiement reçu d'ici là, même après un changement de
  /// nœud. Un nœud menteur (ou détraqué) pourrait ainsi rendre un wallet neuf aveugle pour de bon.
  pub fn create(net: Net, password: &str, height: u64, unix_time: u64) -> Result<Self> {
    if height > net.max_plausible_height(unix_time) {
      return Err(Error::NodeMisbehaved(
        t("hauteur de chaîne dans le futur, essayez un autre nœud", "chain height is in the future, try another node").into(),
      ));
    }
    Self::fresh(Keys::generate(), net, password, height)
  }

  pub fn restore(net: Net, mnemonic: &str, password: &str, restore_height: u64) -> Result<Self> {
    Self::fresh(Keys::from_mnemonic(mnemonic)?, net, password, restore_height)
  }

  pub fn open(password: &str, blob: &[u8]) -> Result<Self> {
    let (sealer, plain) = Sealer::open(password, blob)?;
    let state: State =
      serde_json::from_slice(&plain).map_err(|e| Error::BadVault(e.to_string()))?;
    if state.version != 1 {
      return Err(Error::BadVault(format!("{} {}", t("version d'état inconnue :", "unknown state version:"), state.version)));
    }
    Self::build(state, sealer)
  }

  /// Blob chiffré à écrire sur disque. Ne relance pas Argon2.
  pub fn seal(&self) -> Result<Vec<u8>> {
    let plain = Zeroizing::new(
      serde_json::to_vec(&self.state).map_err(|e| Error::BadVault(e.to_string()))?,
    );
    self.sealer.seal(&plain)
  }

  /// Vrai si `password` est bien celui du coffre ouvert (vérifié en mémoire, ~100 ms d'Argon2).
  pub fn check_password(&self, password: &str) -> Result<bool> {
    self.sealer.check_password(password)
  }

  pub fn change_password(&mut self, new_password: &str) -> Result<()> {
    crate::vault::check_new_password(new_password)?;
    self.sealer = Sealer::new(new_password)?;
    Ok(())
  }

  pub fn net(&self) -> Net {
    self.state.net
  }

  pub fn mnemonic(&self) -> Zeroizing<String> {
    self.keys.mnemonic()
  }

  pub fn primary_address(&self) -> String {
    self.keys.address(self.state.net, 0).to_string()
  }

  pub fn address(&self, index: u32) -> String {
    self.keys.address(self.state.net, index).to_string()
  }

  /// Génère une nouvelle sous-adresse de réception (une par payeur : évite de relier les paiements).
  pub fn new_subaddress(&mut self) -> (u32, String) {
    self.state.subaddresses += 1;
    let i = self.state.subaddresses;
    self.scanner.register_subaddress(
      SubaddressIndex::new(0, i.saturating_add(SUBADDRESS_LOOKAHEAD)).expect("index non nul"),
    );
    (i, self.address(i))
  }

  pub fn subaddress_count(&self) -> u32 {
    self.state.subaddresses
  }

  pub fn scanned_height(&self) -> u64 {
    self.state.next_height
  }

  pub fn restore_height(&self) -> u64 {
    self.state.restore_height
  }

  fn spendable(&self, o: &Owned) -> bool {
    let chain = self.state.next_height;
    o.spent.is_none() &&
      o.height + (DEFAULT_LOCK_WINDOW as u64) <= chain &&
      match o.lock {
        Lock::None => true,
        Lock::Block(b) => b <= chain,
        // Verrou horaire : quasi inexistant sur le réseau, traité comme verrouillé.
        Lock::Time(_) => false,
      }
  }

  pub fn balance(&self) -> Balance {
    let mut b = Balance { total: 0, unlocked: 0, pending_out: 0 };
    for o in &self.state.outputs {
      match &o.spent {
        // Sommes saturantes : un nœud hostile ne peut pas faire reboucler le solde affiché.
        None => {
          b.total = b.total.saturating_add(o.amount);
          if self.spendable(o) {
            b.unlocked = b.unlocked.saturating_add(o.amount);
          }
        }
        Some(s) if s.height.is_none() => b.pending_out = b.pending_out.saturating_add(o.amount),
        Some(_) => {}
      }
    }
    b
  }

  fn rewind(&mut self, to: u64) {
    let to = to.max(self.state.restore_height);
    self.state.outputs.retain(|o| o.height < to);
    for o in &mut self.state.outputs {
      if let Some(s) = &mut o.spent {
        if s.height.is_some_and(|sh| sh >= to) {
          // La dépense redevient « en attente » : elle sera reminée ou expirera.
          s.height = None;
          s.since = to;
        }
      }
    }
    self.state.recent.retain(|(n, _)| *n < to);
    self.state.next_height = to;
  }

  /// Oublie tout ce qui a été lu sur la chaîne et repart de `from` (par défaut, la hauteur de
  /// restauration) : le prochain `sync` rescanne depuis là.
  ///
  /// Sert quand l'état a été appris d'un nœud menteur ou détraqué (paiements inventés, dépenses
  /// cachées, hauteur de départ trop haute) : au-delà des 64 derniers blocs, une réorganisation
  /// ne les corrige plus. Les clés, les sous-adresses et le détail des envois faits par ce wallet
  /// (destinataire, montant, frais) sont gardés ; une dépense pas encore minée redevient
  /// disponible jusqu'à ce qu'elle soit vue sur la chaîne.
  ///
  /// `from` ne dépasse jamais ce qui est déjà scanné : avancer le départ ferait perdre de vue des
  /// paiements. Renvoie la hauteur de départ retenue.
  pub fn rescan(&mut self, from: Option<u64>) -> u64 {
    let from = from.unwrap_or(self.state.restore_height).min(self.state.next_height);
    self.state.restore_height = from;
    self.state.next_height = from;
    self.state.outputs.clear();
    self.state.recent.clear();
    from
  }

  /// Scanne au plus `max_blocks` blocs. À rappeler jusqu'à `done`.
  pub async fn sync<D: ProvidesBlockchainMeta + ProvidesScannableBlocks>(
    &mut self,
    rpc: &D,
    max_blocks: u64,
  ) -> Result<SyncProgress> {
    let tip = rpc.latest_block_number().await.map_err(node)? as u64;
    let next = self.state.next_height;
    if next > tip {
      // Le nœud est en retard (ou sur une chaîne plus courte) : on attend sans rien toucher.
      return Ok(SyncProgress { scanned: next, tip: tip + 1, done: true, new_outputs: 0 });
    }
    let end = tip.min(next + max_blocks.max(1) - 1);
    let blocks =
      rpc.contiguous_scannable_blocks(next as usize ..= end as usize).await.map_err(node)?;
    if blocks.len() as u64 != end - next + 1 {
      return Err(Error::NodeMisbehaved(t("nombre de blocs inattendu", "unexpected number of blocks").into()));
    }

    let mut new_outputs = 0;
    let mut owned_images: HashMap<String, usize> =
      self.state.outputs.iter().enumerate().map(|(i, o)| (o.key_image.clone(), i)).collect();

    for (expected, block) in (next ..).zip(blocks) {
      if block.block.number() as u64 != expected {
        return Err(Error::NodeMisbehaved(t("numéro de bloc inattendu", "unexpected block number").into()));
      }
      // Réorganisation : le parent annoncé n'est pas le bloc que nous avons scanné.
      if let Some((_, known)) = self.state.recent.iter().find(|(n, _)| *n + 1 == expected) {
        if *known != h(block.block.header.previous) {
          self.rewind(expected.saturating_sub(REORG_REWIND));
          return Ok(SyncProgress {
            scanned: self.state.next_height,
            tip: tip + 1,
            done: false,
            new_outputs,
          });
        }
      }

      let hash = block.block.hash();
      let time = block.block.header.timestamp;
      // Images de clé dépensées dans ce bloc, avec la transaction qui les dépense.
      let mut spends: Vec<(String, String)> = vec![];
      for (tx, tx_hash) in block.transactions.iter().zip(&block.block.transactions) {
        for input in &tx.prefix().inputs {
          if let Input::ToKey { key_image, .. } = input {
            spends.push((h(key_image.to_bytes()), h(tx_hash)));
          }
        }
      }

      let found = self
        .scanner
        .scan(block)
        .map_err(|e| Error::NodeMisbehaved(e.to_string()))?
        .ignore_additional_timelock();
      for out in found {
        let key_image = h(self.keys.key_image(out.key(), out.key_offset()));
        // Même image de clé = même sortie dépensable une seule fois (« burning bug ») : on ne
        // compte que la première.
        if owned_images.contains_key(&key_image) {
          continue;
        }
        let lock = match out.additional_timelock() {
          Timelock::None => Lock::None,
          Timelock::Block(b) => Lock::Block(b as u64),
          Timelock::Time(t) => Lock::Time(t),
        };
        owned_images.insert(key_image.clone(), self.state.outputs.len());
        self.state.outputs.push(Owned {
          data: h(out.serialize()),
          key_image,
          amount: out.commitment().amount,
          height: expected,
          time,
          tx: h(out.transaction()),
          subaddress: out.subaddress().map_or(0, |s| s.address()),
          lock,
          spent: None,
        });
        new_outputs += 1;
      }

      for (image, tx) in spends {
        if let Some(&i) = owned_images.get(&image) {
          self.state.outputs[i].spent = Some(Spent { tx, height: Some(expected), since: expected });
        }
      }

      self.state.recent.push((expected, h(hash)));
      if self.state.recent.len() > RECENT_BLOCKS {
        let excess = self.state.recent.len() - RECENT_BLOCKS;
        self.state.recent.drain(.. excess);
      }
      self.state.next_height = expected + 1;
    }

    // Dépenses jamais confirmées : les sorties redeviennent disponibles.
    let now = self.state.next_height;
    for o in &mut self.state.outputs {
      if o.spent.as_ref().is_some_and(|s| s.height.is_none() && s.since + PENDING_TIMEOUT < now) {
        o.spent = None;
      }
    }

    Ok(SyncProgress { scanned: self.state.next_height, tip: tip + 1, done: end == tip, new_outputs })
  }

  /// Prépare une transaction. `amount = None` vide tout le solde disponible vers `dest`.
  pub async fn prepare_send<D: ProvidesBlockchainMeta + ProvidesDecoys + ProvidesFeeRates>(
    &self,
    rpc: &D,
    dest: &str,
    amount: Option<u64>,
    priority: FeePriority,
  ) -> Result<PreparedSend> {
    let address = MoneroAddress::from_str(self.state.net.network(), dest.trim())
      .map_err(|_| Error::BadAddress)?;
    if amount == Some(0) {
      return Err(Error::BadAmount);
    }

    let mut candidates: Vec<&Owned> =
      self.state.outputs.iter().filter(|o| self.spendable(o)).collect();
    let available: u64 = candidates.iter().fold(0u64, |acc, o| acc.saturating_add(o.amount));
    if candidates.is_empty() {
      return Err(Error::NotEnoughFunds { available: 0, needed: amount.unwrap_or(1) });
    }
    // Les plus grosses d'abord : moins d'entrées, donc transaction plus petite et moins liante.
    candidates.sort_by(|a, b| b.amount.cmp(&a.amount));

    let fee_rate = rpc.fee_rate(priority, MAX_FEE_PER_WEIGHT).await.map_err(node)?;
    let block_number = rpc.latest_block_number().await.map_err(node)?;

    let mut inputs: Vec<OutputWithDecoys> = vec![];
    let mut images: Vec<String> = vec![];
    let mut in_sum = 0u64;
    let mut remaining = candidates.into_iter();

    let read_output = |o: &Owned| {
      let bytes = hex::decode(&o.data).map_err(|_| Error::BadVault(t("sortie illisible", "unreadable output").into()))?;
      WalletOutput::read(&mut bytes.as_slice())
        .map_err(|_| Error::BadVault(t("sortie illisible", "unreadable output").into()))
    };

    let build = |inputs: &[OutputWithDecoys], pay: u64| {
      // Clé de vue sortante aléatoire par transaction (ne jamais la réutiliser).
      let mut ovk = Zeroizing::new([0u8; 32]);
      OsRng.fill_bytes(ovk.as_mut());
      SignableTransaction::new(
        RctType::ClsagBulletproofPlus,
        ovk,
        inputs.to_vec(),
        vec![(address, pay)],
        Change::new(self.keys.view_pair(), None),
        vec![],
        fee_rate,
      )
    };

    loop {
      // Ajoute des entrées jusqu'à couvrir le montant (ou toutes, pour un balayage).
      while inputs.len() < MAX_INPUTS && amount.map_or(true, |a| in_sum <= a) {
        let Some(o) = remaining.next() else { break };
        in_sum = in_sum.checked_add(o.amount).ok_or(Error::BadAmount)?;
        images.push(o.key_image.clone());
        inputs.push(
          OutputWithDecoys::new(&mut OsRng, rpc, RING_LEN, block_number, read_output(o)?)
            .await
            .map_err(node)?,
        );
      }

      // Pour un balayage, 1 unité permet de connaître les frais (indépendants des montants).
      match build(&inputs, amount.unwrap_or(1)) {
        Ok(tx) => {
          let fee = tx.necessary_fee();
          let Some(a) = amount else {
            let pay = in_sum.checked_sub(fee).filter(|p| *p > 0).ok_or(
              Error::NotEnoughFunds { available, needed: fee.saturating_add(1) },
            )?;
            let tx = build(&inputs, pay).map_err(|e| Error::Tx(e.to_string()))?;
            let fee = tx.necessary_fee();
            return Ok(PreparedSend { tx, dest: address.to_string(), amount: pay, fee, inputs: images });
          };
          return Ok(PreparedSend { tx, dest: address.to_string(), amount: a, fee, inputs: images });
        }
        Err(SendError::NotEnoughFunds { outputs, necessary_fee, .. }) => {
          let needed = outputs.saturating_add(necessary_fee.unwrap_or(0));
          if inputs.len() >= MAX_INPUTS {
            return Err(Error::Tx(format!(
              "{} ({MAX_INPUTS})",
              t(
                "trop de petites sorties : regroupez-les d'abord, nombre maximal d'entrées",
                "too many small outputs: consolidate them first, maximum inputs"
              )
            )));
          }
          // Les frais ne sont pas couverts : on ajoute une entrée et on recommence.
          let Some(o) = remaining.next() else {
            return Err(Error::NotEnoughFunds { available, needed });
          };
          in_sum = in_sum.checked_add(o.amount).ok_or(Error::BadAmount)?;
          images.push(o.key_image.clone());
          inputs.push(
            OutputWithDecoys::new(&mut OsRng, rpc, RING_LEN, block_number, read_output(o)?)
              .await
              .map_err(node)?,
          );
        }
        Err(e) => return Err(Error::Tx(e.to_string())),
      }
    }
  }

  /// Signe et diffuse. Les entrées sont marquées dépensées seulement si le nœud accepte.
  pub async fn commit_send<D: PublishTransaction>(
    &mut self,
    rpc: &D,
    prepared: PreparedSend,
  ) -> Result<String> {
    let PreparedSend { tx, dest, amount, fee, inputs } = prepared;
    // Refuse une préparation périmée (sortie dépensée entre-temps).
    let taken: HashSet<&String> = inputs.iter().collect();
    if self.state.outputs.iter().any(|o| taken.contains(&o.key_image) && o.spent.is_some()) {
      return Err(Error::Tx(t("une entrée a déjà été dépensée, recommencez l'envoi", "an input was already spent, please start the send again").into()));
    }
    let signed = tx.sign(&mut OsRng, self.keys.spend()).map_err(|e| Error::Tx(e.to_string()))?;
    let txid = h(signed.hash());
    rpc.publish_transaction(&signed).await.map_err(|e| Error::Tx(e.to_string()))?;

    let since = self.state.next_height;
    for o in &mut self.state.outputs {
      if taken.contains(&o.key_image) {
        o.spent = Some(Spent { tx: txid.clone(), height: None, since });
      }
    }
    self.state.sent.push(Sent { tx: txid.clone(), dest, amount, fee });
    Ok(txid)
  }

  /// Historique, du plus récent au plus ancien.
  pub fn history(&self) -> Vec<HistoryEntry> {
    #[derive(Default)]
    struct Acc {
      received: u64,
      spent: u64,
      height: Option<u64>,
      time: Option<u64>,
    }
    let mut by_tx: BTreeMap<&str, Acc> = BTreeMap::new();
    for o in &self.state.outputs {
      let a = by_tx.entry(&o.tx).or_default();
      a.received = a.received.saturating_add(o.amount);
      a.height = Some(o.height);
      a.time = Some(o.time);
      if let Some(s) = &o.spent {
        let a = by_tx.entry(&s.tx).or_default();
        a.spent = a.spent.saturating_add(o.amount);
        if a.height.is_none() {
          a.height = s.height;
        }
      }
    }
    let sent: HashMap<&str, &Sent> = self.state.sent.iter().map(|s| (s.tx.as_str(), s)).collect();
    let chain = self.state.next_height;

    let mut entries: Vec<HistoryEntry> = by_tx
      .into_iter()
      .map(|(tx, a)| {
        let record = sent.get(tx);
        let incoming = a.received >= a.spent;
        // Sortant : entrées − monnaie rendue = montant + frais. On isole le montant si on connaît
        // les frais (transaction faite par ce wallet).
        let net = a.received.abs_diff(a.spent);
        let amount = match record {
          Some(r) if !incoming => r.amount,
          _ => net,
        };
        HistoryEntry {
          tx: tx.to_owned(),
          amount,
          incoming,
          fee: record.map(|r| r.fee),
          dest: record.map(|r| r.dest.clone()),
          height: a.height,
          time: a.time,
          confirmations: a.height.map_or(0, |hh| chain.saturating_sub(hh)),
        }
      })
      .collect();
    entries.sort_by(|a, b| {
      b.height.unwrap_or(u64::MAX).cmp(&a.height.unwrap_or(u64::MAX)).then(a.tx.cmp(&b.tx))
    });
    entries
  }
}
