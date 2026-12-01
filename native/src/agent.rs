//! Accès des agents IA au wallet, par la commande `mxmr` (voir `cli/`).
//!
//! Modèle de sécurité, du plus solide au plus souple :
//!
//! 1. **Un wallet à part.** L'agent ne touche jamais au wallet principal : il dispose d'un wallet
//!    dérivé (`Wallet::child`), que l'utilisateur alimente lui-même. Monero ne sait pas imposer de
//!    plafond sur la chaîne ; la perte maximale est donc le solde de ce wallet, quoi qu'il arrive.
//! 2. **Aucune clé hors de l'app.** `mxmr` n'est qu'un client : il parle à l'app par un socket
//!    local réservé à l'utilisateur, et aucune commande ne rend une clé ou une phrase secrète.
//! 3. **Des limites appliquées ici**, pas par l'agent : plafond par paiement et par jour, et
//!    approbation humaine pour un destinataire inconnu ou un dépassement. La politique, les jetons
//!    et le registre des paiements vivent dans des coffres chiffrés : modifier un fichier ne
//!    permet ni de relever une limite ni d'effacer ce qui a déjà été dépensé aujourd'hui.
//!
//! Ce que cela ne couvre pas : un programme malveillant du même compte macOS peut s'en prendre à
//! l'app elle-même (elle est signée localement). D'où le point 1 : n'y mettre que ce qu'on accepte
//! de perdre.

use metalxmr_core::i18n::t;
use std::{
  collections::VecDeque,
  future::Future,
  os::unix::fs::PermissionsExt,
  path::{Path, PathBuf},
  pin::Pin,
  sync::Arc,
  time::Duration,
};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use monero_wallet::interface::prelude::*;
use metalxmr_core::{check_address, format_xmr, parse_xmr, Error, MoneroDaemon, Net, Wallet};

use crate::net::NodeTransport;

type Daemon = MoneroDaemon<NodeTransport>;

/// Nom du socket dans le dossier de données de l'app.
pub const SOCKET: &str = "agent.sock";
/// Clé de la configuration dans le coffre du wallet principal.
pub const CONFIG_KEY: &str = "agent";
/// Clé du registre dans le coffre du wallet d'agent.
const LEDGER_KEY: &str = "ledger";
/// Libellé de dérivation du wallet d'agent.
pub const CHILD_LABEL: &str = "agent";

/// Taille maximale d'une requête reçue sur le socket.
const MAX_REQUEST: usize = 16 << 10;
/// Connexions traitées en même temps.
const MAX_CONNECTIONS: usize = 8;
/// Une demande en attente d'approbation expire après ce délai (secondes).
pub const PENDING_TTL: u64 = 15 * 60;
/// Demandes en attente au plus : un agent ne peut pas noyer l'utilisateur sous les approbations.
const MAX_PENDING: usize = 5;
/// Entrées gardées dans le registre.
const MAX_LEDGER: usize = 300;
/// Demandes de paiement ou d'adresse par minute.
const RATE_MAX: usize = 10;
/// Sans clé d'idempotence, une demande identique dans ce délai (secondes) est la même demande.
const DUPLICATE_WINDOW: u64 = 10 * 60;
const MAX_REASON: usize = 200;
const MAX_NAME: usize = 40;
const MAX_TOKENS: usize = 16;
const MAX_TRUSTED: usize = 200;
/// Durée maximale d'une session d'agent, en heures.
pub const MAX_SESSION_HOURS: u64 = 24;

pub fn unix_now() -> u64 {
  std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn random_hex(bytes: usize) -> Result<String, String> {
  let mut buf = vec![0u8; bytes];
  // SAFETY : tampon valide de `bytes` octets (≤ 256, la limite de getentropy).
  if unsafe { libc::getentropy(buf.as_mut_ptr().cast(), buf.len()) } != 0 {
    return Err(t("générateur aléatoire indisponible", "random generator unavailable").into());
  }
  Ok(hex::encode(buf))
}

fn clean(text: &str, max: usize) -> String {
  text.chars().filter(|c| !c.is_control()).take(max).collect::<String>().trim().to_owned()
}

fn token_hash(token: &str) -> String {
  hex::encode(Sha256::digest(token.as_bytes()))
}

/// Comparaison en temps constant de deux empreintes hexadécimales.
fn same_hash(a: &str, b: &str) -> bool {
  a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Policy {
  /// Au-delà, le paiement attend une approbation (unités atomiques).
  pub max_per_payment: u64,
  /// Total dépensé sans approbation sur 24 heures glissantes, frais compris.
  pub max_per_day: u64,
  /// Un destinataire jamais approuvé par l'utilisateur exige une approbation.
  pub approve_new_recipients: bool,
}

impl Default for Policy {
  fn default() -> Self {
    Policy { max_per_payment: 50_000_000_000, max_per_day: 200_000_000_000, approve_new_recipients: true }
  }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Token {
  pub name: String,
  /// SHA-256 du jeton : le jeton lui-même n'est montré qu'une fois, à sa création.
  hash: String,
  pub created: u64,
}

/// Ce que le wallet principal garde sur son agent, dans son coffre.
#[derive(Clone, Serialize, Deserialize)]
pub struct Config {
  /// Mot de passe du coffre du wallet d'agent (aléatoire).
  pub key: String,
  #[serde(default)]
  pub policy: Policy,
  #[serde(default)]
  pub tokens: Vec<Token>,
  /// Destinataires que l'agent peut payer sans approbation, dans les limites.
  #[serde(default)]
  pub trusted: Vec<String>,
}

impl Config {
  pub fn new() -> Result<Self, String> {
    Ok(Config { key: random_hex(32)?, policy: Policy::default(), tokens: vec![], trusted: vec![] })
  }

  pub fn read(wallet: &Wallet) -> Option<Self> {
    serde_json::from_str(wallet.extra(CONFIG_KEY)?).ok()
  }

  pub fn write(&self, wallet: &mut Wallet) -> Result<(), String> {
    let text = serde_json::to_string(self).map_err(|e| e.to_string())?;
    wallet.set_extra(CONFIG_KEY, Some(text)).map_err(|e| e.to_string())
  }

  /// Crée un jeton pour un agent nommé et le rend, une seule fois.
  pub fn add_token(&mut self, name: &str) -> Result<String, String> {
    let name = clean(name, MAX_NAME);
    if name.is_empty() {
      return Err(t("nom de l'agent vide", "empty agent name").into());
    }
    if self.tokens.iter().any(|k| k.name == name) {
      return Err(t("un agent porte déjà ce nom", "an agent already has this name").into());
    }
    if self.tokens.len() >= MAX_TOKENS {
      return Err(t("trop d'agents", "too many agents").into());
    }
    let token = format!("mxmr_{}", random_hex(24)?);
    self.tokens.push(Token { name, hash: token_hash(&token), created: unix_now() });
    Ok(token)
  }

  pub fn revoke_token(&mut self, name: &str) {
    self.tokens.retain(|k| k.name != name);
  }

  pub fn trust(&mut self, net: Net, address: &str) -> Result<(), String> {
    let address = check_address(net, address).map_err(|e| e.to_string())?;
    if self.trusted.contains(&address) {
      return Ok(());
    }
    if self.trusted.len() >= MAX_TRUSTED {
      return Err(t("trop de destinataires de confiance", "too many trusted recipients").into());
    }
    self.trusted.push(address);
    Ok(())
  }

  pub fn untrust(&mut self, address: &str) {
    self.trusted.retain(|a| a != address.trim());
  }

  /// Nom de l'agent qui présente ce jeton.
  fn authorize(&self, token: &str) -> Option<&str> {
    let hash = token_hash(token);
    // Toutes les empreintes sont comparées : la durée ne dit pas laquelle a failli correspondre.
    self.tokens.iter().fold(None, |found, k| if same_hash(&k.hash, &hash) { Some(k.name.as_str()) } else { found })
  }

  pub fn json(&self) -> Value {
    json!({
      "policy": {
        "max_per_payment": format_xmr(self.policy.max_per_payment),
        "max_per_day": format_xmr(self.policy.max_per_day),
        "approve_new_recipients": self.policy.approve_new_recipients,
      },
      "tokens": self.tokens.iter().map(|k| json!({ "name": k.name, "created": k.created })).collect::<Vec<_>>(),
      "trusted": self.trusted,
    })
  }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
  /// Attend l'approbation de l'utilisateur.
  Pending,
  Sent,
  Denied,
  /// Personne n'a répondu à temps.
  Expired,
  Failed,
  /// Fonds repris par l'utilisateur vers son wallet principal (hors plafond du jour).
  Swept,
}

/// Une demande de paiement et ce qu'elle est devenue.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Entry {
  pub id: String,
  pub time: u64,
  pub agent: String,
  pub dest: String,
  pub amount: u64,
  #[serde(default)]
  pub fee: u64,
  pub reason: String,
  /// Clé d'idempotence fournie par l'agent (vide : aucune).
  #[serde(default)]
  pub key: String,
  pub status: Status,
  #[serde(default)]
  pub tx: String,
  /// Pourquoi une approbation a été demandée ("new_recipient", "over_payment_limit",
  /// "over_daily_limit"), ou vide.
  #[serde(default)]
  pub why: String,
  /// Qui a décidé : "auto" (dans les limites) ou "human".
  #[serde(default)]
  pub by: String,
  #[serde(default)]
  pub error: String,
}

impl Entry {
  pub fn json(&self) -> Value {
    json!({
      "id": self.id, "time": self.time, "agent": self.agent, "dest": self.dest,
      "amount": format_xmr(self.amount), "fee": format_xmr(self.fee), "reason": self.reason,
      "status": self.status, "tx": self.tx, "why": self.why, "by": self.by, "error": self.error,
      "expires": if self.status == Status::Pending { Some(self.time + PENDING_TTL) } else { None },
    })
  }
}

/// Refus d'une requête d'agent : un code stable (pour `mxmr`) et un message.
#[derive(Debug)]
pub struct Refusal {
  pub code: &'static str,
  pub message: String,
}

fn refuse(code: &'static str, message: impl Into<String>) -> Refusal {
  Refusal { code, message: message.into() }
}

fn invalid(message: impl Into<String>) -> Refusal {
  refuse("invalid", message)
}

#[derive(Debug, PartialEq, Eq)]
pub enum Decision {
  /// Dans les limites : payé sans rien demander.
  Auto,
  /// Demande une approbation, avec le motif.
  Ask(&'static str),
}

/// Total parti sur les dernières 24 heures, frais compris.
pub fn spent_today(ledger: &[Entry], now: u64) -> u64 {
  ledger
    .iter()
    .filter(|e| e.status == Status::Sent && e.time + 86_400 > now)
    .fold(0u64, |acc, e| acc.saturating_add(e.amount).saturating_add(e.fee))
}

/// Le cœur de la politique : ce paiement peut-il partir sans l'utilisateur ?
pub fn decide(policy: &Policy, trusted: &[String], ledger: &[Entry], now: u64, dest: &str, amount: u64) -> Decision {
  if amount > policy.max_per_payment {
    return Decision::Ask("over_payment_limit");
  }
  if spent_today(ledger, now).saturating_add(amount) > policy.max_per_day {
    return Decision::Ask("over_daily_limit");
  }
  if policy.approve_new_recipients && !trusted.iter().any(|a| a == dest) {
    return Decision::Ask("new_recipient");
  }
  Decision::Auto
}

/// Session d'agent ouverte par l'utilisateur : le wallet d'agent déverrouillé, pour un temps borné.
pub struct Session {
  pub wallet: Wallet,
  pub path: PathBuf,
  /// Connexion au nœud propre à l'agent : ses envois ne partagent pas de circuit Tor avec ceux
  /// du wallet principal.
  pub daemon: Daemon,
  pub config: Config,
  /// Fin de la session (heure Unix).
  pub until: u64,
  /// Coupe-circuit : tout est refusé tant qu'il est levé.
  pub paused: bool,
  /// La session survit au verrouillage du wallet principal (choix de l'utilisateur).
  pub keep_when_locked: bool,
  ledger: Vec<Entry>,
  calls: VecDeque<u64>,
}

impl Session {
  pub fn new(wallet: Wallet, path: PathBuf, daemon: Daemon, config: Config, until: u64, keep_when_locked: bool) -> Self {
    let mut ledger: Vec<Entry> = wallet.extra(LEDGER_KEY).and_then(|text| serde_json::from_str(text).ok()).unwrap_or_default();
    // Une demande restée en attente d'une session précédente n'a plus personne pour l'attendre.
    for entry in ledger.iter_mut().filter(|e| e.status == Status::Pending) {
      entry.status = Status::Expired;
    }
    Session { wallet, path, daemon, config, until, paused: false, keep_when_locked, ledger, calls: VecDeque::new() }
  }

  pub fn expired(&self) -> bool {
    unix_now() >= self.until
  }

  fn persist(&mut self) -> Result<(), String> {
    if self.ledger.len() > MAX_LEDGER {
      // Les plus anciennes partent d'abord, jamais une demande encore en attente ni un envoi des
      // dernières 24 heures (il compte dans le plafond du jour).
      let now = unix_now();
      let mut excess = self.ledger.len() - MAX_LEDGER;
      self.ledger.retain(|e| {
        let keep = excess == 0 || e.status == Status::Pending || (e.status == Status::Sent && e.time + 86_400 > now);
        if !keep {
          excess -= 1;
        }
        keep
      });
    }
    let text = serde_json::to_string(&self.ledger).map_err(|e| e.to_string())?;
    self.wallet.set_extra(LEDGER_KEY, Some(text)).map_err(|e| e.to_string())?;
    crate::app::save(&self.wallet, &self.path)
  }

  fn expire_pending(&mut self, now: u64) {
    for entry in self.ledger.iter_mut().filter(|e| e.status == Status::Pending && e.time + PENDING_TTL <= now) {
      entry.status = Status::Expired;
    }
  }

  fn rate_limit(&mut self, now: u64) -> Result<(), Refusal> {
    while self.calls.front().is_some_and(|at| at + 60 <= now) {
      self.calls.pop_front();
    }
    if self.calls.len() >= RATE_MAX {
      return Err(refuse("rate", t("trop de demandes, réessayez dans une minute", "too many requests, retry in a minute")));
    }
    self.calls.push_back(now);
    Ok(())
  }

  fn find(&self, id: &str) -> Option<usize> {
    self.ledger.iter().position(|e| e.id == id)
  }

  /// Entrée telle que l'agent la voit, avec la preuve de paiement d'un envoi.
  fn view(&self, index: usize, duplicate: bool) -> Value {
    let entry = &self.ledger[index];
    let mut out = entry.json();
    if entry.status == Status::Sent {
      if let Some((tx_key, _)) = self.wallet.tx_proof(&entry.tx) {
        out["tx_key"] = json!(tx_key);
      }
    }
    if duplicate {
      out["duplicate"] = json!(true);
    }
    out
  }

  pub fn limits(&self) -> Value {
    let spent = spent_today(&self.ledger, unix_now());
    json!({
      "max_per_payment": format_xmr(self.config.policy.max_per_payment),
      "max_per_day": format_xmr(self.config.policy.max_per_day),
      "spent_today": format_xmr(spent),
      "remaining_today": format_xmr(self.config.policy.max_per_day.saturating_sub(spent)),
      "approve_new_recipients": self.config.policy.approve_new_recipients,
      "trusted_recipients": self.config.trusted,
      "pending_ttl_seconds": PENDING_TTL,
    })
  }

  fn balance(&self) -> Value {
    let b = self.wallet.balance();
    json!({
      "balance": format_xmr(b.total), "unlocked": format_xmr(b.unlocked), "pending_out": format_xmr(b.pending_out),
      "scanned_height": self.wallet.scanned_height(),
    })
  }

  /// Ce que l'app affiche : état, wallet, politique, demandes en attente et journal.
  pub fn info(&mut self) -> Value {
    self.expire_pending(unix_now());
    let mut out = self.config.json();
    let b = self.wallet.balance();
    out["active"] = json!(true);
    out["configured"] = json!(true);
    out["until"] = json!(self.until);
    out["paused"] = json!(self.paused);
    out["keep_when_locked"] = json!(self.keep_when_locked);
    out["address"] = json!(self.wallet.primary_address());
    out["balance"] = json!(format_xmr(b.total));
    out["unlocked"] = json!(format_xmr(b.unlocked));
    out["scanned_height"] = json!(self.wallet.scanned_height());
    out["spent_today"] = json!(format_xmr(spent_today(&self.ledger, unix_now())));
    out["pending"] = json!(self.ledger.iter().filter(|e| e.status == Status::Pending).map(Entry::json).collect::<Vec<_>>());
    out["log"] = json!(self.ledger.iter().rev().take(50).map(Entry::json).collect::<Vec<_>>());
    out
  }

  /// Requête d'un agent, reçue sur le socket. `cmd` hors de cette liste : refusée. Aucune de ces
  /// commandes ne rend de clé, et aucune ne modifie la politique.
  pub async fn request(&mut self, req: &Value) -> Result<Value, Refusal> {
    let cmd = req.get("cmd").and_then(Value::as_str).unwrap_or_default();
    if self.paused {
      return Err(refuse("paused", t("l'utilisateur a suspendu les agents", "the user has paused agents")));
    }
    let token = req.get("token").and_then(Value::as_str).unwrap_or_default();
    let agent = self
      .config
      .authorize(token)
      .ok_or_else(|| refuse("unauthorized", t("jeton absent ou révoqué", "missing or revoked token")))?
      .to_owned();
    let now = unix_now();
    self.expire_pending(now);

    match cmd {
      "status" => Ok(json!({
        "agent": agent, "net": net_name(self.wallet.net()), "session_until": self.until,
        "session_seconds_left": self.until.saturating_sub(now), "balance": self.balance(),
      })),

      "balance" => Ok(self.balance()),

      "limits" => Ok(self.limits()),

      "pay" => self.pay(&agent, req, now).await,

      "request" => {
        let id = req.get("id").and_then(Value::as_str).unwrap_or_default();
        let index = self.find(id).ok_or_else(|| refuse("not_found", t("demande inconnue", "unknown request")))?;
        Ok(self.view(index, false))
      }

      "requests" => Ok(json!(self.ledger.iter().rev().take(20).map(Entry::json).collect::<Vec<_>>())),

      "receive" => {
        self.rate_limit(now)?;
        let label = clean(req.get("label").and_then(Value::as_str).unwrap_or_default(), 60);
        let (index, address) = self.wallet.new_subaddress();
        if !label.is_empty() {
          self.wallet.set_label(index, &label).map_err(|e| invalid(e.to_string()))?;
        }
        self.persist().map_err(|e| refuse("failed", e))?;
        Ok(json!({ "index": index, "address": address, "label": label }))
      }

      "history" => Ok(json!(self
        .wallet
        .history()
        .into_iter()
        .take(50)
        .map(|e| json!({
          "tx": e.tx, "amount": format_xmr(e.amount), "incoming": e.incoming, "fee": e.fee.map(format_xmr),
          "dest": e.dest, "height": e.height, "time": e.time, "confirmations": e.confirmations,
          "subaddress": e.subaddress, "label": e.subaddress.and_then(|i| self.wallet.label(i)),
        }))
        .collect::<Vec<_>>())),

      "proof" => {
        let tx = req.get("tx").and_then(Value::as_str).unwrap_or_default();
        let (tx_key, dests) = self.wallet.tx_proof(tx).ok_or_else(|| {
          refuse("not_found", t("aucune preuve pour cette transaction", "no proof for this transaction"))
        })?;
        let dests: Vec<Value> = dests.iter().map(|(dest, amount)| json!({ "dest": dest, "amount": format_xmr(*amount) })).collect();
        Ok(json!({ "tx": tx, "tx_key": tx_key, "dests": dests }))
      }

      _ => Err(invalid(format!("{} {}", t("commande inconnue :", "unknown command:"), clean(cmd, 40)))),
    }
  }

  async fn pay(&mut self, agent: &str, req: &Value, now: u64) -> Result<Value, Refusal> {
    let text = |key: &str| req.get(key).and_then(Value::as_str).unwrap_or_default();
    let dest = check_address(self.wallet.net(), text("dest")).map_err(|e| invalid(e.to_string()))?;
    // Jamais « tout » : un agent demande un montant précis.
    let amount = parse_xmr(text("amount")).map_err(|e| invalid(e.to_string()))?;
    if amount == 0 {
      return Err(invalid(Error::BadAmount.to_string()));
    }
    let reason = clean(text("reason"), MAX_REASON);
    if reason.chars().count() < 3 {
      return Err(invalid(t("motif du paiement requis (--reason)", "a reason for the payment is required (--reason)")));
    }
    let key = text("key");
    if key.len() > 64 || !key.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c)) {
      return Err(invalid(t("clé d'idempotence invalide", "invalid idempotency key")));
    }

    // Idempotence : un agent qui relance sa commande ne paie pas deux fois.
    let earlier = if key.is_empty() {
      self.ledger.iter().rposition(|e| {
        e.key.is_empty()
          && e.agent == agent
          && e.dest == dest
          && e.amount == amount
          && e.reason == reason
          && e.time + DUPLICATE_WINDOW > now
          && matches!(e.status, Status::Pending | Status::Sent)
      })
    } else {
      self.ledger.iter().rposition(|e| e.key == key && e.agent == agent)
    };
    if let Some(index) = earlier {
      let entry = &self.ledger[index];
      if entry.dest != dest || entry.amount != amount {
        return Err(invalid(t(
          "cette clé d'idempotence a déjà servi pour un autre paiement",
          "this idempotency key was already used for a different payment",
        )));
      }
      match entry.status {
        // Un échec ou une expiration n'a rien payé : la même clé peut retenter.
        Status::Failed | Status::Expired => {
          self.ledger.remove(index);
        }
        _ => return Ok(self.view(index, true)),
      }
    }

    self.rate_limit(now)?;
    let decision = decide(&self.config.policy, &self.config.trusted, &self.ledger, now, &dest, amount);
    let mut entry = Entry {
      id: random_hex(8).map_err(|e| refuse("failed", e))?,
      time: now,
      agent: agent.to_owned(),
      dest,
      amount,
      fee: 0,
      reason,
      key: key.to_owned(),
      status: Status::Pending,
      tx: String::new(),
      why: String::new(),
      by: String::new(),
      error: String::new(),
    };
    match decision {
      Decision::Ask(why) => {
        if self.ledger.iter().filter(|e| e.status == Status::Pending).count() >= MAX_PENDING {
          return Err(refuse("rate", t(
            "trop de demandes en attente d'approbation",
            "too many requests are already waiting for approval",
          )));
        }
        entry.why = why.into();
        self.ledger.push(entry);
        self.persist().map_err(|e| refuse("failed", e))?;
        Ok(self.view(self.ledger.len() - 1, false))
      }
      Decision::Auto => {
        entry.by = "auto".into();
        self.ledger.push(entry);
        let index = self.ledger.len() - 1;
        self.execute(index).await?;
        Ok(self.view(index, false))
      }
    }
  }

  /// Signe et diffuse le paiement d'une entrée. L'entrée finit « sent » ou « failed », et le
  /// coffre est enregistré dans les deux cas.
  async fn execute(&mut self, index: usize) -> Result<(), Refusal> {
    let (dest, amount) = (self.ledger[index].dest.clone(), self.ledger[index].amount);
    let outcome = async {
      let prepared = self.wallet.prepare_send(&self.daemon, &[(dest, Some(amount))], FeePriority::Normal).await?;
      let fee = prepared.fee;
      let tx = self.wallet.commit_send(&self.daemon, prepared).await?;
      Ok::<_, Error>((tx, fee))
    }
    .await;
    let result = match outcome {
      Ok((tx, fee)) => {
        let entry = &mut self.ledger[index];
        entry.status = Status::Sent;
        entry.tx = tx;
        entry.fee = fee;
        Ok(())
      }
      Err(e) => {
        let balance = self.wallet.balance();
        let refusal = match &e {
          // Le solde existe mais n'est pas encore dépensable : monnaie d'un envoi récent ou
          // dépôt pas encore confirmé (10 blocs, une vingtaine de minutes).
          Error::NotEnoughFunds { .. } if balance.total >= amount => refuse("funds_locked", format!(
            "{} ({} {}, {} {})",
            t("fonds pas encore disponibles, réessayez dans une vingtaine de minutes", "funds not available yet, retry in about twenty minutes"),
            format_xmr(balance.unlocked), t("disponibles", "available"), format_xmr(balance.total), t("au total", "in total"),
          )),
          Error::NotEnoughFunds { .. } => refuse("funds", e.to_string()),
          _ => refuse("failed", e.to_string()),
        };
        let entry = &mut self.ledger[index];
        entry.status = Status::Failed;
        entry.error = crate::net::untrusted_text(&refusal.message, 200);
        Err(refusal)
      }
    };
    self.persist().map_err(|e| refuse("failed", e))?;
    result
  }

  /// L'utilisateur approuve une demande en attente : le paiement part.
  pub async fn approve(&mut self, id: &str) -> Result<Value, String> {
    self.expire_pending(unix_now());
    let index = self.find(id).ok_or(t("demande inconnue", "unknown request"))?;
    if self.ledger[index].status != Status::Pending {
      return Err(t("cette demande n'attend plus de réponse", "this request is no longer waiting").into());
    }
    self.ledger[index].by = "human".into();
    self.execute(index).await.map_err(|r| r.message)?;
    Ok(self.ledger[index].json())
  }

  pub fn deny(&mut self, id: &str) -> Result<(), String> {
    let index = self.find(id).ok_or(t("demande inconnue", "unknown request"))?;
    if self.ledger[index].status == Status::Pending {
      self.ledger[index].status = Status::Denied;
      self.ledger[index].by = "human".into();
      self.persist()?;
    }
    Ok(())
  }

  /// Destinataire d'une demande (pour l'ajouter aux destinataires de confiance à l'approbation).
  pub fn dest_of(&self, id: &str) -> Option<String> {
    self.find(id).map(|i| self.ledger[i].dest.clone())
  }

  /// Renvoie tout le solde disponible à `dest` (le wallet principal).
  pub async fn sweep(&mut self, dest: &str) -> Result<String, String> {
    let prepared = self.wallet.prepare_send(&self.daemon, &[(dest.to_owned(), None)], FeePriority::Normal).await.map_err(|e| e.to_string())?;
    let (amount, fee) = (prepared.amount, prepared.fee);
    let tx = self.wallet.commit_send(&self.daemon, prepared).await.map_err(|e| e.to_string())?;
    self.ledger.push(Entry {
      id: random_hex(8)?,
      time: unix_now(),
      agent: String::new(),
      dest: dest.to_owned(),
      amount,
      fee,
      reason: t("retour vers le portefeuille principal", "returned to the main wallet").into(),
      key: String::new(),
      status: Status::Swept,
      tx: tx.clone(),
      why: "sweep".into(),
      by: "human".into(),
      error: String::new(),
    });
    self.persist()?;
    Ok(tx)
  }

  /// Un lot de synchronisation. Rend vrai quand le wallet est à jour.
  pub async fn sync<D: ProvidesBlockchainMeta + ProvidesScannableBlocks>(&mut self, blocks: &D, max: u64) -> Result<bool, String> {
    let before = self.wallet.scanned_height();
    let progress = self.wallet.sync(blocks, max).await.map_err(|e| e.to_string())?;
    if self.wallet.scanned_height() != before {
      crate::app::save(&self.wallet, &self.path)?;
    }
    Ok(progress.done)
  }
}

fn net_name(net: Net) -> &'static str {
  match net {
    Net::Mainnet => "mainnet",
    Net::Stagenet => "stagenet",
    Net::Testnet => "testnet",
  }
}

// --- Socket local -----------------------------------------------------------------------------

pub type Handler = Arc<dyn Fn(Value) -> Pin<Box<dyn Future<Output = Value> + Send>> + Send + Sync>;

/// Réponse d'erreur du socket.
pub fn refusal_json(refusal: &Refusal) -> Value {
  json!({ "ok": false, "code": refusal.code, "error": crate::net::untrusted_text(&refusal.message, 300) })
}

/// Ouvre le socket et sert les requêtes : une ligne JSON par connexion, une ligne en réponse.
/// À appeler dans le runtime tokio. La tâche rendue tourne jusqu'à son abandon.
pub fn serve(path: &Path, handler: Handler) -> Result<tokio::task::JoinHandle<()>, String> {
  let io = |e: std::io::Error| format!("{} {e}", t("socket des agents :", "agent socket:"));
  // Un socket resté d'une exécution précédente n'a plus de serveur.
  let _ = std::fs::remove_file(path);
  let listener = tokio::net::UnixListener::bind(path).map_err(io)?;
  // Le dossier de données est déjà privé (0700) ; le socket l'est aussi.
  std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).map_err(io)?;
  let slots = Arc::new(tokio::sync::Semaphore::new(MAX_CONNECTIONS));
  Ok(tokio::spawn(async move {
    loop {
      let Ok((stream, _)) = listener.accept().await else {
        tokio::time::sleep(Duration::from_millis(200)).await;
        continue;
      };
      let Ok(slot) = slots.clone().try_acquire_owned() else { continue };
      let handler = handler.clone();
      tokio::spawn(async move {
        let _slot = slot;
        let _ = connection(stream, handler).await;
      });
    }
  }))
}

async fn connection(mut stream: tokio::net::UnixStream, handler: Handler) -> Result<(), ()> {
  // Seul l'utilisateur de l'app peut parler au socket, même si ses permissions étaient changées.
  // SAFETY : `getuid` ne peut pas échouer.
  let me = unsafe { libc::getuid() };
  if stream.peer_cred().map_err(|_| ())?.uid() != me {
    return Err(());
  }
  let mut line = Vec::new();
  let read = async {
    let mut chunk = [0u8; 1024];
    loop {
      let n = stream.read(&mut chunk).await.map_err(|_| ())?;
      if n == 0 {
        return Ok::<_, ()>(());
      }
      line.extend_from_slice(&chunk[.. n]);
      if line.contains(&b'\n') {
        return Ok(());
      }
      if line.len() > MAX_REQUEST {
        return Err(());
      }
    }
  };
  tokio::time::timeout(Duration::from_secs(10), read).await.map_err(|_| ())??;
  let end = line.iter().position(|b| *b == b'\n').unwrap_or(line.len());
  let response = match serde_json::from_slice::<Value>(&line[.. end]) {
    Ok(req) if req.is_object() => handler(req).await,
    _ => refusal_json(&invalid(t("requête illisible", "unreadable request"))),
  };
  let mut text = response.to_string();
  text.push('\n');
  stream.write_all(text.as_bytes()).await.map_err(|_| ())?;
  stream.shutdown().await.map_err(|_| ())
}

#[cfg(test)]
mod tests {
  use super::*;

  fn sent(time: u64, amount: u64, fee: u64) -> Entry {
    Entry {
      id: "x".into(), time, agent: "a".into(), dest: "d".into(), amount, fee, reason: "r".into(), key: String::new(),
      status: Status::Sent, tx: String::new(), why: String::new(), by: "auto".into(), error: String::new(),
    }
  }

  #[test]
  fn policy_asks_for_anything_outside_the_limits() {
    let policy = Policy { max_per_payment: 100, max_per_day: 250, approve_new_recipients: true };
    let trusted = vec!["ami".to_owned()];
    let now = 1_000_000;
    // Dans les limites, vers un destinataire approuvé : rien à demander.
    assert_eq!(decide(&policy, &trusted, &[], now, "ami", 100), Decision::Auto);
    assert_eq!(decide(&policy, &trusted, &[], now, "ami", 101), Decision::Ask("over_payment_limit"));
    assert_eq!(decide(&policy, &trusted, &[], now, "inconnu", 1), Decision::Ask("new_recipient"));
    // Le plafond du jour compte les frais, sur 24 heures glissantes.
    let ledger = vec![sent(now - 100, 100, 10), sent(now - 90_000, 100, 10)];
    assert_eq!(spent_today(&ledger, now), 110);
    assert_eq!(decide(&policy, &trusted, &ledger, now, "ami", 100), Decision::Auto);
    let ledger = vec![sent(now - 100, 100, 10), sent(now - 200, 90, 10)];
    assert_eq!(decide(&policy, &trusted, &ledger, now, "ami", 41), Decision::Ask("over_daily_limit"));
    assert_eq!(decide(&policy, &trusted, &ledger, now, "ami", 40), Decision::Auto);
    // Un refus, un échec ou une demande en attente ne consomment pas le plafond.
    let mut denied = sent(now - 10, 200, 0);
    denied.status = Status::Denied;
    assert_eq!(spent_today(&[denied], now), 0);
    // Sans approbation des nouveaux destinataires, seules les limites comptent.
    let open = Policy { approve_new_recipients: false, ..policy };
    assert_eq!(decide(&open, &[], &[], now, "inconnu", 100), Decision::Auto);
    assert_eq!(decide(&open, &[], &[], now, "inconnu", u64::MAX), Decision::Ask("over_payment_limit"));
  }

  #[test]
  fn tokens_are_shown_once_and_revocable() {
    let mut config = Config::new().unwrap();
    assert_eq!(config.key.len(), 64);
    let token = config.add_token(" Claude Code\n").unwrap();
    assert!(token.starts_with("mxmr_") && token.len() == 53);
    assert!(config.add_token("Claude Code").is_err());
    assert!(config.add_token("  ").is_err());
    let other = config.add_token("script").unwrap();
    assert_eq!(config.authorize(&token), Some("Claude Code"));
    assert_eq!(config.authorize(&other), Some("script"));
    assert_eq!(config.authorize("mxmr_faux"), None);
    assert_eq!(config.authorize(""), None);
    // Le jeton n'est pas dans ce qui est enregistré ni dans ce qui est affiché.
    let stored = serde_json::to_string(&config).unwrap();
    assert!(!stored.contains(&token) && !config.json().to_string().contains(&token));
    config.revoke_token("Claude Code");
    assert_eq!(config.authorize(&token), None);
    assert_eq!(config.authorize(&other), Some("script"));
  }
}
