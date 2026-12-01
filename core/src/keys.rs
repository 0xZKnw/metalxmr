//! Dérivation des clés à partir de la phrase de 25 mots (format historique Monero, compatible
//! avec le wallet officiel).

use curve25519_dalek::{EdwardsPoint, Scalar as DScalar};
use rand_core::OsRng;
use serde::{Deserialize, Serialize};
use zeroize::{Zeroize, Zeroizing};

use monero_seed::{Language, Seed};
use monero_wallet::{
  address::{MoneroAddress, Network, SubaddressIndex},
  ed25519::{Point, Scalar},
  ViewPair,
};

use crate::{Error, Result};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Net {
  Mainnet,
  Stagenet,
  Testnet,
}

/// Marge au-dessus de la hauteur estimée (deux semaines de blocs) : horloge du Mac un peu en
/// avance, blocs un peu plus rapides que prévu.
const HEIGHT_MARGIN: u64 = 10_080;

impl Net {
  /// Hauteur de chaîne maximale plausible à l'instant `unix_time` (secondes).
  ///
  /// Même repère que `wallet2` (`get_approximate_blockchain_height`) : le bloc et la date du
  /// passage à un bloc toutes les 120 s. Le 1er décembre 2026, l'estimation dépassait la hauteur
  /// réelle de 2 900 blocs sur mainnet et de 62 700 sur stagenet (ses arrêts passés) : c'est une
  /// borne haute, pas une estimation fine.
  pub fn max_plausible_height(self, unix_time: u64) -> u64 {
    let (fork_height, fork_time): (u64, u64) = match self {
      Net::Mainnet => (1_009_827, 1_458_748_658),
      Net::Stagenet => (32_000, 1_520_937_818),
      Net::Testnet => (624_634, 1_448_285_909),
    };
    fork_height + unix_time.saturating_sub(fork_time) / 120 + HEIGHT_MARGIN
  }

  pub fn network(self) -> Network {
    match self {
      Net::Mainnet => Network::Mainnet,
      Net::Stagenet => Network::Stagenet,
      Net::Testnet => Network::Testnet,
    }
  }
}

/// Clés du wallet. L'entropie et la clé de dépense sont effacées de la mémoire à la destruction.
///
/// Un wallet en lecture seule n'a ni entropie ni clé de dépense : il voit les paiements reçus mais
/// ne peut rien signer.
pub struct Keys {
  entropy: Option<Zeroizing<[u8; 32]>>,
  spend: Option<Zeroizing<Scalar>>,
  view: Zeroizing<Scalar>,
  spend_pub: Point,
}

impl Keys {
  pub fn generate() -> Self {
    let seed = Seed::new(&mut OsRng, Language::English);
    Self::from_entropy(seed.entropy())
  }

  pub fn from_mnemonic(words: &str) -> Result<Self> {
    let mut normalized = words.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase();
    let res = Seed::from_string(Language::English, Zeroizing::new(normalized.clone()));
    normalized.zeroize();
    Ok(Self::from_entropy(res.map_err(|_| Error::BadMnemonic)?.entropy()))
  }

  pub fn from_entropy(entropy: Zeroizing<[u8; 32]>) -> Self {
    // Clé de dépense = entropie réduite mod l ; clé de vue = H(clé de dépense) mod l.
    let spend_d = Zeroizing::new(DScalar::from_bytes_mod_order(*entropy));
    let view = Zeroizing::new(Scalar::hash(spend_d.to_bytes()));
    let spend_pub = Point::from(EdwardsPoint::mul_base(&spend_d));
    Keys { entropy: Some(entropy), spend: Some(Zeroizing::new(Scalar::from(*spend_d))), view, spend_pub }
  }

  /// Clés d'un wallet en lecture seule : clé de dépense publique et clé de vue secrète (hex).
  pub fn from_view(spend_pub_hex: &str, view_hex: &str) -> Result<Self> {
    let mut spend_bytes = [0u8; 32];
    hex::decode_to_slice(spend_pub_hex.trim(), &mut spend_bytes).map_err(|_| Error::BadViewKey)?;
    let spend_pub = monero_wallet::ed25519::CompressedPoint::from(spend_bytes).decompress().ok_or(Error::BadViewKey)?;
    let mut view_bytes = Zeroizing::new([0u8; 32]);
    hex::decode_to_slice(view_hex.trim(), view_bytes.as_mut()).map_err(|_| Error::BadViewKey)?;
    // Forme canonique exigée : une clé non réduite n'est pas celle qu'exporte un wallet.
    let view = Option::<DScalar>::from(DScalar::from_canonical_bytes(*view_bytes)).ok_or(Error::BadViewKey)?;
    let keys = Keys { entropy: None, spend: None, view: Zeroizing::new(Scalar::from(view)), spend_pub };
    // Refuse une clé de dépense invalide (point d'ordre faible) dès maintenant.
    ViewPair::new(keys.spend_pub, keys.view.clone()).map_err(|_| Error::BadViewKey)?;
    Ok(keys)
  }

  /// Lecture seule à partir de l'adresse principale et de la clé de vue secrète, comme les
  /// exporte le wallet officiel. La clé de vue doit correspondre à l'adresse.
  pub fn from_address_and_view(net: Net, address: &str, view_hex: &str) -> Result<Self> {
    let address = MoneroAddress::from_str(net.network(), address.trim()).map_err(|_| Error::BadAddress)?;
    if address.is_subaddress() || address.payment_id().is_some() {
      return Err(Error::BadAddress);
    }
    let keys = Self::from_view(&hex::encode(address.spend().compress().to_bytes()), view_hex)?;
    let view_pub = EdwardsPoint::mul_base(&(*keys.view).into());
    if view_pub.compress().to_bytes() != address.view().compress().to_bytes() {
      return Err(Error::BadViewKey);
    }
    Ok(keys)
  }

  pub fn is_view_only(&self) -> bool {
    self.spend.is_none()
  }

  /// Phrase de 25 mots ; `None` pour un wallet en lecture seule.
  pub fn mnemonic(&self) -> Option<Zeroizing<String>> {
    let entropy = self.entropy.as_ref()?;
    Some(
      Seed::from_entropy(Language::English, entropy.clone())
        .expect("l'entropie d'un wallet existant est toujours valide")
        .to_string(),
    )
  }

  /// Clés d'un wallet dérivé de celui-ci (le wallet d'agent, par exemple) : restaurer la phrase
  /// du wallet parent suffit à le retrouver. La dérivation est à sens unique : les clés dérivées
  /// ne disent rien de celles du parent.
  pub fn child(&self, label: &str) -> Result<Self> {
    let entropy = self.entropy.as_ref().ok_or(Error::ViewOnly)?;
    let mut input = Zeroizing::new(Vec::with_capacity(64 + label.len()));
    input.extend_from_slice(b"MetalXMR child wallet v1\0");
    input.extend_from_slice(label.as_bytes());
    input.push(0);
    input.extend_from_slice(entropy.as_slice());
    let derived = Zeroizing::new(Scalar::hash(input.as_slice()));
    Ok(Self::from_entropy(Zeroizing::new(<[u8; 32]>::from(*derived))))
  }

  pub fn entropy(&self) -> Option<&Zeroizing<[u8; 32]>> {
    self.entropy.as_ref()
  }

  pub fn spend(&self) -> Option<&Zeroizing<Scalar>> {
    self.spend.as_ref()
  }

  /// Clé de vue secrète (hex) : permet de voir tous les paiements reçus, pas de dépenser.
  pub fn view_hex(&self) -> Zeroizing<String> {
    Zeroizing::new(hex::encode(<[u8; 32]>::from(*self.view)))
  }

  pub fn spend_pub_hex(&self) -> String {
    hex::encode(self.spend_pub.compress().to_bytes())
  }

  pub fn view_pair(&self) -> ViewPair {
    ViewPair::new(self.spend_pub, self.view.clone()).expect("clé de dépense publique valide")
  }

  /// Adresse principale (index 0) ou sous-adresse du compte 0.
  pub fn address(&self, net: Net, index: u32) -> MoneroAddress {
    let pair = self.view_pair();
    match SubaddressIndex::new(0, index) {
      None => pair.legacy_address(net.network()),
      Some(sub) => pair.subaddress(net.network(), sub),
    }
  }

  /// Image de clé d'une sortie possédée : (dépense + décalage) · Hp(clé de sortie).
  ///
  /// `None` sans clé de dépense (lecture seule), ou si la sortie n'appartient pas à ce wallet.
  pub fn key_image(&self, output_key: Point, key_offset: Scalar) -> Option<[u8; 32]> {
    let secret = Zeroizing::new((**self.spend.as_ref()?).into() + key_offset.into());
    if EdwardsPoint::mul_base(&secret).compress().to_bytes() != output_key.compress().to_bytes() {
      return None;
    }
    let hp: EdwardsPoint = Point::biased_hash(output_key.compress().to_bytes()).into();
    Some(Point::from(*secret * hp).compress().to_bytes())
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn mnemonic_roundtrip() {
    let keys = Keys::generate();
    let words = keys.mnemonic().unwrap();
    assert_eq!(words.split(' ').count(), 25);
    let again = Keys::from_mnemonic(&format!("  {}  ", words.to_uppercase())).unwrap();
    assert_eq!(keys.entropy().unwrap().as_slice(), again.entropy().unwrap().as_slice());
    assert_eq!(
      keys.address(Net::Mainnet, 0).to_string(),
      again.address(Net::Mainnet, 0).to_string()
    );
  }

  #[test]
  fn child_keys_are_stable_and_distinct() {
    let parent = Keys::generate();
    let (a, b) = (parent.child("agent").unwrap(), parent.child("agent").unwrap());
    assert_eq!(a.address(Net::Stagenet, 0), b.address(Net::Stagenet, 0));
    assert_ne!(a.address(Net::Stagenet, 0), parent.address(Net::Stagenet, 0));
    assert_ne!(a.address(Net::Stagenet, 0), parent.child("autre").unwrap().address(Net::Stagenet, 0));
    // Le wallet dérivé a sa propre phrase, restaurable seule.
    let words = a.mnemonic().unwrap();
    assert_eq!(Keys::from_mnemonic(&words).unwrap().address(Net::Stagenet, 0), a.address(Net::Stagenet, 0));
    let view_only = Keys::from_view(&parent.spend_pub_hex(), &parent.view_hex()).unwrap();
    assert!(view_only.child("agent").is_err());
  }

  #[test]
  fn rejects_bad_checksum() {
    let keys = Keys::generate();
    let mut words: Vec<String> = keys.mnemonic().unwrap().split(' ').map(str::to_owned).collect();
    words[24] = if words[24] == "abbey" { "zoom".into() } else { "abbey".into() };
    // Le 25e mot est une somme de contrôle : un mot arbitraire doit presque toujours échouer.
    let other = Keys::from_mnemonic(&words.join(" "));
    assert!(other.is_err() || words[24] == keys.mnemonic().unwrap().split(' ').nth(24).unwrap());
  }

  #[test]
  fn plausible_heights() {
    // Hauteurs relevées sur des nœuds publics le 1er décembre 2026 à 17 h 35 UTC.
    let now = 1_796_146_548;
    for (net, real) in [(Net::Mainnet, 3_818_559u64), (Net::Stagenet, 2_262_703)] {
      let max = net.max_plausible_height(now);
      assert!(real <= max, "{net:?} : {real} > {max}");
      // Un an d'avance n'est jamais accepté.
      assert!(real + 262_800 > max, "{net:?} : borne trop lâche ({max})");
    }
  }

  #[test]
  fn view_only_keys_see_the_same_addresses_and_cannot_spend() {
    let full = Keys::generate();
    let address = full.address(Net::Stagenet, 0).to_string();
    let watch = Keys::from_address_and_view(Net::Stagenet, &address, &full.view_hex()).unwrap();
    assert!(watch.is_view_only() && watch.mnemonic().is_none() && watch.spend().is_none());
    assert_eq!(watch.address(Net::Stagenet, 0).to_string(), address);
    assert_eq!(watch.address(Net::Stagenet, 3).to_string(), full.address(Net::Stagenet, 3).to_string());
    // Une clé de vue qui n'est pas celle de l'adresse est refusée, comme un autre réseau.
    let other = Keys::generate();
    assert!(Keys::from_address_and_view(Net::Stagenet, &address, &other.view_hex()).is_err());
    assert!(Keys::from_address_and_view(Net::Mainnet, &address, &full.view_hex()).is_err());
    assert!(Keys::from_address_and_view(Net::Stagenet, &full.address(Net::Stagenet, 1).to_string(), &full.view_hex()).is_err());
  }

  #[test]
  fn fresh_wallet_addresses() {
    let keys = Keys::generate();
    let main = keys.address(Net::Mainnet, 0).to_string();
    let sub = keys.address(Net::Mainnet, 1).to_string();
    assert!(main.starts_with('4') && main.len() == 95);
    assert!(sub.starts_with('8') && sub.len() == 95);
    assert!(keys.address(Net::Stagenet, 0).to_string().starts_with('5'));
  }
}

#[cfg(test)]
mod compat {
  use super::*;

  /// Vecteur du wallet officiel (repris des tests de monero-seed) : même phrase, mêmes clés.
  #[test]
  fn wallet2_vector() {
    let keys = Keys::from_mnemonic(
      "washing thirsty occur lectures tuesday fainted toxic adapt abnormal memoir nylon mostly \
       building shrugged online ember northern ruby woes dauntless boil family illness inroads \
       northern",
    )
    .unwrap();
    assert_eq!(
      hex::encode(<[u8; 32]>::from(**keys.spend().unwrap())),
      "c0af65c0dd837e666b9d0dfed62745f4df35aed7ea619b2798a709f0fe545403"
    );
    assert_eq!(
      hex::encode(<[u8; 32]>::from(*keys.view)),
      "513ba91c538a5a9069e0094de90e927c0cd147fa10428ce3ac1afd49f63e3b01"
    );
  }
}
