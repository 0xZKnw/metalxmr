//! Langue des messages destinés à l'utilisateur : anglais (par défaut) ou français.
//! L'hôte (app native ou extension) la règle une fois au démarrage puis à chaque changement.

use core::sync::atomic::{AtomicBool, Ordering};

static FRENCH: AtomicBool = AtomicBool::new(false);

/// Règle la langue à partir d'un code ("fr", "fr-FR", "en"…). Tout ce qui n'est pas du français
/// donne l'anglais.
pub fn set_lang(code: &str) {
  FRENCH.store(code.trim().to_ascii_lowercase().starts_with("fr"), Ordering::Relaxed);
}

pub fn is_french() -> bool {
  FRENCH.load(Ordering::Relaxed)
}

/// Choisit la version française ou anglaise d'un message.
pub fn t(fr: &'static str, en: &'static str) -> &'static str {
  if is_french() {
    fr
  } else {
    en
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::Error;

  #[test]
  fn messages_follow_the_language() {
    set_lang("fr-FR");
    assert_eq!(Error::BadAmount.to_string(), "montant invalide");
    set_lang("en");
    assert_eq!(Error::BadAmount.to_string(), "invalid amount");
    assert_eq!(
      Error::NotEnoughFunds { available: 1_500_000_000_000, needed: 2_000_000_000_000 }.to_string(),
      "not enough funds: available 1.5, needed 2 (fees included)"
    );
    set_lang("de");
    assert!(!is_french());
  }
}
