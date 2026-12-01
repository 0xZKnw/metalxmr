//! Vérification de la preuve de travail des blocs (mainnet, depuis RandomX).
//!
//! Un nœud public ne peut pas dépenser les fonds, mais il peut mentir : inventer un bloc qui
//! contient un paiement pour ce wallet. Le wallet ne rejoue pas toute la chaîne (il faudrait la
//! télécharger depuis l'origine pour connaître la difficulté exacte) ; à la place, chaque bloc qui
//! porte un paiement reçu, et un bloc tiré au hasard par lot, doit avoir un hash RandomX sous un
//! plancher de difficulté inscrit ici. Inventer un paiement coûte alors au nœud le minage d'un
//! vrai bloc, c'est-à-dire la récompense à laquelle il renonce, au lieu de ne rien coûter.
//!
//! Ce que cela ne couvre pas : la validité des transactions du bloc (signatures, doubles
//! dépenses) et les confirmations qui suivent. Un mineur prêt à sacrifier un bloc peut donc
//! encore tromper le wallet ; un nœud sans puissance de calcul ne le peut plus.
//!
//! Les planchers sont au huitième de la difficulté observée, par paliers de 200 000 blocs : la
//! difficulté peut baisser de beaucoup sans que le wallet refuse la vraie chaîne. Le dernier
//! palier vaut pour tous les blocs à venir.

use std::{
  future::Future,
  sync::{Arc, Mutex, PoisonError},
};

use metalxmr_core::{i18n::t, MoneroDaemon, Net, PowCheck};

use crate::{net::NodeTransport, randomx::Vm};

type Daemon = MoneroDaemon<NodeTransport>;

/// Premier bloc RandomX de mainnet (version 12). Avant : CryptoNight, non vérifié ici.
const RANDOMX_FORK: u64 = 1_978_433;
/// La graine RandomX change tous les 2048 blocs, avec 64 blocs de décalage.
const SEED_EPOCH: u64 = 2048;
const SEED_LAG: u64 = 64;

/// (hauteur, plancher) : un huitième de la difficulté relevée sur mainnet à cette hauteur le
/// 1er décembre 2026 (32,7 G au passage à RandomX, 823 G au bloc 3 800 000).
const MAINNET_FLOORS: [(u64, u64); 11] = [
  (RANDOMX_FORK, 4_000_000_000),
  (2_000_000, 15_000_000_000),
  (2_200_000, 22_000_000_000),
  (2_400_000, 35_000_000_000),
  (2_600_000, 35_000_000_000),
  (2_800_000, 35_000_000_000),
  (3_000_000, 35_000_000_000),
  (3_200_000, 35_000_000_000),
  (3_400_000, 60_000_000_000),
  (3_600_000, 85_000_000_000),
  (3_800_000, 100_000_000_000),
];

/// Difficulté minimale exigée d'un bloc, ou `None` s'il n'est pas vérifié (réseau d'essai, bloc
/// antérieur à RandomX).
pub fn floor(net: Net, height: u64) -> Option<u64> {
  if net != Net::Mainnet {
    return None;
  }
  MAINNET_FLOORS.iter().rev().find(|(from, _)| height >= *from).map(|(_, floor)| *floor)
}

/// Hauteur du bloc dont le hash sert de graine RandomX au bloc `height` (`rx_seedheight`).
pub fn seed_height(height: u64) -> u64 {
  if height <= SEED_EPOCH + SEED_LAG {
    0
  } else {
    (height - SEED_LAG - 1) & !(SEED_EPOCH - 1)
  }
}

/// Vrai si `hash` (entier de 256 bits, petit-boutiste) satisfait `difficulty` : la règle du
/// consensus, hash × difficulté < 2^256.
pub fn meets(hash: &[u8; 32], difficulty: u64) -> bool {
  let mut carry = 0u128;
  for word in hash.chunks_exact(8) {
    let word = u64::from_le_bytes(word.try_into().expect("8 octets"));
    carry = (u128::from(word) * u128::from(difficulty) + carry) >> 64;
  }
  carry == 0
}

/// Machines RandomX légères (256 Mio chacune) gardées d'un lot à l'autre, par graine.
#[derive(Default)]
pub struct Machines(Mutex<Vec<([u8; 32], Vm)>>);

impl Machines {
  /// Hash RandomX de `blob` avec la graine `seed`. Bloquant : crée la machine au besoin (~1 s).
  fn hash(&self, seed: [u8; 32], blob: &[u8]) -> Result<[u8; 32], String> {
    let mut machines = self.0.lock().unwrap_or_else(PoisonError::into_inner);
    let at = match machines.iter().position(|(s, _)| *s == seed) {
      Some(at) => at,
      None => {
        // Deux graines au plus : la courante et la précédente (un lot peut chevaucher deux époques).
        if machines.len() >= 2 {
          machines.remove(0);
        }
        machines.push((seed, Vm::light(&seed)?));
        machines.len() - 1
      }
    };
    Ok(machines[at].1.hash(blob))
  }

  /// Libère la mémoire des machines (verrouillage, changement de réseau).
  pub fn clear(&self) {
    self.0.lock().unwrap_or_else(PoisonError::into_inner).clear();
  }
}

/// Vérificateur pour un nœud et un réseau donnés.
pub struct Checker {
  pub net: Net,
  pub daemon: Daemon,
  pub machines: Arc<Machines>,
  /// Hash des blocs-graines déjà demandés au nœud.
  pub seeds: Arc<Mutex<Vec<(u64, [u8; 32])>>>,
}

impl Checker {
  async fn seed(&self, height: u64) -> Result<[u8; 32], String> {
    let at = seed_height(height);
    if let Some((_, hash)) = self.seeds.lock().unwrap_or_else(PoisonError::into_inner).iter().find(|(h, _)| *h == at) {
      return Ok(*hash);
    }
    // Le hash vient du nœud, sans contrôle : une fausse graine ne rend pas le travail moins cher,
    // RandomX coûte autant quelle que soit la clé.
    let reply = self
      .daemon
      .json_rpc_call("get_block_header_by_height", Some(format!(r#"{{"height":{at}}}"#)), 1 << 16)
      .await
      .map_err(|e| e.to_string())?;
    let reply: serde_json::Value = serde_json::from_str(&reply).map_err(|e| e.to_string())?;
    let mut hash = [0u8; 32];
    hex::decode_to_slice(reply["block_header"]["hash"].as_str().unwrap_or_default(), &mut hash)
      .map_err(|_| t("graine RandomX illisible", "unreadable RandomX seed").to_string())?;
    let mut seeds = self.seeds.lock().unwrap_or_else(PoisonError::into_inner);
    if seeds.len() >= 64 {
      seeds.remove(0);
    }
    seeds.push((at, hash));
    Ok(hash)
  }
}

impl PowCheck for Checker {
  fn check(&self, height: u64, blob: &[u8]) -> impl Send + Future<Output = Result<(), String>> {
    let blob = blob.to_vec();
    async move {
      let Some(floor) = floor(self.net, height) else { return Ok(()) };
      let seed = self.seed(height).await?;
      let machines = self.machines.clone();
      // RandomX (quelques ms, ~1 s à la création de la machine) : hors du runtime d'E/S.
      let hash = tokio::task::spawn_blocking(move || machines.hash(seed, &blob)).await.map_err(|e| e.to_string())??;
      if meets(&hash, floor) {
        Ok(())
      } else {
        Err(format!(
          "{} {height} : {}",
          t("bloc", "block"),
          t(
            "preuve de travail insuffisante, ce nœud a peut-être inventé ce bloc (changez de nœud)",
            "insufficient proof of work, this node may have made this block up (switch nodes)"
          )
        ))
      }
    }
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use monero_wallet::block::Block;

  #[test]
  fn floors_and_seed_heights() {
    assert_eq!(floor(Net::Stagenet, 3_900_000), None);
    assert_eq!(floor(Net::Mainnet, RANDOMX_FORK - 1), None);
    assert_eq!(floor(Net::Mainnet, RANDOMX_FORK), Some(4_000_000_000));
    assert_eq!(floor(Net::Mainnet, 3_799_999), Some(85_000_000_000));
    assert_eq!(floor(Net::Mainnet, 9_000_000), Some(100_000_000_000));
    // Les planchers ne baissent jamais d'un palier à l'autre.
    assert!(MAINNET_FLOORS.windows(2).all(|w| w[0].0 < w[1].0 && w[0].1 <= w[1].1));
    assert_eq!(seed_height(100), 0);
    assert_eq!(seed_height(3_800_003), 3_799_040);
    assert_eq!(seed_height(3_799_040 + 2048 + 64), 3_799_040);
    assert_eq!(seed_height(3_799_040 + 2048 + 65), 3_799_040 + 2048);
  }

  #[test]
  fn difficulty_rule() {
    let mut hash = [0u8; 32];
    assert!(meets(&hash, u64::MAX));
    // 2^255 : difficulté 1 passe, 2 non.
    hash[31] = 0x80;
    assert!(meets(&hash, 1) && !meets(&hash, 2));
    // 2^192 − 1 passe la difficulté 2^64 − 1, pas 2^192.
    let mut low = [0xffu8; 32];
    low[24 ..].fill(0);
    assert!(meets(&low, u64::MAX));
    low[24] = 1;
    assert!(!meets(&low, u64::MAX));
  }

  /// Bloc 3 800 003 de mainnet (4 transactions, difficulté 821 253 873 992) et le hash du
  /// bloc-graine 3 799 040, relevés le 1er décembre 2026. Vérifie toute la chaîne de calcul :
  /// sérialisation pour le hachage, graine, RandomX, règle de difficulté. Un seul octet faux et
  /// le hash ne passerait pas (une chance sur 8 × 10^11).
  #[test]
  fn real_mainnet_block_passes_and_a_forged_one_does_not() {
    const BLOCK: &str = "101098f0b3d706eaea2c92c34cb6b418eb3047e31085bc8448a559db065dc4c100f7bff8c9b791e70713d902fff7e70101ffc3f7e70101c0b0db9ac111032f7236f4396ab0723f18ef6f9d9b3d2c7b2966e8b09530cb7c0ae89cd88b9223aa82010321009e7757e3ce34e01e8d01d70a3600726b2cb0c005549b8cb43171572bcd5248b901e8aa029a028a07e56f31ba978a0abd1e3d405b4a1b547bdfce39bb0d418ddc2f023c0000086545c709cd00000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000470d6970082c19cdec7e52d03fe76aeb935777a91261f078adc81b9fc5c845ff715d6bda1dffbe43d23a2655d5aefebe46dabf91c9a98aae705fcd21031a0c3cc29406284073dfb1eef09272c425dfb4c077e949248be7035dcae28c4ef6d33930f2c7b4ae82496c00c79273492e02d3a492c511feeb8a9c3b1cd70dfe173a31f";
    const SEED: &str = "3c84566822d6a64abefa07e2980e99299f24440643e8a77201adb196604b1832";
    const DIFFICULTY: u64 = 821_253_873_992;

    let mut block = Block::read(&mut hex::decode(BLOCK).unwrap().as_slice()).unwrap();
    assert_eq!(block.number(), 3_800_003);
    assert_eq!(hex::encode(block.hash()), "b557cb952e6fc87259051c74649dfa65553d002305cd72c4faee680c8d38ce14");
    let mut seed = [0u8; 32];
    hex::decode_to_slice(SEED, &mut seed).unwrap();

    let machines = Machines::default();
    let hash = machines.hash(seed, &block.serialize_pow_hash()).unwrap();
    assert!(meets(&hash, DIFFICULTY), "le vrai bloc doit satisfaire sa difficulté");
    assert!(meets(&hash, floor(Net::Mainnet, 3_800_003).unwrap()));

    // Le même bloc avec une transaction changée (un paiement inventé, par exemple) : refusé.
    block.transactions[0][0] ^= 1;
    let forged = machines.hash(seed, &block.serialize_pow_hash()).unwrap();
    assert!(!meets(&forged, floor(Net::Mainnet, 3_800_003).unwrap()));
    // La machine est réutilisée pour la même graine.
    assert_eq!(machines.0.lock().unwrap().len(), 1);
  }
}
