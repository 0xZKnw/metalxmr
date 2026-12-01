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
use metalxmr_core::{format_xmr, parse_xmr, vault, MoneroDaemon, Net, PreparedSend, Wallet};

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::{
  blocks::ParallelBlocks,
  p2pool::{self, P2Pool},
  fetch,
  miner::{self, Miner, Profile},
  net::{self, Endpoint, NodeTransport, Tor},
  randomx, socks,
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
}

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
    }
  })
}

/// Après une panique rattrapée : le wallet en mémoire n'est plus digne de confiance (il a pu être
/// interrompu en pleine mise à jour). On le ferme ; la réouverture repart du coffre sur disque,
/// dernier état cohérent enregistré.
pub fn after_panic() {
  let app = app();
  app.lock_epoch.send_modify(|epoch| *epoch += 1);
  app.rt.block_on(async {
    *app.prepared.lock().await = None;
    *app.wallet.lock().await = None;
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

  fn vault_path(&self, net: Net) -> Result<PathBuf, String> {
    Ok(self.dir()?.join(format!("wallet-{}.vault", net_name(net))))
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

fn save(wallet: &Wallet, path: &Path) -> Result<(), String> {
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
    "scanned_height": w.scanned_height(),
    "restore_height": w.restore_height(),
  })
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

    "wallet_exists" => Ok(json!({ "exists": app.vault_path(parse_net(req)?)?.exists() })),

    "wallet_create" | "wallet_restore" => {
      let net = parse_net(req)?;
      let path = app.vault_path(net)?;
      if path.exists() {
        return Err(t("un portefeuille existe déjà pour ce réseau", "a wallet already exists for this network").into());
      }
      let password = s(req, "password")?;
      // Avant tout appel réseau (le cœur revérifie de toute façon).
      vault::check_new_password(password).map_err(|e| e.to_string())?;
      let wallet = if cmd == "wallet_create" {
        // La hauteur actuelle évite de scanner toute la chaîne pour un wallet neuf. Elle vient du
        // nœud : `create` la refuse si elle est dans le futur (voir `Net::max_plausible_height`).
        let height = app.daemon().await?.latest_block_number().await.map_err(|e| e.to_string())? as u64;
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        Wallet::create(net, password, height, now)
      } else {
        let height = req.get("restore_height").and_then(Value::as_u64).unwrap_or(0);
        Wallet::restore(net, s(req, "mnemonic")?, password, height)
      }
      .map_err(|e| e.to_string())?;
      save(&wallet, &path)?;
      let mut info = wallet_info(&wallet);
      if cmd == "wallet_create" {
        info["mnemonic"] = json!(wallet.mnemonic().as_str());
      }
      *app.wallet.lock().await = Some((wallet, path));
      Ok(info)
    }

    "wallet_open" => {
      let path = app.vault_path(parse_net(req)?)?;
      let blob = std::fs::read(&path).map_err(|_| t("aucun portefeuille pour ce réseau", "no wallet for this network").to_string())?;
      let password = Zeroizing::new(s(req, "password")?.to_owned());
      // Argon2 prend ~100 ms et 64 Mio : hors du runtime d'E/S.
      let wallet = tokio::task::spawn_blocking(move || Wallet::open(&password, &blob))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())?;
      let info = wallet_info(&wallet);
      *app.wallet.lock().await = Some((wallet, path));
      Ok(info)
    }

    "wallet_close" => {
      // Interrompt la synchronisation ou la préparation d'envoi en cours : sans cela, la fermeture
      // attendrait la fin d'un appel au nœud, parfois plusieurs minutes à travers Tor.
      app.lock_epoch.send_modify(|epoch| *epoch += 1);
      *app.prepared.lock().await = None;
      // La destruction efface les clés et la clé du coffre de la mémoire.
      *app.wallet.lock().await = None;
      Ok(json!({}))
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
      let progress = tokio::select! {
        biased;
        _ = cancel.changed() => return Err(locked_message().into()),
        res = wallet.sync(&daemon, max) => res.map_err(|e| e.to_string())?,
      };
      if wallet.scanned_height() != before {
        save(wallet, path)?;
      }
      let mut out = json!(progress);
      out["wallet"] = wallet_info(wallet);
      Ok(out)
    }

    "history" => Ok(json!(wallet
      .history()
      .into_iter()
      .map(|e| json!({
        "tx": e.tx, "amount": format_xmr(e.amount), "incoming": e.incoming,
        "fee": e.fee.map(format_xmr), "dest": e.dest, "height": e.height, "time": e.time,
        "confirmations": e.confirmations,
      }))
      .collect::<Vec<_>>())),

    "addresses" => Ok(json!((0 ..= wallet.subaddress_count())
      .map(|i| json!({ "index": i, "address": wallet.address(i) }))
      .collect::<Vec<_>>())),

    "new_subaddress" => {
      let (index, address) = wallet.new_subaddress();
      save(wallet, path)?;
      Ok(json!({ "index": index, "address": address }))
    }

    "mnemonic" => {
      // Afficher la phrase secrète exige de retaper le mot de passe.
      check_password(wallet, s(req, "password")?)?;
      Ok(json!({ "mnemonic": wallet.mnemonic().as_str() }))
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

    "send_prepare" => {
      let daemon = app.daemon().await?;
      let amount = match s(req, "amount")? {
        "all" => None,
        a => Some(parse_xmr(a).map_err(|e| e.to_string())?),
      };
      let priority = match req.get("priority").and_then(Value::as_str).unwrap_or("normal") {
        "low" => FeePriority::Unimportant,
        "normal" => FeePriority::Normal,
        "high" => FeePriority::Elevated,
        "urgent" => FeePriority::Priority,
        _ => return Err(t("priorité inconnue", "unknown priority").into()),
      };
      let dest = s(req, "dest")?;
      let prepared = tokio::select! {
        biased;
        _ = cancel.changed() => return Err(locked_message().into()),
        res = wallet.prepare_send(&daemon, dest, amount, priority) => res.map_err(|e| e.to_string())?,
      };
      let out = json!({
        "dest": prepared.dest, "amount": format_xmr(prepared.amount), "fee": format_xmr(prepared.fee),
        "total": format_xmr(prepared.amount.saturating_add(prepared.fee)),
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

    let mnemonic = metalxmr_core::Keys::generate().mnemonic();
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
