//! API de l'application : une commande JSON en entrée, une réponse JSON en sortie.
//! C'est la seule surface exposée à l'interface Swift.

use metalxmr_core::i18n::{self, t};
use std::{
  io::Write,
  os::unix::fs::{OpenOptionsExt, PermissionsExt},
  path::{Path, PathBuf},
  sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError},
};

use serde_json::{json, Value};
use tokio::sync::Mutex as AsyncMutex;
use zeroize::{Zeroize, Zeroizing};

use monero_wallet::interface::prelude::*;
use metalxmr_core::{format_xmr, parse_xmr, vault, MoneroDaemon, Net, NoPow, OfflineSend, PreparedSend, Wallet, Watcher};

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::{
  agent,
  blocks::ParallelBlocks,
  p2pool::{self, P2Pool},
  fetch,
  miner::{self, Miner, Profile},
  net::{self, Endpoint, NodeTransport, Tor},
  pow, randomx, socks,
};

type Daemon = MoneroDaemon<NodeTransport>;

/// Nœud connecté. `blocks` sert uniquement à la synchronisation : plusieurs connexions en
/// parallèle, chacune sur son circuit Tor, ou en HTTPS direct si l'utilisateur a choisi la synchro
/// rapide. Envois, leurres et frais passent toujours par `daemon`, via Tor.
struct Node {
  url: String,
  daemon: Daemon,
  blocks: ParallelBlocks,
  direct_sync: bool,
}

/// Connexions simultanées pour télécharger les blocs avec un seul nœud (voir `blocks`).
const BLOCK_CONNECTIONS: usize = 4;
/// Avec plusieurs nœuds : connexions par nœud (≤ 3, la limite directe courante par IP).
const CONNECTIONS_PER_NODE: usize = 2;

/// Alterne les connexions des différents nœuds (nœud 1, nœud 2, …, nœud 1, …) : les tranches
/// successives d'un lot tombent sur des nœuds différents. `items` : (indice du nœud, connexion).
fn interleave<T>(items: Vec<(usize, T)>) -> Vec<T> {
  let mut seen: HashMap<usize, usize> = HashMap::new();
  let mut ranked: Vec<(usize, usize, T)> = items
    .into_iter()
    .map(|(node, item)| {
      let rank = seen.entry(node).or_default();
      *rank += 1;
      (*rank, node, item)
    })
    .collect();
  ranked.sort_by_key(|(rank, node, _)| (*rank, *node));
  ranked.into_iter().map(|(_, _, item)| item).collect()
}

enum TorState {
  Off,
  Starting,
  Ready(Tor),
  Failed(String),
}

pub struct App {
  rt: tokio::runtime::Runtime,
  data_dir: Mutex<Option<PathBuf>>,
  tor: Mutex<TorState>,
  node: AsyncMutex<Option<Node>>,
  wallet: AsyncMutex<Option<(Wallet, PathBuf)>>,
  prepared: AsyncMutex<Option<PreparedSend>>,
  miner: Mutex<Option<Miner>>,
  /// P2Pool embarqué (voir `p2pool`), lancé avec le minage quand le pool est local.
  p2pool: Mutex<Option<P2Pool>>,
  /// Client Tor réservé aux mises à jour (circuits séparés du nœud et du pool).
  tor_updates: Mutex<Option<Tor>>,
  /// Octets reçus par le téléchargement de mise à jour en cours.
  download_progress: AtomicU64,
  /// Incrémenté à chaque verrouillage : interrompt la synchronisation ou la préparation d'envoi
  /// en cours, pour que le wallet se ferme tout de suite même si le nœud ne répond plus.
  lock_epoch: tokio::sync::watch::Sender<u64>,
  /// Synchronisation pendant le verrouillage (si l'utilisateur l'a activée), avec le coffre
  /// auquel elle appartient. Ne détient que la clé de vue.
  watcher: AsyncMutex<Option<(Watcher, PathBuf)>>,
  /// Incrémenté au déverrouillage : interrompt la synchronisation verrouillée en cours.
  watch_epoch: tokio::sync::watch::Sender<u64>,
  /// Transaction relue pour une signature hors ligne, en attente du mot de passe.
  offline: AsyncMutex<Option<OfflineSend>>,
  /// Machines RandomX de la vérification des blocs, gardées d'un lot à l'autre.
  pow_machines: Arc<pow::Machines>,
  pow_seeds: Arc<Mutex<Vec<(u64, [u8; 32])>>>,
  /// Client Tor réservé au cours XMR (circuits séparés de tout le reste).
  tor_price: Mutex<Option<Tor>>,
  /// Session d'agent en cours (voir `agent`). Verrou toujours pris après celui de `wallet`.
  agent: AsyncMutex<Option<agent::Session>>,
  /// Tâches de la session d'agent : serveur du socket et synchronisation.
  agent_tasks: Mutex<Vec<tokio::task::JoinHandle<()>>>,
}

/// Marge retirée à la hauteur estimée d'après l'horloge pour un wallet créé hors ligne : la
/// formule surestime (jusqu'à 62 700 blocs sur stagenet), et partir trop haut cacherait des
/// paiements. Le scan commence donc quelques mois trop tôt, sans autre effet.
const OFFLINE_HEIGHT_MARGIN: u64 = 160_080;

/// Verrou std qui survit à une panique survenue ailleurs : les états protégés ici (dossier,
/// état de Tor, mineur) sont remplacés d'un bloc, jamais laissés à moitié modifiés.
fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
  mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Longueur maximale d'un message d'erreur rendu à l'interface.
const MAX_ERROR_TEXT: usize = 400;

/// Message renvoyé quand aucun wallet n'est ouvert (l'interface s'en sert pour se verrouiller).
fn locked_message() -> &'static str {
  t("portefeuille verrouillé", "wallet locked")
}

fn app() -> &'static App {
  static APP: OnceLock<App> = OnceLock::new();
  APP.get_or_init(|| {
    // Une panique est rattrapée à la frontière C (voir `ffi`). Son message peut citer des données
    // reçues du réseau : on ne l'écrit nulle part. (Les tests gardent leurs messages d'échec.)
    #[cfg(not(test))]
    std::panic::set_hook(Box::new(|_| {}));
    App {
    rt: tokio::runtime::Builder::new_multi_thread()
      .worker_threads(2)
      .enable_all()
      .thread_name("metalxmr-io")
      .build()
      .expect("runtime tokio"),
    data_dir: Mutex::new(None),
    tor: Mutex::new(TorState::Off),
    node: AsyncMutex::new(None),
    wallet: AsyncMutex::new(None),
    prepared: AsyncMutex::new(None),
    miner: Mutex::new(None),
    p2pool: Mutex::new(None),
    tor_updates: Mutex::new(None),
    download_progress: AtomicU64::new(0),
    lock_epoch: tokio::sync::watch::channel(0).0,
    watcher: AsyncMutex::new(None),
    watch_epoch: tokio::sync::watch::channel(0).0,
    offline: AsyncMutex::new(None),
    pow_machines: Arc::new(pow::Machines::default()),
    pow_seeds: Arc::new(Mutex::new(Vec::new())),
    tor_price: Mutex::new(None),
    agent: AsyncMutex::new(None),
    agent_tasks: Mutex::new(Vec::new()),
    }
  })
}

/// Après une panique rattrapée : le wallet en mémoire n'est plus digne de confiance (il a pu être
/// interrompu en pleine mise à jour). On le ferme ; la réouverture repart du coffre sur disque,
/// dernier état cohérent enregistré.
pub fn after_panic() {
  let app = app();
  app.lock_epoch.send_modify(|epoch| *epoch += 1);
  app.watch_epoch.send_modify(|epoch| *epoch += 1);
  app.rt.block_on(async {
    *app.prepared.lock().await = None;
    *app.offline.lock().await = None;
    *app.watcher.lock().await = None;
    *app.wallet.lock().await = None;
    agent_close(app).await;
  });
}

type R = Result<Value, String>;

fn s<'a>(req: &'a Value, key: &str) -> Result<&'a str, String> {
  req.get(key).and_then(Value::as_str).ok_or_else(|| format!("{} {key}", t("paramètre manquant :", "missing parameter:")))
}

fn parse_net(req: &Value) -> Result<Net, String> {
  match s(req, "net")? {
    "mainnet" => Ok(Net::Mainnet),
    "stagenet" => Ok(Net::Stagenet),
    "testnet" => Ok(Net::Testnet),
    _ => Err(t("réseau inconnu", "unknown network").into()),
  }
}

/// Nom du wallet demandé (vide : le wallet par défaut du réseau). Il finit dans un nom de
/// fichier : lettres minuscules, chiffres et tirets seulement.
fn wallet_name(req: &Value) -> Result<&str, String> {
  let name = req.get("wallet").and_then(Value::as_str).unwrap_or("");
  let valid = name.len() <= 32 && name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
  if valid { Ok(name) } else { Err(t("nom de portefeuille invalide", "invalid wallet name").into()) }
}

fn unix_now() -> u64 {
  std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Montant d'une requête : un nombre de XMR, ou « all » pour vider le solde disponible.
fn parse_amount(text: &str) -> Result<Option<u64>, String> {
  match text {
    "all" => Ok(None),
    a => Ok(Some(parse_xmr(a).map_err(|e| e.to_string())?)),
  }
}

fn dests_json(dests: &[(String, u64)]) -> Value {
  json!(dests.iter().map(|(dest, amount)| json!({ "dest": dest, "amount": format_xmr(*amount) })).collect::<Vec<_>>())
}

fn net_name(net: Net) -> &'static str {
  match net {
    Net::Mainnet => "mainnet",
    Net::Stagenet => "stagenet",
    Net::Testnet => "testnet",
  }
}

impl App {
  fn dir(&self) -> Result<PathBuf, String> {
    locked(&self.data_dir).clone().ok_or_else(|| t("application non initialisée", "application not initialized").to_string())
  }

  /// Coffre d'un wallet : `wallet-<réseau>.vault` par défaut, `wallet-<réseau>-<nom>.vault` pour
  /// les wallets supplémentaires.
  fn vault_path(&self, net: Net, name: &str) -> Result<PathBuf, String> {
    let file = if name.is_empty() { format!("wallet-{}.vault", net_name(net)) } else { format!("wallet-{}-{name}.vault", net_name(net)) };
    Ok(self.dir()?.join(file))
  }

  /// Noms des wallets présents pour ce réseau (« » : celui par défaut), triés.
  fn wallet_names(&self, net: Net) -> Result<Vec<String>, String> {
    let prefix = format!("wallet-{}", net_name(net));
    let mut names: Vec<String> = std::fs::read_dir(self.dir()?)
      .map_err(|e| e.to_string())?
      .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
      .filter_map(|file| {
        let rest = file.strip_prefix(&prefix)?.strip_suffix(".vault")?;
        if rest.is_empty() { Some(String::new()) } else { rest.strip_prefix('-').map(str::to_owned) }
      })
      .collect();
    names.sort();
    Ok(names)
  }

  /// Vérificateur de preuve de travail pour le nœud connecté (voir `pow`).
  async fn pow_checker(&self, net: Net) -> Result<pow::Checker, String> {
    Ok(pow::Checker { net, daemon: self.daemon().await?, machines: self.pow_machines.clone(), seeds: self.pow_seeds.clone() })
  }

  fn tor_for_price(&self) -> Option<Tor> {
    let mut slot = locked(&self.tor_price);
    if slot.is_none() {
      *slot = self.tor_isolated();
    }
    slot.clone()
  }

  fn tor(&self) -> Option<Tor> {
    match &*locked(&self.tor) {
      TorState::Ready(t) => Some(t.clone()),
      _ => None,
    }
  }

  /// Client Tor aux circuits isolés : le nœud, le pool et GitHub ne partagent jamais un circuit,
  /// donc un même relais de sortie ne peut pas relier ces activités entre elles.
  fn tor_isolated(&self) -> Option<Tor> {
    self.tor().map(|t| t.isolated_client())
  }

  fn tor_for_updates(&self) -> Option<Tor> {
    let mut slot = locked(&self.tor_updates);
    if slot.is_none() {
      *slot = self.tor_isolated();
    }
    slot.clone()
  }

  async fn daemon(&self) -> Result<Daemon, String> {
    self.node.lock().await.as_ref().map(|n| n.daemon.clone()).ok_or_else(|| t("aucun nœud connecté", "no node connected").to_string())
  }

  /// Accès au nœud pour télécharger les blocs (direct ou via Tor, voir `Node`).
  async fn blocks_daemon(&self) -> Result<ParallelBlocks, String> {
    self.node.lock().await.as_ref().map(|n| n.blocks.clone()).ok_or_else(|| t("aucun nœud connecté", "no node connected").to_string())
  }
}

/// Écriture atomique, lisible par l'utilisateur seul : un crash en cours d'écriture ne peut pas
/// corrompre le coffre existant.
fn write_private(path: &Path, bytes: &[u8]) -> Result<(), String> {
  let tmp = path.with_extension("tmp");
  let io = |e: std::io::Error| format!("{} {e}", t("écriture du coffre :", "writing the vault:"));
  // Fichier temporaire toujours neuf (O_EXCL) : jamais d'écriture à travers un lien symbolique ou
  // dans un fichier préexistant aux permissions plus larges.
  let _ = std::fs::remove_file(&tmp);
  let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp).map_err(io)?;
  f.write_all(bytes).map_err(io)?;
  f.sync_all().map_err(io)?;
  std::fs::rename(&tmp, path).map_err(io)
}

pub(crate) fn save(wallet: &Wallet, path: &Path) -> Result<(), String> {
  write_private(path, &wallet.seal().map_err(|e| e.to_string())?)
}

fn wallet_info(w: &Wallet) -> Value {
  let b = w.balance();
  json!({
    "net": net_name(w.net()),
    "address": w.primary_address(),
    "subaddresses": w.subaddress_count(),
    "balance": format_xmr(b.total),
    "unlocked": format_xmr(b.unlocked),
    "pending_out": format_xmr(b.pending_out),
    "pending_in": format_xmr(b.pending_in),
    "scanned_height": w.scanned_height(),
    "restore_height": w.restore_height(),
    "view_only": w.is_view_only(),
  })
}

/// Connexion au nœud courant sur des circuits Tor à part (minage solo, agent) : le nœud ne peut
/// pas relier cette activité à celle du wallet par le circuit.
async fn isolated_daemon(app: &App) -> Result<(Daemon, String), String> {
  let url = app.node.lock().await.as_ref().map(|n| n.url.clone()).ok_or_else(|| t("aucun nœud connecté", "no node connected").to_string())?;
  let ep = Endpoint::parse(&url, 18081)?;
  ep.check_confidential()?;
  let tor = app.tor_isolated();
  if !ep.is_local() && tor.is_none() {
    return Err(t("Tor n'est pas encore prêt", "Tor is not ready yet").into());
  }
  let host = ep.host.clone();
  let daemon = MoneroDaemon::new(NodeTransport::new(tor, ep)).await.map_err(|e| e.to_string())?;
  Ok((daemon, host))
}

/// Coffre du wallet d'agent d'un wallet principal : `wallet-stagenet.vault` → `agent-stagenet.vault`.
fn agent_vault_path(main: &Path) -> Result<PathBuf, String> {
  let name = main.file_name().and_then(|n| n.to_str()).and_then(|n| n.strip_prefix("wallet-")).ok_or(t("coffre introuvable", "vault not found"))?;
  Ok(main.with_file_name(format!("agent-{name}")))
}

/// Ferme la session d'agent : socket retiré, tâches arrêtées, clés du wallet d'agent effacées.
async fn agent_close(app: &App) {
  *app.agent.lock().await = None;
  if let Ok(dir) = app.dir() {
    let _ = std::fs::remove_file(dir.join(agent::SOCKET));
  }
  // En dernier : l'appelant peut être l'une de ces tâches (session expirée).
  for task in locked(&app.agent_tasks).drain(..) {
    task.abort();
  }
}

/// Requête d'un agent arrivée par le socket. Elle n'atteint que `agent::Session::request` : aucune
/// commande de l'app (wallet principal, phrase secrète, réglages) n'est joignable par ce chemin.
async fn agent_socket(app: &'static App, req: Value) -> Value {
  let mut guard = app.agent.lock().await;
  let off = || agent::refusal_json(&agent::Refusal {
    code: "off",
    message: t("l'accès des agents est coupé dans MetalXMR", "agent access is turned off in MetalXMR").into(),
  });
  let Some(session) = guard.as_mut() else { return off() };
  if session.expired() {
    drop(guard);
    agent_close(app).await;
    return off();
  }
  // Sans jeton : de quoi dire à l'agent que l'app est là, rien de plus.
  if req.get("cmd").and_then(Value::as_str) == Some("hello") {
    return json!({ "ok": true, "data": { "app": "MetalXMR", "version": env!("CARGO_PKG_VERSION"), "paused": session.paused } });
  }
  match session.request(&req).await {
    Ok(data) => json!({ "ok": true, "data": data }),
    Err(refusal) => agent::refusal_json(&refusal),
  }
}

/// Synchronise le wallet d'agent tant que la session dure.
async fn agent_sync_loop(app: &'static App) {
  loop {
    let mut done = false;
    {
      let mut guard = app.agent.lock().await;
      let Some(session) = guard.as_mut() else { return };
      if session.expired() {
        drop(guard);
        agent_close(app).await;
        return;
      }
      if let Ok(blocks) = app.blocks_daemon().await {
        done = session.sync(&blocks, 200).await.unwrap_or(true);
      }
    }
    tokio::time::sleep(std::time::Duration::from_secs(if done { 20 } else { 1 })).await;
  }
}

/// État de l'agent pour l'interface, session ouverte ou non.
async fn agent_info(app: &App, main: Option<&(Wallet, PathBuf)>) -> Value {
  if let Some(session) = app.agent.lock().await.as_mut() {
    return session.info();
  }
  let mut out = json!({ "active": false, "configured": false });
  if let Some((wallet, _)) = main {
    if let Some(config) = agent::Config::read(wallet) {
      out = config.json();
      out["active"] = json!(false);
      out["configured"] = json!(true);
    }
  }
  out
}

async fn handle(app: &'static App, cmd: &str, req: &Value) -> R {
  match cmd {
    "init" => {
      if let Some(lang) = req.get("lang").and_then(Value::as_str) {
        i18n::set_lang(lang);
      }
      let dir = PathBuf::from(s(req, "data_dir")?);
      std::fs::create_dir_all(&dir).map_err(|e| format!("{} {e}", t("dossier de données :", "data folder:")))?;
      let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
      // Un P2Pool resté d'une session précédente (app tuée, mise à jour) tournerait dans le vide,
      // un cœur à 100 % : on l'arrête dès le lancement, pas seulement au prochain minage mainnet.
      let orphan = dir.join("p2pool");
      let _ = tokio::task::spawn_blocking(move || p2pool::stop_orphan(&orphan)).await;
      *locked(&app.data_dir) = Some(dir);
      let (p, e) = miner::cores();
      Ok(json!({ "version": env!("CARGO_PKG_VERSION"), "cores_p": p, "cores_e": e, "cpu": randomx::describe_flags() }))
    }

    "tor_start" => {
      {
        let mut tor = locked(&app.tor);
        if matches!(*tor, TorState::Starting | TorState::Ready(_)) {
          return Ok(json!({ "state": "déjà démarré" }));
        }
        *tor = TorState::Starting;
      }
      let res = net::start_tor(&app.dir()?).await;
      let mut tor = locked(&app.tor);
      match res {
        Ok(client) => {
          *tor = TorState::Ready(client);
          Ok(json!({ "state": "ready" }))
        }
        Err(e) => {
          *tor = TorState::Failed(e.clone());
          Err(e)
        }
      }
    }

    "set_lang" => {
      i18n::set_lang(s(req, "lang")?);
      Ok(json!({}))
    }

    "tor_status" => Ok(match &*locked(&app.tor) {
      TorState::Off => json!({ "state": "off" }),
      TorState::Starting => json!({ "state": "starting" }),
      TorState::Ready(_) => json!({ "state": "ready" }),
      TorState::Failed(e) => json!({ "state": "failed", "error": e }),
    }),

    "node_connect" => {
      let url = s(req, "url")?;
      let ep = Endpoint::parse(url, 18081)?;
      ep.check_confidential()?;
      let tor = app.tor_isolated();
      if !ep.is_local() && tor.is_none() {
        return Err(t("Tor n'est pas encore prêt", "Tor is not ready yet").into());
      }
      let daemon = MoneroDaemon::new(NodeTransport::new(tor, ep.clone())).await.map_err(|e| e.to_string())?;
      let height = daemon.latest_block_number().await.map_err(|e| e.to_string())? + 1;
      // Blocs : plusieurs connexions en parallèle, réparties sur plusieurs nœuds (un nœud seul
      // plafonne vers 100 blocs/s, et n'accepte que ~3 connexions directes par IP). Synchro
      // rapide : en HTTPS direct quand le nœud le permet (ni .onion, ni local) ; sinon chaque
      // connexion a son propre circuit Tor. Une connexion qui échoue est laissée de côté.
      let wants_direct = req.get("direct_sync").and_then(Value::as_bool).unwrap_or(false);
      let mut sources = vec![ep.clone()];
      for extra in req.get("block_sources").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str) {
        if let Ok(e) = Endpoint::parse(extra, 18081) {
          if e.check_confidential().is_ok() && !sources.contains(&e) {
            sources.push(e);
          }
        }
      }
      let per_node = if sources.len() > 1 { CONNECTIONS_PER_NODE } else { BLOCK_CONNECTIONS };
      let attempts = sources.iter().enumerate().flat_map(|(n, e)| std::iter::repeat_n((n, e.clone()), per_node)).map(|(n, e)| {
        let direct = wants_direct && e.tls && !e.is_onion() && !e.is_local();
        let transport = if direct { NodeTransport::direct(e) } else { NodeTransport::new(app.tor_isolated(), e) };
        async move { MoneroDaemon::new(transport).await.map(|d| (n, d, direct)) }
      });
      let opened: Vec<(usize, Daemon, bool)> =
        futures::future::join_all(attempts).await.into_iter().filter_map(Result::ok).collect();
      let direct_sync = opened.iter().any(|(_, _, direct)| *direct);
      let mut extra: Vec<Daemon> = interleave(opened.into_iter().map(|(n, d, _)| (n, d)).collect());
      if extra.is_empty() {
        extra.push(daemon.clone());
      }
      let blocks = ParallelBlocks::new(extra);
      *app.node.lock().await = Some(Node { url: url.to_owned(), daemon, blocks, direct_sync });
      Ok(json!({ "url": url, "height": height, "direct_sync": direct_sync }))
    }

    "node_status" => {
      let node = app.node.lock().await.as_ref().map(|n| (n.url.clone(), n.direct_sync));
      match node {
        None => Ok(json!({ "connected": false })),
        Some((url, direct_sync)) => {
          let height = app.daemon().await?.latest_block_number().await.map_err(|e| e.to_string())? + 1;
          Ok(json!({ "connected": true, "url": url, "height": height, "direct_sync": direct_sync }))
        }
      }
    }

    // Mises à jour : lecture de l'API GitHub (JSON) et téléchargement, toujours via Tor.
    "http_get" => {
      let tor = app.tor_for_updates().ok_or(t("Tor n'est pas encore prêt", "Tor is not ready yet"))?;
      let mut body = Vec::new();
      let accept = req.get("accept").and_then(Value::as_str).unwrap_or("application/vnd.github+json");
      let progress = AtomicU64::new(0);
      fetch::get(&tor, s(req, "url")?, accept, 16 << 20, fetch::Sink::Memory(&mut body), &progress).await?;
      Ok(json!({ "body": String::from_utf8_lossy(&body) }))
    }

    "download" => {
      let tor = app.tor_for_updates().ok_or(t("Tor n'est pas encore prêt", "Tor is not ready yet"))?;
      let size = req.get("size").and_then(Value::as_u64).ok_or(t("taille manquante", "missing size"))?;
      app.download_progress.store(0, Ordering::Relaxed);
      let dest = PathBuf::from(s(req, "dest")?);
      fetch::get(&tor, s(req, "url")?, "application/octet-stream", size, fetch::Sink::File(&dest), &app.download_progress)
        .await?;
      Ok(json!({ "received": app.download_progress.load(Ordering::Relaxed) }))
    }

    "download_progress" => Ok(json!({ "received": app.download_progress.load(Ordering::Relaxed) })),

    "wallet_exists" => Ok(json!({ "exists": app.vault_path(parse_net(req)?, wallet_name(req)?)?.exists() })),

    "wallet_list" => Ok(json!({ "wallets": app.wallet_names(parse_net(req)?)? })),

    // Cours XMR, seulement si l'utilisateur l'a activé : une requête sans compte ni clé, par Tor,
    // sur des circuits qui ne servent à rien d'autre. Elle ne contient ni adresse ni montant.
    "price" => {
      let tor = app.tor_for_price().ok_or(t("Tor n'est pas encore prêt", "Tor is not ready yet"))?;
      let mut body = Vec::new();
      let progress = AtomicU64::new(0);
      let url = "https://api.kraken.com/0/public/Ticker?pair=XMRUSD,XMREUR";
      fetch::get_from(&tor, url, &fetch::PRICE_HOSTS, "application/json", 1 << 16, fetch::Sink::Memory(&mut body), &progress).await?;
      let reply: Value = serde_json::from_slice(&body).map_err(|_| t("cours illisible", "unreadable price").to_string())?;
      // Dernier prix échangé ; borné pour qu'une réponse absurde n'affiche pas n'importe quoi.
      let last = |pair: &str| {
        reply["result"][pair]["c"][0].as_str().and_then(|p| p.parse::<f64>().ok()).filter(|p| p.is_finite() && *p > 0.0 && *p < 1e7)
      };
      match (last("XXMRZUSD"), last("XXMRZEUR")) {
        (None, None) => Err(t("cours illisible", "unreadable price").into()),
        (usd, eur) => Ok(json!({ "usd": usd, "eur": eur })),
      }
    }

    // Difficulté et récompense courantes, pour estimer les gains du minage.
    "network_info" => {
      let daemon = app.daemon().await?;
      let info: Value = serde_json::from_str(&daemon.json_rpc_call("get_info", None, 1 << 16).await.map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())?;
      let last: Value =
        serde_json::from_str(&daemon.json_rpc_call("get_last_block_header", None, 1 << 16).await.map_err(|e| e.to_string())?)
          .map_err(|e| e.to_string())?;
      Ok(json!({
        "height": info["height"].as_u64().unwrap_or(0),
        "difficulty": info["difficulty"].as_u64().unwrap_or(0),
        "reward": format_xmr(last["block_header"]["reward"].as_u64().unwrap_or(0)),
      }))
    }

    // Temps de réponse d'un nœud à travers Tor, sans changer le nœud connecté.
    "node_ping" => {
      let ep = Endpoint::parse(s(req, "url")?, 18081)?;
      ep.check_confidential()?;
      let tor = app.tor_isolated();
      if !ep.is_local() && tor.is_none() {
        return Err(t("Tor n'est pas encore prêt", "Tor is not ready yet").into());
      }
      let started = std::time::Instant::now();
      let probe = async {
        let daemon = MoneroDaemon::new(NodeTransport::new(tor, ep)).await.map_err(|e| e.to_string())?;
        daemon.latest_block_number().await.map_err(|e| e.to_string())
      };
      let height = tokio::time::timeout(std::time::Duration::from_secs(45), probe)
        .await
        .map_err(|_| t("délai de connexion dépassé", "connection timed out").to_string())??;
      Ok(json!({ "ms": started.elapsed().as_millis() as u64, "height": height + 1 }))
    }

    // Mesure le hashrate réel des trois profils sur ce Mac (dataset complet, ~25 s en tout).
    "bench" => {
      if locked(&app.miner).is_some() {
        return Err(t("arrêtez le minage avant de lancer la mesure", "stop mining before running the benchmark").into());
      }
      let secs = req.get("secs").and_then(Value::as_f64).unwrap_or(4.0).clamp(1.0, 10.0);
      let rates = tokio::task::spawn_blocking(move || {
        let threads = std::thread::available_parallelism().map_or(4, |n| n.get());
        let dataset = randomx::Dataset::build(b"MetalXMR benchmark", threads)?;
        Ok::<_, String>(miner::benchmark_profiles(dataset, &[(Profile::Eco, secs), (Profile::Balanced, secs), (Profile::Max, secs)]))
      })
      .await
      .map_err(|e| e.to_string())??;
      Ok(json!({ "eco": rates[0], "balanced": rates[1], "max": rates[2] }))
    }

    // Synchronisation pendant le verrouillage : voir `Watcher`. Interrompue par un déverrouillage.
    "watch_sync" => {
      let mut cancel = app.watch_epoch.subscribe();
      let mut guard = app.watcher.lock().await;
      let Some((watcher, _)) = guard.as_mut() else { return Ok(json!({ "watching": false })) };
      let blocks = app.blocks_daemon().await?;
      let max = req.get("max_blocks").and_then(Value::as_u64).unwrap_or(100).clamp(1, 5000);
      let check = req.get("pow").and_then(Value::as_bool).unwrap_or(true);
      let net = watcher.net();
      let progress = if check && pow::floor(net, watcher.scanned_height()).is_some() {
        let checker = app.pow_checker(net).await?;
        tokio::select! {
          biased;
          _ = cancel.changed() => return Ok(json!({ "watching": false })),
          res = watcher.sync(&blocks, &checker, max) => res.map_err(|e| e.to_string())?,
        }
      } else {
        tokio::select! {
          biased;
          _ = cancel.changed() => return Ok(json!({ "watching": false })),
          res = watcher.sync(&blocks, &NoPow, max) => res.map_err(|e| e.to_string())?,
        }
      };
      let (total_outputs, total_received) = watcher.found();
      Ok(json!({
        "watching": true, "scanned": progress.scanned, "tip": progress.tip, "done": progress.done,
        "new_outputs": progress.new_outputs, "received": format_xmr(progress.received),
        "total_outputs": total_outputs, "total_received": format_xmr(total_received),
      }))
    }

    "wallet_create" | "wallet_restore" | "wallet_restore_view" => {
      let net = parse_net(req)?;
      let path = app.vault_path(net, wallet_name(req)?)?;
      if path.exists() {
        return Err(t("ce portefeuille existe déjà", "this wallet already exists").into());
      }
      let password = s(req, "password")?;
      // Avant tout appel réseau (le cœur revérifie de toute façon).
      vault::check_new_password(password).map_err(|e| e.to_string())?;
      let wallet = if cmd == "wallet_create" {
        let now = unix_now();
        let height = if req.get("offline").and_then(Value::as_bool).unwrap_or(false) {
          // Machine sans réseau (signature hors ligne) : hauteur estimée d'après l'horloge, avec
          // une large marge vers le bas.
          net.max_plausible_height(now).saturating_sub(OFFLINE_HEIGHT_MARGIN)
        } else {
          // La hauteur actuelle évite de scanner toute la chaîne pour un wallet neuf. Elle vient
          // du nœud : `create` la refuse si elle est dans le futur (`Net::max_plausible_height`).
          app.daemon().await?.latest_block_number().await.map_err(|e| e.to_string())? as u64
        };
        Wallet::create(net, password, height, now)
      } else if cmd == "wallet_restore_view" {
        // Lecture seule : le fichier exporté par un autre MetalXMR, ou l'adresse principale et la
        // clé de vue secrète comme les donne le wallet officiel.
        match req.get("file").and_then(Value::as_str) {
          Some(file) => Wallet::restore_view_only_file(net, file, password),
          None => {
            let height = req.get("restore_height").and_then(Value::as_u64).unwrap_or(0);
            Wallet::restore_view_only(net, s(req, "address")?, s(req, "view_key")?, password, height)
          }
        }
      } else {
        let height = req.get("restore_height").and_then(Value::as_u64).unwrap_or(0);
        Wallet::restore(net, s(req, "mnemonic")?, password, height)
      }
      .map_err(|e| e.to_string())?;
      save(&wallet, &path)?;
      let mut info = wallet_info(&wallet);
      if cmd == "wallet_create" {
        info["mnemonic"] = json!(wallet.mnemonic().map_err(|e| e.to_string())?.as_str());
      }
      app.watch_epoch.send_modify(|epoch| *epoch += 1);
      *app.watcher.lock().await = None;
      *app.wallet.lock().await = Some((wallet, path));
      Ok(info)
    }

    "wallet_open" => {
      let path = app.vault_path(parse_net(req)?, wallet_name(req)?)?;
      let blob = std::fs::read(&path).map_err(|_| t("aucun portefeuille pour ce réseau", "no wallet for this network").to_string())?;
      let password = Zeroizing::new(s(req, "password")?.to_owned());
      // Argon2 prend ~100 ms et 64 Mio : hors du runtime d'E/S.
      let mut wallet = tokio::task::spawn_blocking(move || Wallet::open(&password, &blob))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())?;
      // Ce qui a été lu pendant le verrouillage est rejoué dans le wallet, puis enregistré.
      app.watch_epoch.send_modify(|epoch| *epoch += 1);
      let mut absorbed = None;
      if let Some((watcher, watched)) = app.watcher.lock().await.take() {
        if watched == path {
          absorbed = wallet.absorb(watcher);
          if absorbed.is_some() {
            save(&wallet, &path)?;
          }
        }
      }
      let mut info = wallet_info(&wallet);
      info["absorbed"] = json!(absorbed);
      *app.wallet.lock().await = Some((wallet, path));
      Ok(info)
    }

    // Les clés d'un wallet d'un autre réseau (le mainnet, d'ordinaire) sur celui-ci : même phrase
    // secrète, même mot de passe, des adresses propres à ce réseau.
    "wallet_from_net" => {
      let net = parse_net(req)?;
      let path = app.vault_path(net, wallet_name(req)?)?;
      if path.exists() {
        return Err(t("ce portefeuille existe déjà", "this wallet already exists").into());
      }
      let from = match s(req, "from_net")? {
        "mainnet" => Net::Mainnet,
        "stagenet" => Net::Stagenet,
        "testnet" => Net::Testnet,
        _ => return Err(t("réseau inconnu", "unknown network").into()),
      };
      if from == net {
        return Err(t("réseau inconnu", "unknown network").into());
      }
      let from_name = req.get("from_wallet").and_then(Value::as_str).unwrap_or("");
      if !(from_name.len() <= 32 && from_name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')) {
        return Err(t("nom de portefeuille invalide", "invalid wallet name").into());
      }
      let blob = std::fs::read(app.vault_path(from, from_name)?)
        .map_err(|_| t("aucun portefeuille pour ce réseau", "no wallet for this network").to_string())?;
      // Rien d'antérieur à scanner si ces clés n'ont jamais servi ici ; sinon, « Rescanner ».
      let now = unix_now();
      let height = match app.daemon().await {
        Ok(daemon) => daemon.latest_block_number().await.map_err(|e| e.to_string())? as u64,
        Err(_) => net.max_plausible_height(now).saturating_sub(OFFLINE_HEIGHT_MARGIN),
      };
      if height > net.max_plausible_height(now) {
        return Err(t("hauteur de chaîne dans le futur, essayez un autre nœud", "chain height is in the future, try another node").into());
      }
      let password = Zeroizing::new(s(req, "password")?.to_owned());
      let wallet = tokio::task::spawn_blocking(move || Wallet::open(&password, &blob)?.on_net(net, &password, height))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())?;
      save(&wallet, &path)?;
      let info = wallet_info(&wallet);
      app.watch_epoch.send_modify(|epoch| *epoch += 1);
      *app.watcher.lock().await = None;
      *app.wallet.lock().await = Some((wallet, path));
      Ok(info)
    }

    "wallet_close" => {
      // Interrompt la synchronisation ou la préparation d'envoi en cours : sans cela, la fermeture
      // attendrait la fin d'un appel au nœud, parfois plusieurs minutes à travers Tor.
      app.lock_epoch.send_modify(|epoch| *epoch += 1);
      *app.prepared.lock().await = None;
      *app.offline.lock().await = None;
      let mut wallet = app.wallet.lock().await;
      // Synchro verrouillée (si demandée) : seule la clé de vue reste en mémoire.
      let watch = req.get("watch").and_then(Value::as_bool).unwrap_or(false);
      let watcher = wallet.as_ref().filter(|_| watch).map(|(w, path)| (w.watcher(), path.clone()));
      app.watch_epoch.send_modify(|epoch| *epoch += 1);
      *app.watcher.lock().await = watcher;
      // La destruction efface les clés et la clé du coffre de la mémoire.
      *wallet = None;
      app.pow_machines.clear();
      // La session d'agent se ferme avec le wallet, sauf si l'utilisateur a choisi de la garder.
      let keep = app.agent.lock().await.as_ref().is_some_and(|session| session.keep_when_locked);
      if !keep || req.get("stop_agent").and_then(Value::as_bool).unwrap_or(false) {
        agent_close(app).await;
      }
      Ok(json!({}))
    }

    // Agents : ce qui ne demande pas le wallet principal ouvert. Couper, suspendre et refuser
    // restent possibles à tout moment, sans mot de passe.
    "agent_stop" => {
      agent_close(app).await;
      Ok(json!({}))
    }

    "agent_pause" => {
      let paused = req.get("paused").and_then(Value::as_bool).unwrap_or(true);
      if let Some(session) = app.agent.lock().await.as_mut() {
        session.paused = paused;
      }
      Ok(json!({ "paused": paused }))
    }

    "agent_deny" => {
      let mut guard = app.agent.lock().await;
      let session = guard.as_mut().ok_or(t("aucune session d'agent", "no agent session"))?;
      session.deny(s(req, "id")?)?;
      Ok(session.info())
    }

    "agent_info" => {
      // `try_lock` : l'état s'affiche même pendant qu'une commande tient le wallet principal.
      let main = app.wallet.try_lock().ok();
      Ok(agent_info(app, main.as_ref().and_then(|guard| guard.as_ref())).await)
    }

    // Minage en solo sur le nœud connecté : réseaux d'essai seulement, où un Mac seul trouve des
    // blocs. La récompense va à `user`, une adresse de ce réseau.
    "miner_start" if req.get("solo").and_then(Value::as_bool) == Some(true) => {
      let net = parse_net(req)?;
      if net == Net::Mainnet {
        return Err(t("le minage en solo n'est proposé que sur stagenet", "solo mining is only offered on stagenet").into());
      }
      let address = metalxmr_core::check_address(net, s(req, "user")?).map_err(|e| e.to_string())?;
      let profile = Profile::parse(s(req, "profile")?).ok_or(t("profil inconnu", "unknown profile"))?;
      let (daemon, host) = isolated_daemon(app).await?;
      let old = locked(&app.miner).take();
      if let Some(old) = old {
        tokio::task::spawn_blocking(move || old.stop()).await.map_err(|e| e.to_string())?;
      }
      let miner = Miner::start_solo(daemon, address, profile, &host);
      let stats = miner.stats();
      *locked(&app.miner) = Some(miner);
      Ok(json!(stats))
    }

    "miner_start" => {
      let pool = Endpoint::parse(s(req, "pool")?, 3333)?;
      let profile = Profile::parse(s(req, "profile")?).ok_or(t("profil inconnu", "unknown profile"))?;
      let tor = app.tor_isolated();
      if !pool.is_local() && tor.is_none() {
        return Err(t("Tor n'est pas encore prêt", "Tor is not ready yet").into());
      }
      // P2Pool embarqué : le mineur ne parle au port local que si c'est bien notre P2Pool qui a
      // accepté la connexion, pas un programme qui aurait pris le port à sa place.
      let builtin = pool.is_local() && pool.port == p2pool::STRATUM_PORT && locked(&app.p2pool).is_some();
      let local_peer: Option<miner::PeerCheck> = builtin
        .then(|| Arc::new(move |port: u16| locked(&app.p2pool).as_mut().is_some_and(|p| p.serves(port))) as miner::PeerCheck);
      let config = miner::Config {
        pool,
        user: s(req, "user")?.to_owned(),
        pass: req.get("pass").and_then(Value::as_str).unwrap_or("x").to_owned(),
        profile,
        local_peer,
      };
      let old = locked(&app.miner).take();
      if let Some(old) = old {
        tokio::task::spawn_blocking(move || old.stop()).await.map_err(|e| e.to_string())?;
      }
      let miner = Miner::start(tor, config)?;
      let stats = miner.stats();
      *locked(&app.miner) = Some(miner);
      Ok(json!(stats))
    }

    "miner_stop" => {
      let old = locked(&app.miner).take();
      if let Some(old) = old {
        tokio::task::spawn_blocking(move || old.stop()).await.map_err(|e| e.to_string())?;
      }
      Ok(json!({}))
    }

    "miner_pause" => {
      let paused = req.get("paused").and_then(Value::as_bool).unwrap_or(true);
      if let Some(m) = locked(&app.miner).as_ref() {
        m.set_paused(paused);
      }
      Ok(json!({ "paused": paused }))
    }

    // Change le profil du mineur en cours, sans le redémarrer (profil Auto de l'app).
    "miner_profile" => {
      let profile = Profile::parse(s(req, "profile")?).ok_or(t("profil inconnu", "unknown profile"))?;
      if let Some(m) = locked(&app.miner).as_ref() {
        m.set_profile(profile);
      }
      Ok(json!({ "profile": s(req, "profile")? }))
    }

    // Réservé aux tests : vérifie qu'une panique du moteur est rattrapée à la frontière C.
    #[cfg(test)]
    "test_panic" => panic!("panique de test"),

    // P2Pool : `binary` vient de l'app (Contents/MacOS/p2pool), `wallet` est l'adresse principale
    // mainnet qui reçoit les gains. Relancer remplace l'instance en cours.
    "p2pool_start" => {
      let binary = PathBuf::from(s(req, "binary")?);
      let wallet = s(req, "wallet")?.to_owned();
      let dir = app.dir()?.join("p2pool");
      // Tout le trafic de P2Pool sort par Tor, sur des circuits à lui (jamais ceux du nœud du
      // wallet) : sans Tor, pas de P2Pool, plutôt qu'un repli en direct.
      let tor = app.tor_isolated().ok_or(t("Tor n'est pas encore prêt", "Tor is not ready yet"))?;
      let proxy = socks::Bridge::start(socks::through_tor(tor)).await?;
      let old = locked(&app.p2pool).take();
      let started = tokio::task::spawn_blocking(move || {
        drop(old);
        P2Pool::start(&binary, &wallet, &dir, &p2pool::default_nodes(), proxy)
      })
      .await
      .map_err(|e| e.to_string())??;
      *locked(&app.p2pool) = Some(started);
      Ok(json!({ "stratum": p2pool::STRATUM }))
    }

    "p2pool_stop" => {
      let old = locked(&app.p2pool).take();
      if let Some(old) = old {
        tokio::task::spawn_blocking(move || old.stop()).await.map_err(|e| e.to_string())?;
      }
      Ok(json!({}))
    }

    "p2pool_stats" => Ok(match locked(&app.p2pool).as_mut() {
      Some(p) => p.stats(),
      None => json!({ "running": false, "status": "stopped" }),
    }),

    "miner_stats" => Ok(match locked(&app.miner).as_ref() {
      Some(m) => json!(m.stats()),
      None => json!(miner::Stats { status: "stopped".into(), ..Default::default() }),
    }),

    _ => handle_wallet(app, cmd, req).await,
  }
}

/// Vérifie le mot de passe contre la clé du coffre ouvert, en mémoire : le fichier sur disque
/// n'est pas relu, donc le remplacer par un autre coffre ne permet pas de passer ce contrôle.
fn check_password(wallet: &Wallet, password: &str) -> Result<(), String> {
  // Argon2 (~100 ms, 64 Mio) : on prévient le runtime que ce thread bloque.
  match tokio::task::block_in_place(|| wallet.check_password(password)) {
    Ok(true) => Ok(()),
    Ok(false) => Err(metalxmr_core::Error::BadPassword.to_string()),
    Err(e) => Err(e.to_string()),
  }
}

/// Efface les chaînes d'un document JSON (mot de passe, phrase secrète) avant de le libérer.
fn wipe(value: &mut Value) {
  match value {
    Value::String(s) => s.zeroize(),
    Value::Array(items) => items.iter_mut().for_each(wipe),
    Value::Object(map) => map.iter_mut().for_each(|(_, v)| wipe(v)),
    _ => {}
  }
}

/// Commandes qui exigent un wallet ouvert.
async fn handle_wallet(app: &'static App, cmd: &str, req: &Value) -> R {
  // Abonné avant d'attendre le wallet : un verrouillage demandé pendant l'attente est vu aussi.
  let mut cancel = app.lock_epoch.subscribe();
  let mut guard = app.wallet.lock().await;
  let (wallet, path) = guard.as_mut().ok_or(locked_message())?;

  match cmd {
    "wallet_info" => Ok(wallet_info(wallet)),

    "sync" => {
      let daemon = app.blocks_daemon().await?;
      let max = req.get("max_blocks").and_then(Value::as_u64).unwrap_or(100).clamp(1, 5000);
      let before = wallet.scanned_height();
      // Interruptible : `sync` n'attend le réseau qu'avant de toucher à l'état, l'abandonner à un
      // point d'attente laisse donc le wallet intact.
      // Preuve de travail (mainnet) : vérifiée pour les blocs qui portent un paiement, sauf si
      // l'utilisateur l'a désactivée.
      let check = req.get("pow").and_then(Value::as_bool).unwrap_or(true);
      let progress = if check && pow::floor(wallet.net(), wallet.scanned_height()).is_some() {
        let checker = app.pow_checker(wallet.net()).await?;
        tokio::select! {
          biased;
          _ = cancel.changed() => return Err(locked_message().into()),
          res = wallet.sync_checked(&daemon, &checker, max) => res.map_err(|e| e.to_string())?,
        }
      } else {
        tokio::select! {
          biased;
          _ = cancel.changed() => return Err(locked_message().into()),
          res = wallet.sync(&daemon, max) => res.map_err(|e| e.to_string())?,
        }
      };
      if wallet.scanned_height() != before {
        save(wallet, path)?;
      }
      // Wallet à jour : on regarde aussi le mempool, pour afficher les paiements pas encore
      // minés. Au mieux : une erreur du nœud ici ne fait pas échouer la synchronisation.
      let mut pool_received = 0;
      if progress.done {
        let daemon = app.daemon().await?;
        tokio::select! {
          biased;
          _ = cancel.changed() => return Err(locked_message().into()),
          res = wallet.sync_pool(&daemon) => pool_received = res.map_or(0, |p| p.received),
        }
      }
      Ok(json!({
        "scanned": progress.scanned, "tip": progress.tip, "done": progress.done,
        "new_outputs": progress.new_outputs, "received": format_xmr(progress.received),
        "pool_received": format_xmr(pool_received),
        "wallet": wallet_info(wallet),
      }))
    }

    "history" => Ok(json!(wallet
      .history()
      .into_iter()
      .map(|e| json!({
        "tx": e.tx, "amount": format_xmr(e.amount), "incoming": e.incoming,
        "fee": e.fee.map(format_xmr), "dest": e.dest, "dests": dests_json(&e.dests), "height": e.height, "time": e.time,
        "confirmations": e.confirmations, "coinbase": e.coinbase, "subaddress": e.subaddress,
        "label": e.subaddress.and_then(|i| wallet.label(i)), "note": e.note, "has_proof": e.has_proof,
      }))
      .collect::<Vec<_>>())),

    "addresses" => Ok(json!((0 ..= wallet.subaddress_count())
      .map(|i| json!({ "index": i, "address": wallet.address(i), "label": wallet.label(i) }))
      .collect::<Vec<_>>())),

    "set_label" => {
      let index = req.get("index").and_then(Value::as_u64).and_then(|i| u32::try_from(i).ok()).ok_or(t("index manquant", "missing index"))?;
      wallet.set_label(index, s(req, "label")?).map_err(|e| e.to_string())?;
      save(wallet, path)?;
      Ok(json!({}))
    }

    "set_note" => {
      wallet.set_note(s(req, "tx")?, s(req, "note")?).map_err(|e| e.to_string())?;
      save(wallet, path)?;
      Ok(json!({}))
    }

    "contacts" => Ok(json!(wallet.contacts())),

    "contact_save" => {
      wallet.save_contact(s(req, "name")?, s(req, "address")?).map_err(|e| e.to_string())?;
      save(wallet, path)?;
      Ok(json!(wallet.contacts()))
    }

    "contact_delete" => {
      wallet.delete_contact(s(req, "address")?);
      save(wallet, path)?;
      Ok(json!(wallet.contacts()))
    }

    // Preuve de paiement d'un envoi fait par ce wallet (clé de transaction).
    "tx_proof" => {
      let tx = s(req, "tx")?;
      let (tx_key, dests) = wallet.tx_proof(tx).ok_or(t(
        "aucune preuve pour cette transaction (elle n'a pas été envoyée par ce portefeuille, ou l'a été avant cette version)",
        "no proof for this transaction (it was not sent by this wallet, or was sent before this version)"
      ))?;
      Ok(json!({ "tx": tx, "tx_key": tx_key, "dests": dests_json(&dests) }))
    }

    // Fichier de lecture seule : il contient la clé de vue secrète, d'où le mot de passe.
    "view_only_export" => {
      check_password(wallet, s(req, "password")?)?;
      Ok(json!({ "file": wallet.view_only_export().as_str() }))
    }

    // Signature hors ligne (voir `Wallet::offline_review`).
    "unsigned_export" => {
      let prepared = app.prepared.lock().await.take().ok_or(t("aucune transaction préparée", "no prepared transaction"))?;
      Ok(json!({ "file": wallet.unsigned_export(&prepared) }))
    }

    "offline_review" => {
      let review = wallet.offline_review(s(req, "file")?).map_err(|e| e.to_string())?;
      let out = json!({
        "dests": dests_json(&review.dests), "amount": format_xmr(review.amount), "fee": format_xmr(review.fee),
        "total": format_xmr(review.amount.saturating_add(review.fee)), "change": format_xmr(review.change),
      });
      *app.offline.lock().await = Some(review);
      Ok(out)
    }

    "offline_sign" => {
      check_password(wallet, s(req, "password")?)?;
      let review = app.offline.lock().await.take().ok_or(t("aucune transaction à signer", "no transaction to sign"))?;
      let file = wallet.offline_sign(review).map_err(|e| e.to_string())?;
      save(wallet, path)?;
      Ok(json!({ "file": file }))
    }

    "offline_cancel" => {
      *app.offline.lock().await = None;
      Ok(json!({}))
    }

    "publish_signed" => {
      let daemon = app.daemon().await?;
      let txid = wallet.publish_signed(&daemon, s(req, "file")?).await.map_err(|e| e.to_string())?;
      save(wallet, path)?;
      Ok(json!({ "tx": txid, "wallet": wallet_info(wallet) }))
    }

    "export_outputs" => Ok(json!({ "file": wallet.export_outputs() })),

    "key_images_for" => {
      check_password(wallet, s(req, "password")?)?;
      Ok(json!({ "file": wallet.key_images_for(s(req, "file")?).map_err(|e| e.to_string())? }))
    }

    "import_key_images" => {
      let count = wallet.import_key_images(s(req, "file")?).map_err(|e| e.to_string())?;
      *app.prepared.lock().await = None;
      save(wallet, path)?;
      Ok(json!({ "count": count, "wallet": wallet_info(wallet) }))
    }

    "new_subaddress" => {
      let (index, address) = wallet.new_subaddress();
      save(wallet, path)?;
      Ok(json!({ "index": index, "address": address }))
    }

    "mnemonic" => {
      // Afficher la phrase secrète exige de retaper le mot de passe.
      check_password(wallet, s(req, "password")?)?;
      Ok(json!({ "mnemonic": wallet.mnemonic().map_err(|e| e.to_string())?.as_str() }))
    }

    "rescan" => {
      // Efface l'historique et repart de zéro : comme pour la phrase secrète, le mot de passe est
      // exigé (un Mac laissé déverrouillé ne suffit pas à lancer des heures de rescan).
      check_password(wallet, s(req, "password")?)?;
      *app.prepared.lock().await = None;
      wallet.rescan(req.get("from").and_then(Value::as_u64));
      save(wallet, path)?;
      Ok(wallet_info(wallet))
    }

    "change_password" => {
      check_password(wallet, s(req, "password")?)?;
      let new = s(req, "new_password")?;
      wallet.change_password(new).map_err(|e| e.to_string())?;
      save(wallet, path)?;
      Ok(json!({}))
    }

    // Agents : tout ce qui élargit ce qu'un agent peut faire exige le wallet principal ouvert et
    // son mot de passe (ou Touch ID). Voir `agent`.
    "agent_setup" => {
      check_password(wallet, s(req, "password")?)?;
      if wallet.net() == Net::Mainnet {
        return Err(t("les agents ne sont proposés que sur stagenet pour l'instant", "agents are only offered on stagenet for now").into());
      }
      let agent_path = agent_vault_path(path)?;
      if agent::Config::read(wallet).is_some() && agent_path.exists() {
        return Err(t("le portefeuille d'agent existe déjà", "the agent wallet already exists").into());
      }
      // Coffre déjà là sans sa configuration (wallet principal restauré depuis sa phrase) : mêmes
      // clés dérivées, relues depuis la hauteur de restauration pour retrouver d'anciens fonds.
      let height = if agent_path.exists() {
        wallet.restore_height()
      } else {
        app.daemon().await?.latest_block_number().await.map_err(|e| e.to_string())? as u64
      };
      let config = agent::Config::new()?;
      let child = tokio::task::block_in_place(|| wallet.child(agent::CHILD_LABEL, &config.key, height)).map_err(|e| e.to_string())?;
      save(&child, &agent_path)?;
      config.write(wallet)?;
      save(wallet, path)?;
      let mut out = config.json();
      out["active"] = json!(false);
      out["configured"] = json!(true);
      out["address"] = json!(child.primary_address());
      Ok(out)
    }

    "agent_start" => {
      check_password(wallet, s(req, "password")?)?;
      let config = agent::Config::read(wallet).ok_or(t("aucun portefeuille d'agent", "no agent wallet"))?;
      let agent_path = agent_vault_path(path)?;
      let blob = std::fs::read(&agent_path).map_err(|_| t("aucun portefeuille d'agent", "no agent wallet").to_string())?;
      let opened = tokio::task::block_in_place(|| Wallet::open(&config.key, &blob)).map_err(|e| e.to_string())?;
      if opened.net() != wallet.net() {
        return Err(t("coffre d'agent d'un autre réseau", "agent vault from another network").into());
      }
      let (daemon, _) = isolated_daemon(app).await?;
      let hours = req.get("hours").and_then(Value::as_u64).unwrap_or(8).clamp(1, agent::MAX_SESSION_HOURS);
      let keep = req.get("keep_when_locked").and_then(Value::as_bool).unwrap_or(false);
      agent_close(app).await;
      let mut session = agent::Session::new(opened, agent_path, daemon, config, agent::unix_now() + hours * 3600, keep);
      let info = session.info();
      *app.agent.lock().await = Some(session);
      let handler: agent::Handler = Arc::new(move |req| Box::pin(agent_socket(app, req)));
      let server = match agent::serve(&app.dir()?.join(agent::SOCKET), handler) {
        Ok(server) => server,
        Err(e) => {
          agent_close(app).await;
          return Err(e);
        }
      };
      *locked(&app.agent_tasks) = vec![server, tokio::spawn(agent_sync_loop(app))];
      Ok(info)
    }

    "agent_policy" | "agent_token_create" | "agent_token_revoke" | "agent_trust" | "agent_untrust" => {
      // Retirer un droit ne demande pas le mot de passe ; en donner un, si.
      if !matches!(cmd, "agent_token_revoke" | "agent_untrust") {
        check_password(wallet, s(req, "password")?)?;
      }
      let mut config = agent::Config::read(wallet).ok_or(t("aucun portefeuille d'agent", "no agent wallet"))?;
      let mut token = None;
      match cmd {
        "agent_policy" => {
          let amount = |key: &str| parse_xmr(s(req, key)?).map_err(|e| e.to_string());
          config.policy = agent::Policy {
            max_per_payment: amount("max_per_payment")?,
            max_per_day: amount("max_per_day")?,
            approve_new_recipients: req.get("approve_new_recipients").and_then(Value::as_bool).unwrap_or(true),
          };
        }
        "agent_token_create" => token = Some(config.add_token(s(req, "name")?)?),
        "agent_token_revoke" => config.revoke_token(s(req, "name")?),
        "agent_trust" => config.trust(wallet.net(), s(req, "address")?)?,
        _ => config.untrust(s(req, "address")?),
      }
      config.write(wallet)?;
      save(wallet, path)?;
      let mut out = config.json();
      if let Some(session) = app.agent.lock().await.as_mut() {
        session.config = config;
        out = session.info();
      } else {
        out["active"] = json!(false);
        out["configured"] = json!(true);
      }
      // Montré une seule fois : seule son empreinte est gardée.
      out["token"] = json!(token);
      Ok(out)
    }

    "agent_approve" => {
      // Comme pour tout envoi : le mot de passe ou l'empreinte, à chaque approbation.
      check_password(wallet, s(req, "password")?)?;
      let id = s(req, "id")?;
      let mut guard = app.agent.lock().await;
      let session = guard.as_mut().ok_or(t("aucune session d'agent", "no agent session"))?;
      let sent = session.approve(id).await?;
      if req.get("trust").and_then(Value::as_bool).unwrap_or(false) {
        if let (Some(dest), Some(mut config)) = (session.dest_of(id), agent::Config::read(wallet)) {
          config.trust(wallet.net(), &dest)?;
          config.write(wallet)?;
          save(wallet, path)?;
          session.config = config;
        }
      }
      let mut info = session.info();
      info["sent"] = sent;
      Ok(info)
    }

    // Reprend tout le solde disponible du wallet d'agent vers l'adresse principale.
    "agent_sweep" => {
      check_password(wallet, s(req, "password")?)?;
      let dest = wallet.primary_address();
      let mut guard = app.agent.lock().await;
      let session = guard.as_mut().ok_or(t("aucune session d'agent", "no agent session"))?;
      let tx = session.sweep(&dest).await?;
      let mut info = session.info();
      info["tx"] = json!(tx);
      Ok(info)
    }

    "send_prepare" => {
      let daemon = app.daemon().await?;
      // Plusieurs destinataires (`dests`), ou un seul (`dest` et `amount`).
      let dests: Vec<(String, Option<u64>)> = match req.get("dests").and_then(Value::as_array) {
        Some(list) => list
          .iter()
          .map(|d| Ok((s(d, "dest")?.to_owned(), parse_amount(s(d, "amount")?)?)))
          .collect::<Result<_, String>>()?,
        None => vec![(s(req, "dest")?.to_owned(), parse_amount(s(req, "amount")?)?)],
      };
      let priority = match req.get("priority").and_then(Value::as_str).unwrap_or("normal") {
        "low" => FeePriority::Unimportant,
        "normal" => FeePriority::Normal,
        "high" => FeePriority::Elevated,
        "urgent" => FeePriority::Priority,
        _ => return Err(t("priorité inconnue", "unknown priority").into()),
      };
      let prepared = tokio::select! {
        biased;
        _ = cancel.changed() => return Err(locked_message().into()),
        res = wallet.prepare_send(&daemon, &dests, priority) => res.map_err(|e| e.to_string())?,
      };
      let out = json!({
        "dest": prepared.dest(), "dests": dests_json(&prepared.dests),
        "amount": format_xmr(prepared.amount), "fee": format_xmr(prepared.fee),
        "total": format_xmr(prepared.amount.saturating_add(prepared.fee)),
        "view_only": wallet.is_view_only(),
      });
      *app.prepared.lock().await = Some(prepared);
      Ok(out)
    }

    "send_commit" => {
      // Signer exige de retaper le mot de passe (ou de le déverrouiller par Touch ID) : un Mac
      // laissé déverrouillé ne suffit pas à vider le solde. Vérifié avant de consommer la
      // préparation : une faute de frappe ne force pas à tout recommencer.
      check_password(wallet, s(req, "password")?)?;
      let daemon = app.daemon().await?;
      let prepared = app.prepared.lock().await.take().ok_or(t("aucune transaction préparée", "no prepared transaction"))?;
      let txid = wallet.commit_send(&daemon, prepared).await.map_err(|e| e.to_string())?;
      save(wallet, path)?;
      Ok(json!({ "tx": txid, "wallet": wallet_info(wallet) }))
    }

    "send_cancel" => {
      *app.prepared.lock().await = None;
      Ok(json!({}))
    }

    _ => Err(format!("{} {cmd}", t("commande inconnue :", "unknown command:"))),
  }
}

/// Point d'entrée unique. Bloquant : à appeler hors du thread principal.
pub fn call(request: &str) -> String {
  let app = app();
  let response = match serde_json::from_str::<Value>(request) {
    Err(_) => Err(t("requête illisible", "unreadable request").to_string()),
    Ok(mut req) => {
      let response = match req.get("cmd").and_then(Value::as_str) {
        None => Err(t("commande manquante", "missing command").to_string()),
        Some(cmd) => {
          let cmd = cmd.to_owned();
          app.rt.block_on(handle(app, &cmd, &req))
        }
      };
      // La requête peut contenir le mot de passe ou la phrase secrète.
      wipe(&mut req);
      response
    }
  };
  let mut envelope = match response {
    Ok(data) => json!({ "ok": true, "data": data }),
    Err(error) => {
      // Codes stables pour l'interface, indépendants de la langue du message.
      let code = if error == locked_message() {
        Some("locked")
      } else if error == metalxmr_core::Error::BadPassword.to_string() {
        Some("bad_password")
      } else {
        None
      };
      // Une erreur peut citer le nœud (motif de rejet d'une transaction, par exemple) : le texte
      // affiché tient sur une ligne et reste court, quoi que le serveur ait répondu.
      json!({ "ok": false, "error": net::untrusted_text(&error, MAX_ERROR_TEXT), "code": code })
    }
  };
  let text = envelope.to_string();
  // La réponse peut contenir la phrase secrète : seule la copie rendue à l'appelant subsiste
  // (elle est effacée par `metalxmr_free`).
  wipe(&mut envelope);
  text
}

#[cfg(test)]
mod tests {
  use std::ffi::{CStr, CString};

  use serde_json::{json, Value};

  /// Passe par l'interface C, comme l'app Swift.
  fn call(req: Value) -> Value {
    let request = CString::new(req.to_string()).unwrap();
    unsafe {
      let out = crate::ffi::metalxmr_call(request.as_ptr());
      assert!(!out.is_null());
      let res = serde_json::from_str(CStr::from_ptr(out).to_str().unwrap()).unwrap();
      crate::ffi::metalxmr_free(out);
      res
    }
  }

  /// Un seul test : l'état de l'application est global au processus.
  #[test]
  fn wallet_commands_enforce_password_and_lock() {
    let dir = std::env::temp_dir().join(format!("metalxmr-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(call(json!({ "cmd": "init", "data_dir": dir, "lang": "en" }))["ok"], true);

    let mnemonic = metalxmr_core::Keys::generate().mnemonic().unwrap();
    let restore = |password: &str| {
      call(json!({ "cmd": "wallet_restore", "net": "stagenet", "mnemonic": mnemonic.as_str(), "password": password, "restore_height": 100 }))
    };
    // Mots de passe trop faibles refusés, sans rien écrire.
    assert_eq!(restore("court123")["ok"], false);
    assert_eq!(restore("aaaaaaaaaaaaaaaa")["ok"], false);
    assert_eq!(call(json!({ "cmd": "wallet_exists", "net": "stagenet" }))["data"]["exists"], false);

    let password = "mot de passe d'essai";
    assert_eq!(restore(password)["ok"], true);

    // Le coffre est privé à l'utilisateur.
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(dir.join("wallet-stagenet.vault")).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);

    // Envoyer exige le mot de passe : sans lui, puis avec un mauvais, rien n'est signé.
    assert_eq!(call(json!({ "cmd": "send_commit" }))["ok"], false);
    let wrong = call(json!({ "cmd": "send_commit", "password": "mauvais mot de passe" }));
    assert_eq!((&wrong["ok"], &wrong["code"]), (&json!(false), &json!("bad_password")));
    // Le bon mot de passe passe le contrôle (et bute ensuite sur l'absence de nœud).
    let right = call(json!({ "cmd": "send_commit", "password": password }));
    assert_eq!((&right["ok"], &right["code"]), (&json!(false), &Value::Null));

    // Un message d'erreur tient sur une ligne et reste court, quoi qu'il cite (ici la commande ;
    // en vrai, la réponse d'un nœud).
    let noisy = call(json!({ "cmd": format!("x\n\u{1b}[31m{}", "A".repeat(5000)) }));
    let text = noisy["error"].as_str().unwrap();
    assert!(text.chars().count() <= super::MAX_ERROR_TEXT && !text.chars().any(char::is_control), "{text}");

    // Rescan : mot de passe exigé ; il repart de la hauteur demandée et l'état est enregistré.
    assert_eq!(call(json!({ "cmd": "rescan", "password": "mauvais mot de passe" }))["code"], "bad_password");
    let rescanned = call(json!({ "cmd": "rescan", "password": password, "from": 40 }));
    assert_eq!((&rescanned["data"]["scanned_height"], &rescanned["data"]["restore_height"]), (&json!(40), &json!(40)));
    assert_eq!(call(json!({ "cmd": "wallet_close" }))["ok"], true);
    let reopened = call(json!({ "cmd": "wallet_open", "net": "stagenet", "password": password }));
    assert_eq!(reopened["data"]["scanned_height"], 40);

    // Libellés, notes et carnet d'adresses : enregistrés dans le coffre.
    let sub = call(json!({ "cmd": "new_subaddress" }))["data"]["index"].clone();
    assert_eq!(call(json!({ "cmd": "set_label", "index": sub, "label": "Boutique" }))["ok"], true);
    assert_eq!(call(json!({ "cmd": "set_note", "tx": "ab".repeat(32), "note": "loyer" }))["ok"], true);
    let friend = metalxmr_core::Keys::generate().address(metalxmr_core::Net::Stagenet, 0).to_string();
    assert_eq!(call(json!({ "cmd": "contact_save", "name": "Zoé", "address": friend }))["data"][0]["name"], "Zoé");
    assert_eq!(call(json!({ "cmd": "contact_save", "name": "x", "address": "pas une adresse" }))["ok"], false);
    assert_eq!(call(json!({ "cmd": "addresses" }))["data"][1]["label"], "Boutique");
    assert_eq!(call(json!({ "cmd": "tx_proof", "tx": "ab".repeat(32) }))["ok"], false);

    // Lecture seule : l'export exige le mot de passe ; le fichier ouvre un second wallet, nommé,
    // qui suit les mêmes adresses sans pouvoir signer ni montrer de phrase secrète.
    assert_eq!(call(json!({ "cmd": "view_only_export", "password": "mauvais mot de passe" }))["code"], "bad_password");
    let export = call(json!({ "cmd": "view_only_export", "password": password }))["data"]["file"].as_str().unwrap().to_owned();
    let main_address = call(json!({ "cmd": "wallet_info" }))["data"]["address"].clone();
    assert_eq!(call(json!({ "cmd": "wallet_restore_view", "net": "stagenet", "wallet": "../evil", "password": password, "file": export }))["ok"], false);
    let watch = call(json!({ "cmd": "wallet_restore_view", "net": "stagenet", "wallet": "suivi", "password": password, "file": export }));
    assert_eq!((&watch["data"]["view_only"], &watch["data"]["address"]), (&json!(true), &main_address));
    assert_eq!(call(json!({ "cmd": "mnemonic", "password": password }))["ok"], false);
    assert_eq!(call(json!({ "cmd": "offline_review", "file": "{}" }))["ok"], false);
    assert_eq!(call(json!({ "cmd": "export_outputs" }))["ok"], true);
    assert_eq!(call(json!({ "cmd": "wallet_list", "net": "stagenet" }))["data"]["wallets"], json!(["", "suivi"]));
    assert!(dir.join("wallet-stagenet-suivi.vault").exists());

    // Retour au wallet complet. Fermé avec la synchro verrouillée : la commande répond sans
    // wallet ouvert (et bute ici sur l'absence de nœud), puis le déverrouillage la reprend.
    assert_eq!(call(json!({ "cmd": "wallet_open", "net": "stagenet", "password": password }))["data"]["view_only"], false);
    assert_eq!(call(json!({ "cmd": "contacts" }))["data"][0]["address"], friend.as_str());
    assert_eq!(call(json!({ "cmd": "wallet_close", "watch": true }))["ok"], true);
    assert_eq!(call(json!({ "cmd": "wallet_info" }))["code"], "locked");
    let watching = call(json!({ "cmd": "watch_sync" }));
    assert_eq!((&watching["ok"], &watching["code"]), (&json!(false), &Value::Null));
    let resumed = call(json!({ "cmd": "wallet_open", "net": "stagenet", "password": password }));
    assert_eq!((&resumed["data"]["absorbed"], &resumed["data"]["scanned_height"]), (&json!(0), &json!(40)));
    // Sans synchro verrouillée, rien à reprendre.
    assert_eq!(call(json!({ "cmd": "wallet_close" }))["ok"], true);
    assert_eq!(call(json!({ "cmd": "watch_sync" }))["data"]["watching"], false);
    assert_eq!(call(json!({ "cmd": "wallet_open", "net": "stagenet", "password": password }))["data"]["absorbed"], Value::Null);
    // Wallet créé hors ligne : possible sans nœud, avec une hauteur de départ prudente.
    let cold = call(json!({ "cmd": "wallet_create", "net": "stagenet", "wallet": "froid", "password": password, "offline": true }));
    assert!(cold["data"]["restore_height"].as_u64().unwrap() > 2_000_000, "{cold}");
    assert_eq!(call(json!({ "cmd": "wallet_open", "net": "stagenet", "password": password }))["ok"], true);

    // Les clés d'un wallet mainnet sur stagenet : même phrase secrète, adresses propres au réseau.
    assert_eq!(call(json!({ "cmd": "wallet_restore", "net": "mainnet", "mnemonic": mnemonic.as_str(), "password": password, "restore_height": 100 }))["ok"], true);
    let from_mainnet = |password: &str, name: &str| {
      call(json!({ "cmd": "wallet_from_net", "net": "stagenet", "wallet": name, "from_net": "mainnet", "password": password }))
    };
    assert_eq!(from_mainnet("mauvais mot de passe", "mainnet")["code"], "bad_password");
    assert_eq!(from_mainnet(password, "")["ok"], false, "un wallet existant n'est jamais remplacé");
    let cloned = from_mainnet(password, "mainnet");
    let expected = metalxmr_core::Keys::from_mnemonic(&mnemonic).unwrap().address(metalxmr_core::Net::Stagenet, 0).to_string();
    assert_eq!((&cloned["data"]["net"], &cloned["data"]["address"]), (&json!("stagenet"), &json!(expected)));
    assert_eq!(call(json!({ "cmd": "wallet_from_net", "net": "stagenet", "wallet": "x", "from_net": "stagenet", "password": password }))["ok"], false);
    // Agents : rien sans le mot de passe, rien sur mainnet, et le socket n'existe pas sans session.
    assert_eq!(call(json!({ "cmd": "agent_setup", "password": "mauvais mot de passe" }))["code"], "bad_password");
    assert_eq!(call(json!({ "cmd": "agent_start", "password": password }))["ok"], false);
    assert_eq!(call(json!({ "cmd": "agent_info" }))["data"]["active"], false);
    assert!(!dir.join(crate::agent::SOCKET).exists());
    assert_eq!(call(json!({ "cmd": "miner_start", "solo": true, "net": "mainnet", "user": expected, "profile": "eco" }))["ok"], false);
    assert_eq!(call(json!({ "cmd": "wallet_open", "net": "stagenet", "password": password }))["ok"], true);

    // La phrase secrète aussi.
    assert_eq!(call(json!({ "cmd": "mnemonic", "password": "mauvais mot de passe" }))["code"], "bad_password");
    assert_eq!(call(json!({ "cmd": "mnemonic", "password": password }))["data"]["mnemonic"], mnemonic.as_str());

    // Verrouillé : toute commande du wallet répond « locked ».
    assert_eq!(call(json!({ "cmd": "wallet_close" }))["ok"], true);
    assert_eq!(call(json!({ "cmd": "wallet_info" }))["code"], "locked");
    assert_eq!(call(json!({ "cmd": "send_commit", "password": password }))["code"], "locked");

    // Une panique du moteur ne ferme pas le processus : elle est rattrapée, et le wallet ouvert
    // est fermé par prudence.
    assert_eq!(call(json!({ "cmd": "wallet_open", "net": "stagenet", "password": password }))["ok"], true);
    let panicked = call(json!({ "cmd": "test_panic" }));
    assert_eq!((&panicked["ok"], &panicked["code"]), (&json!(false), &json!("locked")));
    assert_eq!(call(json!({ "cmd": "wallet_info" }))["code"], "locked");
    // Le moteur reste utilisable après coup.
    assert_eq!(call(json!({ "cmd": "wallet_open", "net": "stagenet", "password": password }))["ok"], true);
    assert_eq!(call(json!({ "cmd": "wallet_close" }))["ok"], true);

    let _ = std::fs::remove_dir_all(&dir);
  }
}

#[cfg(test)]
mod interleave_tests {
  use super::interleave;

  #[test]
  fn alternates_nodes_even_with_missing_connections() {
    // Nœud 1 n'a ouvert qu'une connexion sur deux.
    let got = interleave(vec![(0, "a1"), (0, "a2"), (1, "b1"), (2, "c1"), (2, "c2")]);
    assert_eq!(got, vec!["a1", "b1", "c1", "a2", "c2"]);
    assert!(interleave::<u8>(vec![]).is_empty());
  }
}
