//! Essai de bout en bout des ajouts, à travers Tor :
//! `cargo run --release -p metalxmr-native --example features_e2e <dossier>`
//!
//! Mainnet : synchronisation avec vérification de la preuve de travail (un bloc au hasard par lot
//! est haché en RandomX et comparé au plancher), cours, difficulté, temps de réponse d'un nœud.
//! Stagenet : synchronisation pendant le verrouillage, puis reprise au déverrouillage.
use serde_json::{json, Value};

fn call(req: Value) -> Value {
  let t = std::time::Instant::now();
  let res: Value = serde_json::from_str(&metalxmr_native::app::call(&req.to_string())).unwrap();
  println!("{} ({:.1} s) → {res}", req["cmd"].as_str().unwrap(), t.elapsed().as_secs_f64());
  res
}

fn ok(res: &Value) -> bool {
  res["ok"].as_bool().unwrap_or(false)
}

fn main() {
  let dir = std::env::args().nth(1).expect("dossier de données");
  let password = "mot de passe d'essai";
  let mnemonic = metalxmr_core::Keys::generate().mnemonic().unwrap();

  call(json!({ "cmd": "init", "data_dir": dir }));
  assert!(ok(&call(json!({ "cmd": "tor_start" }))), "Tor n'a pas démarré");

  // Mainnet : preuve de travail.
  let node = "https://node2.monerodevs.org:18089";
  let connected = call(json!({ "cmd": "node_connect", "url": node }));
  assert!(ok(&connected), "nœud mainnet injoignable");
  let tip = connected["data"]["height"].as_u64().unwrap();
  assert!(ok(&call(json!({ "cmd": "node_ping", "url": node }))));
  let network = call(json!({ "cmd": "network_info" }));
  assert!(network["data"]["difficulty"].as_u64().unwrap() > 100_000_000_000, "difficulté mainnet");
  // Le cours peut être refusé aux sorties Tor : affiché, sans faire échouer l'essai.
  call(json!({ "cmd": "price" }));
  let _ = std::fs::remove_file(std::path::Path::new(&dir).join("wallet-mainnet-e2e.vault"));
  assert!(ok(&call(json!({
    "cmd": "wallet_restore", "net": "mainnet", "wallet": "e2e", "mnemonic": mnemonic.as_str(), "password": password,
    "restore_height": tip - 240,
  }))));
  for _ in 0 .. 20 {
    let res = call(json!({ "cmd": "sync", "max_blocks": 40, "pow": true }));
    assert!(ok(&res), "synchronisation mainnet avec preuve de travail");
    if res["data"]["done"].as_bool().unwrap() {
      break;
    }
  }
  call(json!({ "cmd": "wallet_close" }));

  // Stagenet : synchronisation pendant le verrouillage.
  let connected = call(json!({ "cmd": "node_connect", "url": "https://stagenet.xmr.kernal.eu:38089" }));
  assert!(ok(&connected), "nœud stagenet injoignable");
  let tip = connected["data"]["height"].as_u64().unwrap();
  let _ = std::fs::remove_file(std::path::Path::new(&dir).join("wallet-stagenet-e2e.vault"));
  assert!(ok(&call(json!({
    "cmd": "wallet_restore", "net": "stagenet", "wallet": "e2e", "mnemonic": mnemonic.as_str(), "password": password,
    "restore_height": tip - 1_500,
  }))));
  assert!(ok(&call(json!({ "cmd": "sync", "max_blocks": 300 }))));
  let before = call(json!({ "cmd": "wallet_info" }))["data"]["scanned_height"].as_u64().unwrap();
  call(json!({ "cmd": "wallet_close", "watch": true }));
  let mut watched = before;
  for _ in 0 .. 20 {
    let res = call(json!({ "cmd": "watch_sync", "max_blocks": 400 }));
    assert!(ok(&res) && res["data"]["watching"] == true, "synchronisation verrouillée");
    watched = res["data"]["scanned"].as_u64().unwrap();
    if res["data"]["done"].as_bool().unwrap() {
      break;
    }
  }
  assert!(watched > before + 1_000, "la synchro verrouillée n'a pas avancé : {before} → {watched}");
  let reopened = call(json!({ "cmd": "wallet_open", "net": "stagenet", "wallet": "e2e", "password": password }));
  assert_eq!(reopened["data"]["absorbed"], 0);
  assert_eq!(reopened["data"]["scanned_height"].as_u64().unwrap(), watched);
  // La suite se lit normalement, sans désaccord avec ce qui a été repris.
  let next = call(json!({ "cmd": "sync", "max_blocks": 100 }));
  assert!(ok(&next) && next["data"]["done"] == true);
  call(json!({ "cmd": "wallet_close" }));
  // L'état repris a bien été enregistré.
  let again = call(json!({ "cmd": "wallet_open", "net": "stagenet", "wallet": "e2e", "password": password }));
  assert!(again["data"]["scanned_height"].as_u64().unwrap() >= watched);
  println!("OK");
}
