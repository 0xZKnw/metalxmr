//! Coffre chiffré : Argon2id (dérivation depuis le mot de passe) + XChaCha20-Poly1305.
//!
//! Format : "MXMR" | version(1) | m_kib(4 LE) | t(4 LE) | p(4 LE) | sel(16) | nonce(24) | chiffré.
//! L'en-tête entier est authentifié (AAD) : modifier les paramètres Argon2 invalide le coffre.

use crate::i18n::t;
use argon2::{Algorithm, Argon2, Params, Version};
use chacha20poly1305::{
  aead::{Aead, KeyInit, Payload},
  XChaCha20Poly1305, XNonce,
};
use rand_core::{OsRng, RngCore};
use zeroize::Zeroizing;

use crate::{Error, Result};

const MAGIC: &[u8; 4] = b"MXMR";
const VERSION: u8 = 1;
const HEADER_LEN: usize = 4 + 1 + 12 + 16 + 24;

/// Paramètres Argon2id. 64 Mio / 3 passes : au-dessus du minimum OWASP, supportable en WASM.
#[derive(Clone, Copy)]
pub struct Kdf {
  pub m_kib: u32,
  pub t: u32,
  pub p: u32,
}

impl Default for Kdf {
  fn default() -> Self {
    Kdf { m_kib: 64 * 1024, t: 3, p: 1 }
  }
}

fn derive(password: &[u8], salt: &[u8], kdf: Kdf) -> Result<Zeroizing<[u8; 32]>> {
  // Bornes : refuse un coffre forgé qui demanderait une mémoire absurde ou un KDF trivial.
  if !(8 * 1024 ..= 1024 * 1024).contains(&kdf.m_kib) || !(1 ..= 16).contains(&kdf.t) || kdf.p != 1
  {
    return Err(Error::BadVault(t("paramètres Argon2 hors bornes", "Argon2 parameters out of bounds").into()));
  }
  let params = Params::new(kdf.m_kib, kdf.t, kdf.p, Some(32))
    .map_err(|e| Error::BadVault(e.to_string()))?;
  let mut key = Zeroizing::new([0u8; 32]);
  Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
    .hash_password_into(password, salt, key.as_mut())
    .map_err(|e| Error::BadVault(e.to_string()))?;
  Ok(key)
}

/// Clé dérivée gardée en mémoire tant que le wallet est ouvert : chaque sauvegarde rechiffre
/// avec un nonce neuf sans relancer Argon2. Effacée à la destruction.
pub struct Sealer {
  key: Zeroizing<[u8; 32]>,
  kdf: Kdf,
  salt: [u8; 16],
}

impl Sealer {
  pub fn new(password: &str) -> Result<Self> {
    Self::with_kdf(password, Kdf::default())
  }

  pub fn with_kdf(password: &str, kdf: Kdf) -> Result<Self> {
    let mut salt = [0u8; 16];
    OsRng.fill_bytes(&mut salt);
    Ok(Sealer { key: derive(password.as_bytes(), &salt, kdf)?, kdf, salt })
  }

  /// Vérifie un mot de passe contre la clé en mémoire (même sel, mêmes paramètres), sans relire
  /// le coffre sur disque : un fichier remplacé entre-temps ne peut pas fausser la vérification.
  pub fn check_password(&self, password: &str) -> Result<bool> {
    let candidate = derive(password.as_bytes(), &self.salt, self.kdf)?;
    // Comparaison en temps constant.
    let diff = candidate.iter().zip(self.key.iter()).fold(0u8, |acc, (a, b)| acc | (a ^ b));
    Ok(diff == 0)
  }

  pub fn seal(&self, plaintext: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(HEADER_LEN + plaintext.len() + 16);
    out.extend_from_slice(MAGIC);
    out.push(VERSION);
    out.extend_from_slice(&self.kdf.m_kib.to_le_bytes());
    out.extend_from_slice(&self.kdf.t.to_le_bytes());
    out.extend_from_slice(&self.kdf.p.to_le_bytes());
    out.extend_from_slice(&self.salt);
    // Nonce aléatoire de 192 bits : aucune collision réaliste même avec la clé réutilisée.
    let mut nonce = [0u8; 24];
    OsRng.fill_bytes(&mut nonce);
    out.extend_from_slice(&nonce);

    let cipher = XChaCha20Poly1305::new(self.key.as_ref().into());
    let ct = cipher
      .encrypt(XNonce::from_slice(&nonce), Payload { msg: plaintext, aad: &out })
      .map_err(|_| Error::BadVault(t("échec du chiffrement", "encryption failed").into()))?;
    out.extend_from_slice(&ct);
    Ok(out)
  }

  /// Déchiffre un coffre et renvoie le `Sealer` permettant de le réécrire.
  pub fn open(password: &str, blob: &[u8]) -> Result<(Self, Zeroizing<Vec<u8>>)> {
    if blob.len() < HEADER_LEN + 16 || &blob[.. 4] != MAGIC {
      return Err(Error::BadVault(t("en-tête inconnu", "unknown header").into()));
    }
    if blob[4] != VERSION {
      return Err(Error::BadVault(format!("{} {}", t("version non prise en charge :", "unsupported version:"), blob[4])));
    }
    let u32_at = |i: usize| u32::from_le_bytes(blob[i .. i + 4].try_into().expect("4 octets"));
    let kdf = Kdf { m_kib: u32_at(5), t: u32_at(9), p: u32_at(13) };
    let salt: [u8; 16] = blob[17 .. 33].try_into().expect("16 octets");
    let nonce = &blob[33 .. 57];
    let (header, ct) = blob.split_at(HEADER_LEN);

    let key = derive(password.as_bytes(), &salt, kdf)?;
    let cipher = XChaCha20Poly1305::new(key.as_ref().into());
    let plain = cipher
      .decrypt(XNonce::from_slice(nonce), Payload { msg: ct, aad: header })
      .map(Zeroizing::new)
      .map_err(|_| Error::BadPassword)?;
    Ok((Sealer { key, kdf, salt }, plain))
  }
}

/// Longueur minimale d'un nouveau mot de passe, en caractères.
pub const MIN_PASSWORD_CHARS: usize = 10;
/// Nombre minimal de caractères différents dans un nouveau mot de passe.
pub const MIN_PASSWORD_DISTINCT: usize = 5;

/// Refuse un nouveau mot de passe trop faible. Le coffre est un fichier : quiconque le copie peut
/// essayer des mots de passe hors ligne, seule leur robustesse le protège alors. Ne s'applique
/// qu'à la création et au changement : un coffre existant s'ouvre toujours avec son mot de passe.
pub fn check_new_password(password: &str) -> Result<()> {
  // Sans copie du mot de passe : on compte les caractères jamais vus plus tôt dans la chaîne.
  let distinct = password
    .chars()
    .enumerate()
    .filter(|(i, c)| !password.chars().take(*i).any(|earlier| earlier == *c))
    .count();
  if password.chars().count() < MIN_PASSWORD_CHARS || distinct < MIN_PASSWORD_DISTINCT {
    return Err(Error::WeakPassword);
  }
  Ok(())
}

pub fn seal_with(password: &str, plaintext: &[u8], kdf: Kdf) -> Result<Vec<u8>> {
  Sealer::with_kdf(password, kdf)?.seal(plaintext)
}

pub fn open(password: &str, blob: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
  Sealer::open(password, blob).map(|(_, plain)| plain)
}

#[cfg(test)]
mod tests {
  use super::*;

  const FAST: Kdf = Kdf { m_kib: 8 * 1024, t: 1, p: 1 };

  #[test]
  fn roundtrip_and_wrong_password() {
    let blob = seal_with("correct horse", b"secret", FAST).unwrap();
    assert_eq!(open("correct horse", &blob).unwrap().as_slice(), b"secret");
    assert!(matches!(open("wrong", &blob), Err(Error::BadPassword)));
  }

  #[test]
  fn tampering_is_detected() {
    let blob = seal_with("pw", b"secret", FAST).unwrap();
    for i in [5usize, 20, 40, blob.len() - 1] {
      let mut bad = blob.clone();
      bad[i] ^= 1;
      assert!(open("pw", &bad).is_err(), "octet {i} modifié sans détection");
    }
  }

  #[test]
  fn sealer_reseals_without_password() {
    let (sealer, _) = Sealer::open("pw", &seal_with("pw", b"v1", FAST).unwrap()).unwrap();
    let blob = sealer.seal(b"v2").unwrap();
    assert_eq!(open("pw", &blob).unwrap().as_slice(), b"v2");
  }

  #[test]
  fn checks_password_in_memory() {
    let (sealer, _) = Sealer::open("pw", &seal_with("pw", b"v1", FAST).unwrap()).unwrap();
    assert!(sealer.check_password("pw").unwrap());
    assert!(!sealer.check_password("pw2").unwrap());
  }

  #[test]
  fn fresh_salt_and_nonce_each_time() {
    let a = seal_with("pw", b"secret", FAST).unwrap();
    let b = seal_with("pw", b"secret", FAST).unwrap();
    assert_ne!(a, b);
  }

  #[test]
  fn new_passwords_must_be_strong_enough() {
    assert!(check_new_password("mot de passe d'essai").is_ok());
    assert!(check_new_password("Tr0ub4dor&3").is_ok());
    // Trop court, même varié.
    assert!(matches!(check_new_password("aB3$efgh9"), Err(Error::WeakPassword)));
    // Assez long mais presque un seul caractère.
    assert!(matches!(check_new_password("aaaaaaaaaaaa"), Err(Error::WeakPassword)));
    assert!(matches!(check_new_password("abababababab"), Err(Error::WeakPassword)));
    // Les caractères non ASCII comptent pour un caractère, pas pour leurs octets.
    assert!(matches!(check_new_password("éèàùç"), Err(Error::WeakPassword)));
  }

  #[test]
  fn refuses_absurd_kdf_params() {
    let mut blob = seal_with("pw", b"secret", FAST).unwrap();
    blob[5 .. 9].copy_from_slice(&u32::MAX.to_le_bytes());
    assert!(matches!(open("pw", &blob), Err(Error::BadVault(_))));
  }
}
