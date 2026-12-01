//! Cœur du wallet MetalXMR.
//!
//! Ce crate ne fait aucune E/S : le réseau est fourni par l'hôte via `HttpTransport`
//! (Tor côté app native, `fetch` côté extension) et le stockage reçoit un blob déjà chiffré.

pub mod i18n;
pub mod keys;
pub mod vault;
pub mod wallet;

pub use keys::{Keys, Net};
pub use wallet::{check_address, Balance, Contact, HistoryEntry, NoPow, OfflineSend, PoolProgress, PowCheck, PreparedSend, ProvidesPool, SyncProgress, Wallet, Watcher};

pub use monero_daemon_rpc::{HttpTransport, MoneroDaemon};
pub use monero_wallet::interface::InterfaceError;

/// Erreurs remontées à l'interface.
#[derive(Debug, thiserror::Error)]
pub enum Error {
  #[error("{}", i18n::t("phrase mnémonique invalide", "invalid mnemonic"))]
  BadMnemonic,
  #[error("{}", i18n::t("mot de passe incorrect ou coffre corrompu", "wrong password or corrupted vault"))]
  BadPassword,
  #[error("{}", i18n::t("mot de passe trop faible : 10 caractères minimum, dont au moins 5 différents", "password too weak: at least 10 characters, 5 of them different"))]
  WeakPassword,
  #[error("{} {}", i18n::t("coffre illisible :", "unreadable vault:"), .0)]
  BadVault(String),
  #[error("{}", i18n::t("adresse invalide pour ce réseau", "invalid address for this network"))]
  BadAddress,
  #[error("{}", i18n::t("montant invalide", "invalid amount"))]
  BadAmount,
  #[error("{} {}, {} {} ({})", i18n::t("fonds insuffisants : disponible", "not enough funds: available"), format_xmr(*.available), i18n::t("requis", "needed"), format_xmr(*.needed), i18n::t("frais inclus", "fees included"))]
  NotEnoughFunds { available: u64, needed: u64 },
  #[error("{} {}", i18n::t("nœud :", "node:"), .0)]
  Node(String),
  #[error("{} {}", i18n::t("le nœud a renvoyé des données incohérentes :", "the node returned inconsistent data:"), .0)]
  NodeMisbehaved(String),
  #[error("{} {}", i18n::t("transaction :", "transaction:"), .0)]
  Tx(String),
  #[error("{}", i18n::t("portefeuille en lecture seule : il ne peut ni signer ni afficher de phrase secrète", "view-only wallet: it cannot sign or show a secret phrase"))]
  ViewOnly,
  #[error("{}", i18n::t("clé de vue invalide pour cette adresse", "invalid view key for this address"))]
  BadViewKey,
  #[error("{} {}", i18n::t("fichier illisible :", "unreadable file:"), .0)]
  BadFile(String),
}

pub type Result<T> = core::result::Result<T, Error>;

/// 1 XMR = 10^12 unités atomiques.
pub const ATOMIC_PER_XMR: u64 = 1_000_000_000_000;

/// Convertit "1.5" en unités atomiques sans passer par des flottants.
pub fn parse_xmr(s: &str) -> Result<u64> {
  let s = s.trim();
  let (int, frac) = s.split_once('.').unwrap_or((s, ""));
  if (int.is_empty() && frac.is_empty()) || frac.len() > 12 {
    return Err(Error::BadAmount);
  }
  if !int.chars().chain(frac.chars()).all(|c| c.is_ascii_digit()) {
    return Err(Error::BadAmount);
  }
  let int: u64 = if int.is_empty() { 0 } else { int.parse().map_err(|_| Error::BadAmount)? };
  let mut frac_s = frac.to_owned();
  while frac_s.len() < 12 {
    frac_s.push('0');
  }
  let frac: u64 = frac_s.parse().map_err(|_| Error::BadAmount)?;
  int.checked_mul(ATOMIC_PER_XMR).and_then(|v| v.checked_add(frac)).ok_or(Error::BadAmount)
}

/// Formate des unités atomiques en XMR ("1.5", "0.000001").
pub fn format_xmr(atomic: u64) -> String {
  let int = atomic / ATOMIC_PER_XMR;
  let frac = atomic % ATOMIC_PER_XMR;
  if frac == 0 {
    return int.to_string();
  }
  let frac = format!("{frac:012}");
  format!("{int}.{}", frac.trim_end_matches('0'))
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn amounts() {
    assert_eq!(parse_xmr("1").unwrap(), ATOMIC_PER_XMR);
    assert_eq!(parse_xmr("0.000000000001").unwrap(), 1);
    assert_eq!(parse_xmr(".5").unwrap(), ATOMIC_PER_XMR / 2);
    assert!(parse_xmr("1.0000000000001").is_err());
    assert!(parse_xmr("-1").is_err());
    assert!(parse_xmr("1e3").is_err());
    assert!(parse_xmr("99999999999999999999").is_err());
    assert_eq!(format_xmr(1_500_000_000_000), "1.5");
    assert_eq!(format_xmr(1), "0.000000000001");
    assert_eq!(format_xmr(0), "0");
  }
}
