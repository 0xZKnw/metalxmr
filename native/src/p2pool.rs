//! P2Pool embarqué : l'app lance le binaire officiel (Contents/MacOS/p2pool) sur la sidechain
//! nano, branché sur des nœuds Monero publics qui exposent ZMQ, et le mineur s'y connecte en
//! Stratum sur 127.0.0.1:3333.
//!
//! - Rien n'est exposé : Stratum et P2P n'écoutent que sur 127.0.0.1, UPnP est coupé (aucun port
//!   ouvert sur la box). P2Pool se connecte en sortie aux autres nœuds P2Pool.
//! - `--light-mode` : pas de second dataset RandomX de 2 Go, le mineur a déjà le sien.
//! - Les gains vont à l'adresse principale passée en `--wallet`, publique sur la sidechain.
//! - Si l'app meurt sans arrêter P2Pool, le PID noté au démarrage permet de le retrouver et de
//!   l'arrêter au lancement suivant.

use std::{
  fs,
  path::{Path, PathBuf},
  process::{Child, Command, Stdio},
  time::{Duration, Instant},
};

use metalxmr_core::i18n::t;
use monero_wallet::address::{AddressType, MoneroAddress, Network};
use serde_json::{json, Value};

/// Adresse Stratum locale sur laquelle le mineur se connecte.
pub const STRATUM: &str = "127.0.0.1:3333";
/// Port P2P par défaut de la sidechain nano.
const P2P: &str = "127.0.0.1:37890";
/// Taille maximale lue d'un fichier de l'API (quelques Ko en pratique).
const API_FILE_LIMIT: u64 = 1 << 20;

/// Nœud Monero utilisé par P2Pool : RPC (HTTPS ou non) et flux ZMQ.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Node {
  pub host: String,
  pub rpc_port: u16,
  pub zmq_port: u16,
  pub ssl: bool,
}

/// Nœuds publics vérifiés le 1er décembre 2026 : RPC en HTTPS sur 18089 et ZMQ sur 18084.
pub fn default_nodes() -> Vec<Node> {
  ["node2.monerodevs.org", "node.monerodevs.org"]
    .into_iter()
    .map(|host| Node { host: host.into(), rpc_port: 18089, zmq_port: 18084, ssl: true })
    .collect()
}

/// Vérifie que `wallet` est une adresse principale mainnet (P2Pool refuse les sous-adresses).
pub fn check_wallet(wallet: &str) -> Result<(), String> {
  let address = MoneroAddress::from_str(Network::Mainnet, wallet.trim())
    .map_err(|_| t("P2Pool exige une adresse mainnet", "P2Pool requires a mainnet address").to_string())?;
  if !matches!(address.kind(), AddressType::Legacy) {
    return Err(t("P2Pool exige l'adresse principale (4…)", "P2Pool requires the main address (4…)").into());
  }
  Ok(())
}

/// Arguments de la ligne de commande (testés sans lancer le binaire).
pub fn args(wallet: &str, data_dir: &Path, nodes: &[Node]) -> Vec<String> {
  let mut args: Vec<String> = vec![
    "--wallet".into(),
    wallet.trim().into(),
    "--nano".into(),
    "--light-mode".into(),
    "--no-upnp".into(),
    "--stratum".into(),
    STRATUM.into(),
    "--p2p".into(),
    P2P.into(),
    "--data-dir".into(),
    data_dir.display().to_string(),
    "--data-api".into(),
    data_dir.join("api").display().to_string(),
    "--local-api".into(),
    "--no-color".into(),
    "--no-console-log".into(),
    "--loglevel".into(),
    "1".into(),
  ];
  // Plusieurs nœuds : P2Pool bascule seul sur le suivant si l'un tombe.
  for node in nodes {
    args.extend(["--host".into(), node.host.clone(), "--rpc-port".into(), node.rpc_port.to_string()]);
    args.extend(["--zmq-port".into(), node.zmq_port.to_string()]);
    if node.ssl {
      args.push("--rpc-ssl".into());
    }
  }
  args
}

pub struct P2Pool {
  child: Child,
  dir: PathBuf,
  started: Instant,
}

impl P2Pool {
  /// Lance P2Pool. `dir` : son dossier de données (cache de la sidechain, journal, API).
  pub fn start(binary: &Path, wallet: &str, dir: &Path, nodes: &[Node]) -> Result<P2Pool, String> {
    check_wallet(wallet)?;
    if binary.file_name().and_then(|n| n.to_str()) != Some("p2pool") || !binary.is_file() {
      return Err(t("binaire P2Pool introuvable", "P2Pool binary not found").into());
    }
    fs::create_dir_all(dir.join("api")).map_err(|e| format!("P2Pool : {e}"))?;
    stop_orphan(dir);
    // Anciennes statistiques : elles décriraient la session précédente.
    let _ = fs::remove_dir_all(dir.join("api"));
    fs::create_dir_all(dir.join("api")).map_err(|e| format!("P2Pool : {e}"))?;

    let child = Command::new(binary)
      .args(args(wallet, dir, nodes))
      .current_dir(dir)
      .stdin(Stdio::null())
      .stdout(Stdio::null())
      .stderr(Stdio::null())
      .spawn()
      .map_err(|e| format!("{} {e}", t("lancement de P2Pool :", "starting P2Pool:")))?;
    let _ = fs::write(dir.join("p2pool.pid"), child.id().to_string());
    Ok(P2Pool { child, dir: dir.to_owned(), started: Instant::now() })
  }

  /// État et statistiques, lus dans l'API locale de P2Pool.
  pub fn stats(&mut self) -> Value {
    if let Ok(Some(status)) = self.child.try_wait() {
      return json!({
        "running": false,
        "status": "exited",
        "message": format!("{} {status}", t("P2Pool s'est arrêté :", "P2Pool stopped:")),
        "log": last_log_line(&self.dir),
      });
    }
    let api = self.dir.join("api");
    let stratum = read_json(&api.join("local/stratum"));
    let p2p = read_json(&api.join("local/p2p"));
    let pool = read_json(&api.join("pool/stats"));
    let peers = p2p.as_ref().and_then(|p| p["connections"].as_u64()).unwrap_or(0);
    let height = pool.as_ref().and_then(|p| p["pool_statistics"]["sidechainHeight"].as_u64()).unwrap_or(0);
    // Prêt quand la sidechain est connue et que des pairs répondent.
    let status = if stratum.is_some() && height > 0 && peers > 0 { "ready" } else { "syncing" };
    let s = stratum.unwrap_or(Value::Null);
    let p = pool.unwrap_or(Value::Null);
    json!({
      "running": true,
      "status": status,
      "uptime": self.started.elapsed().as_secs(),
      "peers": peers,
      "hashrate_15m": s["hashrate_15m"].as_f64().unwrap_or(0.0),
      "shares_found": s["shares_found"].as_u64().unwrap_or(0),
      "shares_failed": s["shares_failed"].as_u64().unwrap_or(0),
      "current_effort": s["current_effort"].as_f64().unwrap_or(0.0),
      "reward_share_percent": s["block_reward_share_percent"].as_f64().unwrap_or(0.0),
      "sidechain_height": height,
      "pool_hashrate": p["pool_statistics"]["hashRate"].as_f64().unwrap_or(0.0),
      "pool_miners": p["pool_statistics"]["miners"].as_u64().unwrap_or(0),
      "pool_blocks_found": p["pool_statistics"]["totalBlocksFound"].as_u64().unwrap_or(0),
    })
  }

  /// Arrêt propre (SIGTERM), puis forcé au bout de 5 s.
  pub fn stop(mut self) {
    self.shutdown();
  }

  fn shutdown(&mut self) {
    if matches!(self.child.try_wait(), Ok(None)) {
      terminate(self.child.id() as i32);
      let deadline = Instant::now() + Duration::from_secs(5);
      while Instant::now() < deadline && matches!(self.child.try_wait(), Ok(None)) {
        std::thread::sleep(Duration::from_millis(50));
      }
      let _ = self.child.kill();
    }
    let _ = self.child.wait();
    let _ = fs::remove_file(self.dir.join("p2pool.pid"));
  }
}

impl Drop for P2Pool {
  fn drop(&mut self) {
    self.shutdown();
  }
}

fn terminate(pid: i32) {
  // SAFETY : simple envoi de signal à un PID ; aucune mémoire partagée.
  unsafe {
    libc::kill(pid, libc::SIGTERM);
  }
}

/// P2Pool laissé par une session précédente (app tuée) : arrêté s'il s'agit bien de P2Pool.
fn stop_orphan(dir: &Path) {
  let pid_file = dir.join("p2pool.pid");
  let Some(pid) = fs::read_to_string(&pid_file).ok().and_then(|s| s.trim().parse::<i32>().ok()) else {
    return;
  };
  let _ = fs::remove_file(&pid_file);
  if pid <= 1 || !process_is_p2pool(pid) {
    return;
  }
  terminate(pid);
  for _ in 0 .. 100 {
    if !process_is_p2pool(pid) {
      return;
    }
    std::thread::sleep(Duration::from_millis(50));
  }
  // SAFETY : voir `terminate`.
  unsafe {
    libc::kill(pid, libc::SIGKILL);
  }
}

fn process_is_p2pool(pid: i32) -> bool {
  let mut buf = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
  // SAFETY : `buf` est valide pour `buf.len()` octets.
  let n = unsafe { libc::proc_pidpath(pid, buf.as_mut_ptr().cast(), buf.len() as u32) };
  n > 0 && buf[.. n as usize].ends_with(b"/p2pool")
}

fn read_json(path: &Path) -> Option<Value> {
  use std::io::Read;
  let mut text = String::new();
  fs::File::open(path).ok()?.take(API_FILE_LIMIT).read_to_string(&mut text).ok()?;
  serde_json::from_str(&text).ok()
}

/// Dernière ligne utile du journal, pour expliquer un arrêt (bornée en taille).
fn last_log_line(dir: &Path) -> Option<String> {
  use std::io::{Read, Seek, SeekFrom};
  let mut file = fs::File::open(dir.join("p2pool.log")).ok()?;
  let len = file.metadata().ok()?.len();
  file.seek(SeekFrom::Start(len.saturating_sub(4096))).ok()?;
  let mut tail = String::new();
  file.take(4096).read_to_string(&mut tail).ok()?;
  let line = tail.lines().rev().find(|l| !l.trim().is_empty())?;
  Some(line.chars().filter(|c| !c.is_control()).take(200).collect())
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn command_line_keeps_everything_local() {
    let a = args("4ADDR", Path::new("/tmp/p2pool"), &default_nodes());
    let after = |flag: &str| a[a.iter().position(|x| x == flag).unwrap() + 1].clone();
    assert_eq!(after("--stratum"), "127.0.0.1:3333");
    assert_eq!(after("--p2p"), "127.0.0.1:37890");
    assert!(a.contains(&"--no-upnp".to_string()));
    assert!(a.contains(&"--nano".to_string()));
    assert!(a.contains(&"--light-mode".to_string()));
    assert_eq!(a.iter().filter(|x| *x == "--host").count(), default_nodes().len());
    assert_eq!(a.iter().filter(|x| *x == "--rpc-ssl").count(), default_nodes().len());
  }

  #[test]
  fn only_mainnet_main_addresses() {
    // Adresse stagenet : refusée.
    assert!(check_wallet("57H4XGTb66yMF6AYgyVNLuSqL6wSJaJd96rooeACvbkmjBsn9gsVV6BM67u3rG38QGYNQpLXhj2wfUCMQWtS7XPS9GvX4z3").is_err());
    assert!(check_wallet("pas une adresse").is_err());
  }
}
