//! État du wallet : scan des blocs, solde, historique, construction et envoi de transactions.

use crate::i18n::t;
use core::future::Future;
use std::collections::{BTreeMap, HashMap, HashSet};

use rand_core::{OsRng, RngCore};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use curve25519_dalek::{EdwardsPoint, Scalar as DScalar};
use monero_daemon_rpc::{HttpTransport, MoneroDaemon};
use monero_wallet::{
  address::{MoneroAddress, SubaddressIndex},
  block::{Block, BlockHeader},
  extra::Extra,
  interface::prelude::*,
  ringct::RctType,
  send::{Change, SendError, SignableTransaction, TransactionKeys},
  transaction::{Input, Timelock, Transaction, TransactionPrefix},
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
/// Destinataires par transaction (le consensus limite à 16 sorties, monnaie rendue comprise).
pub const MAX_DESTS: usize = 15;
/// Verrou des sorties de minage (récompense de bloc, paiement P2Pool), en blocs.
const COINBASE_LOCK: u64 = 60;
/// Longueur maximale d'un libellé, d'une note ou d'un nom de contact.
const MAX_TEXT: usize = 200;
/// Nombre maximal de contacts, de libellés et de notes.
const MAX_ENTRIES: usize = 2_000;
/// Données de l'hôte (`Wallet::set_extra`) : nombre de clés et taille de chacune.
const MAX_EXTRAS: usize = 16;
const MAX_EXTRA: usize = 512 << 10;
/// Synchro verrouillée : dépenses gardées en mémoire au plus (64 octets chacune).
const WATCHER_MAX_SPENDS: usize = 400_000;

/// Transactions du mempool lues par appel à `sync_pool` (le nœud en sert 100 par requête) ; le
/// reste est lu aux appels suivants.
const POOL_BATCH: usize = 300;
/// Taille de mempool acceptée : au-delà, la liste annoncée par le nœud est refusée.
const POOL_MAX: usize = 100_000;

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
  /// Premier destinataire (seul champ des coffres antérieurs aux envois groupés).
  dest: String,
  /// Total envoyé, hors frais.
  amount: u64,
  fee: u64,
  /// Tous les destinataires, avec leur montant.
  #[serde(default)]
  dests: Vec<(String, u64)>,
  /// Clé(s) secrète(s) de la transaction, en hex : la preuve de paiement. Vide si inconnue.
  #[serde(default)]
  tx_key: String,
}

/// Entrée du carnet d'adresses.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Contact {
  pub name: String,
  pub address: String,
}

/// Clés d'un wallet en lecture seule (à la place de l'entropie).
#[derive(Serialize, Deserialize)]
struct WatchKeys {
  spend_pub: String,
  view: Zeroizing<String>,
}

#[derive(Serialize, Deserialize)]
struct State {
  version: u32,
  net: Net,
  /// Vide pour un wallet en lecture seule (voir `watch`).
  entropy: Zeroizing<String>,
  #[serde(default)]
  watch: Option<WatchKeys>,
  restore_height: u64,
  /// Prochain bloc à scanner.
  next_height: u64,
  recent: Vec<(u64, String)>,
  /// Nombre de sous-adresses générées (l'adresse principale est l'index 0).
  subaddresses: u32,
  outputs: Vec<Owned>,
  sent: Vec<Sent>,
  /// Libellés des adresses (index de sous-adresse → nom).
  #[serde(default)]
  labels: BTreeMap<u32, String>,
  /// Notes de l'utilisateur (transaction → texte).
  #[serde(default)]
  notes: BTreeMap<String, String>,
  #[serde(default)]
  contacts: Vec<Contact>,
  /// Lecture seule : images de clé reçues du wallet hors ligne (clé de sortie → image). Gardées
  /// à travers un rescan, elles permettent de reconnaître les dépenses.
  #[serde(default)]
  images: BTreeMap<String, String>,
  /// Données de l'hôte gardées dans le coffre chiffré (clé → texte) : ce qu'un programme du même
  /// compte ne doit pouvoir ni lire ni modifier en éditant un fichier (voir `Wallet::extra`).
  #[serde(default)]
  extras: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Balance {
  pub total: u64,
  pub unlocked: u64,
  /// Monnaie attendue de transactions envoyées mais pas encore minées.
  pub pending_out: u64,
  /// Paiements reçus vus dans le mempool, pas encore minés (hors du total).
  pub pending_in: u64,
}

/// Paiement reçu vu dans le mempool du nœud : affiché « en attente », jamais compté dans le solde
/// ni dépensable. Gardé en mémoire seulement, et relu à chaque `sync_pool`.
#[derive(Clone, Debug)]
struct PoolTx {
  hash: [u8; 32],
  amount: u64,
  subaddress: u32,
}

#[derive(Clone, Debug, Serialize)]
pub struct PoolProgress {
  /// Paiements en attente connus après cette lecture.
  pub pending: usize,
  /// Paiements découverts par cette lecture, et leur total en unités atomiques.
  pub new_txs: usize,
  pub received: u64,
}

/// Transactions en attente dans le mempool d'un nœud.
pub trait ProvidesPool: Sync {
  /// Identifiants de toutes les transactions du mempool.
  fn pool_hashes(&self) -> impl Send + Future<Output = Result<Vec<[u8; 32]>>>;
}

impl<T: HttpTransport> ProvidesPool for MoneroDaemon<T> {
  fn pool_hashes(&self) -> impl Send + Future<Output = Result<Vec<[u8; 32]>>> {
    async move {
      #[derive(Deserialize)]
      struct Response {
        status: String,
        /// Absent quand le mempool est vide.
        #[serde(default)]
        tx_hashes: Vec<String>,
      }
      let res = self.rpc_call("get_transaction_pool_hashes", None, POOL_MAX * 32).await.map_err(node)?;
      let res: Response = serde_json::from_str(&res).map_err(node)?;
      if res.status != "OK" {
        return Err(Error::Node(res.status.chars().filter(|c| !c.is_control()).take(80).collect()));
      }
      let unreadable = || Error::NodeMisbehaved(t("identifiant de transaction invalide", "invalid transaction id").into());
      res.tx_hashes.iter().map(|hash| hash32(hash).ok_or_else(unreadable)).collect()
    }
  }
}

#[derive(Clone, Debug, Serialize)]
pub struct SyncProgress {
  pub scanned: u64,
  pub tip: u64,
  pub done: bool,
  pub new_outputs: usize,
  /// Unités atomiques reçues dans ce lot, monnaie rendue de nos propres envois exclue.
  pub received: u64,
}

#[derive(Clone, Debug, Serialize)]
pub struct HistoryEntry {
  pub tx: String,
  /// Montant net en unités atomiques ; `incoming` donne le sens.
  pub amount: u64,
  pub incoming: bool,
  pub fee: Option<u64>,
  pub dest: Option<String>,
  /// Tous les destinataires d'un envoi fait par ce wallet.
  pub dests: Vec<(String, u64)>,
  pub height: Option<u64>,
  pub time: Option<u64>,
  pub confirmations: u64,
  /// Récompense de minage (bloc trouvé ou paiement P2Pool).
  pub coinbase: bool,
  /// Sous-adresse qui a reçu le paiement (0 : adresse principale).
  pub subaddress: Option<u32>,
  pub note: Option<String>,
  /// Une preuve de paiement (clé de transaction) est disponible.
  pub has_proof: bool,
}

/// Ce dont un signataire a besoin pour reconstruire la transaction lui-même.
struct Parts {
  inputs: Vec<OutputWithDecoys>,
  payments: Vec<(MoneroAddress, u64)>,
  fee_rate: FeeRate,
}

/// Transaction prête à signer : les frais sont connus, rien n'a encore été diffusé.
pub struct PreparedSend {
  tx: SignableTransaction,
  pub dests: Vec<(String, u64)>,
  /// Total envoyé, hors frais.
  pub amount: u64,
  pub fee: u64,
  inputs: Vec<String>,
  tx_key: Zeroizing<String>,
  parts: Parts,
}

/// Transaction reçue d'un wallet en lecture seule et reconstruite ici, prête à signer hors ligne.
/// Les montants affichés viennent de cette reconstruction, pas de ce qu'annonce le fichier.
pub struct OfflineSend {
  tx: SignableTransaction,
  pub dests: Vec<(String, u64)>,
  pub amount: u64,
  pub fee: u64,
  /// Monnaie rendue à ce wallet.
  pub change: u64,
  /// (clé de sortie, image de clé) de chaque entrée.
  images: Vec<(String, String)>,
  tx_key: Zeroizing<String>,
}

#[derive(Serialize, Deserialize)]
struct UnsignedFile {
  metalxmr_unsigned: u32,
  net: Net,
  inputs: Vec<String>,
  payments: Vec<(String, u64)>,
  fee_rate: String,
}

#[derive(Serialize, Deserialize)]
struct SignedFile {
  metalxmr_signed: u32,
  net: Net,
  tx: String,
  txid: String,
  images: Vec<(String, String)>,
  dests: Vec<(String, u64)>,
  fee: u64,
}

#[derive(Serialize, Deserialize)]
struct OutputsFile {
  metalxmr_outputs: u32,
  net: Net,
  outputs: Vec<String>,
}

#[derive(Serialize, Deserialize)]
struct KeyImagesFile {
  metalxmr_key_images: u32,
  net: Net,
  images: Vec<(String, String)>,
}

#[derive(Serialize, Deserialize)]
struct ViewOnlyFile {
  metalxmr_view_only: u32,
  net: Net,
  address: String,
  view_key: Zeroizing<String>,
  restore_height: u64,
  subaddresses: u32,
}

/// Vérification de la preuve de travail d'un bloc, fournie par l'hôte (RandomX côté app native).
///
/// Le cœur ne l'appelle que pour les blocs qui comptent : ceux qui contiennent un paiement pour
/// ce wallet, et un bloc tiré au hasard par lot.
pub trait PowCheck: Sync {
  /// `blob` : le bloc sérialisé pour le hachage (`Block::serialize_pow_hash`).
  fn check(&self, height: u64, blob: &[u8]) -> impl Send + Future<Output = core::result::Result<(), String>>;
}

/// Aucune vérification (extension navigateur, réseaux d'essai).
pub struct NoPow;

impl PowCheck for NoPow {
  fn check(&self, _height: u64, _blob: &[u8]) -> impl Send + Future<Output = core::result::Result<(), String>> {
    async { Ok(()) }
  }
}

/// Ce qu'un bloc apprend au wallet.
struct Facts {
  height: u64,
  hash: [u8; 32],
  prev: [u8; 32],
  time: u64,
  outputs: Vec<WalletOutput>,
  /// (image de clé dépensée, transaction qui la dépense).
  spends: Vec<([u8; 32], [u8; 32])>,
}

pub struct Wallet {
  state: State,
  keys: Keys,
  scanner: Scanner,
  sealer: Sealer,
  /// Paiements reçus en attente dans le mempool (voir `sync_pool`).
  pool: Vec<PoolTx>,
  /// Transactions du mempool déjà lues : elles ne sont pas redemandées au nœud.
  pool_seen: HashSet<[u8; 32]>,
}

/// Synchronisation pendant que le wallet est verrouillé.
///
/// Ne garde que la clé de vue (dans le scanner) : ni la clé de dépense, ni la clé du coffre. Il
/// continue de lire la chaîne et met de côté ce qui concerne le wallet ; au déverrouillage,
/// `Wallet::absorb` rejoue ces blocs, comme s'ils venaient d'être scannés. Rien n'est écrit sur
/// disque entre-temps.
pub struct Watcher {
  net: Net,
  address: String,
  scanner: Scanner,
  /// Hauteur du wallet au verrouillage : `absorb` exige de la retrouver telle quelle.
  start: u64,
  next: u64,
  recent: Vec<(u64, String)>,
  /// Images de clé des sorties connues du wallet : seules leurs dépenses sont retenues…
  own_images: HashSet<[u8; 32]>,
  /// … jusqu'à ce qu'une nouvelle sortie arrive : son image demande la clé de dépense, donc
  /// toutes les dépenses des blocs suivants sont gardées pour être triées au déverrouillage.
  keep_all: bool,
  /// Transactions envoyées par ce wallet : leur monnaie rendue n'est pas un paiement reçu.
  own_txs: HashSet<[u8; 32]>,
  facts: Vec<Facts>,
  spends_kept: usize,
  /// La chaîne a été réorganisée sous `start`, ou la mémoire allouée est pleine : le wallet
  /// reprendra lui-même au déverrouillage.
  stopped: bool,
}

fn h(bytes: impl AsRef<[u8]>) -> String {
  hex::encode(bytes)
}

fn node<E: core::fmt::Display>(e: E) -> Error {
  Error::Node(e.to_string())
}

fn hash32(text: &str) -> Option<[u8; 32]> {
  let mut out = [0u8; 32];
  hex::decode_to_slice(text, &mut out).ok()?;
  Some(out)
}

fn bad_file() -> Error {
  Error::BadFile(t("ce n'est pas le fichier attendu", "this is not the expected file").into())
}

/// Texte libre de l'utilisateur (libellé, note, nom) : une ligne, longueur bornée.
/// Adresse valide pour ce réseau, sous sa forme canonique.
pub fn check_address(net: Net, address: &str) -> Result<String> {
  MoneroAddress::from_str(net.network(), address.trim()).map(|a| a.to_string()).map_err(|_| Error::BadAddress)
}

fn clean_text(text: &str) -> String {
  text.chars().filter(|c| !c.is_control()).take(MAX_TEXT).collect::<String>().trim().to_owned()
}

fn read_output(data: &str) -> Result<WalletOutput> {
  let unreadable = || Error::BadVault(t("sortie illisible", "unreadable output").into());
  let bytes = hex::decode(data).map_err(|_| unreadable())?;
  WalletOutput::read(&mut bytes.as_slice()).map_err(|_| unreadable())
}

/// Identifiant d'une sortie dont l'image de clé n'est pas connue (lecture seule).
fn placeholder_image(output_key: &str) -> String {
  format!("watch:{output_key}")
}

fn register_subaddresses(scanner: &mut Scanner, count: u32) {
  for i in 1 ..= count.saturating_add(SUBADDRESS_LOOKAHEAD) {
    scanner.register_subaddress(SubaddressIndex::new(0, i).expect("index non nul"));
  }
}

/// Clé(s) secrète(s) d'une transaction, au format du wallet officiel (`get_tx_key`) : la clé
/// principale, suivie des clés additionnelles quand la transaction en utilise.
fn tx_key_hex(ovk: &Zeroizing<[u8; 32]>, inputs: &[OutputWithDecoys], payments: &[(MoneroAddress, u64)]) -> Zeroizing<String> {
  let mut keys = TransactionKeys::new(ovk, inputs.iter().map(|i| (i.key(), i.commitment().commit())).collect());
  let mut next = || Zeroizing::new(h(<[u8; 32]>::from(*keys.next().expect("suite sans fin"))));
  let mut out = Zeroizing::new(String::new());
  out.push_str(&next());
  // Mêmes règles que le constructeur : clés additionnelles dès qu'un destinataire est une
  // sous-adresse, sauf dans une transaction à deux sorties (un paiement + la monnaie rendue).
  let outputs = payments.len() + 1;
  if payments.iter().any(|(a, _)| a.is_subaddress()) && outputs != 2 {
    for _ in 0 .. outputs {
      out.push_str(&next());
    }
  }
  out
}

/// Vrai si `tx_key` est bien la clé de la transaction signée : sa clé publique figure dans
/// `extra`. Une clé qui ne se vérifie pas n'est pas enregistrée comme preuve.
fn tx_key_matches(signed: &Transaction, tx_key: &str, payments: &[(MoneroAddress, u64)]) -> bool {
  let Some(secret) = tx_key.get(.. 64).and_then(hash32) else { return false };
  let Some(secret) = Option::<DScalar>::from(DScalar::from_canonical_bytes(secret)) else { return false };
  let Ok(extra) = Extra::read(&mut signed.prefix().extra.as_slice()) else { return false };
  let Some((keys, _)) = extra.keys() else { return false };
  let Some(public) = keys.first() else { return false };
  let public = public.compress().to_bytes();
  // r·G, ou r·D quand l'unique destinataire est une sous-adresse de clé de dépense D.
  let mut candidates = vec![EdwardsPoint::mul_base(&secret)];
  candidates.extend(payments.iter().filter(|(a, _)| a.is_subaddress()).map(|(a, _)| secret * a.spend().into()));
  candidates.iter().any(|c| c.compress().to_bytes() == public)
}

/// Lit `max_blocks` blocs au plus à partir de `next`. Renvoie la hauteur du dernier bloc du nœud
/// et ce que chaque bloc contient pour ce scanner (vide si le nœud est en retard).
async fn fetch<D, P>(scanner: &mut Scanner, rpc: &D, pow: &P, next: u64, max_blocks: u64) -> Result<(u64, Vec<Facts>)>
where
  D: ProvidesBlockchainMeta + ProvidesScannableBlocks,
  P: PowCheck,
{
  let tip = rpc.latest_block_number().await.map_err(node)? as u64;
  if next > tip {
    return Ok((tip, vec![]));
  }
  let end = tip.min(next + max_blocks.max(1) - 1);
  let blocks = rpc.contiguous_scannable_blocks(next as usize ..= end as usize).await.map_err(node)?;
  if blocks.len() as u64 != end - next + 1 {
    return Err(Error::NodeMisbehaved(t("nombre de blocs inattendu", "unexpected number of blocks").into()));
  }
  // Un bloc du lot est vérifié au hasard, en plus de ceux qui portent un paiement.
  let sampled = next + OsRng.next_u64() % (end - next + 1);

  let mut facts = Vec::with_capacity(blocks.len());
  for (expected, block) in (next ..).zip(blocks) {
    if block.block.number() as u64 != expected {
      return Err(Error::NodeMisbehaved(t("numéro de bloc inattendu", "unexpected block number").into()));
    }
    let hash = block.block.hash();
    let prev = block.block.header.previous;
    let time = block.block.header.timestamp;
    let blob = block.block.serialize_pow_hash();
    let mut spends = vec![];
    for (tx, tx_hash) in block.transactions.iter().zip(&block.block.transactions) {
      for input in &tx.prefix().inputs {
        if let Input::ToKey { key_image, .. } = input {
          spends.push((key_image.to_bytes(), *tx_hash));
        }
      }
    }
    let outputs = scanner.scan(block).map_err(|e| Error::NodeMisbehaved(e.to_string()))?.ignore_additional_timelock();
    if !outputs.is_empty() || expected == sampled {
      pow.check(expected, &blob).await.map_err(Error::NodeMisbehaved)?;
    }
    facts.push(Facts { height: expected, hash, prev, time, outputs, spends });
  }
  Ok((tip, facts))
}

impl Wallet {
  fn build(state: State, sealer: Sealer) -> Result<Self> {
    let keys = match &state.watch {
      Some(watch) => Keys::from_view(&watch.spend_pub, &watch.view)
        .map_err(|_| Error::BadVault(t("clés de lecture illisibles", "unreadable view keys").into()))?,
      None => {
        let mut entropy = Zeroizing::new([0u8; 32]);
        hex::decode_to_slice(state.entropy.as_str(), entropy.as_mut())
          .map_err(|_| Error::BadVault(t("entropie illisible", "unreadable entropy").into()))?;
        Keys::from_entropy(entropy)
      }
    };
    let mut scanner = Scanner::new(keys.view_pair());
    register_subaddresses(&mut scanner, state.subaddresses);
    Ok(Wallet { state, keys, scanner, sealer, pool: vec![], pool_seen: HashSet::new() })
  }

  fn fresh(keys: Keys, net: Net, password: &str, restore_height: u64) -> Result<Self> {
    crate::vault::check_new_password(password)?;
    let state = State {
      version: 1,
      net,
      entropy: Zeroizing::new(keys.entropy().map(|e| h(e.as_slice())).unwrap_or_default()),
      watch: keys.is_view_only().then(|| WatchKeys { spend_pub: keys.spend_pub_hex(), view: keys.view_hex() }),
      restore_height,
      next_height: restore_height,
      recent: vec![],
      subaddresses: 0,
      outputs: vec![],
      sent: vec![],
      labels: BTreeMap::new(),
      notes: BTreeMap::new(),
      contacts: vec![],
      images: BTreeMap::new(),
      extras: BTreeMap::new(),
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

  /// Wallet dérivé de celui-ci (voir `Keys::child`), sur le même réseau.
  pub fn child(&self, label: &str, password: &str, restore_height: u64) -> Result<Self> {
    Self::fresh(self.keys.child(label)?, self.state.net, password, restore_height)
  }

  /// Les mêmes clés sur un autre réseau : la même phrase secrète y donne un wallet distinct,
  /// avec ses propres adresses.
  pub fn on_net(&self, net: Net, password: &str, restore_height: u64) -> Result<Self> {
    let entropy = self.keys.entropy().ok_or(Error::ViewOnly)?;
    Self::fresh(Keys::from_entropy(entropy.clone()), net, password, restore_height)
  }

  /// Wallet en lecture seule, à partir de l'adresse principale et de la clé de vue secrète.
  pub fn restore_view_only(net: Net, address: &str, view_key: &str, password: &str, restore_height: u64) -> Result<Self> {
    Self::fresh(Keys::from_address_and_view(net, address, view_key)?, net, password, restore_height)
  }

  /// Lecture seule à partir du fichier produit par `view_only_export`.
  pub fn restore_view_only_file(net: Net, file: &str, password: &str) -> Result<Self> {
    let file: ViewOnlyFile = serde_json::from_str(file).map_err(|_| bad_file())?;
    if file.metalxmr_view_only != 1 {
      return Err(bad_file());
    }
    if file.net != net {
      return Err(Error::BadAddress);
    }
    let mut wallet = Self::restore_view_only(net, &file.address, &file.view_key, password, file.restore_height)?;
    for _ in 0 .. file.subaddresses.min(100_000) {
      wallet.new_subaddress();
    }
    Ok(wallet)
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

  pub fn is_view_only(&self) -> bool {
    self.keys.is_view_only()
  }

  pub fn mnemonic(&self) -> Result<Zeroizing<String>> {
    self.keys.mnemonic().ok_or(Error::ViewOnly)
  }

  /// Fichier à donner à un autre appareil pour qu'il suive ce wallet en lecture seule. Contient
  /// la clé de vue secrète : qui l'a voit tous les paiements reçus, sans pouvoir dépenser.
  pub fn view_only_export(&self) -> Zeroizing<String> {
    let file = ViewOnlyFile {
      metalxmr_view_only: 1,
      net: self.state.net,
      address: self.primary_address(),
      view_key: self.keys.view_hex(),
      restore_height: self.state.restore_height,
      subaddresses: self.state.subaddresses,
    };
    Zeroizing::new(serde_json::to_string(&file).expect("sérialisation d'une structure simple"))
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

  // Libellés, notes, carnet d'adresses : gardés dans le coffre chiffré.

  pub fn label(&self, index: u32) -> Option<&str> {
    self.state.labels.get(&index).map(String::as_str)
  }

  /// Nomme une adresse de réception (texte vide : retire le libellé).
  pub fn set_label(&mut self, index: u32, label: &str) -> Result<()> {
    if index > self.state.subaddresses {
      return Err(Error::BadAddress);
    }
    let label = clean_text(label);
    if label.is_empty() {
      self.state.labels.remove(&index);
    } else {
      self.state.labels.insert(index, label);
    }
    Ok(())
  }

  /// Note personnelle sur une transaction (texte vide : retire la note).
  pub fn set_note(&mut self, tx: &str, note: &str) -> Result<()> {
    let tx = hash32(tx).map(h).ok_or_else(|| Error::Tx(t("identifiant de transaction invalide", "invalid transaction id").into()))?;
    let note = clean_text(note);
    if note.is_empty() {
      self.state.notes.remove(&tx);
    } else if self.state.notes.len() >= MAX_ENTRIES && !self.state.notes.contains_key(&tx) {
      return Err(Error::Tx(t("trop de notes", "too many notes").into()));
    } else {
      self.state.notes.insert(tx, note);
    }
    Ok(())
  }

  // Données de l'hôte : le cœur les garde sans les interpréter.

  pub fn extra(&self, key: &str) -> Option<&str> {
    self.state.extras.get(key).map(String::as_str)
  }

  /// Enregistre (ou retire, avec `None`) une donnée de l'hôte. Bornée : quelques clés, chacune
  /// d'au plus `MAX_EXTRA` octets.
  pub fn set_extra(&mut self, key: &str, value: Option<String>) -> Result<()> {
    match value {
      None => {
        self.state.extras.remove(key);
      }
      Some(value) => {
        let full = self.state.extras.len() >= MAX_EXTRAS && !self.state.extras.contains_key(key);
        if full || key.len() > 64 || value.len() > MAX_EXTRA {
          return Err(Error::BadFile(t("donnée trop grande pour le coffre", "data too large for the vault").into()));
        }
        self.state.extras.insert(key.to_owned(), value);
      }
    }
    Ok(())
  }

  pub fn contacts(&self) -> &[Contact] {
    &self.state.contacts
  }

  /// Ajoute un contact, ou le renomme si l'adresse est déjà connue.
  pub fn save_contact(&mut self, name: &str, address: &str) -> Result<()> {
    let address = MoneroAddress::from_str(self.state.net.network(), address.trim()).map_err(|_| Error::BadAddress)?.to_string();
    let name = clean_text(name);
    if name.is_empty() {
      return Err(Error::BadFile(t("nom du contact vide", "empty contact name").into()));
    }
    let full = self.state.contacts.len() >= MAX_ENTRIES;
    match self.state.contacts.iter_mut().find(|c| c.address == address) {
      Some(existing) => existing.name = name,
      None if full => return Err(Error::BadFile(t("carnet d'adresses plein", "address book is full").into())),
      None => self.state.contacts.push(Contact { name, address }),
    }
    self.state.contacts.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    Ok(())
  }

  pub fn delete_contact(&mut self, address: &str) {
    self.state.contacts.retain(|c| c.address != address.trim());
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
    let pending_in = self.pending_pool().fold(0u64, |acc, p| acc.saturating_add(p.amount));
    let mut b = Balance { total: 0, unlocked: 0, pending_out: 0, pending_in };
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

  /// Transactions envoyées par ce wallet (leur monnaie rendue n'est pas un paiement reçu).
  fn own_txs(&self) -> HashSet<[u8; 32]> {
    let sent = self.state.sent.iter().map(|s| s.tx.as_str());
    let spent = self.state.outputs.iter().filter_map(|o| o.spent.as_ref()).map(|s| s.tx.as_str());
    sent.chain(spent).filter_map(hash32).collect()
  }

  /// Enregistre ce qu'un bloc contient. `None` : le bloc ne suit pas celui que nous avions
  /// scanné (réorganisation), le wallet a reculé et rien n'a été enregistré.
  fn apply(&mut self, facts: Facts, owned_images: &mut HashMap<String, usize>) -> Option<usize> {
    let expected = facts.height;
    if let Some((_, known)) = self.state.recent.iter().find(|(n, _)| *n + 1 == expected) {
      if *known != h(facts.prev) {
        self.rewind(expected.saturating_sub(REORG_REWIND));
        return None;
      }
    }

    let mut new_outputs = 0;
    for out in facts.outputs {
      let output_key = h(out.key().compress().to_bytes());
      let key_image = match self.keys.key_image(out.key(), out.key_offset()) {
        Some(image) => h(image),
        // Lecture seule : l'image vient du wallet hors ligne, si elle a été importée.
        None => self.state.images.get(&output_key).cloned().unwrap_or_else(|| placeholder_image(&output_key)),
      };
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
        time: facts.time,
        tx: h(out.transaction()),
        subaddress: out.subaddress().map_or(0, |s| s.address()),
        lock,
        spent: None,
      });
      new_outputs += 1;
    }

    for (image, tx) in facts.spends {
      if let Some(&i) = owned_images.get(&h(image)) {
        self.state.outputs[i].spent = Some(Spent { tx: h(tx), height: Some(expected), since: expected });
      }
    }

    self.state.recent.push((expected, h(facts.hash)));
    if self.state.recent.len() > RECENT_BLOCKS {
      let excess = self.state.recent.len() - RECENT_BLOCKS;
      self.state.recent.drain(.. excess);
    }
    self.state.next_height = expected + 1;
    Some(new_outputs)
  }

  /// Dépenses jamais confirmées : les sorties redeviennent disponibles.
  fn expire_pending(&mut self) {
    let now = self.state.next_height;
    for o in &mut self.state.outputs {
      if o.spent.as_ref().is_some_and(|s| s.height.is_none() && s.since + PENDING_TIMEOUT < now) {
        o.spent = None;
      }
    }
  }

  fn owned_images(&self) -> HashMap<String, usize> {
    self.state.outputs.iter().enumerate().map(|(i, o)| (o.key_image.clone(), i)).collect()
  }

  /// Scanne au plus `max_blocks` blocs. À rappeler jusqu'à `done`.
  pub async fn sync<D: ProvidesBlockchainMeta + ProvidesScannableBlocks>(
    &mut self,
    rpc: &D,
    max_blocks: u64,
  ) -> Result<SyncProgress> {
    self.sync_checked(rpc, &NoPow, max_blocks).await
  }

  /// Comme `sync`, en vérifiant la preuve de travail des blocs qui portent un paiement.
  pub async fn sync_checked<D: ProvidesBlockchainMeta + ProvidesScannableBlocks, P: PowCheck>(
    &mut self,
    rpc: &D,
    pow: &P,
    max_blocks: u64,
  ) -> Result<SyncProgress> {
    let next = self.state.next_height;
    // Rien n'est modifié avant la fin des appels au nœud : abandonner ce futur à un point
    // d'attente laisse le wallet intact.
    let (tip, facts) = fetch(&mut self.scanner, rpc, pow, next, max_blocks).await?;
    if next > tip {
      // Le nœud est en retard (ou sur une chaîne plus courte) : on attend sans rien toucher.
      return Ok(SyncProgress { scanned: next, tip: tip + 1, done: true, new_outputs: 0, received: 0 });
    }

    let own_txs = self.own_txs();
    let mut owned_images = self.owned_images();
    let mut new_outputs = 0;
    let mut received = 0u64;
    for block in facts {
      let incoming: u64 = block
        .outputs
        .iter()
        .filter(|o| !own_txs.contains(&o.transaction()))
        .fold(0u64, |acc, o| acc.saturating_add(o.commitment().amount));
      match self.apply(block, &mut owned_images) {
        Some(found) => {
          new_outputs += found;
          if found > 0 {
            received = received.saturating_add(incoming);
          }
        }
        // Réorganisation : le wallet a reculé, le prochain appel reprend de là.
        None => {
          return Ok(SyncProgress { scanned: self.state.next_height, tip: tip + 1, done: false, new_outputs, received });
        }
      }
    }
    self.expire_pending();
    let done = self.state.next_height > tip;
    Ok(SyncProgress { scanned: self.state.next_height, tip: tip + 1, done, new_outputs, received })
  }

  /// Paiements du mempool qui ne sont pas encore sur la chaîne scannée.
  fn pending_pool(&self) -> impl Iterator<Item = &PoolTx> {
    let mined: HashSet<[u8; 32]> = self.state.outputs.iter().filter_map(|o| hash32(&o.tx)).collect();
    self.pool.iter().filter(move |p| !mined.contains(&p.hash))
  }

  /// Lit le mempool du nœud et retient les paiements destinés à ce wallet : ils apparaissent
  /// dans l'historique sans hauteur (« en attente ») et dans `Balance::pending_in`, jusqu'à être
  /// minés ou retirés du mempool. À appeler une fois le wallet à jour (`sync` terminé).
  ///
  /// Rien de ce qui est lu ici n'est enregistré dans le coffre ni compté dans le solde : un nœud
  /// menteur peut au pire afficher, ou cacher, un paiement en attente.
  ///
  /// Vie privée : toutes les transactions du mempool sont demandées au nœud, pas seulement les
  /// nôtres. Il ne peut donc pas en déduire lesquelles nous concernent.
  pub async fn sync_pool<D: ProvidesPool + ProvidesTransactions>(&mut self, rpc: &D) -> Result<PoolProgress> {
    let hashes = rpc.pool_hashes().await?;
    if hashes.len() > POOL_MAX {
      return Err(Error::NodeMisbehaved(t("mempool démesuré", "oversized mempool").into()));
    }
    let current: HashSet<[u8; 32]> = hashes.iter().copied().collect();
    let mut asked = HashSet::new();
    let fresh: Vec<[u8; 32]> =
      hashes.into_iter().filter(|hash| !self.pool_seen.contains(hash) && asked.insert(*hash)).take(POOL_BATCH).collect();
    let txs = if fresh.is_empty() {
      vec![]
    } else {
      match rpc.pruned_transactions(&fresh).await {
        Ok(txs) => txs,
        // Une transaction a quitté le mempool entre les deux appels : on relira au prochain tour.
        Err(TransactionsError::TransactionNotFound) => {
          return Ok(PoolProgress { pending: self.pending_pool().count(), new_txs: 0, received: 0 });
        }
        Err(e) => return Err(node(e)),
      }
    };
    if txs.len() != fresh.len() {
      return Err(Error::NodeMisbehaved(t("nombre de transactions inattendu", "unexpected number of transactions").into()));
    }
    // Plus aucun appel au nœud à partir d'ici : abandonner ce futur avant laisse le wallet intact.

    // Le scanner lit des blocs : les transactions du mempool lui sont présentées dans un bloc
    // factice (transaction de minage vide, index de sortie sans objet puisque rien n'est gardé).
    let miner = Transaction::V2 {
      prefix: TransactionPrefix { additional_timelock: Timelock::None, inputs: vec![Input::Gen(0)], outputs: vec![], extra: vec![] },
      proofs: None,
    };
    let header = BlockHeader { hardfork_version: 16, hardfork_signal: 16, timestamp: 0, previous: [0; 32], nonce: 0 };
    let block = Block::new(header, miner, fresh.clone()).expect("transaction de minage à une entrée");
    let outputs = self
      .scanner
      .scan(ScannableBlock { block, transactions: txs, output_index_for_first_ringct_output: Some(0) })
      .map_err(|e| Error::NodeMisbehaved(e.to_string()))?
      .ignore_additional_timelock();

    self.pool.retain(|p| current.contains(&p.hash));
    self.pool_seen.retain(|hash| current.contains(hash));
    self.pool_seen.extend(fresh);

    // Notre propre monnaie rendue n'est pas un paiement reçu ; une sortie déjà possédée (même
    // image de clé, « burning bug ») ne compte pas deux fois.
    let own_txs = self.own_txs();
    let owned_images = self.owned_images();
    let (mut new_txs, mut received) = (0, 0u64);
    for out in outputs {
      let hash = out.transaction();
      if own_txs.contains(&hash) {
        continue;
      }
      if self.keys.key_image(out.key(), out.key_offset()).is_some_and(|image| owned_images.contains_key(&h(image))) {
        continue;
      }
      let amount = out.commitment().amount;
      received = received.saturating_add(amount);
      match self.pool.iter_mut().find(|p| p.hash == hash) {
        Some(known) => known.amount = known.amount.saturating_add(amount),
        None => {
          new_txs += 1;
          self.pool.push(PoolTx { hash, amount, subaddress: out.subaddress().map_or(0, |s| s.address()) });
        }
      }
    }
    Ok(PoolProgress { pending: self.pending_pool().count(), new_txs, received })
  }

  /// Prépare la synchronisation pendant le verrouillage (voir `Watcher`).
  pub fn watcher(&self) -> Watcher {
    let mut scanner = Scanner::new(self.keys.view_pair());
    register_subaddresses(&mut scanner, self.state.subaddresses);
    Watcher {
      net: self.state.net,
      address: self.primary_address(),
      scanner,
      start: self.state.next_height,
      next: self.state.next_height,
      recent: self.state.recent.clone(),
      own_images: self.state.outputs.iter().filter_map(|o| hash32(&o.key_image)).collect(),
      keep_all: false,
      own_txs: self.own_txs(),
      facts: vec![],
      spends_kept: 0,
      stopped: false,
    }
  }

  /// Rejoue ce que `watcher` a lu pendant le verrouillage. Renvoie le nombre de nouvelles
  /// sorties, ou `None` si ce n'est pas la suite de ce wallet (il reprendra alors par `sync`).
  pub fn absorb(&mut self, watcher: Watcher) -> Option<usize> {
    if watcher.net != self.state.net ||
      watcher.address != self.primary_address() ||
      watcher.start != self.state.next_height ||
      watcher.next < watcher.start
    {
      return None;
    }
    let mut owned_images = self.owned_images();
    let mut new_outputs = 0;
    for block in watcher.facts {
      // Le premier bloc est vérifié contre le dernier bloc scanné par le wallet ; un désaccord
      // (réorganisation) le fait reculer, et le reste est relu par `sync`.
      new_outputs += self.apply(block, &mut owned_images)?;
    }
    // `apply` n'a vu que les blocs qui concernent le wallet : la position et les derniers blocs
    // sont ceux du scan complet fait par `watcher`.
    self.state.recent = watcher.recent;
    self.state.next_height = watcher.next;
    self.expire_pending();
    Some(new_outputs)
  }

  /// Prépare une transaction vers un ou plusieurs destinataires. Un montant `None` (un seul
  /// destinataire) vide tout le solde disponible vers lui.
  pub async fn prepare_send<D: ProvidesBlockchainMeta + ProvidesDecoys + ProvidesFeeRates>(
    &self,
    rpc: &D,
    dests: &[(String, Option<u64>)],
    priority: FeePriority,
  ) -> Result<PreparedSend> {
    if dests.is_empty() || dests.len() > MAX_DESTS {
      return Err(Error::Tx(format!("{} {MAX_DESTS}", t("nombre de destinataires : de 1 à", "number of recipients: from 1 to"))));
    }
    let sweep = dests.iter().any(|(_, a)| a.is_none());
    if sweep && dests.len() != 1 {
      return Err(Error::Tx(t("« tout envoyer » n'accepte qu'un seul destinataire", "“send all” takes a single recipient").into()));
    }
    let mut addresses = Vec::with_capacity(dests.len());
    let mut fixed: Vec<u64> = Vec::with_capacity(dests.len());
    for (dest, amount) in dests {
      addresses.push(MoneroAddress::from_str(self.state.net.network(), dest.trim()).map_err(|_| Error::BadAddress)?);
      if *amount == Some(0) {
        return Err(Error::BadAmount);
      }
      fixed.push(amount.unwrap_or(0));
    }
    // Total à envoyer, ou `None` pour un balayage.
    let amount: Option<u64> = if sweep {
      None
    } else {
      Some(fixed.iter().try_fold(0u64, |acc, a| acc.checked_add(*a)).ok_or(Error::BadAmount)?)
    };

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

    let payments = |sweep_amount: u64| -> Vec<(MoneroAddress, u64)> {
      addresses.iter().zip(&fixed).map(|(a, f)| (*a, if sweep { sweep_amount } else { *f })).collect()
    };
    let build = |inputs: &[OutputWithDecoys], payments: Vec<(MoneroAddress, u64)>| {
      // Clé de vue sortante aléatoire par transaction (ne jamais la réutiliser).
      let mut ovk = Zeroizing::new([0u8; 32]);
      OsRng.fill_bytes(ovk.as_mut());
      let tx_key = tx_key_hex(&ovk, inputs, &payments);
      SignableTransaction::new(
        RctType::ClsagBulletproofPlus,
        ovk,
        inputs.to_vec(),
        payments,
        Change::new(self.keys.view_pair(), None),
        vec![],
        fee_rate,
      )
      .map(|tx| (tx, tx_key))
    };
    let finish = |tx: SignableTransaction, tx_key: Zeroizing<String>, inputs: Vec<OutputWithDecoys>, images: Vec<String>, payments: Vec<(MoneroAddress, u64)>| {
      let fee = tx.necessary_fee();
      let dests: Vec<(String, u64)> = payments.iter().map(|(a, v)| (a.to_string(), *v)).collect();
      let amount = dests.iter().fold(0u64, |acc, (_, v)| acc.saturating_add(*v));
      PreparedSend { tx, dests, amount, fee, inputs: images, tx_key, parts: Parts { inputs, payments, fee_rate } }
    };

    loop {
      // Ajoute des entrées jusqu'à couvrir le montant (ou toutes, pour un balayage).
      while inputs.len() < MAX_INPUTS && amount.map_or(true, |a| in_sum <= a) {
        let Some(o) = remaining.next() else { break };
        in_sum = in_sum.checked_add(o.amount).ok_or(Error::BadAmount)?;
        images.push(o.key_image.clone());
        inputs.push(
          OutputWithDecoys::new(&mut OsRng, rpc, RING_LEN, block_number, read_output(&o.data)?)
            .await
            .map_err(node)?,
        );
      }

      // Pour un balayage, 1 unité permet de connaître les frais (indépendants des montants).
      match build(&inputs, payments(1)) {
        Ok((tx, tx_key)) => {
          if !sweep {
            return Ok(finish(tx, tx_key, inputs, images, payments(0)));
          }
          let fee = tx.necessary_fee();
          let pay = in_sum.checked_sub(fee).filter(|p| *p > 0).ok_or(
            Error::NotEnoughFunds { available, needed: fee.saturating_add(1) },
          )?;
          let (tx, tx_key) = build(&inputs, payments(pay)).map_err(|e| Error::Tx(e.to_string()))?;
          return Ok(finish(tx, tx_key, inputs, images, payments(pay)));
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
            OutputWithDecoys::new(&mut OsRng, rpc, RING_LEN, block_number, read_output(&o.data)?)
              .await
              .map_err(node)?,
          );
        }
        Err(e) => return Err(Error::Tx(e.to_string())),
      }
    }
  }

  fn record_sent(&mut self, txid: &str, dests: Vec<(String, u64)>, amount: u64, fee: u64, tx_key: String) {
    let dest = dests.first().map(|(d, _)| d.clone()).unwrap_or_default();
    self.state.sent.push(Sent { tx: txid.to_owned(), dest, amount, fee, dests, tx_key });
  }

  /// Signe et diffuse. Les entrées sont marquées dépensées seulement si le nœud accepte.
  pub async fn commit_send<D: PublishTransaction>(
    &mut self,
    rpc: &D,
    prepared: PreparedSend,
  ) -> Result<String> {
    let PreparedSend { tx, dests, amount, fee, inputs, tx_key, parts } = prepared;
    let spend = self.keys.spend().ok_or(Error::ViewOnly)?;
    // Refuse une préparation périmée (sortie dépensée entre-temps).
    let taken: HashSet<&String> = inputs.iter().collect();
    if self.state.outputs.iter().any(|o| taken.contains(&o.key_image) && o.spent.is_some()) {
      return Err(Error::Tx(t("une entrée a déjà été dépensée, recommencez l'envoi", "an input was already spent, please start the send again").into()));
    }
    let signed = tx.sign(&mut OsRng, spend).map_err(|e| Error::Tx(e.to_string()))?;
    let txid = h(signed.hash());
    rpc.publish_transaction(&signed).await.map_err(|e| Error::Tx(e.to_string()))?;

    let since = self.state.next_height;
    for o in &mut self.state.outputs {
      if taken.contains(&o.key_image) {
        o.spent = Some(Spent { tx: txid.clone(), height: None, since });
      }
    }
    let proof = if tx_key_matches(&signed, &tx_key, &parts.payments) { tx_key.to_string() } else { String::new() };
    self.record_sent(&txid, dests, amount, fee, proof);
    Ok(txid)
  }

  /// Preuve de paiement d'un envoi fait par ce wallet : la clé de transaction et les
  /// destinataires. Le destinataire (ou un tiers) la vérifie avec `check_tx_key` du wallet
  /// officiel : identifiant de transaction, clé, adresse.
  pub fn tx_proof(&self, tx: &str) -> Option<(String, Vec<(String, u64)>)> {
    let sent = self.state.sent.iter().find(|s| s.tx == tx && !s.tx_key.is_empty())?;
    let dests = if sent.dests.is_empty() { vec![(sent.dest.clone(), sent.amount)] } else { sent.dests.clone() };
    Some((sent.tx_key.clone(), dests))
  }

  // Signature hors ligne. Le wallet en ligne (lecture seule) prépare, celui qui a les clés
  // signe sur une machine sans réseau, et le wallet en ligne diffuse.

  /// Fichier de transaction à signer : les entrées avec leurs leurres, les paiements et le tarif.
  /// Le signataire reconstruit la transaction lui-même à partir de ces éléments.
  pub fn unsigned_export(&self, prepared: &PreparedSend) -> String {
    let file = UnsignedFile {
      metalxmr_unsigned: 1,
      net: self.state.net,
      inputs: prepared.parts.inputs.iter().map(|i| h(i.serialize())).collect(),
      payments: prepared.parts.payments.iter().map(|(a, v)| (a.to_string(), *v)).collect(),
      fee_rate: h(prepared.parts.fee_rate.serialize()),
    };
    serde_json::to_string(&file).expect("sérialisation d'une structure simple")
  }

  /// Relit un fichier `unsigned_export` et reconstruit la transaction avec les clés de ce wallet.
  /// Ce qui est renvoyé (destinataires, montants, frais, monnaie rendue) est ce qui sera signé.
  pub fn offline_review(&self, file: &str) -> Result<OfflineSend> {
    if self.keys.is_view_only() {
      return Err(Error::ViewOnly);
    }
    let file: UnsignedFile = serde_json::from_str(file).map_err(|_| bad_file())?;
    if file.metalxmr_unsigned != 1 || file.inputs.is_empty() || file.inputs.len() > MAX_INPUTS {
      return Err(bad_file());
    }
    if file.net != self.state.net {
      return Err(Error::BadAddress);
    }
    if file.payments.is_empty() || file.payments.len() > MAX_DESTS {
      return Err(bad_file());
    }
    let fee_rate = hex::decode(&file.fee_rate).ok().and_then(|b| FeeRate::read(&mut b.as_slice()).ok()).ok_or_else(bad_file)?;
    // Même plafond que pour un envoi en ligne : le fichier ne peut pas faire brûler le solde.
    if fee_rate.per_weight() > MAX_FEE_PER_WEIGHT {
      return Err(Error::Tx(t("frais annoncés anormalement élevés", "abnormally high fee rate").into()));
    }

    let mut inputs = Vec::with_capacity(file.inputs.len());
    let mut images = Vec::with_capacity(file.inputs.len());
    let mut in_sum = 0u64;
    for data in &file.inputs {
      let bytes = hex::decode(data).map_err(|_| bad_file())?;
      let input = OutputWithDecoys::read(&mut bytes.as_slice()).map_err(|_| bad_file())?;
      let image = self.keys.key_image(input.key(), input.key_offset()).ok_or_else(|| {
        Error::Tx(t("une entrée n'appartient pas à ce portefeuille", "an input does not belong to this wallet").into())
      })?;
      images.push((h(input.key().compress().to_bytes()), h(image)));
      in_sum = in_sum.checked_add(input.commitment().amount).ok_or(Error::BadAmount)?;
      inputs.push(input);
    }

    let mut payments = Vec::with_capacity(file.payments.len());
    let mut amount = 0u64;
    for (dest, value) in &file.payments {
      let address = MoneroAddress::from_str(self.state.net.network(), dest).map_err(|_| Error::BadAddress)?;
      if *value == 0 {
        return Err(Error::BadAmount);
      }
      amount = amount.checked_add(*value).ok_or(Error::BadAmount)?;
      payments.push((address, *value));
    }

    let mut ovk = Zeroizing::new([0u8; 32]);
    OsRng.fill_bytes(ovk.as_mut());
    let tx_key = tx_key_hex(&ovk, &inputs, &payments);
    let tx = SignableTransaction::new(
      RctType::ClsagBulletproofPlus,
      ovk,
      inputs,
      payments.clone(),
      Change::new(self.keys.view_pair(), None),
      vec![],
      fee_rate,
    )
    .map_err(|e| Error::Tx(e.to_string()))?;
    let fee = tx.necessary_fee();
    let change = in_sum
      .checked_sub(amount)
      .and_then(|rest| rest.checked_sub(fee))
      .ok_or(Error::NotEnoughFunds { available: in_sum, needed: amount.saturating_add(fee) })?;
    let dests = payments.iter().map(|(a, v)| (a.to_string(), *v)).collect();
    Ok(OfflineSend { tx, dests, amount, fee, change, images, tx_key })
  }

  /// Signe la transaction relue par `offline_review`. Renvoie le fichier à rapporter au wallet en
  /// ligne ; l'envoi est noté ici pour garder sa preuve de paiement.
  pub fn offline_sign(&mut self, review: OfflineSend) -> Result<String> {
    let OfflineSend { tx, dests, amount, fee, images, tx_key, .. } = review;
    let spend = self.keys.spend().ok_or(Error::ViewOnly)?;
    let payments: Vec<(MoneroAddress, u64)> = dests
      .iter()
      .filter_map(|(d, v)| MoneroAddress::from_str(self.state.net.network(), d).ok().map(|a| (a, *v)))
      .collect();
    let signed = tx.sign(&mut OsRng, spend).map_err(|e| Error::Tx(e.to_string()))?;
    let txid = h(signed.hash());
    let proof = if tx_key_matches(&signed, &tx_key, &payments) { tx_key.to_string() } else { String::new() };
    let file = SignedFile {
      metalxmr_signed: 1,
      net: self.state.net,
      tx: h(signed.serialize()),
      txid: txid.clone(),
      images,
      dests: dests.clone(),
      fee,
    };
    self.record_sent(&txid, dests, amount, fee, proof);
    Ok(serde_json::to_string(&file).expect("sérialisation d'une structure simple"))
  }

  /// Diffuse une transaction signée hors ligne et marque ses entrées dépensées.
  pub async fn publish_signed<D: PublishTransaction>(&mut self, rpc: &D, file: &str) -> Result<String> {
    let file: SignedFile = serde_json::from_str(file).map_err(|_| bad_file())?;
    if file.metalxmr_signed != 1 {
      return Err(bad_file());
    }
    if file.net != self.state.net {
      return Err(Error::BadAddress);
    }
    let bytes = hex::decode(&file.tx).map_err(|_| bad_file())?;
    let signed = Transaction::read(&mut bytes.as_slice()).map_err(|_| bad_file())?;
    let txid = h(signed.hash());
    if txid != file.txid {
      return Err(bad_file());
    }
    // Seules les images réellement dépensées par cette transaction sont retenues : un fichier
    // trafiqué ne peut pas faire passer d'autres sorties pour dépensées.
    let spent_here: HashSet<String> = signed
      .prefix()
      .inputs
      .iter()
      .filter_map(|input| match input {
        Input::ToKey { key_image, .. } => Some(h(key_image.to_bytes())),
        _ => None,
      })
      .collect();
    let images: HashMap<&str, &str> = file
      .images
      .iter()
      .filter(|(_, image)| spent_here.contains(image))
      .map(|(key, image)| (key.as_str(), image.as_str()))
      .collect();

    rpc.publish_transaction(&signed).await.map_err(|e| Error::Tx(e.to_string()))?;

    let since = self.state.next_height;
    for o in &mut self.state.outputs {
      let Ok(output) = read_output(&o.data) else { continue };
      let key = h(output.key().compress().to_bytes());
      if let Some(image) = images.get(key.as_str()) {
        o.key_image = (*image).to_owned();
        o.spent = Some(Spent { tx: txid.clone(), height: None, since });
        self.state.images.insert(key, (*image).to_owned());
      } else if spent_here.contains(&o.key_image) {
        o.spent = Some(Spent { tx: txid.clone(), height: None, since });
      }
    }
    if !self.state.sent.iter().any(|s| s.tx == txid) {
      let amount = file.dests.iter().fold(0u64, |acc, (_, v)| acc.saturating_add(*v));
      self.record_sent(&txid, file.dests, amount, file.fee, String::new());
    }
    Ok(txid)
  }

  /// Lecture seule : liste des sorties reçues, à donner au wallet hors ligne pour qu'il calcule
  /// leurs images de clé.
  pub fn export_outputs(&self) -> String {
    let file = OutputsFile {
      metalxmr_outputs: 1,
      net: self.state.net,
      outputs: self.state.outputs.iter().map(|o| o.data.clone()).collect(),
    };
    serde_json::to_string(&file).expect("sérialisation d'une structure simple")
  }

  /// Wallet complet : images de clé des sorties d'un fichier `export_outputs`. Celles qui ne sont
  /// pas à ce wallet sont ignorées.
  pub fn key_images_for(&self, file: &str) -> Result<String> {
    if self.keys.is_view_only() {
      return Err(Error::ViewOnly);
    }
    let file: OutputsFile = serde_json::from_str(file).map_err(|_| bad_file())?;
    if file.metalxmr_outputs != 1 || file.net != self.state.net {
      return Err(bad_file());
    }
    let images = file
      .outputs
      .iter()
      .filter_map(|data| read_output(data).ok())
      .filter_map(|o| Some((h(o.key().compress().to_bytes()), h(self.keys.key_image(o.key(), o.key_offset())?))))
      .collect();
    let out = KeyImagesFile { metalxmr_key_images: 1, net: self.state.net, images };
    Ok(serde_json::to_string(&out).expect("sérialisation d'une structure simple"))
  }

  /// Lecture seule : enregistre les images de clé venues du wallet hors ligne, puis rescanne
  /// pour reconnaître les dépenses passées. Renvoie le nombre d'images retenues.
  pub fn import_key_images(&mut self, file: &str) -> Result<usize> {
    let file: KeyImagesFile = serde_json::from_str(file).map_err(|_| bad_file())?;
    if file.metalxmr_key_images != 1 || file.net != self.state.net {
      return Err(bad_file());
    }
    let mut count = 0;
    for (key, image) in file.images {
      if hash32(&key).is_some() && hash32(&image).is_some() && self.state.images.len() < 1_000_000 {
        self.state.images.insert(key, image);
        count += 1;
      }
    }
    self.rescan(None);
    Ok(count)
  }

  /// Historique, du plus récent au plus ancien.
  pub fn history(&self) -> Vec<HistoryEntry> {
    #[derive(Default)]
    struct Acc {
      received: u64,
      spent: u64,
      height: Option<u64>,
      time: Option<u64>,
      coinbase: bool,
      subaddress: Option<u32>,
    }
    let mut by_tx: BTreeMap<&str, Acc> = BTreeMap::new();
    for o in &self.state.outputs {
      let a = by_tx.entry(&o.tx).or_default();
      a.received = a.received.saturating_add(o.amount);
      a.height = Some(o.height);
      a.time = Some(o.time);
      // Une sortie de minage est verrouillée 60 blocs par le consensus : c'est ce qui la
      // distingue d'un paiement ordinaire.
      a.coinbase |= o.lock == Lock::Block(o.height + COINBASE_LOCK);
      a.subaddress.get_or_insert(o.subaddress);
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
          dests: record.map(|r| r.dests.clone()).unwrap_or_default(),
          height: a.height,
          time: a.time,
          confirmations: a.height.map_or(0, |hh| chain.saturating_sub(hh)),
          coinbase: incoming && a.coinbase,
          subaddress: if incoming { a.subaddress } else { None },
          note: self.state.notes.get(tx).cloned(),
          has_proof: record.is_some_and(|r| !r.tx_key.is_empty()),
        }
      })
      .collect();
    // Paiements reçus encore dans le mempool : sans hauteur, donc en tête.
    entries.extend(self.pending_pool().map(|p| {
      let tx = h(p.hash);
      HistoryEntry {
        amount: p.amount,
        incoming: true,
        fee: None,
        dest: None,
        dests: vec![],
        height: None,
        time: None,
        confirmations: 0,
        coinbase: false,
        subaddress: Some(p.subaddress),
        note: self.state.notes.get(&tx).cloned(),
        has_proof: false,
        tx,
      }
    }));
    entries.sort_by(|a, b| {
      b.height.unwrap_or(u64::MAX).cmp(&a.height.unwrap_or(u64::MAX)).then(a.tx.cmp(&b.tx))
    });
    entries
  }
}

impl PreparedSend {
  /// Premier destinataire.
  pub fn dest(&self) -> &str {
    self.dests.first().map_or("", |(d, _)| d.as_str())
  }
}

impl Watcher {
  pub fn net(&self) -> Net {
    self.net
  }

  pub fn scanned_height(&self) -> u64 {
    self.next
  }

  /// Nouvelles sorties vues depuis le verrouillage, et total reçu (monnaie rendue de nos
  /// propres envois exclue).
  pub fn found(&self) -> (usize, u64) {
    let outputs = self.facts.iter().flat_map(|f| &f.outputs);
    let received = outputs
      .clone()
      .filter(|o| !self.own_txs.contains(&o.transaction()))
      .fold(0u64, |acc, o| acc.saturating_add(o.commitment().amount));
    (outputs.count(), received)
  }

  /// Scanne au plus `max_blocks` blocs. `received` ne compte que ce lot.
  pub async fn sync<D: ProvidesBlockchainMeta + ProvidesScannableBlocks, P: PowCheck>(
    &mut self,
    rpc: &D,
    pow: &P,
    max_blocks: u64,
  ) -> Result<SyncProgress> {
    if self.stopped {
      return Ok(SyncProgress { scanned: self.next, tip: self.next, done: true, new_outputs: 0, received: 0 });
    }
    let (tip, facts) = fetch(&mut self.scanner, rpc, pow, self.next, max_blocks).await?;
    let mut new_outputs = 0;
    let mut received = 0u64;
    for mut block in facts {
      let expected = block.height;
      if let Some((_, known)) = self.recent.iter().find(|(n, _)| *n + 1 == expected) {
        if *known != h(block.prev) {
          let to = expected.saturating_sub(REORG_REWIND);
          if to < self.start {
            // Réorganisation sous le point de départ : au wallet de la traiter.
            self.stopped = true;
            self.facts.clear();
            self.next = self.start;
            return Ok(SyncProgress { scanned: self.next, tip: tip + 1, done: true, new_outputs: 0, received: 0 });
          }
          self.facts.retain(|f| f.height < to);
          self.recent.retain(|(n, _)| *n < to);
          self.next = to;
          self.keep_all = self.facts.iter().any(|f| !f.outputs.is_empty());
          self.spends_kept = self.facts.iter().map(|f| f.spends.len()).sum();
          return Ok(SyncProgress { scanned: self.next, tip: tip + 1, done: false, new_outputs, received });
        }
      }

      if !block.outputs.is_empty() {
        self.keep_all = true;
        new_outputs += block.outputs.len();
        received = block
          .outputs
          .iter()
          .filter(|o| !self.own_txs.contains(&o.transaction()))
          .fold(received, |acc, o| acc.saturating_add(o.commitment().amount));
      }
      if !self.keep_all {
        block.spends.retain(|(image, _)| self.own_images.contains(image));
      }
      self.recent.push((expected, h(block.hash)));
      if self.recent.len() > RECENT_BLOCKS {
        let excess = self.recent.len() - RECENT_BLOCKS;
        self.recent.drain(.. excess);
      }
      self.next = expected + 1;
      if !block.outputs.is_empty() || !block.spends.is_empty() {
        self.spends_kept += block.spends.len();
        self.facts.push(block);
      }
      if self.spends_kept > WATCHER_MAX_SPENDS {
        // Mémoire allouée pleine : on s'arrête là, le wallet lira la suite au déverrouillage.
        self.stopped = true;
        return Ok(SyncProgress { scanned: self.next, tip: tip + 1, done: true, new_outputs, received });
      }
    }
    Ok(SyncProgress { scanned: self.next, tip: tip + 1, done: self.next > tip, new_outputs, received })
  }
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

  const PASSWORD: &str = "mot de passe d'essai";

  #[test]
  fn pool_payments_show_as_pending_outside_the_balance() {
    let mut w = Wallet::create(Net::Stagenet, PASSWORD, 1_000, 1_796_146_548).unwrap();
    w.pool.push(PoolTx { hash: [7; 32], amount: 250_000_000_000, subaddress: 2 });
    let balance = w.balance();
    assert_eq!((balance.total, balance.unlocked, balance.pending_in), (0, 0, 250_000_000_000));
    let history = w.history();
    assert_eq!(history.len(), 1);
    assert!(history[0].incoming && history[0].height.is_none() && history[0].confirmations == 0);
    assert_eq!((history[0].amount, history[0].subaddress), (250_000_000_000, Some(2)));

    // Une fois la transaction minée et scannée, seule l'entrée confirmée reste.
    w.state.outputs.push(Owned {
      data: String::new(),
      key_image: "aa".repeat(32),
      amount: 250_000_000_000,
      height: 1_000,
      time: 0,
      tx: h([7u8; 32]),
      subaddress: 2,
      lock: Lock::None,
      spent: None,
    });
    assert_eq!(w.balance().pending_in, 0);
    let history = w.history();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].height, Some(1_000));
  }

  #[test]
  fn labels_notes_and_contacts_live_in_the_vault() {
    let mut w = Wallet::create(Net::Stagenet, PASSWORD, 1_000, 1_796_146_548).unwrap();
    let (index, _) = w.new_subaddress();
    w.set_label(index, "  Boutique\n en ligne ").unwrap();
    assert_eq!(w.label(index), Some("Boutique en ligne"));
    // Pas de libellé pour une adresse jamais générée.
    assert!(w.set_label(index + 1, "x").is_err());
    w.set_label(index, "").unwrap();
    assert_eq!(w.label(index), None);
    w.set_label(0, "Principale").unwrap();

    let tx = "ab".repeat(32);
    w.set_note(&tx, "loyer de mars").unwrap();
    assert!(w.set_note("pas un identifiant", "x").is_err());

    let friend = Keys::generate().address(Net::Stagenet, 0).to_string();
    w.save_contact("Zoé", &friend).unwrap();
    w.save_contact("alice", &Keys::generate().address(Net::Stagenet, 1).to_string()).unwrap();
    // Même adresse : renommée, pas dupliquée. Adresse d'un autre réseau : refusée.
    w.save_contact("Zoé B.", &friend).unwrap();
    assert!(w.save_contact("x", &Keys::generate().address(Net::Mainnet, 0).to_string()).is_err());
    assert_eq!(w.contacts().iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["alice", "Zoé B."]);

    let mut reopened = Wallet::open(PASSWORD, &w.seal().unwrap()).unwrap();
    assert_eq!((reopened.label(0), reopened.contacts().len()), (Some("Principale"), 2));
    assert_eq!(reopened.state.notes.get(&tx).map(String::as_str), Some("loyer de mars"));
    reopened.delete_contact(&friend);
    assert_eq!(reopened.contacts().len(), 1);
  }

  /// Un coffre écrit avant ces ajouts (sans libellés, ni carnet, ni destinataires multiples)
  /// s'ouvre toujours.
  #[test]
  fn host_data_lives_in_the_vault_and_is_bounded() {
    let mut w = Wallet::restore(Net::Stagenet, &crate::Keys::generate().mnemonic().unwrap(), "mot de passe d'essai", 10).unwrap();
    assert_eq!(w.extra("agent"), None);
    w.set_extra("agent", Some("{\"k\":1}".into())).unwrap();
    assert!(w.set_extra("gros", Some("x".repeat(MAX_EXTRA + 1))).is_err());
    let reopened = Wallet::open("mot de passe d'essai", &w.seal().unwrap()).unwrap();
    assert_eq!(reopened.extra("agent"), Some("{\"k\":1}"));
    w.set_extra("agent", None).unwrap();
    assert_eq!(w.extra("agent"), None);
    let address = w.primary_address();
    assert_eq!(check_address(Net::Stagenet, &format!(" {address} ")).unwrap(), address);
    assert!(check_address(Net::Mainnet, &address).is_err());
  }

  #[test]
  fn older_vaults_still_open() {
    let w = Wallet::create(Net::Stagenet, PASSWORD, 1_000, 1_796_146_548).unwrap();
    let mut old: serde_json::Value = serde_json::to_value(&w.state).unwrap();
    for key in ["watch", "labels", "notes", "contacts", "images"] {
      old.as_object_mut().unwrap().remove(key);
    }
    old["sent"] = serde_json::json!([{ "tx": "cd".repeat(32), "dest": "dest", "amount": 5, "fee": 1 }]);
    let state: State = serde_json::from_value(old).unwrap();
    let w2 = Wallet::build(state, Sealer::new(PASSWORD).unwrap()).unwrap();
    assert_eq!(w2.primary_address(), w.primary_address());
    assert!(!w2.is_view_only() && w2.tx_proof(&"cd".repeat(32)).is_none());
  }

  #[test]
  fn view_only_wallet_follows_the_same_addresses_without_secrets() {
    let mut full = Wallet::create(Net::Stagenet, PASSWORD, 1_000, 1_796_146_548).unwrap();
    full.new_subaddress();
    full.new_subaddress();
    let file = full.view_only_export();
    let watch = Wallet::restore_view_only_file(Net::Stagenet, &file, PASSWORD).unwrap();
    assert!(watch.is_view_only());
    assert_eq!((watch.primary_address(), watch.address(2), watch.subaddress_count()), (full.primary_address(), full.address(2), 2));
    assert_eq!(watch.restore_height(), 1_000);
    assert!(matches!(watch.mnemonic(), Err(Error::ViewOnly)));
    assert!(matches!(watch.offline_review("{}"), Err(Error::ViewOnly)));
    assert!(matches!(watch.key_images_for("{}"), Err(Error::ViewOnly)));
    // Le fichier ne contient ni l'entropie ni la clé de dépense.
    let entropy = full.state.entropy.as_str();
    assert!(!file.contains(entropy) && !serde_json::to_string(&watch.state).unwrap().contains(entropy));
    // Il survit à une fermeture, et n'est pas accepté sur un autre réseau.
    let reopened = Wallet::open(PASSWORD, &watch.seal().unwrap()).unwrap();
    assert!(reopened.is_view_only() && reopened.primary_address() == full.primary_address());
    assert!(Wallet::restore_view_only_file(Net::Mainnet, &file, PASSWORD).is_err());
  }

  #[test]
  fn key_image_files_are_validated_and_trigger_a_rescan() {
    let full = Wallet::create(Net::Stagenet, PASSWORD, 1_000, 1_796_146_548).unwrap();
    let mut watch = Wallet::restore_view_only_file(Net::Stagenet, &full.view_only_export(), PASSWORD).unwrap();
    watch.state.next_height = 1_500;
    // Aucune sortie : le fichier d'échange est vide mais bien formé, dans les deux sens.
    let images = full.key_images_for(&watch.export_outputs()).unwrap();
    assert_eq!(watch.import_key_images(&images).unwrap(), 0);
    assert_eq!(watch.scanned_height(), 1_000);
    // Entrées mal formées ignorées, autre type de fichier refusé.
    let file = serde_json::json!({ "metalxmr_key_images": 1, "net": "stagenet", "images": [["zz", "zz"], ["ab".repeat(32), "cd".repeat(32)]] });
    assert_eq!(watch.import_key_images(&file.to_string()).unwrap(), 1);
    assert!(watch.import_key_images(&watch.export_outputs()).is_err());
    assert!(full.offline_review(&images).is_err());
  }

  #[test]
  fn history_marks_mining_rewards_and_keeps_notes() {
    let mut w = Wallet::create(Net::Stagenet, PASSWORD, 1_000, 1_796_146_548).unwrap();
    w.state.next_height = 2_000;
    let mut reward = owned(1_200, 7);
    reward.lock = Lock::Block(1_260);
    reward.subaddress = 0;
    let mut payment = owned(1_300, 9);
    payment.subaddress = 2;
    // Verrou choisi par l'expéditeur, autre que celui du minage : paiement ordinaire.
    payment.lock = Lock::Block(1_500);
    w.state.outputs.extend([reward.clone(), payment.clone()]);
    w.set_note(&payment.tx, "facture 12").unwrap();
    let history = w.history();
    let by_tx = |tx: &str| history.iter().find(|e| e.tx == tx).unwrap();
    assert!(by_tx(&reward.tx).coinbase && !by_tx(&payment.tx).coinbase);
    assert_eq!((by_tx(&payment.tx).subaddress, by_tx(&payment.tx).note.as_deref()), (Some(2), Some("facture 12")));
  }

  #[test]
  fn tx_keys_follow_the_official_format() {
    let ovk = Zeroizing::new([7u8; 32]);
    let main = Keys::generate().address(Net::Stagenet, 0);
    let sub = Keys::generate().address(Net::Stagenet, 1);
    // Une clé seule, sauf quand une sous-adresse figure parmi plusieurs destinataires :
    // une clé additionnelle par sortie (les destinataires et la monnaie rendue).
    assert_eq!(tx_key_hex(&ovk, &[], &[(main, 1)]).len(), 64);
    assert_eq!(tx_key_hex(&ovk, &[], &[(sub, 1)]).len(), 64);
    assert_eq!(tx_key_hex(&ovk, &[], &[(main, 1), (main, 2)]).len(), 64);
    assert_eq!(tx_key_hex(&ovk, &[], &[(main, 1), (sub, 2)]).len(), 64 * 4);
    // Déterministe pour une même clé sortante, différente pour une autre.
    assert_eq!(*tx_key_hex(&ovk, &[], &[(main, 1)]), *tx_key_hex(&ovk, &[], &[(sub, 1)]));
    assert_ne!(*tx_key_hex(&ovk, &[], &[(main, 1)]), *tx_key_hex(&Zeroizing::new([8u8; 32]), &[], &[(main, 1)]));
  }

  #[test]
  fn absorb_replays_what_was_read_while_locked() {
    let mut w = Wallet::create(Net::Stagenet, PASSWORD, 1_000, 1_796_146_548).unwrap();
    w.state.next_height = 1_100;
    w.state.recent.push((1_099, h([9u8; 32])));
    let mut coin = owned(1_050, 5);
    coin.key_image = h([3u8; 32]);
    w.state.outputs.push(coin);
    let sealed = w.seal().unwrap();

    // Ce que la synchro verrouillée aurait retenu : le bloc 1 100 dépense notre sortie, puis
    // 99 blocs sans rien pour nous.
    let read = |w: &Wallet, prev: [u8; 32]| {
      let mut watcher = w.watcher();
      assert!(watcher.own_images.contains(&[3u8; 32]));
      watcher.facts.push(Facts { height: 1_100, hash: [1; 32], prev, time: 0, outputs: vec![], spends: vec![([3; 32], [4; 32])] });
      watcher.recent.push((1_199, h([2u8; 32])));
      watcher.next = 1_200;
      watcher
    };

    let mut reopened = Wallet::open(PASSWORD, &sealed).unwrap();
    assert_eq!(reopened.absorb(read(&w, [9; 32])), Some(0));
    assert_eq!((reopened.scanned_height(), reopened.balance().total), (1_200, 0));
    assert_eq!(reopened.state.recent.last().unwrap().0, 1_199);
    assert_eq!(reopened.state.outputs[0].spent.as_ref().unwrap().height, Some(1_100));

    // Le wallet a avancé entre-temps : ce n'est plus sa suite, rien n'est touché.
    let mut moved = Wallet::open(PASSWORD, &sealed).unwrap();
    let stale = read(&moved, [9; 32]);
    moved.state.next_height += 1;
    assert_eq!(moved.absorb(stale), None);
    assert_eq!(moved.balance().total, 5);

    // Le premier bloc lu ne suit pas le dernier bloc du wallet (réorganisation) : le wallet
    // recule et relira lui-même.
    let mut forked = Wallet::open(PASSWORD, &sealed).unwrap();
    assert_eq!(forked.absorb(read(&forked, [8; 32])), None);
    assert_eq!(forked.scanned_height(), 1_100 - REORG_REWIND);
    assert!(forked.state.outputs[0].spent.is_none());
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
    w.state.sent.push(Sent { tx: "ab".repeat(32), dest: "dest".into(), amount: 1, fee: 1, dests: vec![], tx_key: String::new() });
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

