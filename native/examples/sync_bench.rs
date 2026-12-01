//! Débit de récupération des blocs mainnet : via Tor, via plusieurs circuits en parallèle, en direct.
//! `cargo run --release -p metalxmr-native --example sync_bench <dossier> [hauteur] [url https]`
//! Outil de mesure uniquement : l'app, elle, ne se connecte jamais en direct.
use std::{sync::Arc, time::Instant};

use http_body_util::{BodyExt, Full};
use hyper::{body::Bytes, Request};
use hyper_util::rt::TokioIo;
use metalxmr_core::{HttpTransport, InterfaceError, MoneroDaemon};
use metalxmr_native::net::{self, Endpoint, NodeTransport};
use monero_wallet::interface::ProvidesScannableBlocks;
use tokio::net::TcpStream;
use tokio_rustls::{
  rustls::{pki_types::ServerName, ClientConfig, RootCertStore},
  TlsConnector,
};

static REQUESTS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Transport HTTPS direct, une connexion par requête (mesure seulement).
#[derive(Clone)]
struct Direct(Endpoint);

impl HttpTransport for Direct {
  async fn post(&self, route: &str, body: Vec<u8>, _limit: Option<usize>) -> Result<Vec<u8>, InterfaceError> {
    let e = |x: String| InterfaceError::InterfaceError(x);
    let roots = RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
    let config = ClientConfig::builder_with_provider(Arc::new(tokio_rustls::rustls::crypto::ring::default_provider()))
      .with_safe_default_protocol_versions()
      .unwrap()
      .with_root_certificates(roots)
      .with_no_client_auth();
    let tcp = TcpStream::connect((self.0.host.as_str(), self.0.port)).await.map_err(|x| e(x.to_string()))?;
    let tls = TlsConnector::from(Arc::new(config))
      .connect(ServerName::try_from(self.0.host.clone()).unwrap(), tcp)
      .await
      .map_err(|x| e(x.to_string()))?;
    let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(tls)).await.map_err(|x| e(x.to_string()))?;
    tokio::spawn(conn);
    let req = Request::post(format!("/{}", route.trim_start_matches('/')))
      .header("host", format!("{}:{}", self.0.host, self.0.port))
      .header("content-type", "application/json")
      .body(Full::new(Bytes::from(body)))
      .unwrap();
    let res = sender.send_request(req).await.map_err(|x| e(x.to_string()))?;
    REQUESTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    Ok(res.into_body().collect().await.map_err(|x| e(x.to_string()))?.to_bytes().to_vec())
  }
}

async fn fetch<T: HttpTransport>(d: &MoneroDaemon<T>, from: usize, n: usize) -> (usize, f64) {
  let t = Instant::now();
  let blocks = tokio::time::timeout(std::time::Duration::from_secs(300), d.contiguous_scannable_blocks(from ..= from + n - 1))
    .await
    .expect("délai : récupération des blocs")
    .expect("blocs");
  (blocks.len(), t.elapsed().as_secs_f64())
}

fn call(req: serde_json::Value) -> serde_json::Value {
  let res: serde_json::Value = serde_json::from_str(&metalxmr_native::app::call(&req.to_string())).unwrap();
  assert!(res["ok"].as_bool().unwrap_or(false), "{} : {}", req["cmd"], res["error"]);
  res["data"].clone()
}

/// `wallet <dossier vide> <hauteur>` : lots de 3000 blocs depuis `hauteur`, comme dans l'app.
fn wallet(dir: &str, height: u64) {
  use serde_json::json;
  let password = "mot de passe jetable, 25 car.";
  call(json!({ "cmd": "init", "data_dir": dir }));
  call(json!({ "cmd": "tor_start" }));
  let direct = std::env::var("DIRECT").is_ok();
  // Mêmes sources que l'app (Nodes.blockSources, mainnet).
  let sources = ["https://monero.stackwallet.com:18081", "https://mainnet.xmr.kernal.eu:18089", "https://xmr-node.cakewallet.com:18081", "https://xmr.cryptostorm.is:18081"];
  let node = call(json!({ "cmd": "node_connect", "url": "https://node2.monerodevs.org:18089", "direct_sync": direct, "block_sources": sources }));
  println!("blocs en direct : {}", node["direct_sync"]);
  let mnemonic = call(json!({ "cmd": "wallet_create", "net": "mainnet", "password": password }))["mnemonic"]
    .as_str().unwrap().to_owned();
  call(json!({ "cmd": "wallet_close" }));
  std::fs::remove_file(std::path::Path::new(dir).join("wallet-mainnet.vault")).unwrap();
  call(json!({ "cmd": "wallet_restore", "net": "mainnet", "password": password, "mnemonic": mnemonic, "restore_height": height }));
  let start = Instant::now();
  let mut total = 0;
  for _ in 0 .. 3 {
    let t = Instant::now();
    let before = call(json!({ "cmd": "wallet_info" }))["scanned_height"].as_u64().unwrap();
    let res = call(json!({ "cmd": "sync", "max_blocks": 3000 }));
    let n = res["scanned"].as_u64().unwrap() - before;
    total += n;
    println!("lot : {n} blocs en {:.1} s → {:.1} blocs/s", t.elapsed().as_secs_f64(), n as f64 / t.elapsed().as_secs_f64());
  }
  println!("total : {total} blocs en {:.1} s → {:.1} blocs/s", start.elapsed().as_secs_f64(), total as f64 / start.elapsed().as_secs_f64());
}

/// `parallel <dossier> <hauteur>` : le composant de l'app (`ParallelBlocks`) avec 4, 8 et 12
/// connexions, en direct puis via Tor, 2000 blocs à chaque essai (plages distinctes).
async fn parallel(dir: &std::path::Path, height: usize) {
  use metalxmr_native::blocks::ParallelBlocks;
  let ep = Endpoint::parse("https://node2.monerodevs.org:18089", 18089).unwrap();
  let tor = net::start_tor(dir).await.unwrap();
  let mut from = height;
  for direct in [true, false] {
    for k in [4usize, 8, 12] {
      let mut daemons = vec![];
      for _ in 0 .. k {
        let transport = if direct { NodeTransport::direct(ep.clone()) } else { NodeTransport::new(Some(tor.isolated_client()), ep.clone()) };
        if let Ok(d) = MoneroDaemon::new(transport).await {
          daemons.push(d);
        }
      }
      let opened = daemons.len();
      if opened == 0 {
        println!("{} {k:>2} connexions : aucune n'a pu s'ouvrir", if direct { "direct" } else { "Tor   " });
        continue;
      }
      let blocks = ParallelBlocks::new(daemons);
      let t = Instant::now();
      let res = blocks.contiguous_scannable_blocks(from ..= from + 1999).await;
      let s = t.elapsed().as_secs_f64();
      match res {
        Ok(b) => println!("{} {k:>2} connexions ({opened} ouvertes) : {} blocs en {s:>5.1} s → {:>6.1} blocs/s", if direct { "direct" } else { "Tor   " }, b.len(), b.len() as f64 / s),
        Err(e) => println!("{} {k:>2} connexions ({opened} ouvertes) : erreur après {s:.1} s : {e}", if direct { "direct" } else { "Tor   " }),
      }
      from += 2000;
    }
  }
}

/// `probe <url>…` : pour chaque nœud, 20 blocs en direct et le nombre de requêtes nécessaires
/// (1 à 2 : `get_blocks.bin` rapide ; ~40+ : repli bloc par bloc, monero-project/monero#10120).
async fn probe(urls: &[String]) {
  for url in urls {
    REQUESTS.store(0, std::sync::atomic::Ordering::Relaxed);
    let ep = Endpoint::parse(url, 18089).unwrap();
    let t = Instant::now();
    let res = tokio::time::timeout(std::time::Duration::from_secs(90), async {
      let d = MoneroDaemon::new(Direct(ep)).await.map_err(|e| e.to_string())?;
      let base = REQUESTS.load(std::sync::atomic::Ordering::Relaxed);
      let t = Instant::now();
      d.contiguous_scannable_blocks(3_549_000 ..= 3_549_019).await.map_err(|e| e.to_string())?;
      Ok::<_, String>((REQUESTS.load(std::sync::atomic::Ordering::Relaxed) - base, t.elapsed().as_secs_f64()))
    })
    .await;
    match res {
      Ok(Ok((n, s))) => println!("{url:<45} 20 blocs : {n:>3} requêtes, {s:>5.1} s"),
      Ok(Err(e)) => println!("{url:<45} erreur : {e}"),
      Err(_) => println!("{url:<45} délai dépassé ({:.0} s)", t.elapsed().as_secs_f64()),
    }
  }
}

#[tokio::main]
async fn main() {
  let args: Vec<String> = std::env::args().collect();
  if args.get(1).map(String::as_str) == Some("probe") {
    return probe(&args[2 ..]).await;
  }
  if args.get(1).map(String::as_str) == Some("parallel") {
    return parallel(std::path::Path::new(&args[2]), args[3].parse().unwrap()).await;
  }
  if args.get(1).map(String::as_str) == Some("wallet") {
    // Bout en bout par le moteur de l'app (Tor + scan + sauvegarde), wallet jetable.
    return tokio::task::spawn_blocking(move || wallet(&args[2], args[3].parse().unwrap())).await.unwrap();
  }
  let dir = std::path::PathBuf::from(std::env::args().nth(1).expect("dossier"));
  let height: usize = std::env::args().nth(2).map_or(3_549_000, |h| h.parse().unwrap());
  let url = std::env::args().nth(3).unwrap_or("https://node2.monerodevs.org:18089".into());
  let ep = Endpoint::parse(&url, 18089).unwrap();
  const N: usize = 1000;

  let t = Instant::now();
  let tor = net::start_tor(&dir).await.unwrap();
  println!("Tor prêt en {:.1} s", t.elapsed().as_secs_f64());

  let t = Instant::now();
  let direct = tokio::time::timeout(std::time::Duration::from_secs(60), MoneroDaemon::new(Direct(ep.clone())))
    .await
    .expect("délai : MoneroDaemon::new en direct")
    .unwrap();
  println!("direct : nœud prêt en {:.1} s", t.elapsed().as_secs_f64());
  let (n, s) = fetch(&direct, height, N).await;
  println!("direct          : {n} blocs en {s:>6.1} s → {:>7.1} blocs/s", n as f64 / s);

  let via_tor = MoneroDaemon::new(NodeTransport::new(Some(tor.isolated_client()), ep.clone())).await.unwrap();
  let (n, s) = fetch(&via_tor, height + N, N).await;
  println!("Tor, 1 circuit  : {n} blocs en {s:>6.1} s → {:>7.1} blocs/s", n as f64 / s);

  for circuits in [4usize, 8] {
    let mut daemons = vec![];
    for _ in 0 .. circuits {
      daemons.push(MoneroDaemon::new(NodeTransport::new(Some(tor.isolated_client()), ep.clone())).await.unwrap());
    }
    // Plages distinctes d'un essai à l'autre : aucun cache côté nœud ne fausse la mesure.
    let start = height + 2 * N + if circuits == 4 { 0 } else { N };
    let per = N / circuits;
    let t = Instant::now();
    let tasks = daemons.into_iter().enumerate().map(|(i, d)| {
      let from = start + i * per;
      tokio::spawn(async move { fetch(&d, from, per).await.0 })
    });
    let mut total = 0;
    for task in tasks.collect::<Vec<_>>() {
      total += task.await.unwrap();
    }
    let s = t.elapsed().as_secs_f64();
    println!("Tor, {circuits} circuits : {total} blocs en {s:>6.1} s → {:>7.1} blocs/s", total as f64 / s);
  }
}
