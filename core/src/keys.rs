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
pub struct Keys {
  entropy: Zeroizing<[u8; 32]>,
  spend: Zeroizing<Scalar>,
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
    Keys { entropy, spend: Zeroizing::new(Scalar::from(*spend_d)), view, spend_pub }
  }

  pub fn mnemonic(&self) -> Zeroizing<String> {
    Seed::from_entropy(Language::English, self.entropy.clone())
      .expect("l'entropie d'un wallet existant est toujours valide")
      .to_string()
  }

  pub fn entropy(&self) -> &Zeroizing<[u8; 32]> {
    &self.entropy
  }

  pub fn spend(&self) -> &Zeroizing<Scalar> {
    &self.spend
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
  pub fn key_image(&self, output_key: Point, key_offset: Scalar) -> [u8; 32] {
    let secret = Zeroizing::new((*self.spend).into() + key_offset.into());
    let hp: EdwardsPoint = Point::biased_hash(output_key.compress().to_bytes()).into();
    Point::from(*secret * hp).compress().to_bytes()
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn mnemonic_roundtrip() {
    let keys = Keys::generate();
    let words = keys.mnemonic();
    assert_eq!(words.split(' ').count(), 25);
    let again = Keys::from_mnemonic(&format!("  {}  ", words.to_uppercase())).unwrap();
    assert_eq!(keys.entropy().as_slice(), again.entropy().as_slice());
    assert_eq!(
      keys.address(Net::Mainnet, 0).to_string(),
      again.address(Net::Mainnet, 0).to_string()
    );
  }

  #[test]
  fn rejects_bad_checksum() {
    let keys = Keys::generate();
    let mut words: Vec<String> = keys.mnemonic().split(' ').map(str::to_owned).collect();
    words[24] = if words[24] == "abbey" { "zoom".into() } else { "abbey".into() };
    // Le 25e mot est une somme de contrôle : un mot arbitraire doit presque toujours échouer.
    let other = Keys::from_mnemonic(&words.join(" "));
    assert!(other.is_err() || words[24] == keys.mnemonic().split(' ').nth(24).unwrap());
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
      hex::encode(<[u8; 32]>::from(**keys.spend())),
      "c0af65c0dd837e666b9d0dfed62745f4df35aed7ea619b2798a709f0fe545403"
    );
    assert_eq!(
      hex::encode(<[u8; 32]>::from(*keys.view)),
      "513ba91c538a5a9069e0094de90e927c0cd147fa10428ce3ac1afd49f63e3b01"
    );
  }
}
