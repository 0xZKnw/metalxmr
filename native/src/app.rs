//! API de l'application : une commande JSON en entrée, une réponse JSON en sortie.
//! C'est la seule surface exposée à l'interface Swift.

use metalxmr_core::i18n::{self, t};
use std::{
  io::Write,
  os::unix::fs::{OpenOptionsExt, PermissionsExt},
  path::{Path, PathBuf},
  sync::{Mutex, OnceLock},
};

use serde_json::{json, Value};
use tokio::sync::Mutex as AsyncMutex;
use zeroize::{Zeroize, Zeroizing};

use monero_wallet::interface::prelude::*;
use metalxmr_core::{format_xmr, parse_xmr, MoneroDaemon, Net, PreparedSend, Wallet};

use std::sync::atomic::{AtomicU64, Ordering};

use crate::{
  fetch,
  miner::{self, Miner, Profile},
  net::{self, Endpoint, NodeTransport, Tor},
  randomx,
};

type Daemon = MoneroDaemon<NodeTransport>;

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
  node: AsyncMutex<Option<(String, Daemon)>>,
  wallet: AsyncMutex<Option<(Wallet, PathBuf)>>,
  prepared: AsyncMutex<Option<PreparedSend>>,
  miner: Mutex<Option<Miner>>,
  /// Client Tor réservé aux mises à jour (circuits séparés du nœud et du pool).
  tor_updates: Mutex<Option<Tor>>,
  /// Octets reçus par le téléchargement de mise à jour en cours.
  download_progress: AtomicU64,
}

fn app() -> &'static App {
  static APP: OnceLock<App> = OnceLock::new();
  APP.get_or_init(|| App {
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
    tor_updates: Mutex::new(None),
    download_progress: AtomicU64::new(0),
  })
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
    self.data_dir.lock().unwrap().clone().ok_or_else(|| t("application non initialisée", "application not initialized").to_string())
  }

  fn vault_path(&self, net: Net) -> Result<PathBuf, String> {
    Ok(self.dir()?.join(format!("wallet-{}.vault", net_name(net))))
  }

  fn tor(&self) -> Option<Tor> {
    match &*self.tor.lock().unwrap() {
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
    let mut slot = self.tor_updates.lock().unwrap();
    if slot.is_none() {
      *slot = self.tor_isolated();
    }
    slot.clone()
  }

  async fn daemon(&self) -> Result<Daemon, String> {
    self.node.lock().await.as_ref().map(|(_, d)| d.clone()).ok_or_else(|| t("aucun nœud connecté", "no node connected").to_string())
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
      *app.data_dir.lock().unwrap() = Some(dir);
      let (p, e) = miner::cores();
      Ok(json!({ "version": env!("CARGO_PKG_VERSION"), "cores_p": p, "cores_e": e, "cpu": randomx::describe_flags() }))
    }

    "tor_start" => {
      {
        let mut tor = app.tor.lock().unwrap();
        if matches!(*tor, TorState::Starting | TorState::Ready(_)) {
          return Ok(json!({ "state": "déjà démarré" }));
        }
        *tor = TorState::Starting;
      }
      let res = net::start_tor(&app.dir()?).await;
      let mut tor = app.tor.lock().unwrap();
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

    "tor_status" => Ok(match &*app.tor.lock().unwrap() {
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
      let daemon = MoneroDaemon::new(NodeTransport::new(tor, ep)).await.map_err(|e| e.to_string())?;
      let height = daemon.latest_block_number().await.map_err(|e| e.to_string())? + 1;
      *app.node.lock().await = Some((url.to_owned(), daemon));
      Ok(json!({ "url": url, "height": height }))
    }

    "node_status" => {
      let url = app.node.lock().await.as_ref().map(|(u, _)| u.clone());
      match url {
        None => Ok(json!({ "connected": false })),
        Some(url) => {
          let height = app.daemon().await?.latest_block_number().await.map_err(|e| e.to_string())? + 1;
          Ok(json!({ "connected": true, "url": url, "height": height }))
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
      if password.chars().count() < 8 {
        return Err(t("mot de passe trop court (8 caractères minimum)", "password too short (8 characters minimum)").into());
      }
      let wallet = if cmd == "wallet_create" {
        // La hauteur actuelle évite de scanner toute la chaîne pour un wallet neuf.
        let height = app.daemon().await?.latest_block_number().await.map_err(|e| e.to_string())? as u64;
        Wallet::create(net, password, height)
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
      let config = miner::Config {
        pool,
        user: s(req, "user")?.to_owned(),
        pass: req.get("pass").and_then(Value::as_str).unwrap_or("x").to_owned(),
        profile,
      };
      let old = app.miner.lock().unwrap().take();
      if let Some(old) = old {
        tokio::task::spawn_blocking(move || old.stop()).await.map_err(|e| e.to_string())?;
      }
      let miner = Miner::start(tor, config)?;
      let stats = miner.stats();
      *app.miner.lock().unwrap() = Some(miner);
      Ok(json!(stats))
    }

    "miner_stop" => {
      let old = app.miner.lock().unwrap().take();
      if let Some(old) = old {
        tokio::task::spawn_blocking(move || old.stop()).await.map_err(|e| e.to_string())?;
      }
      Ok(json!({}))
    }

    "miner_pause" => {
      let paused = req.get("paused").and_then(Value::as_bool).unwrap_or(true);
      if let Some(m) = app.miner.lock().unwrap().as_ref() {
        m.set_paused(paused);
      }
      Ok(json!({ "paused": paused }))
    }

    "miner_stats" => Ok(match app.miner.lock().unwrap().as_ref() {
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
  let mut guard = app.wallet.lock().await;
  let (wallet, path) = guard.as_mut().ok_or(t("portefeuille verrouillé", "wallet locked"))?;

  match cmd {
    "wallet_info" => Ok(wallet_info(wallet)),

    "sync" => {
      let daemon = app.daemon().await?;
      let max = req.get("max_blocks").and_then(Value::as_u64).unwrap_or(100).clamp(1, 1000);
      let before = wallet.scanned_height();
      let progress = wallet.sync(&daemon, max).await.map_err(|e| e.to_string())?;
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

    "change_password" => {
      check_password(wallet, s(req, "password")?)?;
      let new = s(req, "new_password")?;
      if new.chars().count() < 8 {
        return Err(t("mot de passe trop court (8 caractères minimum)", "password too short (8 characters minimum)").into());
      }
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
      let prepared =
        wallet.prepare_send(&daemon, s(req, "dest")?, amount, priority).await.map_err(|e| e.to_string())?;
      let out = json!({
        "dest": prepared.dest, "amount": format_xmr(prepared.amount), "fee": format_xmr(prepared.fee),
        "total": format_xmr(prepared.amount.saturating_add(prepared.fee)),
      });
      *app.prepared.lock().await = Some(prepared);
      Ok(out)
    }

    "send_commit" => {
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
    Err(error) => json!({ "ok": false, "error": error }),
  };
  let text = envelope.to_string();
  // La réponse peut contenir la phrase secrète : seule la copie rendue à l'appelant subsiste
  // (elle est effacée par `metalxmr_free`).
  wipe(&mut envelope);
  text
}
