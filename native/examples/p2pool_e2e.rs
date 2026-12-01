//! Essai de bout en bout de P2Pool embarqué, sur mainnet (wallet jetable, ~1 min de minage Éco) :
//! `cargo run --release -p metalxmr-native --example p2pool_e2e <dossier vide> <chemin du binaire p2pool>`
use serde_json::{json, Value};
use std::time::{Duration, Instant};

fn call(req: Value) -> Value {
  let res: Value = serde_json::from_str(&metalxmr_native::app::call(&req.to_string())).unwrap();
  assert!(res["ok"].as_bool().unwrap_or(false), "{} : {}", req["cmd"], res["error"]);
  res["data"].clone()
}

fn main() {
  let dir = std::env::args().nth(1).expect("dossier");
  let binary = std::env::args().nth(2).expect("binaire p2pool");
  call(json!({ "cmd": "init", "data_dir": dir }));
  call(json!({ "cmd": "tor_start" }));
  call(json!({ "cmd": "node_connect", "url": "https://node2.monerodevs.org:18089" }));
  let address = call(json!({ "cmd": "wallet_create", "net": "mainnet", "password": "mot de passe jetable, 25 car." }))["address"]
    .as_str()
    .unwrap()
    .to_owned();

  let start = Instant::now();
  call(json!({ "cmd": "p2pool_start", "binary": binary, "wallet": address }));
  loop {
    std::thread::sleep(Duration::from_secs(10));
    let s = call(json!({ "cmd": "p2pool_stats" }));
    println!("{:>4} s  p2pool {}", start.elapsed().as_secs(), s);
    if s["status"] == "ready" || s["status"] == "exited" || start.elapsed() > Duration::from_secs(300) {
      break;
    }
  }

  call(json!({ "cmd": "miner_start", "pool": "127.0.0.1:3333", "user": address, "profile": "eco" }));
  let mining = Instant::now();
  while mining.elapsed() < Duration::from_secs(75) {
    std::thread::sleep(Duration::from_secs(15));
    println!("{:>4} s  mineur {}", start.elapsed().as_secs(), call(json!({ "cmd": "miner_stats" })));
  }
  println!("p2pool {}", call(json!({ "cmd": "p2pool_stats" })));
  call(json!({ "cmd": "miner_stop" }));
  call(json!({ "cmd": "p2pool_stop" }));
  let pid_left = std::path::Path::new(&dir).join("p2pool/p2pool.pid").exists();
  println!("arrêté, fichier PID restant : {pid_left}");
}
