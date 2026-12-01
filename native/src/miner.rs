//! Mineur RandomX : threads de hachage, client Stratum (P2Pool ou pool), statistiques.

use metalxmr_core::i18n::t;
use std::{
  collections::VecDeque,
  sync::{
    atomic::{AtomicBool, AtomicU64, Ordering},
    Arc, Condvar, Mutex, MutexGuard, PoisonError,
  },
  thread::JoinHandle,
  time::{Duration, Instant},
};

use serde::Serialize;
use serde_json::{json, Value};
use tokio::{
  io::{AsyncBufRead, AsyncBufReadExt, AsyncWriteExt, BufReader},
  sync::mpsc,
};

use metalxmr_core::MoneroDaemon;

/// Nœud du minage en solo.
type Node = MoneroDaemon<net::NodeTransport>;

use crate::{
  net::{self, Endpoint, Tor},
  randomx::{Dataset, Vm},
};

/// Position du nonce (4 octets) dans le blob de hachage Monero.
const NONCE_OFFSET: usize = 39;
/// Taille maximale d'une ligne Stratum : un pool hostile ne peut pas saturer la mémoire en
/// n'envoyant jamais de fin de ligne.
const MAX_LINE: usize = 64 * 1024;
/// Parts en attente d'envoi au pool.
const SHARE_QUEUE: usize = 256;

/// Longueur maximale d'un message du pool montré à l'utilisateur.
const MAX_POOL_TEXT: usize = 120;
/// Longueur maximale d'un identifiant de travail ou de session. Il est renvoyé au pool avec chaque
/// part : sans borne, un pool hostile (cible triviale + identifiant de 64 Ko) ferait émettre des
/// centaines de Mo par seconde.
const MAX_POOL_ID: usize = 128;

/// Verrou std qui survit à la panique d'un autre thread : un thread de minage qui tombe ne doit
/// pas entraîner les autres ni l'interface.
fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
  mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Texte venu du pool, rendu inoffensif avant affichage : une seule ligne, longueur bornée.
/// Un pool hostile ne peut pas afficher un long message d'hameçonnage dans l'app.
fn pool_text(text: &str) -> String {
  net::untrusted_text(text, MAX_POOL_TEXT)
}

/// Profil d'utilisation du processeur.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Profile {
  /// Cœurs efficaces uniquement, en priorité de fond : silencieux, la machine reste fluide.
  Eco,
  /// Cœurs performants : le meilleur rapport hashrate / chaleur.
  Balanced,
  /// Tous les cœurs.
  Max,
}

impl Profile {
  pub fn parse(s: &str) -> Option<Self> {
    match s {
      "eco" => Some(Profile::Eco),
      "balanced" => Some(Profile::Balanced),
      "max" => Some(Profile::Max),
      _ => None,
    }
  }
}

/// Nombre de cœurs performants et efficaces (Apple Silicon).
pub fn cores() -> (usize, usize) {
  fn sysctl(name: &str) -> Option<usize> {
    let name = std::ffi::CString::new(name).ok()?;
    let mut value: i32 = 0;
    let mut len = std::mem::size_of::<i32>();
    let rc = unsafe {
      libc::sysctlbyname(name.as_ptr(), (&mut value as *mut i32).cast(), &mut len, std::ptr::null_mut(), 0)
    };
    (rc == 0 && value > 0).then_some(value as usize)
  }
  let total = std::thread::available_parallelism().map_or(4, |n| n.get());
  match (sysctl("hw.perflevel0.physicalcpu"), sysctl("hw.perflevel1.physicalcpu")) {
    (Some(p), Some(e)) => (p, e),
    _ => (total, 0),
  }
}

/// Classe de priorité d'un thread de minage.
///
/// macOS ne permet pas d'épingler un thread sur un cœur : la classe de QoS est le seul levier.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Qos {
  /// Ordonnancé en priorité sur les cœurs performants.
  High,
  /// Priorité réduite : cède la place au travail interactif.
  Utility,
  /// Confiné aux cœurs efficaces, à fréquence réduite.
  Background,
}

fn set_qos(qos: Qos) {
  let class = match qos {
    Qos::High => libc::qos_class_t::QOS_CLASS_USER_INITIATED,
    Qos::Utility => libc::qos_class_t::QOS_CLASS_UTILITY,
    Qos::Background => libc::qos_class_t::QOS_CLASS_BACKGROUND,
  };
  unsafe { libc::pthread_set_qos_class_self_np(class, 0) };
}

/// Répartition des threads d'un profil, calibrée par mesure (`examples/bench.rs`, Apple M5) :
/// tous les threads en haute priorité donnent le meilleur débit total ; la priorité de fond
/// confine aux cœurs efficaces à fréquence réduite (silencieux, machine fluide).
pub fn plan(profile: Profile) -> Vec<(usize, Qos)> {
  let (p, e) = cores();
  match profile {
    Profile::Eco => vec![(e.max(1), Qos::Background)],
    Profile::Balanced => vec![(p, Qos::High)],
    Profile::Max => vec![(p + e, Qos::High)],
  }
}

#[derive(Clone)]
struct Job {
  id: String,
  blob: Vec<u8>,
  target: u64,
  dataset: Arc<Dataset>,
}

struct Share {
  job_id: String,
  nonce: u32,
  hash: [u8; 32],
}

#[derive(Default)]
struct Slot {
  job: Option<Arc<Job>>,
  stop: bool,
  /// Rôle de chaque thread : priorité de travail, ou `None` (en veille). Un changement de profil
  /// réécrit ce plan sans recréer les threads ni le dataset.
  layout: Vec<Option<Qos>>,
}

struct Shared {
  slot: Mutex<Slot>,
  wake: Condvar,
  /// Incrémenté à chaque changement de travail : les threads le lisent à chaque hash.
  generation: AtomicU64,
  paused: AtomicBool,
  hashes: AtomicU64,
}

impl Shared {
  fn publish(&self, job: Option<Arc<Job>>) {
    let mut slot = locked(&self.slot);
    slot.job = job;
    self.generation.fetch_add(1, Ordering::SeqCst);
    self.wake.notify_all();
  }
}

fn worker(
  shared: Arc<Shared>,
  index: usize,
  count: usize,
  shares: mpsc::Sender<Share>,
) {
  let mut qos: Option<Qos> = None;
  let mut vm: Option<(Vm, *const Dataset)> = None;
  // Point de départ aléatoire dans la tranche de nonces du thread : deux instances du mineur sur
  // le même travail ne refont pas les mêmes hashes.
  let mut salt = [0u8; 4];
  let _ = getrandom(&mut salt);
  let slice = u32::MAX / count as u32;

  loop {
    // Attend un travail (ou l'arrêt).
    let (job, seen) = {
      let mut slot = locked(&shared.slot);
      loop {
        if slot.stop {
          return;
        }
        let role = slot.layout.get(index).copied().flatten();
        if let (false, Some(role), Some(job)) = (shared.paused.load(Ordering::Relaxed), role, slot.job.clone()) {
          // Changement de profil : le thread adopte lui-même sa nouvelle priorité.
          if qos != Some(role) {
            set_qos(role);
            qos = Some(role);
          }
          break (job, shared.generation.load(Ordering::SeqCst));
        }
        // Sans travail, on libère la machine virtuelle : le dataset périmé peut être désalloué.
        drop(vm.take());
        slot = shared.wake.wait(slot).unwrap_or_else(PoisonError::into_inner);
      }
    };

    let dataset_ptr = Arc::as_ptr(&job.dataset);
    if vm.as_ref().map_or(true, |(_, p)| *p != dataset_ptr) {
      drop(vm.take());
      match Vm::fast(job.dataset.clone()) {
        Ok(new) => vm = Some((new, dataset_ptr)),
        Err(_) => return,
      }
    }
    let machine = &mut vm.as_mut().expect("créée ci-dessus").0;

    let mut blob = job.blob.clone();
    let mut nonce = (index as u32).wrapping_mul(slice).wrapping_add(u32::from_le_bytes(salt) % slice.max(1));
    blob[NONCE_OFFSET .. NONCE_OFFSET + 4].copy_from_slice(&nonce.to_le_bytes());
    machine.first(&blob);
    let mut local = 0u64;

    loop {
      let next = nonce.wrapping_add(1);
      blob[NONCE_OFFSET .. NONCE_OFFSET + 4].copy_from_slice(&next.to_le_bytes());
      let hash = machine.next(&blob);
      local += 1;

      // Un hash est valide si ses 8 octets de poids fort (petit-boutiste) sont sous la cible.
      if u64::from_le_bytes(hash[24 ..].try_into().expect("8 octets")) < job.target {
        // File bornée : si le pool n'absorbe plus (ou annonce une cible absurde), la part est perdue
        // plutôt que d'empiler en mémoire.
        let _ = shares.try_send(Share { job_id: job.id.clone(), nonce, hash });
      }
      nonce = next;

      if local == 32 {
        shared.hashes.fetch_add(local, Ordering::Relaxed);
        local = 0;
      }
      if shared.generation.load(Ordering::Relaxed) != seen || shared.paused.load(Ordering::Relaxed) {
        // Vide le pipeline : le hash en cours appartient à l'ancien travail.
        let _ = machine.last();
        shared.hashes.fetch_add(local + 1, Ordering::Relaxed);
        break;
      }
    }
  }
}

fn getrandom(buf: &mut [u8]) -> Result<(), ()> {
  let rc = unsafe { libc::getentropy(buf.as_mut_ptr().cast(), buf.len()) };
  if rc == 0 {
    Ok(())
  } else {
    Err(())
  }
}

/// Cible 64 bits à partir du champ `target` Stratum (4 ou 8 octets, petit-boutiste, en hex).
fn parse_target(hex_target: &str) -> Option<u64> {
  let bytes = hex::decode(hex_target).ok()?;
  match bytes.len() {
    4 => {
      let t = u32::from_le_bytes(bytes.try_into().ok()?) as u64;
      (t != 0).then(|| u64::MAX / (0xFFFF_FFFF / t))
    }
    8 => Some(u64::from_le_bytes(bytes.try_into().ok()?)),
    _ => None,
  }
}

#[derive(Clone, Debug, Serialize, Default)]
pub struct Stats {
  pub running: bool,
  pub paused: bool,
  /// Code d'état : "stopped", "connecting", "dataset", "mining", "paused" ou "retrying".
  pub status: String,
  pub threads: usize,
  pub hashrate_10s: f64,
  pub hashrate_60s: f64,
  pub total_hashes: u64,
  pub accepted: u64,
  pub rejected: u64,
  pub difficulty: u64,
  pub height: u64,
  pub pool: String,
  /// Minage en solo sur le nœud (stagenet) : `accepted` compte alors des blocs trouvés.
  pub solo: bool,
  /// Détail de la dernière erreur (état « retrying »), déjà traduit.
  pub message: String,
  pub uptime_secs: u64,
}

#[derive(Default)]
struct Meter {
  samples: VecDeque<(Instant, u64)>,
}

impl Meter {
  fn push(&mut self, total: u64) {
    let now = Instant::now();
    self.samples.push_back((now, total));
    while self.samples.front().is_some_and(|(t, _)| now.duration_since(*t) > Duration::from_secs(75)) {
      self.samples.pop_front();
    }
  }

  fn rate(&self, window: Duration) -> f64 {
    let Some(&(now, latest)) = self.samples.back() else { return 0.0 };
    let old = self
      .samples
      .iter()
      .find(|(t, _)| now.duration_since(*t) <= window)
      .copied()
      .unwrap_or((now, latest));
    let secs = now.duration_since(old.0).as_secs_f64();
    if secs < 0.5 {
      0.0
    } else {
      (latest - old.1) as f64 / secs
    }
  }
}

struct Info {
  status: String,
  message: String,
  accepted: u64,
  rejected: u64,
  difficulty: u64,
  height: u64,
  meter: Meter,
}

/// Dit si l'autre bout d'une connexion locale, partie du port donné, est bien le pool attendu.
pub type PeerCheck = Arc<dyn Fn(u16) -> bool + Send + Sync>;

pub struct Config {
  pub pool: Endpoint,
  pub user: String,
  pub pass: String,
  pub profile: Profile,
  /// Pool local dont le processus est connu (P2Pool embarqué) : le mineur ne lui parle qu'après
  /// avoir vérifié que c'est bien lui qui a accepté la connexion (voir `connect_verified`).
  pub local_peer: Option<PeerCheck>,
}

/// Un mineur en cours d'exécution. `stop` (ou la destruction) arrête tout proprement.
pub struct Miner {
  shared: Arc<Shared>,
  info: Arc<Mutex<Info>>,
  workers: Vec<JoinHandle<()>>,
  net_task: Option<tokio::task::JoinHandle<()>>,
  started: Instant,
  pool: String,
  solo: bool,
}

/// Plan d'un profil sur `total` threads : les rôles de `plan`, puis des threads en veille.
fn layout(groups: &[(usize, Qos)], total: usize) -> Vec<Option<Qos>> {
  let mut roles: Vec<Option<Qos>> = groups.iter().flat_map(|(n, q)| std::iter::repeat(Some(*q)).take(*n)).collect();
  roles.resize(total.max(roles.len()), None);
  roles
}

/// Un thread par cœur, quel que soit le profil : passer de l'un à l'autre ne crée ni ne détruit
/// rien. Leur rôle vient de `Slot::layout`, à écrire avant ou après le lancement.
fn spawn_workers(shared: &Arc<Shared>, count: usize, shares: &mpsc::Sender<Share>) -> Vec<JoinHandle<()>> {
  (0 .. count)
    .map(|i| {
      let (shared, shares) = (shared.clone(), shares.clone());
      std::thread::Builder::new()
        .name(format!("metalxmr-miner-{i}"))
        .spawn(move || worker(shared, i, count, shares))
        .expect("création d'un thread de minage")
    })
    .collect()
}

/// Nombre de threads au travail dans un plan.
fn active(layout: &[Option<Qos>]) -> usize {
  layout.iter().filter(|r| r.is_some()).count()
}

fn new_shared() -> Arc<Shared> {
  Arc::new(Shared {
    slot: Mutex::new(Slot::default()),
    wake: Condvar::new(),
    generation: AtomicU64::new(0),
    paused: AtomicBool::new(false),
    hashes: AtomicU64::new(0),
  })
}

impl Miner {
  /// Lance le minage. Doit être appelé dans un runtime tokio.
  pub fn start(tor: Option<Tor>, config: Config) -> Result<Miner, String> {
    config.pool.check_confidential()?;
    let pool = format!("{}:{}", config.pool.host, config.pool.port);
    Ok(Self::launch(config.profile, pool, false, |shared, info, rx| stratum_loop(tor, config, shared, info, rx)))
  }

  /// Minage en solo : le travail vient du nœud (`get_block_template`) et un bloc trouvé lui est
  /// soumis directement. Réservé aux réseaux d'essai, où la difficulté laisse une chance à un Mac
  /// seul. `node` : nom du nœud, pour l'affichage.
  pub fn start_solo(daemon: Node, address: String, profile: Profile, node: &str) -> Miner {
    Self::launch(profile, format!("solo · {node}"), true, |shared, info, rx| solo_loop(daemon, address, shared, info, rx))
  }

  fn launch<F, Fut>(profile: Profile, pool: String, solo: bool, net: F) -> Miner
  where
    F: FnOnce(Arc<Shared>, Arc<Mutex<Info>>, mpsc::Receiver<Share>) -> Fut,
    Fut: std::future::Future<Output = ()> + Send + 'static,
  {
    let (p, e) = cores();
    let total = (p + e).max(1);
    let shared = new_shared();
    locked(&shared.slot).layout = layout(&plan(profile), total);
    let info = Arc::new(Mutex::new(Info {
      status: "connecting".into(),
      message: String::new(),
      accepted: 0,
      rejected: 0,
      difficulty: 0,
      height: 0,
      meter: Meter::default(),
    }));
    let (tx, rx) = mpsc::channel(SHARE_QUEUE);
    let workers = spawn_workers(&shared, total, &tx);
    let net_task = tokio::spawn(net(shared.clone(), info.clone(), rx));
    Miner { shared, info, workers, net_task: Some(net_task), started: Instant::now(), pool, solo }
  }

  /// Change de profil à chaud : mêmes threads, même dataset, même connexion au pool.
  pub fn set_profile(&self, profile: Profile) {
    let mut slot = locked(&self.shared.slot);
    let total = slot.layout.len();
    slot.layout = layout(&plan(profile), total);
    // Les threads quittent leur boucle de hash, relisent leur rôle et changent de priorité.
    self.shared.generation.fetch_add(1, Ordering::SeqCst);
    self.shared.wake.notify_all();
  }

  pub fn set_paused(&self, paused: bool) {
    self.shared.paused.store(paused, Ordering::SeqCst);
    let _guard = locked(&self.shared.slot);
    self.shared.wake.notify_all();
  }

  pub fn stats(&self) -> Stats {
    let total = self.shared.hashes.load(Ordering::Relaxed);
    let mut info = locked(&self.info);
    info.meter.push(total);
    let paused = self.shared.paused.load(Ordering::Relaxed);
    Stats {
      running: true,
      paused,
      status: if paused { "paused".into() } else { info.status.clone() },
      message: info.message.clone(),
      threads: active(&locked(&self.shared.slot).layout),
      hashrate_10s: info.meter.rate(Duration::from_secs(10)),
      hashrate_60s: info.meter.rate(Duration::from_secs(60)),
      total_hashes: total,
      accepted: info.accepted,
      rejected: info.rejected,
      difficulty: info.difficulty,
      height: info.height,
      pool: self.pool.clone(),
      solo: self.solo,
      uptime_secs: self.started.elapsed().as_secs(),
    }
  }

  pub fn stop(mut self) {
    self.shutdown();
  }

  fn shutdown(&mut self) {
    if let Some(task) = self.net_task.take() {
      task.abort();
    }
    {
      let mut slot = locked(&self.shared.slot);
      slot.stop = true;
      slot.job = None;
      self.shared.generation.fetch_add(1, Ordering::SeqCst);
      self.shared.wake.notify_all();
    }
    for w in self.workers.drain(..) {
      let _ = w.join();
    }
  }
}

impl Drop for Miner {
  fn drop(&mut self) {
    self.shutdown();
  }
}

/// Lit une ligne d'au plus `MAX_LINE` octets. `partial` garde ce qui a déjà été lu : la fonction
/// peut être annulée (dans un `select!`) puis rappelée sans rien perdre. `None` = fin du flux.
async fn read_line<R: AsyncBufRead + Unpin>(reader: &mut R, partial: &mut Vec<u8>) -> Result<Option<String>, String> {
  loop {
    let available = reader.fill_buf().await.map_err(|e| format!("{} {e}", t("lecture :", "read:")))?;
    if available.is_empty() {
      return Ok(None);
    }
    let (chunk, done) = match available.iter().position(|b| *b == b'\n') {
      Some(i) => (&available[.. i], Some(i + 1)),
      None => (available, None),
    };
    if partial.len() + chunk.len() > MAX_LINE {
      return Err(t("message du pool trop long", "pool message too long").into());
    }
    partial.extend_from_slice(chunk);
    let used = done.unwrap_or(chunk.len());
    reader.consume(used);
    if done.is_some() {
      let line = String::from_utf8_lossy(partial).into_owned();
      partial.clear();
      return Ok(Some(line));
    }
  }
}

fn set_status(info: &Mutex<Info>, status: impl Into<String>) {
  locked(&info).status = status.into();
}

async fn stratum_loop(
  tor: Option<Tor>,
  config: Config,
  shared: Arc<Shared>,
  info: Arc<Mutex<Info>>,
  mut shares: mpsc::Receiver<Share>,
) {
  let mut backoff = 2u64;
  let mut dataset: Option<Arc<Dataset>> = None;
  loop {
    set_status(&info, "connecting");
    let err = match stratum_session(tor.as_ref(), &config, &shared, &info, &mut shares, &mut dataset).await {
      Ok(()) => t("connexion fermée par le pool", "connection closed by the pool").to_string(),
      Err(e) => e,
    };
    // Sans pool, miner ne sert à rien : on met les threads au repos jusqu'à la reconnexion.
    shared.publish(None);
    {
      let mut info = locked(&info);
      info.status = "retrying".into();
      info.message = format!("{err} — {} {backoff} s", t("nouvelle tentative dans", "retrying in"));
    }
    tokio::time::sleep(Duration::from_secs(backoff)).await;
    backoff = (backoff * 2).min(60);
    // Purge les parts trouvées pour une session morte.
    while shares.try_recv().is_ok() {}
  }
}

/// Connexion à un pool de cette machine dont on connaît le processus (P2Pool embarqué).
///
/// Un port local n'authentifie rien : n'importe quel programme de la machine peut ouvrir
/// 127.0.0.1:3333 avant P2Pool et se faire passer pour lui, pour récupérer la puissance de calcul
/// et l'adresse du wallet. Rien n'est donc envoyé avant que `is_ours` ait reconnu le processus qui
/// tient l'autre bout de la connexion.
async fn connect_verified(port: u16, is_ours: &PeerCheck) -> Result<net::Stream, String> {
  let tcp = tokio::net::TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, port))
    .await
    .map_err(|e| format!("{} {e}", t("connexion locale :", "local connection:")))?;
  let local = tcp.local_addr().map_err(|e| format!("{} {e}", t("connexion locale :", "local connection:")))?.port();
  // Le pool accepte la connexion au prochain tour de sa boucle : on lui laisse un instant.
  for _ in 0 .. 30 {
    if is_ours(local) {
      return Ok(Box::pin(tcp));
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
  }
  Err(format!(
    "{} {port} {}",
    t("le port", "port"),
    t(
      "est tenu par un autre programme que P2Pool : rien ne lui est envoyé",
      "is held by a program other than P2Pool: nothing is sent to it"
    )
  ))
}

async fn stratum_session(
  tor: Option<&Tor>,
  config: &Config,
  shared: &Arc<Shared>,
  info: &Arc<Mutex<Info>>,
  shares: &mut mpsc::Receiver<Share>,
  dataset: &mut Option<Arc<Dataset>>,
) -> Result<(), String> {
  let connecting = async {
    match &config.local_peer {
      Some(is_ours) => connect_verified(config.pool.port, is_ours).await,
      None => net::connect(tor, &config.pool).await,
    }
  };
  let stream = tokio::time::timeout(Duration::from_secs(90), connecting)
    .await
    .map_err(|_| t("délai de connexion dépassé", "connection timed out").to_string())??;
  let (read, mut write) = tokio::io::split(stream);
  let mut reader = BufReader::new(read);
  let mut partial = Vec::new();

  let login = json!({
    "id": 1, "jsonrpc": "2.0", "method": "login",
    "params": { "login": config.user, "pass": config.pass, "agent": "metalxmr", "algo": ["rx/0"] }
  });
  write.write_all(format!("{login}\n").as_bytes()).await.map_err(|e| format!("{} {e}", t("envoi :", "send:")))?;

  let mut session = String::new();
  let mut next_id = 2u64;
  let mut keepalive = tokio::time::interval(Duration::from_secs(60));
  keepalive.tick().await;

  loop {
    tokio::select! {
      line = read_line(&mut reader, &mut partial) => {
        let Some(line) = line? else { return Ok(()) };
        let Ok(msg) = serde_json::from_str::<Value>(&line) else { continue };

        if msg.get("method").and_then(Value::as_str) == Some("job") {
          apply_job(&msg["params"], shared, info, dataset).await?;
        } else if msg.get("id").and_then(Value::as_u64) == Some(1) {
          if let Some(e) = msg.get("error").filter(|e| !e.is_null()) {
            return Err(format!(
              "{} {}",
              t("connexion refusée par le pool :", "login refused by the pool:"),
              pool_text(e["message"].as_str().unwrap_or("error"))
            ));
          }
          session = msg["result"]["id"].as_str().unwrap_or_default().to_owned();
          if session.len() > MAX_POOL_ID {
            return Err(t("réponse du pool illisible (identifiant)", "unreadable pool reply (identifier)").into());
          }
          apply_job(&msg["result"]["job"], shared, info, dataset).await?;
        } else if msg.get("id").is_some() {
          // Réponse à une part soumise.
          let mut info = locked(&info);
          if msg.get("error").is_some_and(|e| !e.is_null()) {
            info.rejected += 1;
          } else if msg["result"]["status"].as_str() == Some("OK") {
            info.accepted += 1;
          }
        }
      }
      share = shares.recv() => {
        let Some(share) = share else { return Ok(()) };
        let submit = json!({
          "id": next_id, "jsonrpc": "2.0", "method": "submit",
          "params": {
            "id": session, "job_id": share.job_id,
            "nonce": hex::encode(share.nonce.to_le_bytes()), "result": hex::encode(share.hash)
          }
        });
        next_id += 1;
        write.write_all(format!("{submit}\n").as_bytes()).await.map_err(|e| format!("{} {e}", t("envoi :", "send:")))?;
      }
      _ = keepalive.tick() => {
        let ping = json!({ "id": 0, "jsonrpc": "2.0", "method": "keepalived", "params": { "id": session } });
        write.write_all(format!("{ping}\n").as_bytes()).await.map_err(|e| format!("{} {e}", t("envoi :", "send:")))?;
      }
    }
  }
}

async fn apply_job(
  job: &Value,
  shared: &Arc<Shared>,
  info: &Arc<Mutex<Info>>,
  dataset: &mut Option<Arc<Dataset>>,
) -> Result<(), String> {
  let blob = hex::decode(job["blob"].as_str().unwrap_or_default()).map_err(|_| t("travail illisible", "unreadable job"))?;
  if blob.len() < NONCE_OFFSET + 4 || blob.len() > 512 {
    return Err(t("travail illisible (taille du blob)", "unreadable job (blob size)").into());
  }
  let target = job["target"].as_str().and_then(parse_target).ok_or(t("travail illisible (cible)", "unreadable job (target)"))?;
  let seed = hex::decode(job["seed_hash"].as_str().unwrap_or_default()).map_err(|_| t("travail illisible", "unreadable job"))?;
  if seed.len() != 32 {
    return Err(t("travail illisible (graine)", "unreadable job (seed)").into());
  }
  let id = job["job_id"].as_str().unwrap_or_default().to_owned();
  if id.len() > MAX_POOL_ID {
    return Err(t("travail illisible (identifiant)", "unreadable job (identifier)").into());
  }
  let height = job["height"].as_u64().unwrap_or(0);
  set_job(id, blob, target, seed, height, shared, info, dataset).await
}

/// Publie un travail aux threads, après avoir (re)construit le dataset si la graine a changé.
#[allow(clippy::too_many_arguments)]
async fn set_job(
  id: String,
  blob: Vec<u8>,
  target: u64,
  seed: Vec<u8>,
  height: u64,
  shared: &Arc<Shared>,
  info: &Arc<Mutex<Info>>,
  dataset: &mut Option<Arc<Dataset>>,
) -> Result<(), String> {
  let current = match dataset.as_ref().filter(|d| d.seed == seed) {
    Some(d) => d.clone(),
    None => {
      // Nouvelle graine (~tous les 2 jours) : on arrête les threads et on libère l'ancien dataset
      // avant d'allouer le nouveau.
      shared.publish(None);
      *dataset = None;
      set_status(info, "dataset");
      let threads = std::thread::available_parallelism().map_or(4, |n| n.get());
      let built = tokio::task::spawn_blocking(move || Dataset::build(&seed, threads))
        .await
        .map_err(|e| format!("dataset : {e}"))??;
      *dataset = Some(built.clone());
      built
    }
  };

  {
    let mut info = locked(&info);
    info.status = "mining".into();
    info.message.clear();
    info.difficulty = u64::MAX / target.max(1);
    info.height = height;
  }
  shared.publish(Some(Arc::new(Job { id, blob, target, dataset: current })));
  Ok(())
}

// --- Minage en solo ---------------------------------------------------------------------------

/// Intervalle entre deux regards sur la chaîne.
const SOLO_POLL: Duration = Duration::from_secs(5);
/// Un modèle de bloc est refait au moins à cette fréquence, pour inclure les nouvelles transactions.
const SOLO_REFRESH: Duration = Duration::from_secs(60);
/// Modèles gardés : un bloc trouvé sur le modèle précédent reste soumis.
const SOLO_TEMPLATES: usize = 4;
/// Taille maximale d'un modèle de bloc (il liste les transactions à inclure).
const SOLO_MAX_TEMPLATE: usize = 4 << 20;

async fn solo_loop(
  daemon: Node,
  address: String,
  shared: Arc<Shared>,
  info: Arc<Mutex<Info>>,
  mut shares: mpsc::Receiver<Share>,
) {
  let mut backoff = 2u64;
  let mut dataset: Option<Arc<Dataset>> = None;
  loop {
    set_status(&info, "connecting");
    let Err(err) = solo_session(&daemon, &address, &shared, &info, &mut shares, &mut dataset).await;
    shared.publish(None);
    {
      let mut info = locked(&info);
      info.status = "retrying".into();
      info.message = format!("{} — {} {backoff} s", pool_text(&err), t("nouvelle tentative dans", "retrying in"));
    }
    tokio::time::sleep(Duration::from_secs(backoff)).await;
    backoff = (backoff * 2).min(60);
    while shares.try_recv().is_ok() {}
  }
}

async fn node_call(daemon: &Node, method: &str, params: Option<Value>, limit: usize) -> Result<Value, String> {
  let call = daemon.json_rpc_call(method, params.map(|p| p.to_string()), limit);
  let text = tokio::time::timeout(Duration::from_secs(90), call)
    .await
    .map_err(|_| t("délai de réponse du nœud dépassé", "the node took too long to answer").to_string())?
    .map_err(|e| e.to_string())?;
  serde_json::from_str(&text).map_err(|_| t("réponse du nœud illisible", "unreadable node reply").to_string())
}

/// Tourne jusqu'à la première erreur (le nœud ne répond plus, modèle illisible).
async fn solo_session(
  daemon: &Node,
  address: &str,
  shared: &Arc<Shared>,
  info: &Arc<Mutex<Info>>,
  shares: &mut mpsc::Receiver<Share>,
  dataset: &mut Option<Arc<Dataset>>,
) -> Result<std::convert::Infallible, String> {
  // (identifiant du travail, bloc complet où poser le nonce).
  let mut templates: VecDeque<(String, Vec<u8>)> = VecDeque::new();
  let mut serial = 0u64;
  let mut tip = String::new();
  let mut refreshed = Instant::now();
  let mut poll = tokio::time::interval(SOLO_POLL);
  let mut stale = true;

  loop {
    tokio::select! {
      _ = poll.tick() => {
        // Le dernier en-tête est une petite réponse : le modèle complet n'est redemandé que si la
        // chaîne a avancé, ou de temps en temps pour les nouvelles transactions.
        let header = node_call(daemon, "get_last_block_header", None, 1 << 16).await?;
        let hash = header["block_header"]["hash"].as_str().unwrap_or_default();
        if hash.is_empty() {
          return Err(t("réponse du nœud illisible", "unreadable node reply").into());
        }
        if hash != tip || stale || refreshed.elapsed() >= SOLO_REFRESH {
          let template = node_call(
            daemon,
            "get_block_template",
            Some(json!({ "wallet_address": address, "reserve_size": 8 })),
            SOLO_MAX_TEMPLATE,
          ).await?;
          let block = hex::decode(template["blocktemplate_blob"].as_str().unwrap_or_default()).map_err(|_| t("travail illisible", "unreadable job"))?;
          let blob = hex::decode(template["blockhashing_blob"].as_str().unwrap_or_default()).map_err(|_| t("travail illisible", "unreadable job"))?;
          let seed = hex::decode(template["seed_hash"].as_str().unwrap_or_default()).map_err(|_| t("travail illisible", "unreadable job"))?;
          let difficulty = template["difficulty"].as_u64().unwrap_or(0);
          // Une difficulté au-delà de 64 bits n'existe sur aucun réseau d'essai.
          let wide = template["difficulty_top64"].as_u64().unwrap_or(0) != 0;
          if block.len() < NONCE_OFFSET + 4 || blob.len() < NONCE_OFFSET + 4 || blob.len() > 512 || seed.len() != 32 || difficulty == 0 || wide {
            return Err(t("travail illisible", "unreadable job").into());
          }
          serial += 1;
          let id = serial.to_string();
          templates.push_back((id.clone(), block));
          while templates.len() > SOLO_TEMPLATES {
            templates.pop_front();
          }
          // Les 64 bits de poids fort sous 2^64 / difficulté : condition suffisante pour que le
          // hash entier passe la difficulté (le nœud revérifie de toute façon).
          let target = u64::MAX / difficulty;
          set_job(id, blob, target, seed, template["height"].as_u64().unwrap_or(0), shared, info, dataset).await?;
          tip = hash.to_owned();
          refreshed = Instant::now();
          stale = false;
        }
      }
      share = shares.recv() => {
        let Some(share) = share else { return Err(t("mineur arrêté", "miner stopped").into()) };
        let Some((_, block)) = templates.iter().find(|(id, _)| *id == share.job_id) else { continue };
        let mut block = block.clone();
        block[NONCE_OFFSET .. NONCE_OFFSET + 4].copy_from_slice(&share.nonce.to_le_bytes());
        let reply = node_call(daemon, "submit_block", Some(json!([hex::encode(&block)])), 1 << 16).await;
        let mut info = locked(info);
        match reply {
          Ok(r) if r["status"].as_str() == Some("OK") => info.accepted += 1,
          _ => info.rejected += 1,
        }
        // Trouvé ou non, ce modèle est consommé : le prochain regard en demande un neuf.
        stale = true;
      }
    }
  }
}

/// Mesure le hashrate réel d'un profil pendant `secs` secondes (dataset fourni).
pub fn benchmark(dataset: Arc<Dataset>, groups: &[(usize, Qos)], secs: f64) -> f64 {
  let total = groups.iter().map(|g| g.0).sum::<usize>().max(1);
  let steps = [(layout(groups, total), secs)];
  benchmark_layouts(dataset, total, &steps)[0]
}

/// Enchaîne plusieurs profils sur les MÊMES threads (comme `Miner::set_profile`) et mesure le
/// débit de chacun : vérifie la bascule à chaud, sans pool.
pub fn benchmark_profiles(dataset: Arc<Dataset>, profiles: &[(Profile, f64)]) -> Vec<f64> {
  let (p, e) = cores();
  let total = (p + e).max(1);
  let steps: Vec<_> = profiles.iter().map(|(profile, secs)| (layout(&plan(*profile), total), *secs)).collect();
  benchmark_layouts(dataset, total, &steps)
}

fn benchmark_layouts(dataset: Arc<Dataset>, total: usize, steps: &[(Vec<Option<Qos>>, f64)]) -> Vec<f64> {
  let shared = new_shared();
  let (tx, _rx) = mpsc::channel(SHARE_QUEUE);
  let workers = spawn_workers(&shared, total, &tx);
  // Cible nulle : aucun hash n'est jamais « valide », on ne fait que compter.
  shared.publish(Some(Arc::new(Job { id: String::new(), blob: vec![0u8; 76], target: 0, dataset })));
  let mut rates = vec![];
  for (roles, secs) in steps {
    {
      let mut slot = locked(&shared.slot);
      slot.layout = roles.clone();
      shared.generation.fetch_add(1, Ordering::SeqCst);
      shared.wake.notify_all();
    }
    // Laisse les machines virtuelles se créer et les priorités s'appliquer avant de mesurer.
    std::thread::sleep(Duration::from_millis(500));
    let (t0, h0) = (Instant::now(), shared.hashes.load(Ordering::Relaxed));
    std::thread::sleep(Duration::from_secs_f64(*secs));
    rates.push((shared.hashes.load(Ordering::Relaxed) - h0) as f64 / t0.elapsed().as_secs_f64());
  }
  {
    let mut slot = locked(&shared.slot);
    slot.stop = true;
    slot.job = None;
    shared.generation.fetch_add(1, Ordering::SeqCst);
    shared.wake.notify_all();
  }
  for w in workers {
    let _ = w.join();
  }
  rates
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn targets() {
    // Difficulté 1000 encodée sur 4 octets, comme l'envoient les pools.
    let t32 = (0xFFFF_FFFFu64 / 1000) as u32;
    let target = parse_target(&hex::encode(t32.to_le_bytes())).unwrap();
    let diff = u64::MAX / target;
    assert!((999 ..= 1001).contains(&diff), "difficulté {diff}");
    assert_eq!(parse_target("ffffffffffffff00").unwrap(), 0x00ff_ffff_ffff_ffff);
    assert!(parse_target("00000000").is_none());
    assert!(parse_target("zz").is_none());
  }

  #[tokio::test]
  async fn stratum_lines_are_bounded() {
    let mut partial = Vec::new();
    let mut ok = BufReader::new(&b"{\"a\":1}\nrest"[..]);
    assert_eq!(read_line(&mut ok, &mut partial).await.unwrap().as_deref(), Some("{\"a\":1}"));

    let flood = vec![b'x'; MAX_LINE * 4];
    let mut partial = Vec::new();
    let mut bad = BufReader::new(flood.as_slice());
    assert!(read_line(&mut bad, &mut partial).await.is_err());
    assert!(partial.len() <= MAX_LINE);
  }

  /// Un programme qui tient le port du pool local à la place de P2Pool n'obtient ni l'adresse du
  /// wallet ni la puissance de calcul : la connexion est abandonnée avant le premier octet.
  #[tokio::test]
  async fn impostor_on_the_local_pool_port_gets_nothing() {
    use tokio::io::AsyncReadExt;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let impostor = tokio::spawn(async move {
      let (mut socket, _) = listener.accept().await.unwrap();
      let mut received = Vec::new();
      let _ = socket.read_to_end(&mut received).await;
      received
    });

    // Le processus attendu n'a pas accepté cette connexion.
    let refuse: PeerCheck = Arc::new(|_| false);
    assert!(connect_verified(port, &refuse).await.is_err());
    assert!(impostor.await.unwrap().is_empty(), "l'imposteur ne doit rien recevoir");

    // Le bon processus : la connexion est rendue, prête pour le login.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let accept: PeerCheck = Arc::new(|_| true);
    assert!(connect_verified(port, &accept).await.is_ok());
  }

  #[test]
  fn pool_messages_are_tamed() {
    assert_eq!(pool_text("invalid\naddress\u{1b}[31m"), "invalidaddress[31m");
    assert_eq!(pool_text(&"x".repeat(5000)).len(), MAX_POOL_TEXT);
  }

  #[test]
  fn layouts_keep_every_thread_and_park_the_rest() {
    let eco = layout(&[(6, Qos::Background)], 10);
    assert_eq!(eco.len(), 10);
    assert_eq!(active(&eco), 6);
    assert!(eco[.. 6].iter().all(|r| *r == Some(Qos::Background)) && eco[6 ..].iter().all(Option::is_none));
    let max = layout(&[(10, Qos::High)], 10);
    assert_eq!(active(&max), 10);
    // Un plan plus grand que prévu n'est jamais tronqué.
    assert_eq!(layout(&[(4, Qos::High)], 2).len(), 4);
  }

  #[test]
  fn plans_cover_all_profiles() {
    let (p, e) = cores();
    assert!(p >= 1);
    assert_eq!(plan(Profile::Balanced), vec![(p, Qos::High)]);
    assert_eq!(plan(Profile::Max), vec![(p + e, Qos::High)]);
    assert!(plan(Profile::Eco)[0].0 >= 1);
  }

  #[test]
  fn meter_rates() {
    let mut m = Meter::default();
    let now = Instant::now();
    m.samples.push_back((now - Duration::from_secs(10), 0));
    m.samples.push_back((now, 10_000));
    let r = m.rate(Duration::from_secs(60));
    assert!((r - 1000.0).abs() < 1.0, "{r}");
  }
}
